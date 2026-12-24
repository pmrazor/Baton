//! What the editor works out from texts alone: languages, line endings, places, Git marks and blame.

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

/// What changed from `original` to `text`, from top to bottom. Gives a coarser answer at the deadline.
pub fn marks(original: &str, text: &str, deadline: Instant) -> Vec<Mark> {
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
            Some(Mark { rows, kind })
        })
        .collect()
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
}
