//! Pure text editing commands for the code editor: toggle line comment, select next occurrence,
//! move lines up/down, and copy lines up/down. All functions assume `\n` line endings.

use std::{
    ops::{Range, RangeInclusive},
    time::Instant,
};

/// A UTF-8 byte range and whether the caret is at its start (`reversed`), matching
/// `EditorState::selections()` / `set_selections()`.
pub type Selection = (Range<usize>, bool);

/// Editor commands exposed both via keyboard shortcuts and the command palette.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditCommand {
    ToggleComment,
    SelectNextOccurrence,
    MoveLinesUp,
    MoveLinesDown,
    CopyLinesUp,
    CopyLinesDown,
}

/// One atomic replacement covering the minimum affected lines, and the selections after it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
    pub selections: Vec<Selection>,
}

/// Comment tokens for a file language.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentStyle {
    /// Line comment prefix, e.g. `//` or `#`.
    Line(&'static str),
    /// Per-line block wrapper, e.g. `/*` ... `*/` or `<!--` ... `-->`.
    Block(&'static str, &'static str),
}

/// Comment tokens for `language` (from [`crate::code_text::language`]) and file `path`.
pub fn comment_style(language: &str, path: &str) -> Option<CommentStyle> {
    let ext = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    if matches!(ext.as_deref(), Some("scss" | "less")) {
        return Some(CommentStyle::Line("//"));
    }
    match language {
        "rust" | "typescript" | "tsx" | "javascript" | "json" | "go" | "c" | "cpp" | "java" => {
            Some(CommentStyle::Line("//"))
        }
        "lua" => Some(CommentStyle::Line("--")),
        "python" | "bash" | "yaml" | "toml" => Some(CommentStyle::Line("#")),
        "css" => Some(CommentStyle::Block("/*", "*/")),
        "html" | "markdown" => Some(CommentStyle::Block("<!--", "-->")),
        _ => None,
    }
}

/// Byte span of one line excluding its trailing `\n`.
#[derive(Clone, Copy, Debug)]
struct Line {
    start: usize,
    end: usize,
}

impl Line {
    fn len(self) -> usize {
        self.end - self.start
    }

    fn as_str(self, text: &str) -> &str {
        &text[self.start..self.end]
    }
}

/// Splits `text` on `\n` so that `text` equals the lines joined by `\n`.
fn split_lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut start = 0;
    for (at, _) in text.match_indices('\n') {
        lines.push(Line { start, end: at });
        start = at + 1;
    }
    lines.push(Line { start, end: text.len() });
    lines
}

/// Index of the line containing byte `offset` (`offset <= text.len()`).
fn line_of_offset(lines: &[Line], offset: usize) -> usize {
    let i = lines.partition_point(|line| line.end < offset);
    i.min(lines.len() - 1)
}

/// Inclusive line range touched by a single selection. A non-empty selection ending at column 0
/// of a line does not include that line.
fn selection_lines(lines: &[Line], range: &Range<usize>) -> RangeInclusive<usize> {
    let start = line_of_offset(lines, range.start);
    if range.is_empty() {
        return start..=start;
    }
    let mut end = line_of_offset(lines, range.end);
    if end > start && range.end == lines[end].start {
        end -= 1;
    }
    start..=end
}

/// Whether `range` is non-empty and ends at column 0 of the line following `end_line`.
fn ends_at_next_line_start(lines: &[Line], range: &Range<usize>) -> Option<usize> {
    if range.is_empty() {
        return None;
    }
    let end = line_of_offset(lines, range.end);
    (end > 0 && range.end == lines[end].start).then(|| end - 1)
}

fn leading_indent(line: &str) -> usize {
    line.bytes().take_while(|b| matches!(b, b' ' | b'\t')).count()
}

fn trailing_ws(line: &str) -> usize {
    line.bytes().rev().take_while(|b| matches!(b, b' ' | b'\t')).count()
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Byte splice within the original text, used to remap selection endpoints after commenting.
#[derive(Clone, Copy)]
struct Splice {
    start: usize,
    end: usize,
    new_len: usize,
    /// For zero-width insertions at `start`: `true` shifts an endpoint sitting right at `start`
    /// forward (prefix), `false` leaves it before the inserted text (suffix).
    shift_at_start: bool,
}

fn map_offset_through_splices(offset: usize, splices: &[Splice]) -> usize {
    let mut out = offset as isize;
    for s in splices {
        let old_len = s.end - s.start;
        let delta = s.new_len as isize - old_len as isize;
        if old_len == 0 {
            if offset > s.start || (s.shift_at_start && offset == s.start) {
                out += delta;
            }
        } else if offset >= s.end {
            out += delta;
        } else if offset > s.start {
            // Inside a deleted/replaced token: clamp to the splice start (adjusted by earlier splices).
            out -= (offset - s.start) as isize;
        }
    }
    out.max(0) as usize
}

/// Toggles line comments on all lines touched by `selections`.
pub fn toggle_comment(text: &str, selections: &[Selection], language: &str, path: &str) -> Option<Edit> {
    let style = comment_style(language, path)?;
    if selections.is_empty() {
        return None;
    }
    let lines = split_lines(text);

    // Collect sorted, unique touched line indices.
    let mut touched = Vec::new();
    for (range, _) in selections {
        touched.extend(selection_lines(&lines, range));
    }
    touched.sort_unstable();
    touched.dedup();

    let non_blank: Vec<usize> = touched.iter().copied().filter(|&r| !is_blank(lines[r].as_str(text))).collect();

    // Only blank lines touched.
    if non_blank.is_empty() {
        // Single collapsed cursor on a blank line: insert comment token at the end of the line.
        if touched.len() == 1 && selections.len() == 1 && selections[0].0.is_empty() {
            let line = lines[touched[0]];
            let (inserted, cursor_offset) = match style {
                CommentStyle::Line(tok) => (format!("{tok} "), line.end + tok.len() + 1),
                CommentStyle::Block(open, close) => (format!("{open}  {close}"), line.end + open.len() + 1),
            };
            return Some(Edit {
                range: line.end..line.end,
                text: inserted,
                selections: vec![(cursor_offset..cursor_offset, false)],
            });
        }
        return None;
    }

    let all_commented = non_blank.iter().all(|&r| is_line_commented(lines[r].as_str(text), style));
    let min_indent = non_blank.iter().map(|&r| leading_indent(lines[r].as_str(text))).min().unwrap_or(0);

    let first = *non_blank.first()?;
    let last = *non_blank.last()?;
    let mut splices = Vec::new();
    let mut new_text = String::new();
    let mut non_blank_iter = non_blank.iter().copied().peekable();

    for (r, &line) in lines.iter().enumerate().take(last + 1).skip(first) {
        if r > first {
            new_text.push('\n');
        }
        let s = line.as_str(text);
        if non_blank_iter.peek() == Some(&r) {
            non_blank_iter.next();
            if all_commented {
                uncomment_line(s, line.start, style, &mut new_text, &mut splices);
            } else {
                comment_line(s, line.start, min_indent, style, &mut new_text, &mut splices);
            }
        } else {
            new_text.push_str(s);
        }
    }

    let new_selections = selections
        .iter()
        .map(|(range, reversed)| {
            let start = map_offset_through_splices(range.start, &splices);
            let end = map_offset_through_splices(range.end, &splices);
            (start..end, *reversed && start != end)
        })
        .collect();

    Some(Edit { range: lines[first].start..lines[last].end, text: new_text, selections: new_selections })
}

fn is_line_commented(line: &str, style: CommentStyle) -> bool {
    match style {
        CommentStyle::Line(tok) => line.trim_start().starts_with(tok),
        CommentStyle::Block(open, close) => {
            let trimmed = line.trim();
            trimmed.len() >= open.len() + close.len() && trimmed.starts_with(open) && trimmed.ends_with(close)
        }
    }
}

fn comment_line(
    line: &str,
    line_start: usize,
    min_indent: usize,
    style: CommentStyle,
    out: &mut String,
    splices: &mut Vec<Splice>,
) {
    match style {
        CommentStyle::Line(tok) => {
            let at = min_indent.min(line.len());
            out.push_str(&line[..at]);
            out.push_str(tok);
            out.push(' ');
            out.push_str(&line[at..]);
            splices.push(Splice {
                start: line_start + at,
                end: line_start + at,
                new_len: tok.len() + 1,
                shift_at_start: true,
            });
        }
        CommentStyle::Block(open, close) => {
            let indent = leading_indent(line);
            let trailing = trailing_ws(line);
            let content_end = line.len() - trailing;
            out.push_str(&line[..indent]);
            out.push_str(open);
            out.push(' ');
            out.push_str(&line[indent..content_end]);
            out.push(' ');
            out.push_str(close);
            out.push_str(&line[content_end..]);
            splices.push(Splice {
                start: line_start + indent,
                end: line_start + indent,
                new_len: open.len() + 1,
                shift_at_start: true,
            });
            splices.push(Splice {
                start: line_start + content_end,
                end: line_start + content_end,
                new_len: close.len() + 1,
                shift_at_start: false,
            });
        }
    }
}

fn uncomment_line(
    line: &str,
    line_start: usize,
    style: CommentStyle,
    out: &mut String,
    splices: &mut Vec<Splice>,
) {
    match style {
        CommentStyle::Line(tok) => {
            let indent = leading_indent(line);
            let after_tok = indent + tok.len();
            let remove_end = if line.as_bytes().get(after_tok) == Some(&b' ') { after_tok + 1 } else { after_tok };
            out.push_str(&line[..indent]);
            out.push_str(&line[remove_end..]);
            splices.push(Splice {
                start: line_start + indent,
                end: line_start + remove_end,
                new_len: 0,
                shift_at_start: false,
            });
        }
        CommentStyle::Block(open, close) => {
            let indent = leading_indent(line);
            let trailing = trailing_ws(line);
            let content_end = line.len() - trailing;
            let open_end = indent + open.len();
            let close_start = content_end - close.len();
            // Strip at most one space after `open` and at most one space before `close` without
            // overlapping when the inner content is a single space (e.g. `/* */`).
            let inner_start = if open_end < close_start && line.as_bytes()[open_end] == b' ' {
                open_end + 1
            } else {
                open_end
            };
            let inner_end = if close_start > inner_start && line.as_bytes()[close_start - 1] == b' ' {
                close_start - 1
            } else {
                close_start
            };
            out.push_str(&line[..indent]);
            out.push_str(&line[inner_start..inner_end]);
            out.push_str(&line[content_end..]);
            splices.push(Splice {
                start: line_start + indent,
                end: line_start + inner_start,
                new_len: 0,
                shift_at_start: false,
            });
            splices.push(Splice {
                start: line_start + inner_end,
                end: line_start + content_end,
                new_len: 0,
                shift_at_start: false,
            });
        }
    }
}

/// Selects the word under an empty cursor, or adds the next occurrence of the active selection,
/// wrapping around and skipping already-selected ranges.
///
/// Returns `(new_selections, whole_word)` where `new_selections[0]` is the newly active selection,
/// and `whole_word` tells the caller whether subsequent presses should stay whole-word.
pub fn select_next_occurrence(
    text: &str,
    selections: &[Selection],
    whole_word: bool,
) -> Option<(Vec<Selection>, bool)> {
    let (active_range, active_reversed) = selections.first()?;
    if active_range.is_empty() {
        let word = word_at(text, active_range.start)?;
        let mut next = Vec::with_capacity(selections.len());
        next.push((word, false));
        next.extend(selections.iter().skip(1).cloned());
        return Some((next, true));
    }

    let needle = &text[active_range.clone()];
    let found = find_next_match(text, needle, active_range.end, whole_word, selections)?;
    let mut next = Vec::with_capacity(selections.len() + 1);
    next.push((found, *active_reversed));
    next.extend(selections.iter().cloned());
    Some((next, whole_word))
}

fn word_at(text: &str, offset: usize) -> Option<Range<usize>> {
    let offset = offset.min(text.len());
    let before = text[..offset].chars().next_back().is_some_and(is_word_char);
    let after = text[offset..].chars().next().is_some_and(is_word_char);
    if !before && !after {
        return None;
    }
    let start = text[..offset]
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_word_char(c))
        .last()
        .map_or(offset, |(i, _)| i);
    let end = offset
        + text[offset..]
            .char_indices()
            .take_while(|&(_, c)| is_word_char(c))
            .last()
            .map_or(0, |(i, c)| i + c.len_utf8());
    (start < end).then_some(start..end)
}

fn is_whole_word(text: &str, range: &Range<usize>) -> bool {
    let left_ok = text[..range.start].chars().next_back().is_none_or(|c| !is_word_char(c));
    let right_ok = text[range.end..].chars().next().is_none_or(|c| !is_word_char(c));
    left_ok && right_ok
}

fn overlaps_any(range: &Range<usize>, selections: &[Selection]) -> bool {
    selections.iter().any(|(sel, _)| {
        if sel.is_empty() {
            range.start <= sel.start && sel.start <= range.end
        } else {
            sel.start < range.end && range.start < sel.end
        }
    })
}

fn find_next_match(
    text: &str,
    needle: &str,
    search_from: usize,
    whole_word: bool,
    selections: &[Selection],
) -> Option<Range<usize>> {
    if needle.is_empty() || needle.len() > text.len() {
        return None;
    }
    let check = |cand: &Range<usize>| (!whole_word || is_whole_word(text, cand)) && !overlaps_any(cand, selections);

    // Search forward from `search_from` to end of file.
    let mut pos = search_from;
    while pos + needle.len() <= text.len() {
        let Some(rel) = text[pos..].find(needle) else { break };
        let start = pos + rel;
        let cand = start..start + needle.len();
        if check(&cand) {
            return Some(cand);
        }
        pos = start + text[start..].chars().next()?.len_utf8();
    }

    // Wrap around from 0 up to `search_from`.
    let mut pos = 0;
    while pos < search_from && pos + needle.len() <= text.len() {
        let Some(rel) = text[pos..].find(needle) else { break };
        let start = pos + rel;
        if start >= search_from {
            break;
        }
        let cand = start..start + needle.len();
        if check(&cand) {
            return Some(cand);
        }
        pos = start + text[start..].chars().next()?.len_utf8();
    }

    None
}

/// Merges sorted line ranges. When `merge_adjacent` is true, touching ranges (`a..=b` and `b+1..=c`)
/// are merged into one block; otherwise only overlapping ranges are merged.
fn merge_line_blocks(lines: &[Line], selections: &[Selection], merge_adjacent: bool) -> Vec<RangeInclusive<usize>> {
    let mut ranges: Vec<RangeInclusive<usize>> = selections.iter().map(|(r, _)| selection_lines(lines, r)).collect();
    ranges.sort_by_key(|r| (*r.start(), *r.end()));
    let mut merged: Vec<RangeInclusive<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            let limit = if merge_adjacent { last.end().saturating_add(1) } else { *last.end() };
            if *range.start() <= limit {
                *last = *last.start()..=(*last.end()).max(*range.end());
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

/// Moves each block of selected lines up (`up == true`) or down (`up == false`) by one line.
pub fn move_lines(text: &str, selections: &[Selection], up: bool) -> Option<Edit> {
    if selections.is_empty() {
        return None;
    }
    let lines = split_lines(text);
    // The empty rest after a final line break is not a line: moving across it would lose that line break.
    let count = lines.len() - usize::from(text.ends_with('\n'));
    let blocks = merge_line_blocks(&lines, selections, true);
    let movable: Vec<RangeInclusive<usize>> = blocks
        .into_iter()
        .filter(|b| *b.start() < count)
        .map(|b| *b.start()..=(*b.end()).min(count - 1))
        .filter(|b| if up { *b.start() > 0 } else { *b.end() + 1 < count })
        .collect();
    if movable.is_empty() {
        return None;
    }

    let first = if up { *movable[0].start() - 1 } else { *movable[0].start() };
    let last = if up { *movable.last()?.end() } else { *movable.last()?.end() + 1 };

    let mut order: Vec<usize> = (first..=last).collect();
    for block in &movable {
        if up {
            let lo = *block.start() - 1 - first;
            let hi = *block.end() - first;
            order[lo..=hi].rotate_left(1);
        } else {
            let lo = *block.start() - first;
            let hi = *block.end() + 1 - first;
            order[lo..=hi].rotate_right(1);
        }
    }

    let mut new_text = String::with_capacity(lines[last].end - lines[first].start);
    let mut new_starts = vec![0usize; last - first + 1];
    let mut pos = lines[first].start;
    for (i, &orig) in order.iter().enumerate() {
        if i > 0 {
            new_text.push('\n');
            pos += 1;
        }
        new_starts[orig - first] = pos;
        let s = lines[orig].as_str(text);
        new_text.push_str(s);
        pos += s.len();
    }

    let start_of = |orig: usize| {
        if (first..=last).contains(&orig) { new_starts[orig - first] } else { lines[orig].start }
    };
    let map_point = |offset: usize| {
        let orig = line_of_offset(&lines, offset);
        start_of(orig) + (offset - lines[orig].start)
    };
    let total_len = text.len();
    let new_selections = selections
        .iter()
        .map(|(range, reversed)| {
            let start = map_point(range.start);
            let end = if range.is_empty() {
                start
            } else if let Some(end_line) = ends_at_next_line_start(&lines, range) {
                (start_of(end_line) + lines[end_line].len() + 1).min(total_len)
            } else {
                map_point(range.end)
            };
            (start..end, *reversed && start != end)
        })
        .collect();

    Some(Edit { range: lines[first].start..lines[last].end, text: new_text, selections: new_selections })
}

/// Duplicates each block of selected lines. When `down` is true, selections move to the lower copy;
/// when `down` is false, selections stay on the upper copy.
pub fn copy_lines(text: &str, selections: &[Selection], down: bool) -> Option<Edit> {
    if selections.is_empty() {
        return None;
    }
    let lines = split_lines(text);
    let blocks = merge_line_blocks(&lines, selections, false);
    let first = *blocks[0].start();
    let last = *blocks.last()?.end();

    let mut new_text = String::new();
    let mut upper_starts = vec![0usize; last - first + 1];
    let mut lower_starts = vec![0usize; last - first + 1];
    let mut pos = lines[first].start;
    let mut bi = 0;
    let mut r = first;
    let mut emitted = false;

    while r <= last {
        if bi < blocks.len() && *blocks[bi].start() == r {
            let block = &blocks[bi];
            for k in *block.start()..=*block.end() {
                if emitted {
                    new_text.push('\n');
                    pos += 1;
                }
                emitted = true;
                upper_starts[k - first] = pos;
                let s = lines[k].as_str(text);
                new_text.push_str(s);
                pos += s.len();
            }
            for k in *block.start()..=*block.end() {
                new_text.push('\n');
                pos += 1;
                lower_starts[k - first] = pos;
                let s = lines[k].as_str(text);
                new_text.push_str(s);
                pos += s.len();
            }
            r = *block.end() + 1;
            bi += 1;
        } else {
            if emitted {
                new_text.push('\n');
                pos += 1;
            }
            emitted = true;
            upper_starts[r - first] = pos;
            lower_starts[r - first] = pos;
            let s = lines[r].as_str(text);
            new_text.push_str(s);
            pos += s.len();
            r += 1;
        }
    }

    let old_span = lines[last].end - lines[first].start;
    let new_total_len = text.len() - old_span + new_text.len();
    let starts = if down { &lower_starts } else { &upper_starts };
    let map_point = |offset: usize| {
        let orig = line_of_offset(&lines, offset);
        starts[orig - first] + (offset - lines[orig].start)
    };

    let new_selections = selections
        .iter()
        .map(|(range, reversed)| {
            let start = map_point(range.start);
            let end = if range.is_empty() {
                start
            } else if let Some(end_line) = ends_at_next_line_start(&lines, range) {
                (starts[end_line - first] + lines[end_line].len() + 1).min(new_total_len)
            } else {
                map_point(range.end)
            };
            (start..end, *reversed && start != end)
        })
        .collect();

    Some(Edit { range: lines[first].start..lines[last].end, text: new_text, selections: new_selections })
}

/// 0-based half-open row ranges touched by `selections` (a non-empty selection ending at column 0
/// of a line does not include that line).
pub fn touched_rows(text: &str, selections: &[Selection]) -> Vec<Range<usize>> {
    let lines = split_lines(text);
    selections
        .iter()
        .map(|(range, _)| {
            let r = selection_lines(&lines, range);
            *r.start()..*r.end() + 1
        })
        .collect()
}

/// Reverts every Git-diff hunk whose gutter mark overlaps any range in `rows`, returning one atomic [`Edit`].
/// Uses [`crate::code_text::diff_hunks`] so marks and reverts never disagree.
pub fn revert_change(base: &str, text: &str, rows: &[Range<usize>], deadline: Instant) -> Option<Edit> {
    if rows.is_empty() {
        return None;
    }
    let hunks = crate::code_text::diff_hunks(base, text, deadline);
    let touched: Vec<&crate::code_text::Hunk> = hunks
        .iter()
        .filter(|hunk| {
            rows.iter().any(|r| !r.is_empty() && hunk.mark.rows.start < r.end && r.start < hunk.mark.rows.end)
        })
        .collect();
    if touched.is_empty() {
        return None;
    }
    let old_lines: Vec<&str> = base.split_inclusive('\n').collect();
    let new_lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut new_starts = Vec::with_capacity(new_lines.len() + 1);
    let mut pos = 0usize;
    for line in &new_lines {
        new_starts.push(pos);
        pos += line.len();
    }
    new_starts.push(pos);

    let first_new = touched.first()?.new_rows.start;
    let last_new = touched.last()?.new_rows.end;
    let edit_range = new_starts[first_new]..new_starts[last_new];

    let mut replacement = String::new();
    let mut cursor_row = first_new;
    for hunk in &touched {
        if hunk.new_rows.start > cursor_row {
            for line in &new_lines[cursor_row..hunk.new_rows.start] {
                replacement.push_str(line);
            }
        }
        for line in &old_lines[hunk.old_rows.clone()] {
            replacement.push_str(line);
        }
        cursor_row = hunk.new_rows.end;
    }

    let new_total_len = text.len() - edit_range.len() + replacement.len();
    let caret = edit_range.start.min(new_total_len);
    Some(Edit { range: edit_range, text: replacement, selections: vec![(caret..caret, false)] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_text::{from_disk, language, to_disk};
    use std::time::Duration;

    fn apply(text: &str, edit: &Edit) -> String {
        let mut out = String::with_capacity(text.len() - edit.range.len() + edit.text.len());
        out.push_str(&text[..edit.range.start]);
        out.push_str(&edit.text);
        out.push_str(&text[edit.range.end..]);
        out
    }

    #[test]
    fn comment_styles_follow_language_and_path() {
        for (path, expected) in [
            ("a.rs", Some(CommentStyle::Line("//"))),
            ("a.java", Some(CommentStyle::Line("//"))),
            ("a.ts", Some(CommentStyle::Line("//"))),
            ("a.tsx", Some(CommentStyle::Line("//"))),
            ("a.js", Some(CommentStyle::Line("//"))),
            ("a.json", Some(CommentStyle::Line("//"))),
            ("a.py", Some(CommentStyle::Line("#"))),
            ("a.sh", Some(CommentStyle::Line("#"))),
            ("a.yaml", Some(CommentStyle::Line("#"))),
            ("a.toml", Some(CommentStyle::Line("#"))),
            ("a.css", Some(CommentStyle::Block("/*", "*/"))),
            ("a.scss", Some(CommentStyle::Line("//"))),
            ("a.LESS", Some(CommentStyle::Line("//"))),
            ("a.html", Some(CommentStyle::Block("<!--", "-->"))),
            ("a.md", Some(CommentStyle::Block("<!--", "-->"))),
            ("a.txt", None),
            ("a.diff", None),
            ("a.scss/readme", None),
        ] {
            assert_eq!(comment_style(language(path), path), expected, "{path}");
        }
    }

    #[test]
    fn toggle_comment_line_tokens_indent_and_blank_lines() {
        let text = "  let a = 1;\n\n    let b = 2;\n";
        let sel = vec![(0..text.len(), false)];
        let edit = toggle_comment(text, &sel, "rust", "a.rs").unwrap();
        let after = apply(text, &edit);
        assert_eq!(after, "  // let a = 1;\n\n  //   let b = 2;\n");
        // Selection ended at col 0 of the trailing empty line; line 3 is untouched.
        assert_eq!(edit.range, 0..text.len() - 1);

        // Toggling again uncomments back to exact original.
        let edit2 = toggle_comment(&after, &edit.selections, "rust", "a.rs").unwrap();
        assert_eq!(apply(&after, &edit2), text);
    }

    #[test]
    fn toggle_comment_partial_comments_then_uncomments() {
        let text = "// one\ntwo\n";
        let edit = toggle_comment(text, &[(0..10, false)], "rust", "a.rs").unwrap();
        let after = apply(text, &edit);
        assert_eq!(after, "// // one\n// two\n");

        let edit2 = toggle_comment(&after, &edit.selections, "rust", "a.rs").unwrap();
        assert_eq!(apply(&after, &edit2), text);
    }

    #[test]
    fn toggle_comment_uncomment_without_space_and_tabs() {
        let text = "\t#hello\n\t#  world";
        let edit = toggle_comment(text, &[(0..text.len(), false)], "python", "a.py").unwrap();
        assert_eq!(apply(text, &edit), "\thello\n\t world");

        // Tabs indent commenting.
        let tabs = "\ta\n\t\tb";
        let edit = toggle_comment(tabs, &[(0..tabs.len(), false)], "python", "a.py").unwrap();
        assert_eq!(apply(tabs, &edit), "\t# a\n\t# \tb");
    }

    #[test]
    fn toggle_comment_block_forms_and_korean() {
        let css = "  color: red;\n  background: blue;\n";
        let edit = toggle_comment(css, &[(2..34, true)], "css", "a.css").unwrap();
        let after = apply(css, &edit);
        assert_eq!(after, "  /* color: red; */\n  /* background: blue; */\n");
        assert_eq!(edit.selections, vec![(5..46, true)]);
        let edit2 = toggle_comment(&after, &edit.selections, "css", "a.css").unwrap();
        assert_eq!(apply(&after, &edit2), css);
        assert_eq!(edit2.selections, vec![(2..34, true)]);

        let md = "  # 안녕하세요\n";
        let edit = toggle_comment(md, &[(4..10, false)], "markdown", "a.md").unwrap();
        let after = apply(md, &edit);
        assert_eq!(after, "  <!-- # 안녕하세요 -->\n");
        assert_eq!(&after[edit.selections[0].0.clone()], "안녕");
        let edit2 = toggle_comment(&after, &edit.selections, "markdown", "a.md").unwrap();
        assert_eq!(apply(&after, &edit2), md);
        assert_eq!(edit2.selections, vec![(4..10, false)]);

        // Block uncomment with tight tokens and single-space interior.
        let tight = "/*a*/\n/* */";
        let edit = toggle_comment(tight, &[(0..tight.len(), false)], "css", "a.css").unwrap();
        assert_eq!(apply(tight, &edit), "a\n");
    }

    #[test]
    fn toggle_comment_scss_uses_slashes_and_text_does_nothing() {
        let text = "  $x: 1;";
        let edit = toggle_comment(text, &[(0..0, false)], "css", "a.scss").unwrap();
        assert_eq!(apply(text, &edit), "  // $x: 1;");
        assert!(toggle_comment(text, &[(0..0, false)], "text", "a.txt").is_none());
        assert!(toggle_comment(text, &[(0..0, false)], "diff", "a.patch").is_none());
    }

    #[test]
    fn toggle_comment_blank_lines_and_empty_file() {
        // Single cursor on empty file inserts token and round-trips.
        let edit = toggle_comment("", &[(0..0, false)], "rust", "a.rs").unwrap();
        assert_eq!(apply("", &edit), "// ");
        assert_eq!(edit.selections, vec![(3..3, false)]);
        let back = toggle_comment("// ", &edit.selections, "rust", "a.rs").unwrap();
        assert_eq!(apply("// ", &back), "");
        assert_eq!(back.selections, vec![(0..0, false)]);

        // Block comment on blank indented line puts cursor inside.
        let edit = toggle_comment("  ", &[(2..2, false)], "css", "a.css").unwrap();
        assert_eq!(apply("  ", &edit), "  /*  */");
        assert_eq!(edit.selections, vec![(5..5, false)]);
        let back = toggle_comment("  /*  */", &edit.selections, "css", "a.css").unwrap();
        assert_eq!(apply("  /*  */", &back), "  ");

        // Multiple blank lines or non-empty blank selection: do nothing.
        assert!(toggle_comment("\n\n", &[(0..2, false)], "rust", "a.rs").is_none());
        assert!(toggle_comment("   \n", &[(0..3, false)], "rust", "a.rs").is_none());
    }

    #[test]
    fn toggle_comment_selection_ending_at_col_0_excludes_next_line_and_multi_cursor() {
        let text = "one\ntwo\nthree\n";
        // Selection `0..4` covers "one\n", ending at col 0 of "two".
        let edit = toggle_comment(text, &[(0..4, false)], "rust", "a.rs").unwrap();
        assert_eq!(apply(text, &edit), "// one\ntwo\nthree\n");
        assert_eq!(edit.range, 0..3);

        // Disjoint cursors on line 0 and line 2 leave line 1 untouched.
        let edit = toggle_comment(text, &[(9..9, false), (1..1, false)], "rust", "a.rs").unwrap();
        assert_eq!(apply(text, &edit), "// one\ntwo\n// three\n");
        assert_eq!(edit.selections, vec![(15..15, false), (4..4, false)]);
    }

    #[test]
    fn select_next_occurrence_word_whole_word_wrap_and_korean() {
        let text = "foo foobar Foo foo";
        // Start from empty cursor inside first `foo`.
        let (s1, ww1) = select_next_occurrence(text, &[(1..1, false)], false).unwrap();
        assert_eq!((s1.clone(), ww1), (vec![(0..3, false)], true));

        // Next skips `foobar` (whole-word) and `Foo` (case sensitive), picks last `foo`.
        let (s2, ww2) = select_next_occurrence(text, &s1, ww1).unwrap();
        assert_eq!((s2.clone(), ww2), (vec![(15..18, false), (0..3, false)], true));

        // All whole-word occurrences already selected.
        assert!(select_next_occurrence(text, &s2, ww2).is_none());

        // Without whole-word (manual selection), `foobar`'s `foo` matches too.
        let (m1, ww) = select_next_occurrence(text, &[(0..3, true)], false).unwrap();
        assert_eq!((m1.clone(), ww), (vec![(4..7, true), (0..3, true)], false));

        // Wrap around from last occurrence.
        let (w1, _) = select_next_occurrence(text, &[(15..18, false)], true).unwrap();
        assert_eq!(w1, vec![(0..3, false), (15..18, false)]);

        // Korean word boundaries.
        let ko = "안녕 안녕하세요 안녕_1 안녕";
        let (k1, ww) = select_next_occurrence(ko, &[(3..3, false)], false).unwrap();
        assert_eq!((&ko[k1[0].0.clone()], ww), ("안녕", true));
        let (k2, _) = select_next_occurrence(ko, &k1, ww).unwrap();
        assert_eq!(k2[0].0.start, ko.rfind("안녕").unwrap());
        assert!(select_next_occurrence(ko, &k2, ww).is_none());

        // Cursor on whitespace or punctuation does nothing.
        assert!(select_next_occurrence("a + b", &[(2..2, false)], false).is_none());
        assert!(select_next_occurrence("", &[(0..0, false)], false).is_none());
    }

    #[test]
    fn move_lines_single_block_boundaries_and_no_trailing_newline() {
        // Without trailing newline.
        let text = "one\ntwo\nthree";
        assert!(move_lines(text, &[(1..1, false)], true).is_none());
        assert!(move_lines(text, &[(10..10, false)], false).is_none());

        let down = move_lines(text, &[(1..1, false)], false).unwrap();
        assert_eq!(apply(text, &down), "two\none\nthree");
        assert_eq!(down.selections, vec![(5..5, false)]);

        // Move last line up without creating a trailing newline.
        let up = move_lines(text, &[(9..12, true)], true).unwrap();
        assert_eq!(apply(text, &up), "one\nthree\ntwo");
        assert_eq!(up.selections, vec![(5..8, true)]);
        assert_eq!(&apply(text, &up)[up.selections[0].0.clone()], "hre");

        // Single line / empty file: nothing.
        assert!(move_lines("only", &[(0..0, false)], true).is_none());
        assert!(move_lines("only", &[(0..0, false)], false).is_none());
        assert!(move_lines("", &[(0..0, false)], true).is_none());
    }

    #[test]
    fn move_lines_preserves_trailing_newline_col0_and_multi_selection() {
        let text = "가나다\n라마바\n사아자\n";
        // Selection ending at col 0 of line 2 selects only line 1 ("라마바\n").
        let sel = vec![(10..20, false)];
        let up = move_lines(text, &sel, true).unwrap();
        let after = apply(text, &up);
        assert_eq!(after, "라마바\n가나다\n사아자\n");
        assert_eq!(up.selections, vec![(0..10, false)]);
        assert_eq!(&after[0..10], "라마바\n");

        // Moving line 0 down over line 1 with trailing newline keeps the trailing newline.
        let down = move_lines(&after, &up.selections, false).unwrap();
        assert_eq!(apply(&after, &down), text);
        assert_eq!(down.selections, sel);

        // Multiple selections: active first, disjoint blocks both move; blocked top stays put.
        let m = "a\nb\nc\nd\ne";
        let up = move_lines(m, &[(6..7, false), (2..3, false)], true).unwrap();
        assert_eq!(apply(m, &up), "b\na\nd\nc\ne");
        assert_eq!(up.selections, vec![(4..5, false), (0..1, false)]);

        let up2 = move_lines("a\nb\nc", &[(0..0, false), (4..4, false)], true).unwrap();
        assert_eq!(apply("a\nb\nc", &up2), "a\nc\nb");
        assert_eq!(up2.selections, vec![(0..0, false), (2..2, false)]);
        // Now adjacent at top: neither can move up.
        assert!(move_lines("a\nc\nb", &up2.selections, true).is_none());
    }

    #[test]
    fn move_lines_never_loses_the_final_line_break() {
        let text = "a\nb\n";
        // The last real line can't go down, and the empty rest after it can't go up.
        assert!(move_lines(text, &[(2..2, false)], false).is_none());
        assert!(move_lines(text, &[(4..4, false)], true).is_none());
        // Cursors on both: only the real line moves.
        let up = move_lines(text, &[(2..2, false), (4..4, false)], true).unwrap();
        assert_eq!(apply(text, &up), "b\na\n");
        assert_eq!(up.selections, vec![(0..0, false), (4..4, false)]);
        assert!(move_lines("\n", &[(0..0, false)], false).is_none());
    }

    #[test]
    fn copy_lines_up_down_no_trailing_newline_and_multi_cursor() {
        // Last line without trailing newline: never adds a trailing newline.
        let text = "one\ntwo";
        let down = copy_lines(text, &[(5..7, true)], true).unwrap();
        assert_eq!(apply(text, &down), "one\ntwo\ntwo");
        assert_eq!(down.selections, vec![(9..11, true)]);

        let up = copy_lines(text, &[(5..7, true)], false).unwrap();
        assert_eq!(apply(text, &up), "one\ntwo\ntwo");
        assert_eq!(up.selections, vec![(5..7, true)]);

        // With trailing newline: keeps trailing newline.
        let with_nl = "하나\n둘\n";
        let down = copy_lines(with_nl, &[(0..6, false)], true).unwrap();
        assert_eq!(apply(with_nl, &down), "하나\n하나\n둘\n");
        assert_eq!(down.selections, vec![(7..13, false)]);

        // Empty file duplicates empty line.
        let empty_down = copy_lines("", &[(0..0, false)], true).unwrap();
        assert_eq!(apply("", &empty_down), "\n");
        assert_eq!(empty_down.selections, vec![(1..1, false)]);
        let empty_up = copy_lines("", &[(0..0, false)], false).unwrap();
        assert_eq!(apply("", &empty_up), "\n");
        assert_eq!(empty_up.selections, vec![(0..0, false)]);

        // Multiple selections on separate lines duplicate each block, keeping active first.
        let multi = "a\nb\nc";
        let down = copy_lines(multi, &[(4..5, false), (0..1, false)], true).unwrap();
        assert_eq!(apply(multi, &down), "a\na\nb\nc\nc");
        assert_eq!(down.selections, vec![(8..9, false), (2..3, false)]);
    }

    #[test]
    fn revert_change_handles_added_modified_deleted_boundaries_and_crlf() {
        let deadline = || Instant::now() + Duration::from_secs(5);
        let run = |base: &str, text: &str, rows: Range<usize>| {
            revert_change(base, text, std::slice::from_ref(&rows), deadline()).map(|edit| apply(text, &edit))
        };

        // Unchanged line returns None.
        assert_eq!(run("a\nb\nc\n", "a\nB\nc\n", 0..1), None);
        assert_eq!(run("a\nb\n", "a\nb\n", 0..1), None);

        // Modified block.
        assert_eq!(run("a\nb\nc\n", "a\nB1\nB2\nc\n", 2..3).as_deref(), Some("a\nb\nc\n"));

        // Added block at start, middle, end.
        assert_eq!(run("a\nb\n", "x\ny\na\nb\n", 0..1).as_deref(), Some("a\nb\n"));
        assert_eq!(run("a\nb\n", "a\nx\nb\n", 1..2).as_deref(), Some("a\nb\n"));
        assert_eq!(run("a\nb\n", "a\nb\nx\ny\n", 3..4).as_deref(), Some("a\nb\n"));

        // Deleted block at start, middle, end, and entire file deleted.
        assert_eq!(run("x\na\nb\n", "a\nb\n", 0..1).as_deref(), Some("x\na\nb\n"));
        assert_eq!(run("a\nx\nb\n", "a\nb\n", 1..2).as_deref(), Some("a\nx\nb\n"));
        assert_eq!(run("a\nb\nx\n", "a\nb\n", 1..2).as_deref(), Some("a\nb\nx\n"));
        assert_eq!(run("a\nb\n", "", 0..1).as_deref(), Some("a\nb\n"));
        assert_eq!(run("", "a\nb\n", 0..1).as_deref(), Some(""));

        // Missing final newline on either side.
        assert_eq!(run("a\nb", "a\nb\n", 1..2).as_deref(), Some("a\nb"));
        assert_eq!(run("a\nb\n", "a\nb", 1..2).as_deref(), Some("a\nb\n"));
        assert_eq!(run("a", "a\nb", 1..2).as_deref(), Some("a"));
        assert_eq!(run("a\nb", "a", 0..1).as_deref(), Some("a\nb"));

        // Selection spanning multiple hunks reverts all touched hunks and keeps unchanged lines between them.
        assert_eq!(
            run("1\n2\n3\n4\n5\n", "1\nTWO\n3\nFOUR\n5\n", 1..4).as_deref(),
            Some("1\n2\n3\n4\n5\n")
        );
        // Partial selection touches only the first hunk, leaving the second intact.
        assert_eq!(
            run("1\n2\n3\n4\n5\n", "1\nTWO\n3\nFOUR\n5\n", 1..3).as_deref(),
            Some("1\n2\n3\nFOUR\n5\n")
        );

        // CRLF files: buffers hold `\n`, revert restores `\n`, saving converts back to `\r\n`.
        let (base, crlf) = from_disk("one\r\ntwo\r\nthree\r\n".into());
        assert!(crlf);
        let edited = "one\nTWO\nthree\n";
        let reverted = run(&base, edited, 1..2).unwrap();
        assert_eq!(reverted, "one\ntwo\nthree\n");
        assert_eq!(to_disk(&reverted, crlf), "one\r\ntwo\r\nthree\r\n");
    }
}
