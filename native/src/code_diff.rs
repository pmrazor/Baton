//! Turns the two sides of a file into the unified patch gpui-component's diff view takes.

use std::{
    fmt::Write as _,
    time::{Duration, Instant},
};

use baton_core::gitdiff::GitDiffTexts;
use gpui_component::diff::DiffFile;
use similar::{Algorithm, DiffTag, capture_diff_slices_deadline, group_diff_ops};

/// From this many lines on, the patch leaves out unchanged parts instead of letting them unfold.
const WHOLE_FILE_LINES: usize = 20_000;

/// Added and removed line counts between `old` and `new`, with a short deadline.
pub fn line_counts(old: &str, new: &str) -> (u32, u32) {
    if old == new {
        return (0, 0);
    }
    let a: Vec<&str> = old.split_inclusive('\n').collect();
    let b: Vec<&str> = new.split_inclusive('\n').collect();
    let deadline = Instant::now() + Duration::from_millis(500);
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(deadline));
    let (mut added, mut removed) = (0u32, 0u32);
    for op in ops {
        if op.tag() != DiffTag::Equal {
            removed = removed.saturating_add(op.old_range().len() as u32);
            added = added.saturating_add(op.new_range().len() as u32);
        }
    }
    (added, removed)
}

/// The patch and what the view shows of it, or what to say instead.
pub fn compare(path: &str, orig_path: Option<&str>, texts: &GitDiffTexts) -> Result<(String, Vec<DiffFile>), String> {
    if texts.binary {
        return Err("바이너리 파일은 비교할 수 없어요".into());
    }
    let (old, new) = (texts.original.as_deref(), texts.modified.as_deref());
    let patch = patch(orig_path.unwrap_or(path), path, old, new).ok_or("바뀐 내용이 없어요")?;
    let files = DiffFile::parse(&patch).map_err(|err| format!("변경 내용을 표시하지 못했어요: {err}"))?;
    Ok((patch, files))
}

/// `None` if no line differs. A missing side is `/dev/null`.
fn patch(old_path: &str, new_path: &str, old: Option<&str>, new: Option<&str>) -> Option<String> {
    // Not `TextDiff::from_lines`: it also breaks lines at a lone `\r`, which a patch can't express.
    let [a, b] = [old, new].map(|text| text.unwrap_or_default().split_inclusive('\n').collect::<Vec<_>>());
    let lines = a.len().max(b.len());
    let context = if lines < WHOLE_FILE_LINES { lines } else { 3 };
    let deadline = Instant::now() + Duration::from_secs(3);
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(deadline));
    if ops.iter().all(|op| op.tag() == DiffTag::Equal) {
        return None;
    }

    let side = |prefix, path, text: Option<_>| text.map_or("/dev/null".into(), |_| quoted(prefix, path));
    let mut patch = format!("--- {}\n+++ {}\n", side("a/", old_path, old), side("b/", new_path, new));
    for group in group_diff_ops(ops, context) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else { continue };
        let old = range(first.old_range().start, last.old_range().end);
        let new = range(first.new_range().start, last.new_range().end);
        let _ = writeln!(patch, "@@ -{old} +{new} @@");
        for op in &group {
            if op.tag() == DiffTag::Equal {
                a[op.old_range()].iter().for_each(|line| push(&mut patch, ' ', line));
            } else {
                a[op.old_range()].iter().for_each(|line| push(&mut patch, '-', line));
                b[op.new_range()].iter().for_each(|line| push(&mut patch, '+', line));
            }
        }
    }
    Some(patch)
}

fn push(patch: &mut String, sign: char, line: &str) {
    patch.push(sign);
    patch.push_str(line);
    if !line.ends_with('\n') {
        patch.push_str("\n\\ No newline at end of file\n");
    }
}

/// `start` counts from 0; an empty range names the line before it.
fn range(start: usize, end: usize) -> String {
    let count = end - start;
    format!("{},{count}", start + usize::from(count > 0))
}

/// The path as Git writes it in a header.
fn quoted(prefix: &str, path: &str) -> String {
    if !path.contains(|c: char| c.is_control() || matches!(c, '"' | '\\')) {
        return format!("{prefix}{path}");
    }
    let mut out = format!("\"{prefix}");
    for c in path.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            c if c.is_ascii_control() => {
                let _ = write!(out, "\\{:03o}", c as u32);
            }
            c => out.push(c),
        }
    }
    out + "\""
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_component::diff::DiffFileStatus;

    fn texts(original: Option<&str>, modified: Option<&str>) -> GitDiffTexts {
        GitDiffTexts { original: original.map(Into::into), modified: modified.map(Into::into), binary: false }
    }

    #[test]
    fn patches_can_be_read_back() {
        for (old, new, added, deleted) in [
            ("a\nb\nc\n", "a\nB\nc\nd\n", 2, 1),
            ("a\nb", "a\nb\n", 1, 1),
            ("a\nb\n", "a\nc", 1, 1),
            ("a\r\nb\r\n", "a\r\nc\r\n", 1, 1),
            ("a\r\nb\r\n", "a\nb\n", 2, 2),
            ("a\rb\n", "a\rc\n", 1, 1),
            ("--- x\n@@ y\n", "+++ x\n@@ y\n", 1, 1),
            ("", "a\n", 1, 0),
        ] {
            let (_, files) = compare("src/a.rs", None, &texts(Some(old), Some(new))).unwrap();
            assert_eq!(files.len(), 1);
            assert_eq!(files[0].path().as_ref(), "src/a.rs");
            assert_eq!((files[0].additions(), files[0].deletions()), (added, deleted), "{old:?} {new:?}");
        }
    }

    #[test]
    fn missing_sides_and_odd_paths() {
        let status = |old, new| compare("a.txt", None, &texts(old, new)).unwrap().1[0].status();
        assert_eq!(status(None, Some("a")), DiffFileStatus::Added);
        assert_eq!(status(Some("a"), None), DiffFileStatus::Deleted);
        for path in ["with space.txt", "한글/\"따옴표\"\t\\.txt"] {
            let (_, files) = compare(path, Some("old name"), &texts(Some("a"), Some("b"))).unwrap();
            assert_eq!(files[0].path().as_ref(), path);
            assert_eq!(files[0].original_path().unwrap().as_ref(), "old name");
        }
    }

    #[test]
    fn long_files_leave_out_unchanged_parts() {
        let long = "x\n".repeat(WHOLE_FILE_LINES);
        let changed = |text: &str| compare("a", None, &texts(Some(text), Some(&format!("{text}y\n")))).unwrap().0;
        assert_eq!(changed(&long).lines().count(), 2 + 1 + 3 + 1);
        assert_eq!(changed(&"x\n".repeat(50)).lines().count(), 2 + 1 + 50 + 1);
    }

    #[test]
    fn says_why_there_is_nothing_to_show() {
        assert_eq!(compare("a", None, &texts(Some("a"), Some("a"))).err().unwrap(), "바뀐 내용이 없어요");
        let binary = GitDiffTexts { binary: true, ..texts(None, None) };
        assert_eq!(compare("a", None, &binary).err().unwrap(), "바이너리 파일은 비교할 수 없어요");
    }
}
