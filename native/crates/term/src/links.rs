//! Links on screen: ones the program marked (OSC 8) and web addresses in the text.

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Point},
    term::{cell::Flags, point_to_viewport, viewport_to_point},
};

use crate::{Cell, Emulator};

/// Maximum cells scanned on each side of the hovered cell in a wrapped logical line.
const HALF_LIMIT: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// Always `http://` or `https://`.
    pub url: String,
    /// The visible cells it covers, `(row, first, end)` with `end` exclusive.
    pub cells: Vec<(usize, usize, usize)>,
}

impl Emulator {
    /// The web link at a cell. Addresses that wrap onto the next rows are found whole.
    pub fn link_at(&self, at: Cell) -> Option<Link> {
        let cols = self.term.columns();
        let rows = self.term.screen_lines();
        if at.row >= rows || at.col >= cols {
            return None;
        }
        let grid = self.term.grid();
        let display_offset = grid.display_offset();
        let point = viewport_to_point(display_offset, Point::new(at.row, Column(at.col)));
        let topmost = self.term.topmost_line();
        let bottommost = self.term.bottommost_line();
        if point.line < topmost || point.line > bottommost {
            return None;
        }

        // Check OSC 8 hyperlink first.
        if let Some(target) = grid[point].hyperlink() {
            if !is_http_url(target.uri()) {
                return None;
            }
            let same = |r: usize, c: usize| {
                let p = viewport_to_point(display_offset, Point::new(r, Column(c)));
                p.line >= topmost
                    && p.line <= bottommost
                    && grid[p].hyperlink().as_ref() == Some(&target)
            };
            let (mut sr, mut sc) = (at.row, at.col);
            loop {
                let prev = if sc > 0 {
                    (sr, sc - 1)
                } else if sr > 0 {
                    (sr - 1, cols - 1)
                } else {
                    break;
                };
                if !same(prev.0, prev.1) {
                    break;
                }
                (sr, sc) = prev;
            }
            let (mut er, mut ec) = (at.row, at.col);
            loop {
                let next = if ec + 1 < cols {
                    (er, ec + 1)
                } else if er + 1 < rows {
                    (er + 1, 0)
                } else {
                    break;
                };
                if !same(next.0, next.1) {
                    break;
                }
                (er, ec) = next;
            }
            let mut cells = Vec::with_capacity(er - sr + 1);
            for row in sr..=er {
                let first = if row == sr { sc } else { 0 };
                let last = if row == er { ec } else { cols - 1 };
                cells.push((row, first, last + 1));
            }
            return Some(Link { url: target.uri().to_owned(), cells });
        }

        if grid[point].flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
            return None;
        }

        let last_col = Column(cols - 1);
        let mut start_line = point.line;
        let mut cells_before = point.column.0;
        while start_line > topmost
            && cells_before < HALF_LIMIT
            && grid[start_line - 1i32][last_col].flags.contains(Flags::WRAPLINE)
        {
            start_line -= 1;
            cells_before += cols;
        }
        let mut end_line = point.line;
        let mut cells_after = cols - 1 - point.column.0;
        while end_line < bottommost
            && cells_after < HALF_LIMIT
            && grid[end_line][last_col].flags.contains(Flags::WRAPLINE)
        {
            end_line += 1;
            cells_after += cols;
        }

        let mut text = String::new();
        let mut positions: Vec<(usize, Point)> = Vec::new();
        let mut target_byte = None;
        for line_i in start_line.0..=end_line.0 {
            let line = alacritty_terminal::index::Line(line_i);
            let c_start = if start_line == point.line && line == start_line {
                point.column.0.saturating_sub(HALF_LIMIT)
            } else {
                0
            };
            let c_end = if end_line == point.line && line == end_line {
                (point.column.0 + HALF_LIMIT).min(cols - 1)
            } else {
                cols - 1
            };
            for col in c_start..=c_end {
                let p = Point::new(line, Column(col));
                let cell = &grid[p];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let byte_start = text.len();
                if p == point {
                    target_byte = Some(byte_start);
                }
                positions.push((byte_start, p));
                if cell.flags.contains(Flags::HIDDEN) {
                    text.push(' ');
                } else if cell.zerowidth().is_some_and(|z| !z.is_empty()) {
                    // Treat combining grapheme as non-ASCII delimiter.
                    text.push('\u{fffd}');
                } else {
                    text.push(cell.c);
                }
            }
        }
        let target_byte = target_byte?;

        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let Some(s_len) = scheme_len(bytes, i) else {
                i += 1;
                continue;
            };
            if i > 0 && bytes[i - 1].is_ascii_alphanumeric() {
                i += 1;
                continue;
            }
            let mut raw_end = i + s_len;
            while raw_end < bytes.len() && is_url_byte(bytes[raw_end]) {
                raw_end += 1;
            }
            let url = trim_url(&text[i..raw_end]);
            let url_end = i + url.len();
            if url.len() > s_len
                && !matches!(url.as_bytes()[s_len], b'/' | b'?' | b'#')
                && i <= target_byte
                && target_byte < url_end
            {
                let mut cells: Vec<(usize, usize, usize)> = Vec::new();
                for &(b, p) in &positions {
                    if b < i {
                        continue;
                    }
                    if b >= url_end {
                        break;
                    }
                    let Some(vp) = point_to_viewport(display_offset, p) else { continue };
                    if vp.line >= rows {
                        continue;
                    }
                    if let Some((r, _, end)) = cells.last_mut()
                        && *r == vp.line
                        && *end == vp.column.0
                    {
                        *end = vp.column.0 + 1;
                    } else {
                        cells.push((vp.line, vp.column.0, vp.column.0 + 1));
                    }
                }
                if !cells.is_empty() {
                    return Some(Link { url: url.to_owned(), cells });
                }
            }
            i = raw_end;
        }
        None
    }
}

fn scheme_len(bytes: &[u8], at: usize) -> Option<usize> {
    let rest = bytes.get(at..)?;
    if rest.len() >= 8 && rest[..8].eq_ignore_ascii_case(b"https://") {
        Some(8)
    } else if rest.len() >= 7 && rest[..7].eq_ignore_ascii_case(b"http://") {
        Some(7)
    } else {
        None
    }
}

fn is_http_url(uri: &str) -> bool {
    let bytes = uri.as_bytes();
    scheme_len(bytes, 0).is_some_and(|n| bytes.len() > n && !matches!(bytes[n], b'/' | b'?' | b'#'))
}

fn is_url_byte(b: u8) -> bool {
    b > 0x20 && b < 0x7f && !matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>')
}

fn trim_url(mut s: &str) -> &str {
    loop {
        let b = s.as_bytes();
        let drop = match b.last().copied() {
            Some(b'.' | b',' | b';' | b':' | b'!' | b'?' | b'\'' | b'"') => true,
            Some(b')') => count_byte(b, b')') > count_byte(b, b'('),
            Some(b']') => count_byte(b, b']') > count_byte(b, b'['),
            Some(b'}') => count_byte(b, b'}') > count_byte(b, b'{'),
            Some(b'>') => count_byte(b, b'>') > count_byte(b, b'<'),
            _ => false,
        };
        if drop {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn count_byte(bytes: &[u8], target: u8) -> usize {
    bytes.iter().filter(|&&b| b == target).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn osc8_hyperlinks_take_priority_and_handle_wide_and_wrap() {
        let mut term = Emulator::new(10, 4);
        term.feed("\x1b]8;;https://example.com\x07한글링크!\x1b]8;;\x07\r\n");
        let link = Link { url: "https://example.com".into(), cells: vec![(0, 0, 9)] };
        assert_eq!(term.link_at(Cell { row: 0, col: 0 }), Some(link.clone()));
        // Wide char spacer also resolves to the hyperlink.
        assert_eq!(term.link_at(Cell { row: 0, col: 1 }), Some(link.clone()));
        assert_eq!(term.link_at(Cell { row: 0, col: 8 }), Some(link));
        assert_eq!(term.link_at(Cell { row: 0, col: 9 }), None);

        // OSC 8 wraps across rows and takes priority over visible URL text.
        term.feed("\x1b]8;;https://real.example\x07http://fake.x\x1b]8;;\x07\r\n");
        assert_eq!(
            term.link_at(Cell { row: 2, col: 1 }),
            Some(Link { url: "https://real.example".into(), cells: vec![(1, 0, 10), (2, 0, 3)] })
        );

        // Non-http OSC 8 schemes return None.
        term.feed("\x1b]8;;file:///etc/hosts\x07hosts\x1b]8;;\x07");
        assert_eq!(term.link_at(Cell { row: 3, col: 0 }), None);
    }

    #[test]
    fn plain_urls_punctuation_brackets_and_delimiters() {
        let mut term = Emulator::new(80, 6);
        term.feed("HTTP://a.com.,;:!?'\" (https://b.com/x(1)).\r\n");
        term.feed("https://en.wikipedia.org/wiki/Rust_(programming_language) http://[::1]:8080/x\r\n");
        term.feed("\"https://q.example\" <https://angle.example> │http://box.example│\r\n");
        term.feed("ftp://nope.example http:// http://. https://ok.example");

        assert_eq!(
            term.link_at(Cell { row: 0, col: 0 }),
            Some(Link { url: "HTTP://a.com".into(), cells: vec![(0, 0, 12)] })
        );
        // Trailing period is trimmed and not clickable.
        assert_eq!(term.link_at(Cell { row: 0, col: 12 }), None);
        assert_eq!(
            term.link_at(Cell { row: 0, col: 25 }),
            Some(Link { url: "https://b.com/x(1)".into(), cells: vec![(0, 22, 40)] })
        );
        assert_eq!(
            term.link_at(Cell { row: 1, col: 10 }),
            Some(Link {
                url: "https://en.wikipedia.org/wiki/Rust_(programming_language)".into(),
                cells: vec![(1, 0, 57)],
            })
        );
        assert_eq!(
            term.link_at(Cell { row: 1, col: 60 }),
            Some(Link { url: "http://[::1]:8080/x".into(), cells: vec![(1, 58, 77)] })
        );
        assert_eq!(
            term.link_at(Cell { row: 2, col: 2 }),
            Some(Link { url: "https://q.example".into(), cells: vec![(2, 1, 18)] })
        );
        assert_eq!(
            term.link_at(Cell { row: 2, col: 22 }),
            Some(Link { url: "https://angle.example".into(), cells: vec![(2, 21, 42)] })
        );
        assert_eq!(
            term.link_at(Cell { row: 2, col: 46 }),
            Some(Link { url: "http://box.example".into(), cells: vec![(2, 45, 63)] })
        );
        assert_eq!(term.link_at(Cell { row: 3, col: 2 }), None);
        assert_eq!(term.link_at(Cell { row: 3, col: 21 }), None);
        assert_eq!(term.link_at(Cell { row: 3, col: 29 }), None);
        assert_eq!(
            term.link_at(Cell { row: 3, col: 40 }),
            Some(Link { url: "https://ok.example".into(), cells: vec![(3, 36, 54)] })
        );
    }

    #[test]
    fn hangul_wide_chars_and_styled_dev_server_output() {
        let mut term = Emulator::new(80, 3);
        term.feed("접속: http://localhost:5173/에서\r\n");
        term.feed("  \x1b[32m➜\x1b[0m  \x1b[1mLocal:\x1b[0m   \x1b[36mhttp://local\x1b[1mhost:5173/\x1b[0m");

        // "접속: " takes 2+2+1+1 = 6 columns.
        assert_eq!(
            term.link_at(Cell { row: 0, col: 10 }),
            Some(Link { url: "http://localhost:5173/".into(), cells: vec![(0, 6, 28)] })
        );
        assert_eq!(term.link_at(Cell { row: 0, col: 28 }), None);
        assert_eq!(
            term.link_at(Cell { row: 1, col: 20 }),
            Some(Link { url: "http://localhost:5173/".into(), cells: vec![(1, 14, 36)] })
        );
        // Out of bounds.
        assert_eq!(term.link_at(Cell { row: 99, col: 0 }), None);
        assert_eq!(term.link_at(Cell { row: 0, col: 99 }), None);
    }

    #[test]
    fn wrapped_urls_including_offscreen_parts_and_long_lines() {
        let mut term = Emulator::new(15, 2);
        term.feed("https://example.com/very/long/path");
        // Row 0 is in scrollback; rows 1..2 are visible (wrapped).
        assert_eq!(term.scrolled().1, 1);
        assert_eq!(
            term.link_at(Cell { row: 0, col: 3 }),
            Some(Link {
                url: "https://example.com/very/long/path".into(),
                cells: vec![(0, 0, 15), (1, 0, 4)],
            })
        );

        // Scroll up so the tail is below the visible viewport.
        term.scroll(1);
        assert_eq!(
            term.link_at(Cell { row: 0, col: 2 }),
            Some(Link {
                url: "https://example.com/very/long/path".into(),
                cells: vec![(0, 0, 15), (1, 0, 15)],
            })
        );

        // Very long wrapped line (> 5000 cells) stays bounded and finds URL near cursor.
        let mut long = Emulator::new(80, 4);
        long.feed(&"a".repeat(3000));
        long.feed(" https://mid.example/ok ");
        long.feed(&"b".repeat(3000));
        long.scroll(38);
        let found = (0..4).find_map(|r| (0..80).find_map(|c| long.link_at(Cell { row: r, col: c })));
        assert_eq!(found.map(|l| l.url), Some("https://mid.example/ok".into()));
    }
}
