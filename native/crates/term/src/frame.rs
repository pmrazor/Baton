//! What is on screen, grouped into runs that a view can shape as one piece of text.

use alacritty_terminal::{
    grid::Dimensions,
    index::{Column, Line},
    selection::SelectionRange,
    term::{cell::Flags, color::Colors, point_to_viewport},
    vte::ansi::{Color, CursorShape as VteCursorShape, NamedColor},
};

use crate::{Cell, Emulator, indexed_rgb, rgb_to_u32};

/// A colour as the program chose it; the view maps it to the theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Colour {
    /// The terminal's own text colour.
    Foreground,
    /// The terminal's own background.
    Background,
    /// One of the 16 theme colours: 0–7 normal, 8–15 bright.
    Ansi(u8),
    /// `0xRRGGBB`; also what the 6×6×6 cube and the greys (16–255) are turned into.
    Rgb(u32),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Underline {
    #[default]
    None,
    Single,
    Double,
    Curly,
}

/// Colours are final: inverse video is already applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CellStyle {
    pub fg: Colour,
    pub bg: Colour,
    pub bold: bool,
    pub italic: bool,
    /// Drawn with a weaker `fg`.
    pub dim: bool,
    pub underline: Underline,
    /// `None`: the text's colour.
    pub underline_colour: Option<Colour>,
    pub strikethrough: bool,
}

impl Default for CellStyle {
    fn default() -> Self {
        Self {
            fg: Colour::Foreground,
            bg: Colour::Background,
            bold: false,
            italic: false,
            dim: false,
            underline: Underline::None,
            underline_colour: None,
            strikethrough: false,
        }
    }
}

/// Neighbouring cells of one row with the same style.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub col: usize,
    /// Columns it covers.
    pub cols: usize,
    /// Every character in it takes two columns (Hangul, CJK, emoji); otherwise every one takes one.
    pub wide: bool,
    /// Includes combining characters, so it can have more `char`s than cells. Spaces are kept.
    pub text: String,
    pub style: CellStyle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Bar,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub at: Cell,
    pub shape: CursorShape,
    pub wide: bool,
    pub blinking: bool,
}

/// The visible rows. Cells that draw nothing (blank, plain background) are left out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    pub cols: usize,
    /// One entry for each row on screen.
    pub rows: Vec<Vec<Run>>,
    /// `None` when hidden or scrolled out of view.
    pub cursor: Option<Cursor>,
    /// Selected columns, `(row, first, end)` with `end` exclusive.
    pub selection: Vec<(usize, usize, usize)>,
}

impl Emulator {
    pub fn frame(&self) -> Frame {
        let content = self.term.renderable_content();
        let (cols, rows) = self.size();
        let mut frame = Frame { cols: cols.into(), rows: vec![Vec::new(); rows.into()], ..Frame::default() };
        for cell in content.display_iter {
            let Some(at) = point_to_viewport(content.display_offset, cell.point) else { continue };
            if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                continue;
            }
            let style = style(cell.fg, cell.bg, cell.underline_color(), cell.flags, content.colors);
            let blank = cell.c == ' ' || cell.c == '\t' || cell.flags.contains(Flags::HIDDEN);
            if blank && style.bg == Colour::Background && style.underline == Underline::None && !style.strikethrough {
                continue;
            }
            let wide = cell.flags.contains(Flags::WIDE_CHAR);
            let (col, width) = (at.column.0, if wide { 2 } else { 1 });
            let Some(row) = frame.rows.get_mut(at.line) else { continue };
            let fits = row.last().is_some_and(|r| r.col + r.cols == col && r.wide == wide && r.style == style);
            if !fits {
                row.push(Run { col, cols: 0, wide, text: String::new(), style });
            }
            let Some(run) = row.last_mut() else { continue };
            run.cols += width;
            run.text.push(if blank { ' ' } else { cell.c });
            run.text.extend(cell.zerowidth().into_iter().flatten());
        }
        let shape = match content.cursor.shape {
            VteCursorShape::Hidden => None,
            VteCursorShape::Underline => Some(CursorShape::Underline),
            VteCursorShape::Beam => Some(CursorShape::Bar),
            _ => Some(CursorShape::Block),
        };
        frame.cursor = shape.zip(point_to_viewport(content.display_offset, content.cursor.point)).and_then(|(shape, at)| {
            (at.line < frame.rows.len()).then(|| Cursor {
                at: Cell { row: at.line, col: at.column.0 },
                shape,
                wide: self.term.grid()[content.cursor.point].flags.contains(Flags::WIDE_CHAR),
                blinking: self.term.cursor_style().blinking,
            })
        });
        if let Some(sel) = content.selection {
            frame.selection = self.selection_spans(sel, content.display_offset, cols.into(), rows.into());
        }
        frame
    }

    /// The cell the program's cursor is in, also while it is hidden; `None` when scrolled out of view.
    pub fn cursor_cell(&self) -> Option<Cell> {
        let grid = self.term.grid();
        let at = point_to_viewport(grid.display_offset(), grid.cursor.point)?;
        (at.line < usize::from(self.size().1)).then_some(Cell { row: at.line, col: at.column.0 })
    }

    fn selection_spans(
        &self,
        sel: SelectionRange,
        display_offset: usize,
        cols: usize,
        rows: usize,
    ) -> Vec<(usize, usize, usize)> {
        if cols == 0 || rows == 0 {
            return Vec::new();
        }
        let vis_top = Line(-(display_offset as i32)).max(self.term.topmost_line());
        let vis_bottom = Line(rows as i32 - 1 - display_offset as i32).min(self.term.bottommost_line());
        if sel.end.line < vis_top || sel.start.line > vis_bottom {
            return Vec::new();
        }
        let first_line = sel.start.line.max(vis_top);
        let last_line = sel.end.line.min(vis_bottom);
        let mut out = Vec::with_capacity((last_line.0 - first_line.0 + 1) as usize);
        for line_i in first_line.0..=last_line.0 {
            let line = Line(line_i);
            let row = (line_i + display_offset as i32) as usize;
            if row >= rows {
                continue;
            }
            let (first, last) = if sel.is_block {
                (sel.start.column.0, sel.end.column.0)
            } else {
                (
                    if line == sel.start.line { sel.start.column.0 } else { 0 },
                    if line == sel.end.line { sel.end.column.0 } else { cols - 1 },
                )
            };
            if first >= cols {
                continue;
            }
            let last = last.min(cols - 1);
            if first > last {
                continue;
            }
            let grid_row = &self.term.grid()[line];
            let mut first = first;
            if grid_row[Column(first)].flags.contains(Flags::WIDE_CHAR_SPACER) {
                first = first.saturating_sub(1);
            }
            let end = if grid_row[Column(last)].flags.contains(Flags::WIDE_CHAR) {
                (last + 2).min(cols)
            } else {
                (last + 1).min(cols)
            };
            if first < end {
                out.push((row, first, end));
            }
        }
        out
    }
}

fn style(fg: Color, bg: Color, underline_color: Option<Color>, flags: Flags, colors: &Colors) -> CellStyle {
    let (mut fg, mut bg) = (colour(fg, colors), colour(bg, colors));
    if flags.contains(Flags::INVERSE) {
        std::mem::swap(&mut fg, &mut bg);
    }
    let underline = if !flags.intersects(Flags::ALL_UNDERLINES) {
        Underline::None
    } else if flags.contains(Flags::DOUBLE_UNDERLINE) {
        Underline::Double
    } else if flags.contains(Flags::UNDERCURL) {
        Underline::Curly
    } else {
        Underline::Single
    };
    let underline_colour = if underline == Underline::None {
        None
    } else {
        underline_color.map(|c| colour(c, colors))
    };
    CellStyle {
        fg,
        bg,
        bold: flags.contains(Flags::BOLD),
        italic: flags.contains(Flags::ITALIC),
        dim: flags.contains(Flags::DIM),
        underline,
        underline_colour,
        strikethrough: flags.contains(Flags::STRIKEOUT),
    }
}

fn colour(colour: Color, colors: &Colors) -> Colour {
    match colour {
        Color::Spec(rgb) => Colour::Rgb(rgb_to_u32(rgb)),
        Color::Indexed(n) => {
            if let Some(rgb) = colors[usize::from(n)] {
                Colour::Rgb(rgb_to_u32(rgb))
            } else if n < 16 {
                Colour::Ansi(n)
            } else {
                Colour::Rgb(rgb_to_u32(indexed_rgb(n)))
            }
        }
        Color::Named(name) => {
            if let Some(rgb) = colors[name] {
                return Colour::Rgb(rgb_to_u32(rgb));
            }
            match name {
                NamedColor::Background => Colour::Background,
                name if (name as usize) < 16 => Colour::Ansi(name as u8),
                // The dim variants come with `Flags::DIM`.
                name if (NamedColor::DimBlack as usize..=NamedColor::DimWhite as usize)
                    .contains(&(name as usize)) =>
                {
                    let idx = name as usize - NamedColor::DimBlack as usize;
                    colors[idx].map_or(Colour::Ansi(idx as u8), |rgb| Colour::Rgb(rgb_to_u32(rgb)))
                }
                _ => colors[NamedColor::Foreground]
                    .map_or(Colour::Foreground, |rgb| Colour::Rgb(rgb_to_u32(rgb))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SelectionKind;

    #[test]
    fn a_hidden_cursor_still_has_a_place() {
        let mut term = Emulator::new(20, 3);
        term.feed("\x1b[?25l안녕");
        assert_eq!(term.frame().cursor, None);
        assert_eq!(term.cursor_cell(), Some(Cell { row: 0, col: 4 }));
    }

    #[test]
    fn wide_characters_get_their_own_run() {
        let mut term = Emulator::new(20, 3);
        term.feed("ab한글c");
        let frame = term.frame();
        let runs: Vec<_> = frame.rows[0].iter().map(|r| (r.col, r.cols, r.wide, r.text.as_str())).collect();
        assert_eq!(runs, [(0, 2, false, "ab"), (2, 4, true, "한글"), (6, 1, false, "c")]);
        assert_eq!(frame.cursor.unwrap().at, Cell { row: 0, col: 7 });
    }

    #[test]
    fn underlines_and_underline_colours() {
        let mut term = Emulator::new(40, 2);
        term.feed("\x1b[4ma\x1b[4:2mb\x1b[4:3mc\x1b[4:4md\x1b[4:5me\x1b[24mf");
        let runs = &term.frame().rows[0];
        let kinds: Vec<_> = runs.iter().map(|r| (r.text.as_str(), r.style.underline)).collect();
        assert_eq!(
            kinds,
            [
                ("a", Underline::Single),
                ("b", Underline::Double),
                ("c", Underline::Curly),
                ("de", Underline::Single),
                ("f", Underline::None),
            ]
        );

        let mut term = Emulator::new(40, 2);
        term.feed("\x1b]4;1;rgb:10/20/30\x07");
        term.feed("\x1b[4:3;58;2;255;0;128ma\x1b[58;5;196mb\x1b[58;5;1mc\x1b[59md\x1b[24;58;2;1;2;3me");
        let runs = &term.frame().rows[0];
        let ucolours: Vec<_> = runs.iter().map(|r| (r.text.as_str(), r.style.underline_colour)).collect();
        assert_eq!(
            ucolours,
            [
                ("a", Some(Colour::Rgb(0xff0080))),
                ("b", Some(Colour::Rgb(0xff0000))),
                ("c", Some(Colour::Rgb(0x102030))),
                ("d", None),
                ("e", None),
            ]
        );
    }

    #[test]
    fn osc_redefined_colours_become_rgb() {
        let mut term = Emulator::new(20, 2);
        term.feed("\x1b]4;1;rgb:aa/00/11\x07\x1b]10;rgb:11/22/33\x07\x1b]11;rgb:44/55/66\x07");
        term.feed("a\x1b[31mb\x1b[7mc");
        let runs = &term.frame().rows[0];
        assert_eq!(runs[0].style.fg, Colour::Rgb(0x112233));
        assert_eq!(runs[0].style.bg, Colour::Rgb(0x445566));
        assert_eq!(runs[1].style.fg, Colour::Rgb(0xaa0011));
        assert_eq!(runs[1].style.bg, Colour::Rgb(0x445566));
        assert_eq!(runs[2].style.fg, Colour::Rgb(0x445566));
        assert_eq!(runs[2].style.bg, Colour::Rgb(0xaa0011));

        term.feed("\x1b]104;1\x07\x1b]110\x07\x1b]111\x07");
        let runs = &term.frame().rows[0];
        assert_eq!(runs[0].style.fg, Colour::Foreground);
        assert_eq!(runs[0].style.bg, Colour::Background);
        assert_eq!(runs[1].style.fg, Colour::Ansi(1));
    }

    #[test]
    fn frame_selection_linear_block_wide_and_scrolled() {
        let mut term = Emulator::new(10, 4);
        assert!(term.frame().selection.is_empty());

        term.feed("0123456789\r\n");
        term.feed("가나다라\r\n");
        term.feed("abcdefghij\r\n");
        term.feed("ABCDEFGHIJ");

        // Linear across rows, ending on the leading cell of wide char '나' (col 2..4).
        term.select_start(SelectionKind::Simple, Cell { row: 0, col: 5 }, false);
        term.select_to(Cell { row: 2, col: 3 }, true);
        assert_eq!(term.frame().selection, [(0, 5, 10), (1, 0, 10), (2, 0, 4)]);

        // Start on spacer of '가' (col 1), end on leading cell of '나' (col 2) -> whole wide chars.
        term.select_start(SelectionKind::Simple, Cell { row: 1, col: 1 }, false);
        term.select_to(Cell { row: 1, col: 2 }, true);
        assert_eq!(term.frame().selection, [(1, 0, 4)]);

        // Block selection on rows 1..=3.
        term.select_start(SelectionKind::Block, Cell { row: 1, col: 1 }, false);
        term.select_to(Cell { row: 3, col: 4 }, true);
        assert_eq!(term.frame().selection, [(1, 0, 6), (2, 1, 5), (3, 1, 5)]);

        // Partially scrolled off-screen: only visible rows appear.
        term.feed("\r\n\r\n");
        assert_eq!(term.frame().selection, [(0, 1, 5), (1, 1, 5)]);
    }
}
