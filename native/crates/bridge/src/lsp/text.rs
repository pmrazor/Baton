//! Position encoding conversions (Unicode char columns ↔ UTF-16 / UTF-32 / UTF-8)
//! and minimal incremental `didChange` diffing.
//!
//! The native editor counts columns in 0-based Unicode `char`s (which matches UTF-32).
//! LSP defaults to UTF-16 code units unless the server negotiates `utf-32`.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use lsp_types::{
    CompletionItem, CompletionList, CompletionTextEdit, Diagnostic, Hover, InsertTextFormat, ParameterLabel, Position,
    PositionEncodingKind, PrepareRenameResponse, Range, SignatureHelp, TextDocumentContentChangeEvent, TextEdit, Uri,
};

use super::uri::uri_to_path;

/// Maximum size of an unopened file read from disk solely for UTF-16 column conversion.
pub const MAX_DISK_FILE_BYTES: u64 = 2 * 1024 * 1024;

/// Position encoding negotiated with a language server during `initialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PositionEncoding {
    /// 1 code unit per Unicode scalar value (`char`). No conversion needed.
    Utf32,
    /// LSP default: UTF-16 code units (surrogate pairs count as 2).
    #[default]
    Utf16,
    /// UTF-8 byte offsets (supported defensively if a server returns it).
    Utf8,
}

impl PositionEncoding {
    pub fn from_server(kind: Option<&PositionEncodingKind>) -> Self {
        match kind {
            Some(k) if *k == PositionEncodingKind::UTF32 => Self::Utf32,
            Some(k) if *k == PositionEncodingKind::UTF8 => Self::Utf8,
            _ => Self::Utf16,
        }
    }
}

/// Pre-indexed lines of a document for fast O(1) line lookup and O(log L) byte-offset lookup.
/// Strips trailing `\r` from each line so CRLF files on disk align with `\n`-only editor text.
pub struct LineIndex<'a> {
    text: &'a str,
    /// Start byte offset of each line.
    line_starts: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    pub fn new(text: &'a str) -> Self {
        let mut line_starts = vec![0];
        for (idx, b) in text.bytes().enumerate() {
            if b == b'\n' {
                line_starts.push(idx + 1);
            }
        }
        Self { text, line_starts }
    }

    fn line_str(&self, line: u32) -> Option<&'a str> {
        let idx = line as usize;
        let start = *self.line_starts.get(idx)?;
        let end = match self.line_starts.get(idx + 1) {
            Some(&next) => next.saturating_sub(1), // exclude '\n'
            None => self.text.len(),
        };
        let slice = &self.text[start..end];
        Some(slice.strip_suffix('\r').unwrap_or(slice))
    }

    /// Converts a 0-based Unicode `char` column position to the server's wire encoding.
    /// Clamps columns past line end to the end of the line.
    pub fn char_to_wire(&self, pos: Position, enc: PositionEncoding) -> Position {
        if enc == PositionEncoding::Utf32 {
            return pos;
        }
        let Some(line) = self.line_str(pos.line) else {
            return pos;
        };
        let col = match enc {
            PositionEncoding::Utf32 => pos.character,
            PositionEncoding::Utf16 => line
                .chars()
                .take(pos.character as usize)
                .map(|c| c.len_utf16() as u32)
                .sum(),
            PositionEncoding::Utf8 => line
                .chars()
                .take(pos.character as usize)
                .map(|c| c.len_utf8() as u32)
                .sum(),
        };
        Position::new(pos.line, col)
    }

    /// Converts a wire-encoded position to 0-based Unicode `char` columns.
    /// Clamps columns past line end (including `\r` on CRLF lines) to the line's char count.
    pub fn wire_to_char(&self, pos: Position, enc: PositionEncoding) -> Position {
        if enc == PositionEncoding::Utf32 {
            return pos;
        }
        let Some(line) = self.line_str(pos.line) else {
            return pos;
        };
        let target = pos.character;
        let mut acc = 0u32;
        let mut chars = 0u32;
        for ch in line.chars() {
            if acc >= target {
                break;
            }
            let step = match enc {
                PositionEncoding::Utf32 => 1,
                PositionEncoding::Utf16 => ch.len_utf16() as u32,
                PositionEncoding::Utf8 => ch.len_utf8() as u32,
            };
            if acc + step > target {
                // Landed inside a multi-unit character (e.g. UTF-16 surrogate pair); snap to start.
                break;
            }
            acc += step;
            chars += 1;
        }
        Position::new(pos.line, chars)
    }

    pub fn range_char_to_wire(&self, range: Range, enc: PositionEncoding) -> Range {
        Range::new(self.char_to_wire(range.start, enc), self.char_to_wire(range.end, enc))
    }

    pub fn range_wire_to_char(&self, range: Range, enc: PositionEncoding) -> Range {
        Range::new(self.wire_to_char(range.start, enc), self.wire_to_char(range.end, enc))
    }

    /// Converts a UTF-8 byte offset within `self.text` to a wire-encoded `Position`.
    pub fn byte_offset_to_wire(&self, byte_offset: usize, enc: PositionEncoding) -> Position {
        let clamped = byte_offset.min(self.text.len());
        let line_idx = match self.line_starts.binary_search(&clamped) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        };
        let line_start = self.line_starts[line_idx];
        let prefix = &self.text[line_start..clamped];
        let prefix = prefix.strip_suffix('\r').unwrap_or(prefix);
        let col = match enc {
            PositionEncoding::Utf32 => prefix.chars().count() as u32,
            PositionEncoding::Utf16 => prefix.chars().map(|c| c.len_utf16() as u32).sum(),
            PositionEncoding::Utf8 => prefix.len() as u32,
        };
        Position::new(line_idx as u32, col)
    }
}

/// Computes a single minimal incremental `didChange` edit from `old` to `new`
/// by stripping the longest common prefix and suffix on UTF-8 `char` boundaries.
/// Returns `None` when `old == new`.
pub fn compute_incremental_change(
    old: &str,
    new: &str,
    enc: PositionEncoding,
) -> Option<TextDocumentContentChangeEvent> {
    if old == new {
        return None;
    }

    let old_bytes = old.as_bytes();
    let new_bytes = new.as_bytes();

    // Common prefix in bytes, snapped back to a UTF-8 char boundary in both strings.
    let mut prefix = old_bytes
        .iter()
        .zip(new_bytes.iter())
        .take_while(|(a, b)| a == b)
        .count();
    while prefix > 0 && (!old.is_char_boundary(prefix) || !new.is_char_boundary(prefix)) {
        prefix -= 1;
    }

    // Common suffix on the remaining slices, snapped back so ends are char boundaries.
    let old_rem = &old_bytes[prefix..];
    let new_rem = &new_bytes[prefix..];
    let mut suffix = old_rem
        .iter()
        .rev()
        .zip(new_rem.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    while suffix > 0
        && (!old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix))
    {
        suffix -= 1;
    }

    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;

    let index = LineIndex::new(old);
    let start = index.byte_offset_to_wire(prefix, enc);
    let end = index.byte_offset_to_wire(old_end, enc);

    Some(TextDocumentContentChangeEvent {
        range: Some(Range::new(start, end)),
        range_length: None,
        text: new[prefix..new_end].to_owned(),
    })
}

/// Reads an unopened file from disk for encoding conversion, capped at [`MAX_DISK_FILE_BYTES`].
/// Returns `None` if missing, unreadable, too large, or invalid UTF-8.
pub fn read_disk_text(path: &Path) -> Option<Arc<str>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_DISK_FILE_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some(Arc::from(text))
}

/// Cached text resolver for batch conversions across multiple files (open buffers + disk fallback).
pub struct TextCache {
    open: HashMap<Uri, Arc<str>>,
    disk: HashMap<Uri, Option<Arc<str>>>,
}

impl TextCache {
    pub fn new(open: HashMap<Uri, Arc<str>>) -> Self {
        Self { open, disk: HashMap::new() }
    }

    pub fn get(&mut self, uri: &Uri) -> Option<Arc<str>> {
        if let Some(text) = self.open.get(uri) {
            return Some(text.clone());
        }
        if let Some(cached) = self.disk.get(uri) {
            return cached.clone();
        }
        let loaded = uri_to_path(uri).and_then(|p| read_disk_text(&p));
        self.disk.insert(uri.clone(), loaded.clone());
        loaded
    }

    pub fn range_wire_to_char(&mut self, uri: &Uri, range: Range, enc: PositionEncoding) -> Range {
        if enc == PositionEncoding::Utf32 {
            return range;
        }
        match self.get(uri) {
            Some(text) => LineIndex::new(&text).range_wire_to_char(range, enc),
            None => range,
        }
    }
}

pub fn convert_diagnostic_from_wire(
    diag: &mut Diagnostic,
    uri: &Uri,
    enc: PositionEncoding,
    cache: &mut TextCache,
) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    diag.range = cache.range_wire_to_char(uri, diag.range, enc);
    if let Some(related) = &mut diag.related_information {
        for info in related {
            info.location.range = cache.range_wire_to_char(&info.location.uri, info.location.range, enc);
        }
    }
}

/// The text of a snippet without its tab stops: placeholders keep their default, choices their first
/// value, variables and transforms are left out.
pub fn plain_snippet(snippet: &str) -> String {
    let mut chars = snippet.chars().peekable();
    let mut out = String::with_capacity(snippet.len());
    plain_until(&mut chars, false, &mut out);
    out
}

fn plain_until(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, nested: bool, out: &mut String) {
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next_if(|c| matches!(c, '$' | '}' | '\\')) {
                Some(escaped) => out.push(escaped),
                None => out.push('\\'),
            },
            '}' if nested => return,
            '$' if chars.next_if_eq(&'{').is_some() => {
                while chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_').is_some() {}
                match chars.next() {
                    Some(':') => plain_until(chars, true, out),
                    Some('|') => {
                        let mut first = true;
                        while let Some(c) = chars.next() {
                            match c {
                                '\\' => {
                                    if let Some(c) = chars.next().filter(|_| first) {
                                        out.push(c);
                                    }
                                }
                                ',' => first = false,
                                '|' if chars.next_if_eq(&'}').is_some() => break,
                                c if first => out.push(c),
                                _ => {}
                            }
                        }
                    }
                    Some('/') => plain_until(chars, true, &mut String::new()),
                    _ => {}
                }
            }
            '$' if chars.peek().is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_') => {
                while chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_').is_some() {}
            }
            c => out.push(c),
        }
    }
}

fn snippet_to_plain(item: &mut CompletionItem) {
    if item.insert_text_format != Some(InsertTextFormat::SNIPPET) {
        return;
    }
    item.insert_text_format = Some(InsertTextFormat::PLAIN_TEXT);
    if let Some(text) = &mut item.insert_text {
        *text = plain_snippet(text);
    }
    match &mut item.text_edit {
        Some(CompletionTextEdit::Edit(edit)) => edit.new_text = plain_snippet(&edit.new_text),
        Some(CompletionTextEdit::InsertAndReplace(edit)) => edit.new_text = plain_snippet(&edit.new_text),
        None => {}
    }
}

pub fn convert_completion_item_from_wire(item: &mut CompletionItem, enc: PositionEncoding, lines: &LineIndex<'_>) {
    snippet_to_plain(item);
    if enc == PositionEncoding::Utf32 {
        return;
    }
    if let Some(edit) = &mut item.text_edit {
        match edit {
            CompletionTextEdit::Edit(te) => te.range = lines.range_wire_to_char(te.range, enc),
            CompletionTextEdit::InsertAndReplace(ire) => {
                ire.insert = lines.range_wire_to_char(ire.insert, enc);
                ire.replace = lines.range_wire_to_char(ire.replace, enc);
            }
        }
    }
    if let Some(edits) = &mut item.additional_text_edits {
        for te in edits {
            te.range = lines.range_wire_to_char(te.range, enc);
        }
    }
}

pub fn convert_completion_item_to_wire(item: &mut CompletionItem, enc: PositionEncoding, lines: &LineIndex<'_>) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    if let Some(edit) = &mut item.text_edit {
        match edit {
            CompletionTextEdit::Edit(te) => te.range = lines.range_char_to_wire(te.range, enc),
            CompletionTextEdit::InsertAndReplace(ire) => {
                ire.insert = lines.range_char_to_wire(ire.insert, enc);
                ire.replace = lines.range_char_to_wire(ire.replace, enc);
            }
        }
    }
    if let Some(edits) = &mut item.additional_text_edits {
        for te in edits {
            te.range = lines.range_char_to_wire(te.range, enc);
        }
    }
}

pub fn convert_completion_list_from_wire(list: &mut CompletionList, enc: PositionEncoding, lines: &LineIndex<'_>) {
    for item in &mut list.items {
        convert_completion_item_from_wire(item, enc, lines);
    }
}

pub fn convert_hover_from_wire(hover: &mut Hover, enc: PositionEncoding, lines: &LineIndex<'_>) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    if let Some(range) = &mut hover.range {
        *range = lines.range_wire_to_char(*range, enc);
    }
}

pub fn convert_text_edits_from_wire(edits: &mut [TextEdit], enc: PositionEncoding, lines: &LineIndex<'_>) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    for edit in edits {
        edit.range = lines.range_wire_to_char(edit.range, enc);
    }
}

pub fn convert_prepare_rename_from_wire(
    resp: &mut PrepareRenameResponse,
    enc: PositionEncoding,
    lines: &LineIndex<'_>,
) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    match resp {
        PrepareRenameResponse::Range(r) => *r = lines.range_wire_to_char(*r, enc),
        PrepareRenameResponse::RangeWithPlaceholder { range, .. } => *range = lines.range_wire_to_char(*range, enc),
        PrepareRenameResponse::DefaultBehavior { .. } => {}
    }
}

pub fn convert_signature_help_from_wire(help: &mut SignatureHelp, enc: PositionEncoding) {
    if enc == PositionEncoding::Utf32 {
        return;
    }
    for sig in &mut help.signatures {
        let Some(params) = &mut sig.parameters else { continue };
        let lines = LineIndex::new(&sig.label);
        for param in params {
            if let ParameterLabel::LabelOffsets([start, end]) = &mut param.label {
                *start = lines.wire_to_char(Position::new(0, *start), enc).character;
                *end = lines.wire_to_char(Position::new(0, *end), enc).character;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_conversion_korean_and_emoji_both_ways() {
        // Line 0: "한글😀끝"
        // Chars:  0='한', 1='글', 2='😀'(2 utf16), 3='끝', 4=EOL
        // UTF-16: 0='한', 1='글', 2..4='😀', 4='끝', 5=EOL
        let text = "한글😀끝\nabc🦀def\r\n";
        let idx = LineIndex::new(text);

        // char -> utf16
        assert_eq!(idx.char_to_wire(Position::new(0, 0), PositionEncoding::Utf16), Position::new(0, 0));
        assert_eq!(idx.char_to_wire(Position::new(0, 2), PositionEncoding::Utf16), Position::new(0, 2));
        assert_eq!(idx.char_to_wire(Position::new(0, 3), PositionEncoding::Utf16), Position::new(0, 4));
        assert_eq!(idx.char_to_wire(Position::new(0, 4), PositionEncoding::Utf16), Position::new(0, 5));
        // Clamped past line end
        assert_eq!(idx.char_to_wire(Position::new(0, 99), PositionEncoding::Utf16), Position::new(0, 5));

        // utf16 -> char
        assert_eq!(idx.wire_to_char(Position::new(0, 2), PositionEncoding::Utf16), Position::new(0, 2));
        // Middle of surrogate pair snaps cleanly to start of emoji
        assert_eq!(idx.wire_to_char(Position::new(0, 3), PositionEncoding::Utf16), Position::new(0, 2));
        assert_eq!(idx.wire_to_char(Position::new(0, 4), PositionEncoding::Utf16), Position::new(0, 3));
        assert_eq!(idx.wire_to_char(Position::new(0, 5), PositionEncoding::Utf16), Position::new(0, 4));
        // CRLF line end clamping (UTF-16 col 99 clamps to 7 chars: "abc🦀def")
        assert_eq!(idx.wire_to_char(Position::new(1, 5), PositionEncoding::Utf16), Position::new(1, 4));
        assert_eq!(idx.wire_to_char(Position::new(1, 99), PositionEncoding::Utf16), Position::new(1, 7));

        // UTF-32 is identity
        assert_eq!(idx.char_to_wire(Position::new(0, 3), PositionEncoding::Utf32), Position::new(0, 3));
        assert_eq!(idx.wire_to_char(Position::new(0, 3), PositionEncoding::Utf32), Position::new(0, 3));
    }

    #[test]
    fn incremental_diff_handles_emoji_shared_utf8_bytes_and_multiline() {
        // '😀' (F0 9F 98 80) and '🦀' (F0 9F A6 80) share both leading AND trailing UTF-8 bytes!
        let old = "한글😀끝";
        let new = "한글🦀끝";
        let utf16 = compute_incremental_change(old, new, PositionEncoding::Utf16).unwrap();
        assert_eq!(utf16.range, Some(Range::new(Position::new(0, 2), Position::new(0, 4))));
        assert_eq!(utf16.text, "🦀");

        let utf32 = compute_incremental_change(old, new, PositionEncoding::Utf32).unwrap();
        assert_eq!(utf32.range, Some(Range::new(Position::new(0, 2), Position::new(0, 3))));
        assert_eq!(utf32.text, "🦀");

        // Identical text yields None.
        assert!(compute_incremental_change(old, old, PositionEncoding::Utf16).is_none());

        // Multiline insertion + deletion.
        let old_m = "fn main() {\n    let x = \"😀\";\n}\n";
        let new_m = "fn main() {\n    let x = \"😀!\";\n    println!();\n}\n";
        let diff = compute_incremental_change(old_m, new_m, PositionEncoding::Utf16).unwrap();
        // Line 1: `    let x = "😀` is 13 BMP chars + 2 utf-16 units = col 15; common suffix is `;\n}\n`.
        assert_eq!(diff.range, Some(Range::new(Position::new(1, 15), Position::new(1, 16))));
        assert_eq!(diff.text, "!\";\n    println!()");
        // Verify applying the edit reconstructs `new_m` exactly!
        assert_eq!(apply_utf16_change(old_m, &diff), new_m);
    }

    #[test]
    fn incremental_diff_roundtrips_edge_cases() {
        let cases = [
            ("", "hello"),
            ("hello", ""),
            ("abc", "abcdef"),
            ("abcdef", "abc"),
            ("abcdef", "def"),
            ("def", "abcdef"),
            ("a\nb\nc", "a\nX\nY\nc"),
            ("가나다라", "가마바라"),
            ("😀😀😀", "😀🦀😀"),
            ("line1\n", "line1\nline2\n"),
        ];
        for (old, new) in cases {
            let change = compute_incremental_change(old, new, PositionEncoding::Utf16).unwrap();
            assert_eq!(apply_utf16_change(old, &change), new, "failed for {old:?} -> {new:?}");
        }
    }

    fn apply_utf16_change(old: &str, change: &TextDocumentContentChangeEvent) -> String {
        let range = change.range.unwrap();
        let idx = LineIndex::new(old);
        let start_char = idx.wire_to_char(range.start, PositionEncoding::Utf16);
        let end_char = idx.wire_to_char(range.end, PositionEncoding::Utf16);
        let to_byte = |p: Position| -> usize {
            let start = idx.line_starts[p.line as usize];
            let line = idx.line_str(p.line).unwrap();
            let offset: usize = line.chars().take(p.character as usize).map(char::len_utf8).sum();
            start + offset
        };
        let s = to_byte(start_char);
        let e = to_byte(end_char);
        format!("{}{}{}", &old[..s], change.text, &old[e..])
    }
}
