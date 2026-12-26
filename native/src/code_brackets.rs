//! Matching bracket pairs for the code editor, ignoring strings and comments.

/// A matched pair of ASCII brackets (`()`, `[]`, `{}`), as UTF-8 byte offsets of the opening and
/// closing characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pair {
    pub open: usize,
    pub close: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bracket {
    Paren = 0,
    Square = 1,
    Brace = 2,
}

#[derive(Clone, Copy)]
struct Open {
    kind: Bracket,
    offset: usize,
    /// Closing this `{` returns to the enclosing JS/TS template literal.
    resume_template: bool,
}

#[derive(Clone, Copy, Default)]
struct Rules {
    slash_line: bool,
    /// `//` except right after `:` or `(` (SCSS/Less comments vs CSS `url(http://...)`).
    css_slash_line: bool,
    slash_block: bool,
    nested_block: bool,
    hash_line: bool,
    /// `#` except right after `$` or `{` (shell `${#var}`, `$#`).
    bash_hash: bool,
    /// `#` only at start of line or after space/tab (YAML).
    yaml_hash: bool,
    dash_line: bool,
    lua_block: bool,
    html_comment: bool,
    double_quote: bool,
    single_quote: bool,
    /// Single-quoted strings do not interpret backslash escapes (shell, TOML, YAML).
    single_no_escape: bool,
    /// `'` does not open a string when directly after an alphanumeric character (HTML prose).
    single_not_word: bool,
    backtick: bool,
    /// Backtick strings span lines without backslash escapes (Go).
    backtick_raw: bool,
    template_literal: bool,
    triple_quotes: bool,
    rust: bool,
}

fn rules(language: &str) -> Rules {
    match language {
        "rust" => Rules {
            slash_line: true,
            slash_block: true,
            nested_block: true,
            double_quote: true,
            rust: true,
            ..Rules::default()
        },
        "javascript" | "jsx" | "typescript" | "tsx" => Rules {
            slash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            template_literal: true,
            ..Rules::default()
        },
        "json" | "jsonc" | "json5" => Rules {
            slash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            ..Rules::default()
        },
        "css" | "scss" | "less" => Rules {
            css_slash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            ..Rules::default()
        },
        "c" | "cpp" | "c++" | "java" | "zig" | "kotlin" | "csharp" | "c#" | "objc" | "php" => Rules {
            slash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            ..Rules::default()
        },
        "swift" => Rules {
            slash_line: true,
            slash_block: true,
            nested_block: true,
            double_quote: true,
            triple_quotes: true,
            ..Rules::default()
        },
        "go" => Rules {
            slash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            backtick: true,
            backtick_raw: true,
            ..Rules::default()
        },
        "python" => Rules {
            hash_line: true,
            double_quote: true,
            single_quote: true,
            triple_quotes: true,
            ..Rules::default()
        },
        "bash" | "sh" | "zsh" | "shell" => Rules {
            bash_hash: true,
            double_quote: true,
            single_quote: true,
            single_no_escape: true,
            backtick: true,
            ..Rules::default()
        },
        "yaml" => Rules {
            yaml_hash: true,
            double_quote: true,
            single_quote: true,
            single_no_escape: true,
            ..Rules::default()
        },
        "toml" => Rules {
            hash_line: true,
            double_quote: true,
            single_quote: true,
            single_no_escape: true,
            triple_quotes: true,
            ..Rules::default()
        },
        "ruby" => Rules {
            hash_line: true,
            double_quote: true,
            single_quote: true,
            backtick: true,
            ..Rules::default()
        },
        "sql" => Rules {
            dash_line: true,
            slash_block: true,
            double_quote: true,
            single_quote: true,
            ..Rules::default()
        },
        "lua" => Rules {
            dash_line: true,
            lua_block: true,
            double_quote: true,
            single_quote: true,
            ..Rules::default()
        },
        "html" | "xml" | "svg" | "vue" => Rules {
            html_comment: true,
            double_quote: true,
            single_quote: true,
            single_not_word: true,
            ..Rules::default()
        },
        "markdown" => Rules { html_comment: true, ..Rules::default() },
        "text" | "diff" => Rules::default(),
        // Unknown languages: brackets, with double-quoted strings only.
        _ => Rules { double_quote: true, ..Rules::default() },
    }
}

/// Finds all matched bracket pairs in `text`, sorted by opening UTF-8 byte offset.
///
/// The pairs form a properly nested forest: no two pairs partially overlap. Brackets inside
/// strings and comments (according to `language`, as returned by [`crate::code_text::language`]) are
/// skipped. A mismatched closing bracket pops to its nearest matching opener so later code
/// recovers.
pub fn pairs(text: &str, language: &str) -> Vec<Pair> {
    let rules = rules(language);
    let bytes = text.as_bytes();
    let mut stack: Vec<Open> = Vec::new();
    // Open bracket counts per template-interpolation frame, keeping unmatched closers O(1).
    let mut counts: Vec<[usize; 3]> = vec![[0; 3]];
    let mut out: Vec<Pair> = Vec::new();
    let mut i = 0;

    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'/' => {
                if (rules.slash_line
                    || (rules.css_slash_line
                        && !i.checked_sub(1).is_some_and(|p| matches!(bytes[p], b':' | b'('))))
                    && bytes.get(i + 1) == Some(&b'/')
                {
                    i = skip_line(bytes, i + 2);
                    continue;
                }
                if rules.slash_block && bytes.get(i + 1) == Some(&b'*') {
                    i = skip_block_comment(bytes, i, rules.nested_block);
                    continue;
                }
                i += 1;
            }
            b'#' => {
                let starts_comment = rules.hash_line
                    || (rules.bash_hash && !i.checked_sub(1).is_some_and(|p| matches!(bytes[p], b'$' | b'{')))
                    || (rules.yaml_hash
                        && (i == 0 || matches!(bytes[i - 1], b' ' | b'\t' | b'\n' | b'\r')));
                if starts_comment {
                    i = skip_line(bytes, i + 1);
                    continue;
                }
                i += 1;
            }
            b'-' if rules.dash_line && bytes.get(i + 1) == Some(&b'-') => {
                if rules.lua_block && bytes[i + 2..].starts_with(b"[[") {
                    i = skip_until(bytes, i + 4, b"]]");
                } else {
                    i = skip_line(bytes, i + 2);
                }
            }
            b'<' if rules.html_comment && bytes[i..].starts_with(b"<!--") => {
                i = skip_until(bytes, i + 4, b"-->");
            }
            b'r' if rules.rust => {
                if let Some(end) = skip_rust_raw_string(bytes, i) {
                    i = end;
                } else {
                    i += 1;
                }
            }
            b'"' if rules.double_quote => {
                if rules.triple_quotes && bytes[i..].starts_with(b"\"\"\"") {
                    i = skip_triple_quote(bytes, i, b'"', true);
                } else {
                    i = skip_quoted(bytes, i, b'"', true, rules.rust);
                }
            }
            b'\'' if rules.rust => {
                i = skip_rust_char(text, i).unwrap_or(i + 1);
            }
            b'\'' if rules.single_quote => {
                if rules.single_not_word && i.checked_sub(1).is_some_and(|p| is_word_byte(bytes[p])) {
                    i += 1;
                } else if rules.triple_quotes && bytes[i..].starts_with(b"'''") {
                    i = skip_triple_quote(bytes, i, b'\'', !rules.single_no_escape);
                } else {
                    i = skip_quoted(bytes, i, b'\'', !rules.single_no_escape, false);
                }
            }
            b'`' if rules.template_literal => {
                i = enter_template(bytes, i + 1, &mut stack, &mut counts);
            }
            b'`' if rules.backtick => {
                i = skip_quoted(bytes, i, b'`', !rules.backtick_raw, rules.backtick_raw);
            }
            b'(' | b'[' | b'{' => {
                let kind = match b {
                    b'(' => Bracket::Paren,
                    b'[' => Bracket::Square,
                    _ => Bracket::Brace,
                };
                stack.push(Open { kind, offset: i, resume_template: false });
                counts.last_mut().expect("frame")[kind as usize] += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                let kind = match b {
                    b')' => Bracket::Paren,
                    b']' => Bracket::Square,
                    _ => Bracket::Brace,
                };
                if counts.last().expect("frame")[kind as usize] > 0 {
                    // Guaranteed to find a match within the current template frame.
                    let pos = stack.iter().rposition(|entry| entry.kind == kind).expect("counted opener");
                    let matched = stack[pos];
                    let frame = counts.last_mut().expect("frame");
                    for popped in stack.drain(pos..) {
                        frame[popped.kind as usize] -= 1;
                    }
                    out.push(Pair { open: matched.offset, close: i });
                    if matched.resume_template {
                        counts.pop();
                        i = enter_template(bytes, i + 1, &mut stack, &mut counts);
                        continue;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }

    out.sort_unstable_by_key(|pair| pair.open);
    out
}

/// Returns the bracket pair to highlight for `cursor` (a UTF-8 byte offset), given `pairs` as
/// returned by [`pairs`] (properly nested and sorted by `open`).
///
/// - If `cursor` is directly before or after a matched bracket, returns that bracket's pair; when
///   both sides have a matched bracket, prefers the one after `cursor`.
/// - Otherwise returns the innermost pair that encloses `cursor`.
pub fn around(pairs: &[Pair], cursor: usize) -> Option<Pair> {
    let end = pairs.partition_point(|pair| pair.open < cursor);
    // An opening bracket directly after `cursor` (`open == cursor`) always wins.
    if let Some(&pair) = pairs.get(end).filter(|pair| pair.open == cursor) {
        return Some(pair);
    }
    // Scan pairs with `open < cursor` from largest `open` downwards.
    // Because pairs are properly nested, the first pair with `close > cursor` is the innermost
    // enclosing pair, and no earlier pair can have `close == cursor` or `close + 1 == cursor`.
    let mut before = None;
    for &pair in pairs[..end].iter().rev() {
        if pair.close == cursor {
            return Some(pair);
        }
        if pair.close > cursor {
            return before.or(Some(pair));
        }
        if before.is_none() && pair.close + 1 == cursor {
            before = Some(pair);
        }
    }
    before
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b >= 0x80
}

fn skip_line(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i] != b'\n' {
        i += 1;
    }
    i
}

fn skip_until(bytes: &[u8], mut i: usize, needle: &[u8]) -> usize {
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            return i + needle.len();
        }
        i += 1;
    }
    bytes.len()
}

fn skip_block_comment(bytes: &[u8], mut i: usize, nested: bool) -> usize {
    i += 2;
    let mut depth = 1usize;
    while i < bytes.len() {
        if nested && bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
            depth += 1;
            i += 2;
        } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn skip_quoted(bytes: &[u8], mut i: usize, quote: u8, escape: bool, multiline: bool) -> usize {
    i += 1;
    while i < bytes.len() {
        let b = bytes[i];
        if b == quote {
            return i + 1;
        }
        if !multiline && b == b'\n' {
            return i + 1;
        }
        if escape && b == b'\\' {
            if !multiline && matches!(bytes.get(i + 1), Some(b'\n' | b'\r')) {
                i += 1;
            } else {
                i = (i + 2).min(bytes.len());
            }
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn skip_triple_quote(bytes: &[u8], mut i: usize, quote: u8, escape: bool) -> usize {
    i += 3;
    while i < bytes.len() {
        if escape && bytes[i] == b'\\' {
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == quote && bytes.get(i + 1) == Some(&quote) && bytes.get(i + 2) == Some(&quote) {
            // Up to two extra quotes directly before the closing delimiter belong to the string
            // (e.g. `"""foo""""` ends with `"`, then `"""`).
            let mut n = 3;
            while n < 6 && bytes.get(i + n) == Some(&quote) {
                n += 1;
            }
            return i + if n <= 5 { n } else { 3 };
        } else {
            i += 1;
        }
    }
    bytes.len()
}

fn skip_rust_raw_string(bytes: &[u8], i: usize) -> Option<usize> {
    let valid_prefix = i == 0
        || !is_ident_byte(bytes[i - 1])
        || (matches!(bytes[i - 1], b'b' | b'c') && (i == 1 || !is_ident_byte(bytes[i - 2])));
    if !valid_prefix {
        return None;
    }
    let mut j = i + 1;
    let mut hashes = 0;
    while j < bytes.len() && bytes[j] == b'#' {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    j += 1;
    while j < bytes.len() {
        if bytes[j] == b'"' {
            let mut matched = 0;
            while matched < hashes && bytes.get(j + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(j + 1 + matched);
            }
        }
        j += 1;
    }
    Some(bytes.len())
}

fn skip_rust_char(text: &str, i: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let next = *bytes.get(i + 1)?;
    if next == b'\\' {
        let esc = *bytes.get(i + 2)?;
        let end = match esc {
            b'u' if bytes.get(i + 3) == Some(&b'{') => {
                let mut j = i + 4;
                let mut digits = 0;
                while j < bytes.len() && (bytes[j].is_ascii_hexdigit() || bytes[j] == b'_') {
                    digits += usize::from(bytes[j].is_ascii_hexdigit());
                    j += 1;
                }
                if digits > 0 && bytes.get(j) == Some(&b'}') { j + 1 } else { return None }
            }
            b'x' => {
                if bytes.get(i + 3).is_some_and(u8::is_ascii_hexdigit)
                    && bytes.get(i + 4).is_some_and(u8::is_ascii_hexdigit)
                {
                    i + 5
                } else {
                    return None;
                }
            }
            b'\n' | b'\r' => return None,
            _ => i + 3,
        };
        return (bytes.get(end) == Some(&b'\'')).then_some(end + 1);
    }
    if matches!(next, b'\'' | b'\n' | b'\r') {
        return None;
    }
    let ch = text[i + 1..].chars().next()?;
    let end = i + 1 + ch.len_utf8();
    (bytes.get(end) == Some(&b'\'')).then_some(end + 1)
}

fn enter_template(bytes: &[u8], mut i: usize, stack: &mut Vec<Open>, counts: &mut Vec<[usize; 3]>) -> usize {
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'`' => return i + 1,
            b'$' if bytes.get(i + 1) == Some(&b'{') => {
                stack.push(Open { kind: Bracket::Brace, offset: i + 1, resume_template: true });
                let mut frame = [0; 3];
                frame[Bracket::Brace as usize] = 1;
                counts.push(frame);
                return i + 2;
            }
            _ => i += 1,
        }
    }
    bytes.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Brute-force reference implementation of `around` to cross-check the fast lookup.
    fn around_slow(pairs: &[Pair], cursor: usize) -> Option<Pair> {
        if let Some(&pair) = pairs.iter().find(|p| p.open == cursor || p.close == cursor) {
            return Some(pair);
        }
        if cursor > 0
            && let Some(&pair) = pairs.iter().find(|p| p.open + 1 == cursor || p.close + 1 == cursor)
        {
            return Some(pair);
        }
        pairs
            .iter()
            .copied()
            .filter(|p| p.open < cursor && cursor < p.close)
            .min_by_key(|p| p.close - p.open)
    }

    fn pair(open: usize, close: usize) -> Pair {
        Pair { open, close }
    }

    fn check_all_cursors(text: &str, lang: &str) -> Vec<Pair> {
        let found = pairs(text, lang);
        // Verify sorted, valid UTF-8 boundaries, and properly nested.
        for pair in &found {
            assert!(pair.open < pair.close, "{pair:?}");
            assert!(text.is_char_boundary(pair.open) && text.is_char_boundary(pair.open + 1));
            assert!(text.is_char_boundary(pair.close) && text.is_char_boundary(pair.close + 1));
        }
        assert!(found.windows(2).all(|w| w[0].open < w[1].open));
        for cursor in 0..=text.len() {
            assert_eq!(
                around(&found, cursor),
                around_slow(&found, cursor),
                "cursor {cursor} in {text:?} ({lang})"
            );
        }
        found
    }

    #[test]
    fn adjacent_and_enclosing_precedence() {
        // Adjacent brackets: prefer after cursor, unless only before has a partner.
        let text = "()()";
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(0, 1), pair(2, 3)]);
        assert_eq!(around(&found, 0), Some(pair(0, 1))); // before `(`
        assert_eq!(around(&found, 1), Some(pair(0, 1))); // between `(` and `)`
        assert_eq!(around(&found, 2), Some(pair(2, 3))); // between `)` and `(`, prefers after
        assert_eq!(around(&found, 3), Some(pair(2, 3))); // between `(` and `)`
        assert_eq!(around(&found, 4), Some(pair(2, 3))); // after final `)` (end of text)

        // Unmatched bracket after cursor falls back to matched bracket before cursor.
        let text = "())";
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(0, 1)]);
        assert_eq!(around(&found, 2), Some(pair(0, 1))); // `)` at 2 has no partner, `)` at 1 does
        assert_eq!(around(&found, 3), None);

        // Unmatched opener after matched opener falls back to matched opener before cursor.
        let text = "([x)";
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(0, 3)]);
        assert_eq!(around(&found, 1), Some(pair(0, 3)));

        // Nested pairs: adjacent beats enclosing, after beats before.
        let text = "{(x)}";
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(0, 4), pair(1, 3)]);
        assert_eq!(around(&found, 0), Some(pair(0, 4))); // before `{`
        assert_eq!(around(&found, 1), Some(pair(1, 3))); // after `{`, before `(` -> prefers `(`
        assert_eq!(around(&found, 2), Some(pair(1, 3))); // inside `(`
        assert_eq!(around(&found, 3), Some(pair(1, 3))); // before `)`
        assert_eq!(around(&found, 4), Some(pair(0, 4))); // after `)`, before `}` -> prefers `}`
        assert_eq!(around(&found, 5), Some(pair(0, 4))); // after `}`

        // Cursor inside outer pair, after inner closer with a space before outer closer.
        let text = "{ (x) }";
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(0, 6), pair(2, 4)]);
        assert_eq!(around(&found, 1), Some(pair(0, 6))); // after `{`, space after -> outer
        assert_eq!(around(&found, 2), Some(pair(2, 4))); // before `(` -> inner
        assert_eq!(around(&found, 5), Some(pair(2, 4))); // directly after `)` -> inner
        assert_eq!(around(&found, 6), Some(pair(0, 6))); // directly before `}` -> outer

        // Cursor outside all brackets, empty input.
        assert_eq!(around(&check_all_cursors("abc", "rust"), 0), None);
        assert_eq!(around(&check_all_cursors("", "rust"), 0), None);
        let found = check_all_cursors("  (a)  ", "rust");
        assert_eq!(around(&found, 0), None);
        assert_eq!(around(&found, 1), None);
        assert_eq!(around(&found, 6), None);
        assert_eq!(around(&found, 7), None);
    }

    #[test]
    fn mismatch_recovery_keeps_later_code_intact() {
        // Missing `]` inside `{ ... }`: `}` pops `[` and closes `{`, then `(ok)` still matches.
        let found = check_all_cursors("{ [ a } (ok)", "rust");
        assert_eq!(found, [pair(0, 6), pair(8, 11)]);

        // Stray closing bracket does not pop an unrelated opener.
        let found = check_all_cursors("{ a ) b }", "rust");
        assert_eq!(found, [pair(0, 8)]);

        // Interleaved `([)]`: `)` closes `(`, discarding `[`; trailing `]` is ignored.
        let found = check_all_cursors("([)] (after)", "rust");
        assert_eq!(found, [pair(0, 2), pair(5, 11)]);
    }

    #[test]
    fn non_ascii_korean_byte_offsets() {
        // Each Hangul syllable is 3 UTF-8 bytes.
        let text = "가(나[다])라";
        // Bytes: 가=0..3, (=3, 나=4..7, [=7, 다=8..11, ]=11, )=12, 라=13..16
        let found = check_all_cursors(text, "rust");
        assert_eq!(found, [pair(3, 12), pair(7, 11)]);
        assert_eq!(&text[3..4], "(");
        assert_eq!(&text[12..13], ")");
        assert_eq!(&text[7..8], "[");
        assert_eq!(&text[11..12], "]");
        // Cursor on character borders around Korean text.
        assert_eq!(around(&found, 0), None); // before 가
        assert_eq!(around(&found, 3), Some(pair(3, 12))); // after 가, before (
        assert_eq!(around(&found, 4), Some(pair(3, 12))); // after (, before 나
        assert_eq!(around(&found, 7), Some(pair(7, 11))); // after 나, before [
        assert_eq!(around(&found, 8), Some(pair(7, 11))); // after [, before 다
        assert_eq!(around(&found, 11), Some(pair(7, 11))); // after 다, before ]
        assert_eq!(around(&found, 12), Some(pair(3, 12))); // after ], before )
        assert_eq!(around(&found, 13), Some(pair(3, 12))); // after ), before 라
        assert_eq!(around(&found, 16), None); // after 라
    }

    #[test]
    fn rust_comments_strings_raw_strings_chars_and_lifetimes() {
        let code = concat!(
            "fn f<'a, 'b>(x: &'a str) {\n",
            "    // comment with ( and {\n",
            "    /* outer /* nested ( */ still comment } */\n",
            "    let a = \"multi\nline (\";\n",
            "    let b = r#\"raw \" ( }\"#;\n",
            "    let c = br##\"raw \"# [\"##;\n",
            "    let r#match = ('{', '\\'', '\\u{7b}', '가', b']');\n",
            "    let s = \"escaped \\\"(\";\n",
            "}\n",
        );
        let found = check_all_cursors(code, "rust");
        // Expect: `(x: &'a str)`, `{ ... }`, and `('{', '\'', '\u{7b}', '가', b']')`.
        let texts: Vec<&str> = found.iter().map(|p| &code[p.open..=p.close]).collect();
        assert_eq!(texts.len(), 3, "{texts:#?}");
        assert_eq!(texts[0], "(x: &'a str)");
        assert!(texts[1].starts_with('{') && texts[1].ends_with('}'));
        assert_eq!(texts[2], "('{', '\\'', '\\u{7b}', '가', b']')");

        // Cursor inside a string or comment sees the enclosing function body `{ ... }`.
        let in_comment = code.find("comment with").unwrap();
        let in_string = code.find("raw \" (").unwrap();
        assert_eq!(around(&found, in_comment), Some(found[1]));
        assert_eq!(around(&found, in_string), Some(found[1]));
    }

    #[test]
    fn js_ts_template_literals_and_comments() {
        let code = concat!(
            "function f(a) {\n",
            "  // line (\n",
            "  /* block /* not nested */ (1)\n",
            "  const x = `hi ( ${g({ k: `inner ) ${h(2)}` })} ${a} )`;\n",
            "  const y = `escaped \\${ (`;\n",
            "}\n",
        );
        let found = check_all_cursors(code, "typescript");
        let slices: Vec<&str> = found.iter().map(|p| &code[p.open..=p.close]).collect();
        assert!(slices.contains(&"(a)"));
        assert!(slices.contains(&"(1)"));
        assert!(slices.contains(&"(2)"));
        assert!(slices.contains(&"{h(2)}"));
        assert!(slices.contains(&"({ k: `inner ) ${h(2)}` })"));
        assert!(slices.contains(&"{ k: `inner ) ${h(2)}` }"));
        assert!(slices.contains(&"{g({ k: `inner ) ${h(2)}` })}"));
        assert!(slices.contains(&"{a}"));
        assert_eq!(slices.len(), 9, "{slices:#?}");

        // Unmatched bracket inside `${ ... }` must not close an outer `(`.
        let bad = "f(`a ${ ) }`)";
        let found = check_all_cursors(bad, "javascript");
        let slices: Vec<&str> = found.iter().map(|p| &bad[p.open..=p.close]).collect();
        assert_eq!(slices, ["(`a ${ ) }`)", "{ ) }"]);
    }

    #[test]
    fn unterminated_single_line_quotes_end_at_newline() {
        let js = "const s = \"unterminated (\nconst x = (1);\n";
        let found = check_all_cursors(js, "javascript");
        assert_eq!(found.len(), 1);
        assert_eq!(&js[found[0].open..=found[0].close], "(1)");

        let py = "s = 'unterminated [\nx = [1]\n";
        let found = check_all_cursors(py, "python");
        assert_eq!(found.len(), 1);
        assert_eq!(&py[found[0].open..=found[0].close], "[1]");
    }

    #[test]
    fn python_shell_yaml_toml_ruby_sql_lua_html_css() {
        // Python triple quotes and `#` comments.
        let py = "def f():\n    \"\"\"doc (\n    \"\"\"\n    '''doc [\"'''\n    # (\n    return (1)\n";
        let found = check_all_cursors(py, "python");
        assert_eq!(found.iter().map(|p| &py[p.open..=p.close]).collect::<Vec<_>>(), ["()", "(1)"]);

        // Shell: `#` comments, `${#arr[@]}` not treated as comment, single quotes literal.
        let sh = "echo ${#arr[0]} # (\nfoo 'a\\' (bar)\n";
        let found = check_all_cursors(sh, "bash");
        assert_eq!(found.iter().map(|p| &sh[p.open..=p.close]).collect::<Vec<_>>(), ["{#arr[0]}", "[0]", "(bar)"]);

        // TOML: `#` comments, literal single quotes, triple quotes.
        let toml = "a = '''\n(\n''' # [\nb = [1, 2]\n";
        let found = check_all_cursors(toml, "toml");
        assert_eq!(found.iter().map(|p| &toml[p.open..=p.close]).collect::<Vec<_>>(), ["[1, 2]"]);

        // YAML: `#` after whitespace is a comment.
        let yaml = "a: [1, 2] # (\n";
        let found = check_all_cursors(yaml, "yaml");
        assert_eq!(found.iter().map(|p| &yaml[p.open..=p.close]).collect::<Vec<_>>(), ["[1, 2]"]);

        // Ruby: `#` comment and backtick string.
        let rb = "x = `(` # {\n(1)\n";
        let found = check_all_cursors(rb, "ruby");
        assert_eq!(found.iter().map(|p| &rb[p.open..=p.close]).collect::<Vec<_>>(), ["(1)"]);

        // SQL & Lua: `--` comments.
        let sql = "SELECT (1) -- (\n/* [ */ FROM (t)\n";
        let found = check_all_cursors(sql, "sql");
        assert_eq!(found.iter().map(|p| &sql[p.open..=p.close]).collect::<Vec<_>>(), ["(1)", "(t)"]);

        let lua = "local x = --[[ ( ]] (1) -- [\n";
        let found = check_all_cursors(lua, "lua");
        assert_eq!(found.iter().map(|p| &lua[p.open..=p.close]).collect::<Vec<_>>(), ["(1)"]);

        // HTML/XML: `<!-- -->` comments, quoted attrs, and apostrophes in text.
        let html = "<!-- ( --><div title=\"[\" class='a )'>don't (click)</div>";
        let found = check_all_cursors(html, "html");
        assert_eq!(found.iter().map(|p| &html[p.open..=p.close]).collect::<Vec<_>>(), ["(click)"]);

        // CSS: `url(http://...)` is not broken by SCSS `//` comment handling.
        let css = "a { background: url(http://example.com/a.png); /* ( */ }\n// {\nb { (1) }\n";
        let found = check_all_cursors(css, "css");
        let slices: Vec<&str> = found.iter().map(|p| &css[p.open..=p.close]).collect();
        assert!(slices.contains(&"(http://example.com/a.png)"), "{slices:#?}");
        assert!(slices.contains(&"{ (1) }"), "{slices:#?}");
    }

    #[test]
    fn plain_text_markdown_and_unknown_languages() {
        for lang in ["text", "markdown", "diff"] {
            let doc = "I don't (think) it's [broken].\n";
            let found = check_all_cursors(doc, lang);
            assert_eq!(
                found.iter().map(|p| &doc[p.open..=p.close]).collect::<Vec<_>>(),
                ["(think)", "[broken]"],
                "{lang}"
            );
        }
        // Markdown skips HTML comments, not `#` headings.
        let md = "# Heading (1)\n<!-- ( -->\n[link](url)\n";
        let found = check_all_cursors(md, "markdown");
        assert_eq!(
            found.iter().map(|p| &md[p.open..=p.close]).collect::<Vec<_>>(),
            ["(1)", "[link]", "(url)"]
        );

        // Unknown language: double-quoted strings skipped, single quotes / comments not skipped.
        let unknown = "foo \"(\" // (1) 'don't' (2)\n";
        let found = check_all_cursors(unknown, "fortran");
        assert_eq!(
            found.iter().map(|p| &unknown[p.open..=p.close]).collect::<Vec<_>>(),
            ["(1)", "(2)"]
        );
    }

    #[test]
    fn large_and_adversarial_inputs_stay_linear() {
        // ~200 KB of nested blocks and many lookups.
        let chunk = "fn f(a: [i32; 4]) { let s = \"(\"; /* ) */ let v = (a[0]); }\n";
        let large = chunk.repeat(3500);
        let found = pairs(&large, "rust");
        assert_eq!(found.len(), 3500 * 5);
        for offset in (0..large.len()).step_by(97) {
            let _ = around(&found, offset);
        }

        // Adversarial unmatched closers after deep nesting must not go quadratic.
        let bad = format!("{}{}", "(".repeat(20_000), "]".repeat(20_000));
        assert!(pairs(&bad, "rust").is_empty());
    }
}
