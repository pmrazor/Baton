//! Same-word and same-selection occurrence search for the code editor.

use std::ops::Range;

/// Files larger than this skip occurrence highlighting.
pub const MAX_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of highlighted occurrences.
pub const MAX_MATCHES: usize = 1000;

/// What to search for, derived from a single cursor or single-line selection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Whole-word occurrences; all occurrences (including the cursor's) are marked if at least 2 exist.
    Word(String),
    /// Exact single-line selection; all other non-overlapping occurrences are marked.
    Selection { text: String, selected: Range<usize> },
}

/// Whether `ch` belongs to a word (any Unicode letter or digit, plus `_`).
pub fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

/// Extracts the search target for `selection` (UTF-8 byte offsets) in `text`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn target(text: &str, selection: Range<usize>) -> Option<Target> {
    if text.len() > MAX_BYTES
        || selection.start > selection.end
        || selection.end > text.len()
        || !text.is_char_boundary(selection.start)
        || !text.is_char_boundary(selection.end)
    {
        return None;
    }
    if selection.is_empty() {
        word_at(text, selection.start).map(|word| Target::Word(word.to_owned()))
    } else {
        selection_target(&text[selection.clone()], selection)
    }
}

/// Extracts the search target from a single line starting at byte offset `line_start` in the
/// document, avoiding a full-document copy on cursor movement.
pub fn target_on_line(line: &str, line_start: usize, selection: Range<usize>) -> Option<Target> {
    let start = selection.start.checked_sub(line_start)?;
    let end = selection.end.checked_sub(line_start)?;
    if start > end || end > line.len() || !line.is_char_boundary(start) || !line.is_char_boundary(end) {
        return None;
    }
    if start == end {
        word_at(line, start).map(|word| Target::Word(word.to_owned()))
    } else {
        selection_target(&line[start..end], selection)
    }
}

/// Finds UTF-8 byte ranges to highlight for `target` in `text`, up to `limit`.
pub fn find(text: &str, target: &Target, limit: usize) -> Vec<Range<usize>> {
    if text.len() > MAX_BYTES || limit == 0 {
        return Vec::new();
    }
    match target {
        Target::Word(word) => {
            if word.chars().nth(1).is_none() {
                return Vec::new();
            }
            let mut matches: Vec<Range<usize>> = text
                .match_indices(word.as_str())
                .filter_map(|(start, matched)| {
                    let end = start + matched.len();
                    let left_ok = text[..start].chars().next_back().is_none_or(|ch| !is_word_char(ch));
                    let right_ok = text[end..].chars().next().is_none_or(|ch| !is_word_char(ch));
                    (left_ok && right_ok).then_some(start..end)
                })
                .take(limit)
                .collect();
            if matches.len() < 2 {
                matches.clear();
            }
            matches
        }
        Target::Selection { text: needle, selected } => {
            if needle.chars().nth(1).is_none()
                || needle.contains(['\n', '\r'])
                || !needle.chars().any(|ch| !ch.is_whitespace())
                || selected.start > selected.end
                || selected.end > text.len()
                || !text.is_char_boundary(selected.start)
                || !text.is_char_boundary(selected.end)
            {
                return Vec::new();
            }
            let before = text[..selected.start].match_indices(needle.as_str()).map(|(i, m)| i..i + m.len());
            let after = text[selected.end..]
                .match_indices(needle.as_str())
                .map(|(i, m)| selected.end + i..selected.end + i + m.len());
            before.chain(after).take(limit).collect()
        }
    }
}

fn word_at(text: &str, cursor: usize) -> Option<&str> {
    let start = text[..cursor]
        .char_indices()
        .rev()
        .take_while(|&(_, ch)| is_word_char(ch))
        .last()
        .map_or(cursor, |(i, _)| i);
    let end = cursor
        + text[cursor..]
            .char_indices()
            .take_while(|&(_, ch)| is_word_char(ch))
            .last()
            .map_or(0, |(i, ch)| i + ch.len_utf8());
    let word = &text[start..end];
    word.chars().nth(1).is_some().then_some(word)
}

fn selection_target(slice: &str, selected: Range<usize>) -> Option<Target> {
    if slice.contains(['\n', '\r']) || slice.chars().nth(1).is_none() || !slice.chars().any(|ch| !ch.is_whitespace()) {
        return None;
    }
    Some(Target::Selection { text: slice.to_owned(), selected })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_at(text: &str, selection: Range<usize>) -> Vec<Range<usize>> {
        let Some(target) = target(text, selection) else { return Vec::new() };
        find(text, &target, MAX_MATCHES)
    }

    #[test]
    fn whole_word_respects_word_borders_and_case() {
        let text = "foo foobar bar_foo Foo foo_1 foo";
        // Cursor at start, middle, and end of first `foo` gives the same target and marks.
        let first_end = 3;
        let last_start = text.rfind("foo").unwrap();
        let expected = vec![0..3, last_start..last_start + 3];
        for cursor in 0..=first_end {
            assert_eq!(target(text, cursor..cursor), Some(Target::Word("foo".into())));
            assert_eq!(find_at(text, cursor..cursor), expected, "cursor {cursor}");
        }
        // Only one occurrence -> nothing highlighted.
        let unique = text.find("Foo").unwrap();
        assert_eq!(find_at(text, unique..unique), Vec::<Range<usize>>::new());

        // Single-character word is ignored.
        let single = "a a a";
        assert_eq!(target(single, 0..0), None);
        assert_eq!(find_at(single, 0..0), Vec::<Range<usize>>::new());

        // Digits and underscores are word characters.
        let ident = "v_1 x v_1 v_10";
        assert_eq!(find_at(ident, 1..1), vec![0..3, 6..9]);

        // Between spaces -> no word.
        let gap = "foo  foo";
        assert_eq!(target(gap, 4..4), None);
    }

    #[test]
    fn korean_words_and_byte_offsets() {
        // Each Hangul syllable is 3 UTF-8 bytes.
        let text = "변수 변수명 (변수) 가나다 가";
        // `변수`: 0..6, `변수명`: 7..16, `(변수)`: 18..24
        let second = text.find("(변수)").unwrap() + 1;
        assert_eq!(&text[0..6], "변수");
        assert_eq!(&text[second..second + 6], "변수");
        for cursor in [0, 3, 6] {
            assert_eq!(target(text, cursor..cursor), Some(Target::Word("변수".into())));
            assert_eq!(find_at(text, cursor..cursor), vec![0..6, second..second + 6]);
        }
        // Single Korean syllable is 3 bytes but only 1 char -> ignored.
        let one = text.rfind('가').unwrap();
        assert_eq!(target(text, one..one), None);

        // Non-empty Korean selection matches exact substring inside longer words too.
        let sel = find_at(text, 0..6);
        assert_eq!(sel, vec![7..13, second..second + 6]);
    }

    #[test]
    fn selection_matches_other_exact_occurrences_and_handles_overlaps() {
        let text = "foo foobar Foo foo";
        // Selecting first `foo` (0..3) marks `foo` inside `foobar` and the trailing `foo`, not itself or `Foo`.
        assert_eq!(find_at(text, 0..3), vec![4..7, 15..18]);

        // Punctuation and mixed space+non-space single-line selections work.
        let punct = "a + b; a + b;";
        assert_eq!(find_at(punct, 0..5), vec![7..12]);

        // Whitespace-only, 1-char, and multi-line selections produce no target.
        assert_eq!(target("   \t  ", 0..3), None);
        assert_eq!(target("aa aa", 0..1), None);
        assert_eq!(target("a\nb a\nb", 0..3), None);

        // Overlaps: never overlap the active selection or another match.
        assert_eq!(find_at("aaaa", 0..2), vec![2..4]);
        assert_eq!(find_at("aaaa", 1..3), Vec::<Range<usize>>::new());
        assert_eq!(find_at("aaaaa", 2..4), vec![0..2]);
        assert_eq!(find_at("abababa", 0..3), vec![4..7]);
        assert_eq!(find_at("abababa", 2..5), Vec::<Range<usize>>::new());
        assert_eq!(find_at("abaaba", 3..6), vec![0..3]);
    }

    #[test]
    fn target_on_line_matches_full_text_target() {
        let text = "first line\n가나 foo_2 bar\nlast";
        let line_start = "first line\n".len();
        let line = "가나 foo_2 bar";
        for offset in line_start..=line_start + line.len() {
            if text.is_char_boundary(offset) {
                assert_eq!(target_on_line(line, line_start, offset..offset), target(text, offset..offset));
            }
        }
        let sel = line_start + 7..line_start + 12;
        assert_eq!(target_on_line(line, line_start, sel.clone()), target(text, sel));
    }

    #[test]
    fn enforces_match_count_and_file_size_limits() {
        let many = "word ".repeat(MAX_MATCHES + 50);
        let found = find_at(&many, 0..0);
        assert_eq!(found.len(), MAX_MATCHES);
        assert_eq!(found[0], 0..4);

        let selected = find_at(&many, 0..4);
        assert_eq!(selected.len(), MAX_MATCHES);
        assert_eq!(selected[0], 5..9);

        let mut huge = "word ".repeat(MAX_BYTES / 5 + 2);
        assert!(huge.len() > MAX_BYTES);
        assert_eq!(target(&huge, 0..0), None);
        assert_eq!(find(&huge, &Target::Word("word".into()), MAX_MATCHES), Vec::<Range<usize>>::new());
        huge.truncate(MAX_BYTES);
        assert!(target(&huge, 0..0).is_some());
    }
}
