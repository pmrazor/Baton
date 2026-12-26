//! What the editor works out from texts alone: languages, line endings, places, what a reload changes,
//! Git marks and blame.

use std::{ops::Range, time::Instant};

use baton_core::gitblame::BlameHunk;
use gpui_component::input::{Rope, RopeExt as _};
use similar::{Algorithm, DiffTag, capture_diff_slices_deadline};

use crate::code::Place;

/// The highlighter's name for a file, `text` if it has none.
pub fn language(path: &str) -> &'static str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name {
        "Cargo.lock" | "uv.lock" | "poetry.lock" => return "toml",
        "PKGBUILD" | ".bashrc" | ".zshrc" | ".profile" | ".bash_profile" => return "bash",
        ".babelrc" | ".prettierrc" | ".eslintrc" => return "json",
        _ => {}
    }
    match name.rsplit_once('.').map(|(_, extension)| extension.to_ascii_lowercase()).as_deref() {
        Some("rs") => "rust",
        Some("ts" | "mts" | "cts") => "typescript",
        Some("tsx") => "tsx",
        Some("js" | "mjs" | "cjs" | "jsx") => "javascript",
        Some("json" | "jsonc" | "json5" | "webmanifest") => "json",
        Some("md" | "markdown" | "mdx") => "markdown",
        Some("py" | "pyi" | "pyw") => "python",
        Some("sh" | "bash" | "zsh" | "ksh") => "bash",
        Some("html" | "htm" | "xhtml" | "vue" | "svg" | "xml") => "html",
        Some("css" | "scss" | "less") => "css",
        Some("toml") => "toml",
        Some("yaml" | "yml") => "yaml",
        Some("diff" | "patch") => "diff",
        Some("go") => "go",
        Some("java") => "java",
        Some("c" | "h") => "c",
        Some("cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx") => "cpp",
        Some("lua") => "lua",
        _ => "text",
    }
}

/// Splits a file into the text to edit and whether every line of it ends with `\r\n`. A file that
/// mixes line endings is edited as it is, so that saving changes no other line.
pub fn from_disk(text: String) -> (String, bool) {
    let breaks = text.matches('\n').count();
    let crlf = breaks > 0 && text.matches("\r\n").count() == breaks;
    if crlf { (text.replace("\r\n", "\n"), true) } else { (text, false) }
}

/// The opposite of [`from_disk`]. Pasted `\r\n` doesn't become `\r\r\n`.
pub fn to_disk(text: &str, crlf: bool) -> String {
    if crlf { text.replace("\r\n", "\n").replace('\n', "\r\n") } else { text.to_owned() }
}

/// Where a place is in the text, in bytes; the nearest one if the text is shorter.
pub fn offset_of(text: &Rope, place: Place) -> usize {
    let row = place.line.max(1) - 1;
    if row >= text.lines_len() {
        return text.len();
    }
    let line = text.slice_line(row);
    let ahead = line.chars().take(place.column.max(1) - 1).take_while(|c| !matches!(c, '\n' | '\r'));
    text.line_start_offset(row) + ahead.map(char::len_utf8).sum::<usize>()
}

/// The opposite of [`offset_of`].
#[cfg(test)]
pub fn place_of(text: &Rope, offset: usize) -> Place {
    let point = text.offset_to_point(offset);
    let line = text.slice_line(point.row);
    let mut left = point.column;
    let ahead = line.chars().take_while(|c| {
        let before = left > 0;
        left = left.saturating_sub(c.len_utf8());
        before
    });
    Place { line: point.row + 1, column: ahead.count() + 1 }
}

/// The bytes of `old` and `new` that differ, `None` if the texts are the same. They are whole lines,
/// so no character, grapheme or CRLF is cut.
///
/// The range in `old` is either all of it or has a line break or two characters on one side, which
/// is what makes the editor record the replacement as an undo step of its own instead of as typing.
pub fn changed_lines(old: &str, new: &str) -> Option<(Range<usize>, Range<usize>)> {
    if old == new {
        return None;
    }
    let line_start =
        |text: &str, at: usize| text.as_bytes()[..at].iter().rposition(|b| *b == b'\n').map_or(0, |i| i + 1);
    let same = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let mut start = line_start(old, same);
    let mut tail = old[start..].bytes().rev().zip(new[start..].bytes().rev()).take_while(|(a, b)| a == b).count();
    let whole = |text: &str| {
        let at = text.len() - tail;
        at == start || text.as_bytes()[at - 1] == b'\n'
    };
    if !(whole(old) && whole(new)) {
        let ahead = old.as_bytes()[old.len() - tail..].iter().position(|b| *b == b'\n');
        tail = ahead.map_or(0, |i| tail - i - 1);
    }
    let (before, after) = (&old[start..old.len() - tail], &new[start..new.len() - tail]);
    if start > 0 && !before.contains('\n') && !after.contains('\n') && before.chars().nth(1).is_none() {
        start = line_start(old, start - 1);
    }
    Some((start..old.len() - tail, start..new.len() - tail))
}

/// Where byte offsets of `old` are in `new`, given [`changed_lines`]: on the same text if its line
/// stayed, else in the line that took its place.
pub fn follow<const N: usize>(
    old: &str,
    new: &str,
    (before, after): &(Range<usize>, Range<usize>),
    offsets: [usize; N],
    deadline: Instant,
) -> [usize; N] {
    let [a, b] = [&old[before.clone()], &new[after.clone()]].map(|text| text.split_inclusive('\n').collect::<Vec<_>>());
    let ops = capture_diff_slices_deadline(Algorithm::Myers, &a, &b, Some(deadline));
    let start_of = |lines: &[&str], row: usize| lines[..row].iter().map(|line| line.len()).sum::<usize>();
    offsets.map(|offset| {
        // Also an insertion right at the offset pushes it along.
        if offset >= before.end {
            return offset - before.end + after.end;
        }
        if offset < before.start {
            return offset;
        }
        let mut column = offset - before.start;
        let mut row = 0;
        while column >= a[row].len() {
            column -= a[row].len();
            row += 1;
        }
        let Some(op) = ops.iter().find(|op| op.old_range().contains(&row)) else { return after.start };
        let (from, to) = (op.old_range(), op.new_range());
        after.start
            + match op.tag() {
                DiffTag::Delete => start_of(&b, to.start),
                _ => {
                    let row_after = to.start + (row - from.start).min(to.len() - 1);
                    start_of(&b, row_after) + column_in(a[row], b[row_after], column)
                }
            }
    })
}

/// Where a column of `old` is in the line `new` that took its place.
fn column_in(old: &str, new: &str, column: usize) -> usize {
    let [old, new] = [old, new].map(|line| line.trim_end_matches(['\r', '\n']));
    let ahead = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    let tail = old.bytes().rev().zip(new.bytes().rev()).take_while(|(a, b)| a == b).count();
    let tail = tail.min(old.len() - ahead).min(new.len() - ahead);
    let left = old.len().saturating_sub(column);
    if left <= tail {
        return new.len() - left;
    }
    (0..=column.min(new.len())).rev().find(|&at| new.is_char_boundary(at)).unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkKind {
    Added,
    Modified,
    /// Lines are missing before this one, or after it if it is the last.
    Deleted,
}

/// Changed rows, counted from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mark {
    pub rows: Range<usize>,
    pub kind: MarkKind,
}

/// One changed block between `original` and `text`, in both line spaces (`split_inclusive('\n')`).
/// [`marks`] and change-revert both derive from this so gutter marks and edits never disagree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    pub mark: Mark,
    pub old_rows: Range<usize>,
    pub new_rows: Range<usize>,
}

/// All changed blocks from `original` to `text`, from top to bottom. Gives a coarser answer at the deadline.
pub fn diff_hunks(original: &str, text: &str, deadline: Instant) -> Vec<Hunk> {
    let [old, new] = [original, text].map(|text| text.split_inclusive('\n').collect::<Vec<_>>());
    let last = new.len().saturating_sub(1);
    capture_diff_slices_deadline(Algorithm::Myers, &old, &new, Some(deadline))
        .into_iter()
        .filter_map(|op| {
            let (kind, rows) = match op.tag() {
                DiffTag::Equal => return None,
                DiffTag::Insert => (MarkKind::Added, op.new_range()),
                DiffTag::Replace => (MarkKind::Modified, op.new_range()),
                DiffTag::Delete => {
                    let row = op.new_range().start.min(last);
                    (MarkKind::Deleted, row..row + 1)
                }
            };
            Some(Hunk {
                mark: Mark { rows, kind },
                old_rows: op.old_range(),
                new_rows: op.new_range(),
            })
        })
        .collect()
}

/// What changed from `original` to `text`, from top to bottom. Gives a coarser answer at the deadline.
#[cfg(test)]
pub fn marks(original: &str, text: &str, deadline: Instant) -> Vec<Mark> {
    diff_hunks(original, text, deadline).into_iter().map(|hunk| hunk.mark).collect()
}

/// The index in `marks` to jump to from 0-based `row`, wrapping around at either end.
pub fn next_mark(marks: &[Mark], row: usize, forward: bool) -> Option<usize> {
    if marks.is_empty() {
        return None;
    }
    if forward {
        Some(marks.iter().position(|mark| mark.rows.start > row).unwrap_or(0))
    } else {
        Some(marks.iter().rposition(|mark| mark.rows.end <= row).unwrap_or(marks.len() - 1))
    }
}

/// Old lines of a hunk from `original` (without a trailing newline), for preview popovers.
pub fn hunk_old_text(original: &str, hunk: &Hunk) -> String {
    if hunk.old_rows.is_empty() {
        return String::new();
    }
    let old: Vec<&str> = original.split_inclusive('\n').collect();
    let end = hunk.old_rows.end.min(old.len());
    let start = hunk.old_rows.start.min(end);
    let joined: String = old[start..end].concat();
    joined.strip_suffix('\n').unwrap_or(&joined).strip_suffix('\r').unwrap_or(joined.strip_suffix('\n').unwrap_or(&joined)).to_owned()
}

/// Maximum number of lines sent with full code; selections longer than this send only the reference line.
pub const MAX_CHAT_SNIPPET_LINES: usize = 300;

/// Formats a selection (or the cursor's current line when empty) as a Markdown reference block for chat.
pub fn format_chat_snippet(path: &str, text: &str, selection: Range<usize>) -> String {
    let start_off = selection.start.min(text.len());
    let end_off = selection.end.min(text.len()).max(start_off);
    let mut line_starts = vec![0usize];
    for (at, _) in text.match_indices('\n') {
        line_starts.push(at + 1);
    }
    let row_of = |offset: usize| line_starts.partition_point(|&start| start <= offset).saturating_sub(1);
    let line_end = |row: usize| {
        let raw_end = line_starts.get(row + 1).map_or(text.len(), |&next| next - 1);
        text[line_starts[row]..raw_end].strip_suffix('\r').map_or(raw_end, |s| line_starts[row] + s.len())
    };

    let (start_row, end_row, code) = if start_off == end_off {
        let row = row_of(start_off);
        let code = &text[line_starts[row]..line_end(row)];
        (row, row, code)
    } else {
        let start_row = row_of(start_off);
        let mut end_row = row_of(end_off);
        if end_row > start_row && end_off == line_starts[end_row] {
            end_row -= 1;
        }
        let raw = &text[start_off..end_off];
        let trimmed = raw.strip_suffix('\n').unwrap_or(raw);
        let trimmed = if raw.ends_with('\n') { trimmed.strip_suffix('\r').unwrap_or(trimmed) } else { trimmed };
        (start_row, end_row, trimmed)
    };

    let start_line = start_row + 1;
    let end_line = end_row + 1;
    let header = if start_line == end_line {
        format!("`{path}` {start_line}번째 줄")
    } else {
        format!("`{path}` {start_line}-{end_line}번째 줄")
    };
    if end_line - start_line + 1 > MAX_CHAT_SNIPPET_LINES {
        return header;
    }

    let fence_len = max_backtick_run(code).max(2) + 1;
    let fence = "`".repeat(fence_len);
    let lang = match language(path) {
        "text" => "",
        other => other,
    };
    format!("{header}\n{fence}{lang}\n{code}\n{fence}")
}

fn max_backtick_run(text: &str) -> usize {
    let (mut best, mut run) = (0usize, 0usize);
    for b in text.bytes() {
        if b == b'`' {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

/// The suffix to insert at the end of `existing` composer text so `snippet` is separated by a blank line.
pub fn append_chat_text(existing: &str, snippet: &str) -> String {
    let sep = if existing.is_empty() || existing.ends_with("\n\n") {
        ""
    } else if existing.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    format!("{sep}{snippet}")
}

/// The marks that touch `rows`.
pub fn marks_in(marks: &[Mark], rows: Range<usize>) -> &[Mark] {
    let start = marks.partition_point(|mark| mark.rows.end <= rows.start);
    let end = marks.partition_point(|mark| mark.rows.start < rows.end);
    &marks[start..end.max(start)]
}

/// Who last changed a line (counted from 1), if that is committed.
pub fn blame_line(hunks: &[BlameHunk], line: usize, now: i64) -> Option<String> {
    let hunk = hunks.iter().find(|hunk| {
        let start = hunk.start_line as usize;
        (start..start + hunk.line_count as usize).contains(&line)
    })?;
    (!hunk.is_uncommitted).then(|| format!("{} · {} · {}", hunk.author, ago(hunk.author_time, now), hunk.summary))
}

/// How long ago, both in Unix seconds.
fn ago(then: i64, now: i64) -> String {
    const HOUR: i64 = 3600;
    const DAY: i64 = 24 * HOUR;
    match now - then {
        ..60 => "방금".into(),
        s @ ..HOUR => format!("{}분 전", s / 60),
        s @ ..DAY => format!("{}시간 전", s / HOUR),
        s if s < 30 * DAY => format!("{}일 전", s / DAY),
        s if s < 365 * DAY => format!("{}개월 전", s / (30 * DAY)),
        s => format!("{}년 전", s / (365 * DAY)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn languages_come_from_the_file_name() {
        for (path, expected) in [
            ("src/main.rs", "rust"),
            ("a.b/App.TSX", "tsx"),
            ("Cargo.lock", "toml"),
            ("a/.zshrc", "bash"),
            ("x.patch", "diff"),
            ("a/main.go", "go"),
            ("src/Main.java", "java"),
            ("x.H", "c"),
            ("x.hpp", "cpp"),
            ("x.lua", "lua"),
            ("LICENSE", "text"),
            ("a.rs/data", "text"),
        ] {
            assert_eq!(language(path), expected, "{path}");
        }
    }

    #[test]
    fn line_endings_survive() {
        for (disk, text, crlf) in
            [("a\r\nb\r\n", "a\nb\n", true), ("a\nb", "a\nb", false), ("a\r\nb\n", "a\r\nb\n", false), ("a", "a", false)]
        {
            assert_eq!(from_disk(disk.into()), (text.into(), crlf));
            assert_eq!(to_disk(text, crlf), disk);
        }
        assert_eq!(to_disk("a\r\nb\n", true), "a\r\nb\r\n");
    }

    #[test]
    fn places_count_characters() {
        let text = Rope::from("가나다\nabc\n");
        let at = |line, column| offset_of(&text, Place { line, column });
        assert_eq!([at(1, 1), at(1, 3), at(1, 99), at(2, 2), at(0, 0), at(9, 1)], [0, 6, 9, 11, 0, 14]);
        for offset in [0, 6, 9, 11, 14] {
            assert_eq!(offset_of(&text, place_of(&text, offset)), offset);
        }
    }

    #[test]
    fn marks_name_the_changed_rows() {
        let marks_of = |old, new| {
            let marks = marks(old, new, Instant::now() + Duration::from_secs(5));
            marks.into_iter().map(|mark| (mark.kind, mark.rows)).collect::<Vec<_>>()
        };
        assert_eq!(
            marks_of("a\nb\nc\nd\n", "a\nB\nc\nd\ne\nf\n"),
            [(MarkKind::Modified, 1..2), (MarkKind::Added, 4..6)]
        );
        assert_eq!(marks_of("a\nb\nc\n", "a\nc\n"), [(MarkKind::Deleted, 1..2)]);
        assert_eq!(marks_of("a\nb\n", "a\n"), [(MarkKind::Deleted, 0..1)]);
        assert_eq!(marks_of("a\n", "a\n"), []);

        let all = [0..2, 5..6, 8..20].map(|rows| Mark { rows, kind: MarkKind::Added });
        assert_eq!(marks_in(&all, 5..9), &all[1..]);
        assert_eq!(marks_in(&all, 2..5), &[]);
        assert_eq!(marks_in(&all, 10..12), &all[2..]);
    }

    #[test]
    fn a_reload_changes_whole_lines() {
        let changed = |old: &'static str, new: &'static str| {
            changed_lines(old, new).map(|(before, after)| (&old[before], &new[after]))
        };
        assert_eq!(changed("a\nb\n", "a\nb\n"), None);
        for (old, new, expected) in [
            ("a\nb\nc\n", "a\nB\nc\n", ("b\n", "B\n")),
            ("a\nb\n", "x\na\nb\n", ("", "x\n")),
            ("a\nb\n", "a\nx\nb\n", ("", "x\n")),
            ("a\nb\nc\n", "a\nc\n", ("b\n", "")),
            // Korean letters share leading bytes, and a CRLF stays whole.
            ("가\n나다\n라\n", "가\n나닥\n라\n", ("나다\n", "나닥\n")),
            ("a\r\nb\r\n", "a\nb\r\n", ("a\r\n", "a\n")),
            // Too little to be an undo step of its own takes the line before along.
            ("a\n", "a\nb", ("a\n", "a\nb")),
            ("a\nb", "a\nc", ("a\nb", "a\nc")),
            ("a\nbc", "a\nbd", ("bc", "bd")),
            // All of it.
            ("a", "b", ("a", "b")),
            ("", "a", ("", "a")),
        ] {
            assert_eq!(changed(old, new), Some(expected), "{old:?} {new:?}");
        }
    }

    #[test]
    fn places_follow_their_text() {
        let after = |old: &str, new: &str, offset: usize| {
            let change = changed_lines(old, new).unwrap();
            follow(old, new, &change, [offset], Instant::now() + Duration::from_secs(5))[0]
        };
        let old = "one\ntwo\nthree\n";
        // Lines added above and at the very place.
        for offset in [4, 6, 8, old.len()] {
            assert_eq!(after(old, "new\none\nnew\ntwo\nthree\n", offset), offset + 8, "{offset}");
        }
        // Changes on both sides of a line that stayed.
        assert_eq!(after(old, "1\ntwo\n3\n", 6), 4);
        // Within a changed line: before the change, after it, and in it.
        assert_eq!(after(old, "one\ntWo\nthree\n", 4), 4);
        assert_eq!(after(old, "one\ntWo\nthree\n", 6), 6);
        assert_eq!(after("let a = b;\n", "let apple = b;\n", 8), 12);
        // Never inside a character.
        assert_eq!(after("abcd\n", "가\n", 2), 0);
        // A removed line leaves the place where it was.
        assert_eq!(after(old, "one\nthree\n", 6), 4);
    }

    #[test]
    fn blame_names_the_author_of_committed_lines() {
        let hunk = |start_line, is_uncommitted| BlameHunk {
            start_line,
            line_count: 2,
            hash: String::new(),
            author: "Kim".into(),
            author_time: 1000,
            summary: "Fix".into(),
            is_uncommitted,
        };
        let hunks = [hunk(1, false), hunk(3, true)];
        assert_eq!(blame_line(&hunks, 2, 1000 + 7300).as_deref(), Some("Kim · 2시간 전 · Fix"));
        assert_eq!(blame_line(&hunks, 3, 2000), None);
        assert_eq!(blame_line(&hunks, 9, 2000), None);
    }

    #[test]
    fn next_mark_jumps_and_wraps_around() {
        let m = [Mark { rows: 2..4, kind: MarkKind::Modified }, Mark { rows: 10..12, kind: MarkKind::Added }];
        assert_eq!(next_mark(&[], 0, true), None);
        assert_eq!(next_mark(&[], 0, false), None);

        // Forward: before first, inside first, between, at last, after last (wraps).
        assert_eq!(next_mark(&m, 0, true), Some(0));
        assert_eq!(next_mark(&m, 2, true), Some(1));
        assert_eq!(next_mark(&m, 3, true), Some(1));
        assert_eq!(next_mark(&m, 5, true), Some(1));
        assert_eq!(next_mark(&m, 10, true), Some(0));
        assert_eq!(next_mark(&m, 20, true), Some(0));

        // Backward: after last, inside last, at last, between, inside first (wraps), before first (wraps).
        assert_eq!(next_mark(&m, 20, false), Some(1));
        assert_eq!(next_mark(&m, 11, false), Some(0));
        assert_eq!(next_mark(&m, 10, false), Some(0));
        assert_eq!(next_mark(&m, 5, false), Some(0));
        assert_eq!(next_mark(&m, 3, false), Some(1));
        assert_eq!(next_mark(&m, 2, false), Some(1));
        assert_eq!(next_mark(&m, 0, false), Some(1));
    }

    #[test]
    fn chat_snippet_formats_lines_fences_languages_and_limits() {
        let code = "fn a() {\n    let s = \"```\";\n}\n";
        // Single line from collapsed cursor.
        assert_eq!(
            format_chat_snippet("src/a.rs", code, 0..0),
            "`src/a.rs` 1번째 줄\n```rust\nfn a() {\n```"
        );
        // Backticks inside selection lengthen fence beyond longest run.
        let line2_start = code.find("    let").unwrap();
        assert_eq!(
            format_chat_snippet("src/a.rs", code, line2_start..line2_start),
            "`src/a.rs` 2번째 줄\n````rust\n    let s = \"```\";\n````"
        );
        // Multi-line selection ending at col 0 of next line excludes that line.
        assert_eq!(
            format_chat_snippet("src/a.rs", code, 0..code.len()),
            "`src/a.rs` 1-3번째 줄\n````rust\nfn a() {\n    let s = \"```\";\n}\n````"
        );
        // Unknown language leaves fence tag empty.
        assert_eq!(
            format_chat_snippet("README.unknown", "hello\nworld", 0..11),
            "`README.unknown` 1-2번째 줄\n```\nhello\nworld\n```"
        );
        // Exactly 300 lines includes code; 301 lines sends only the reference line.
        let lines_300: String = (1..=300).map(|n| format!("line {n}\n")).collect();
        assert!(format_chat_snippet("a.rs", &lines_300, 0..lines_300.len()).contains("```rust\n"));
        let lines_301: String = (1..=301).map(|n| format!("line {n}\n")).collect();
        assert_eq!(format_chat_snippet("a.rs", &lines_301, 0..lines_301.len()), "`a.rs` 1-301번째 줄");

        // Appending preserves typed text with one blank line between.
        assert_eq!(append_chat_text("", "SNIP"), "SNIP");
        assert_eq!(append_chat_text("확인해 주세요", "SNIP"), "\n\nSNIP");
        assert_eq!(append_chat_text("확인해 주세요\n", "SNIP"), "\nSNIP");
        assert_eq!(append_chat_text("확인해 주세요\n\n", "SNIP"), "SNIP");
    }
}
