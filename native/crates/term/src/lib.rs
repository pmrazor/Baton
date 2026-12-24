//! Terminal emulator model: feeds PTY text into a grid and hands out what a view needs to draw.
//! It also encodes keys and mouse actions, and keeps the selection. No UI toolkit, no PTY.
//!
//! Cell positions given to and returned by [`Emulator`] are of the visible rows: row 0 is the top
//! row on screen, whatever is scrolled into view.

mod frame;
mod input;
mod links;
mod select;

pub use frame::{CellStyle, Colour, Cursor, CursorShape, Frame, Run, Underline};
pub use input::{Key, KeyInput, Modifiers, MouseAction, MouseButton};
pub use links::Link;
pub use select::SelectionKind;

use std::{cell::RefCell, rc::Rc};

use alacritty_terminal::{
    Term,
    event::{Event, EventListener},
    grid::{Dimensions, Scroll},
    index::Line,
    term::{Config, TermMode, color},
    vte::ansi::{CursorShape as VteCursorShape, CursorStyle, NamedColor, Processor, Rgb},
};

/// Lines kept above the screen, like the Tauri app.
pub const SCROLLBACK: usize = 5000;

/// A cell on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub row: usize,
    pub col: usize,
}

/// Something the program in the terminal asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Request {
    /// Text to send back to the program (answers to its queries).
    Reply(String),
    /// A new title; `None` resets it.
    Title(Option<String>),
    /// Text to put on the clipboard (OSC 52). Reading the clipboard is never allowed.
    Copy(String),
    Bell,
}

/// The colours the terminal is drawn with, `0xRRGGBB`, for programs that ask for them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReportedColours {
    pub foreground: u32,
    pub background: u32,
}

#[derive(Clone, Default)]
struct Listener(Rc<RefCell<Vec<Event>>>);

impl EventListener for Listener {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}

impl Dimensions for Size {
    fn total_lines(&self) -> usize {
        self.rows
    }
    fn screen_lines(&self) -> usize {
        self.rows
    }
    fn columns(&self) -> usize {
        self.cols
    }
}

pub struct Emulator {
    term: Term<Listener>,
    parser: Processor,
    events: Listener,
    colours: ReportedColours,
}

impl Emulator {
    pub fn new(cols: u16, rows: u16) -> Self {
        let events = Listener::default();
        let config = Config {
            scrolling_history: SCROLLBACK,
            default_cursor_style: CursorStyle { shape: VteCursorShape::Block, blinking: true },
            ..Config::default()
        };
        Self {
            term: Term::new(config, &size(cols, rows), events.clone()),
            parser: Processor::new(),
            events,
            colours: ReportedColours { foreground: 0xececec, background: 0x1a1a1a },
        }
    }

    /// Adds output of the program. The requests must be carried out in order.
    pub fn feed(&mut self, text: &str) -> Vec<Request> {
        self.parser.advance(&mut self.term, text.as_bytes());
        let events = std::mem::take(&mut *self.events.0.borrow_mut());
        events
            .into_iter()
            .filter_map(|event| match event {
                Event::PtyWrite(text) => Some(Request::Reply(text)),
                Event::Title(title) => Some(Request::Title(Some(title))),
                Event::ResetTitle => Some(Request::Title(None)),
                Event::ClipboardStore(_, text) => Some(Request::Copy(text)),
                Event::Bell => Some(Request::Bell),
                Event::ColorRequest(index, format) => {
                    self.reported_colour(index).map(|rgb| Request::Reply(format(rgb)))
                }
                _ => None,
            })
            .collect()
    }

    pub fn set_colours(&mut self, colours: ReportedColours) {
        self.colours = colours;
    }

    /// Columns and rows.
    pub fn size(&self) -> (u16, u16) {
        (self.term.columns() as u16, self.term.screen_lines() as u16)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.term.resize(size(cols, rows));
    }

    /// Scrolls the view, up (into the past) for positive `lines`.
    pub fn scroll(&mut self, lines: i32) {
        self.term.scroll_display(Scroll::Delta(lines));
    }

    pub fn scroll_to_bottom(&mut self) {
        self.term.scroll_display(Scroll::Bottom);
    }

    /// Lines scrolled up from the bottom, and lines there are above the screen.
    pub fn scrolled(&self) -> (usize, usize) {
        (self.term.grid().display_offset(), self.term.history_size())
    }

    /// Forgets the lines above the cursor's, which becomes the first (what "지우기" does).
    pub fn clear(&mut self) {
        if self.is_full_screen() {
            return;
        }
        let grid = self.term.grid_mut();
        let cursor_line = grid.cursor.point.line.0.max(0) as usize;
        if cursor_line > 0 {
            // Temporarily reset the template so newly exposed bottom lines keep default bg.
            let template = std::mem::take(&mut grid.cursor.template);
            let region = Line(0)..Line(grid.screen_lines() as i32);
            grid.scroll_up(&region, cursor_line);
            grid.cursor.template = template;
        }
        grid.clear_history();
        grid.cursor.point.line = Line(0);
        grid.saved_cursor.point.line =
            Line((grid.saved_cursor.point.line.0 - cursor_line as i32).max(0));
        self.term.selection = None;
        self.term.vi_mode_cursor.point.line = Line(0);
    }

    fn reported_colour(&self, index: usize) -> Option<Rgb> {
        if index < color::COUNT
            && let Some(rgb) = self.term.colors()[index]
        {
            return Some(rgb);
        }
        match index {
            idx if idx == NamedColor::Foreground as usize || idx == NamedColor::Cursor as usize => {
                Some(u32_to_rgb(self.colours.foreground))
            }
            idx if idx == NamedColor::Background as usize => {
                Some(u32_to_rgb(self.colours.background))
            }
            16..=255 => Some(indexed_rgb(index as u8)),
            _ => None,
        }
    }

    /// The program wants mouse actions itself (shift still selects text).
    pub fn wants_mouse(&self) -> bool {
        self.term.mode().intersects(TermMode::MOUSE_MODE)
    }

    /// A full-screen program such as vim is running: there is no scrollback.
    pub fn is_full_screen(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }
}

fn size(cols: u16, rows: u16) -> Size {
    // alacritty_terminal needs at least two columns (wide characters) and one row.
    Size { cols: cols.max(2).into(), rows: rows.max(1).into() }
}

pub(crate) fn u32_to_rgb(hex: u32) -> Rgb {
    Rgb { r: ((hex >> 16) & 0xff) as u8, g: ((hex >> 8) & 0xff) as u8, b: (hex & 0xff) as u8 }
}

pub(crate) fn rgb_to_u32(rgb: Rgb) -> u32 {
    u32::from_be_bytes([0, rgb.r, rgb.g, rgb.b])
}

/// Converts an xterm 256-colour index in `16..=255` to RGB.
pub(crate) fn indexed_rgb(n: u8) -> Rgb {
    if n < 232 {
        let i = n - 16;
        let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
        Rgb { r: level(i / 36), g: level(i / 6 % 6), b: level(i % 6) }
    } else {
        let v = 8 + 10 * (n - 232);
        Rgb { r: v, g: v, b: v }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replies(reqs: Vec<Request>) -> Vec<String> {
        reqs.into_iter()
            .filter_map(|r| match r {
                Request::Reply(s) => Some(s),
                _ => None,
            })
            .collect()
    }

    fn row_text(frame: &Frame, row: usize) -> String {
        let cols = frame.cols;
        let mut buf: Vec<Option<char>> = vec![Some(' '); cols];
        for run in &frame.rows[row] {
            let mut c = run.col;
            for ch in run.text.chars() {
                if c < cols {
                    buf[c] = Some(ch);
                }
                if run.wide && c + 1 < cols {
                    buf[c + 1] = None;
                }
                c += if run.wide { 2 } else { 1 };
            }
        }
        buf.into_iter().flatten().collect::<String>().trim_end().to_owned()
    }

    #[test]
    fn color_requests_report_theme_indexed_and_overrides() {
        let mut term = Emulator::new(20, 5);
        term.set_colours(ReportedColours { foreground: 0x112233, background: 0xabcdef });

        let reqs = term.feed("\x1b]10;?\x07\x1b]11;?\x1b\\\x1b]12;?\x07");
        assert_eq!(
            replies(reqs),
            [
                "\x1b]10;rgb:1111/2222/3333\x07",
                "\x1b]11;rgb:abab/cdcd/efef\x1b\\",
                "\x1b]12;rgb:1111/2222/3333\x07",
            ]
        );

        // Cube index 196 = (5, 0, 0) -> (255, 0, 0); greys 232 = 8, 255 = 238.
        let reqs = term.feed("\x1b]4;196;?\x07\x1b]4;232;?\x07\x1b]4;255;?\x07");
        assert_eq!(
            replies(reqs),
            [
                "\x1b]4;196;rgb:ffff/0000/0000\x07",
                "\x1b]4;232;rgb:0808/0808/0808\x07",
                "\x1b]4;255;rgb:eeee/eeee/eeee\x07",
            ]
        );

        // ANSI 0..15 ignored by default, answered after OSC 4 override, ignored after OSC 104 reset.
        assert!(replies(term.feed("\x1b]4;1;?\x07")).is_empty());
        assert_eq!(
            replies(term.feed("\x1b]4;1;rgb:12/34/56\x07\x1b]4;1;?\x07")),
            ["\x1b]4;1;rgb:1212/3434/5656\x07"]
        );
        assert!(replies(term.feed("\x1b]104;1\x07\x1b]4;1;?\x07")).is_empty());

        // OSC 10/11 overrides and OSC 110/111 resets.
        let reqs = term.feed("\x1b]10;rgb:aa/bb/cc\x07\x1b]11;rgb:01/02/03\x07\x1b]10;?\x07\x1b]11;?\x07");
        assert_eq!(
            replies(reqs),
            ["\x1b]10;rgb:aaaa/bbbb/cccc\x07", "\x1b]11;rgb:0101/0202/0303\x07"]
        );
        let reqs = term.feed("\x1b]110\x07\x1b]111\x07\x1b]10;?\x07\x1b]11;?\x07");
        assert_eq!(
            replies(reqs),
            ["\x1b]10;rgb:1111/2222/3333\x07", "\x1b]11;rgb:abab/cdcd/efef\x07"]
        );

        // TextAreaSizeRequest stays ignored.
        assert!(term.feed("\x1b[14t").is_empty());
    }

    #[test]
    fn clear_keeps_cursor_line_and_drops_scrollback() {
        let mut term = Emulator::new(30, 4);
        for i in 0..8 {
            term.feed(&format!("line {i}\r\n"));
        }
        term.feed("한글 프롬프트> ");
        term.scroll(3);
        assert!(term.scrolled().0 > 0);
        assert!(term.scrolled().1 > 0);

        term.select_all();
        assert!(term.selected_text().is_some());

        // Active SGR bg must not tint newly vacated rows.
        term.feed("\x1b[41m");
        term.clear();

        assert_eq!(term.scrolled(), (0, 0));
        assert!(term.selected_text().is_none());
        let frame = term.frame();
        assert_eq!(row_text(&frame, 0), "한글 프롬프트>");
        assert!(frame.rows[1].is_empty());
        assert!(frame.rows[2].is_empty());
        assert!(frame.rows[3].is_empty());
        assert_eq!(frame.cursor.unwrap().at, Cell { row: 0, col: 15 });

        // Clearing again when cursor is already on row 0 still drops scrollback.
        term.feed("\r\n\r\n\r\n\r\nrow");
        assert!(term.scrolled().1 > 0);
        term.feed("\x1b[Htop");
        term.clear();
        assert_eq!(term.scrolled(), (0, 0));
        assert_eq!(row_text(&term.frame(), 0), "top");
    }

    #[test]
    fn clear_is_noop_on_alt_screen() {
        let mut term = Emulator::new(20, 4);
        term.feed("\x1b[?1049hfirst\r\nsecond\r\nthird");
        term.clear();
        let frame = term.frame();
        assert_eq!(row_text(&frame, 0), "first");
        assert_eq!(row_text(&frame, 1), "second");
        assert_eq!(row_text(&frame, 2), "third");
        assert_eq!(frame.cursor.unwrap().at, Cell { row: 2, col: 5 });
    }

    #[test]
    fn resize_and_split_escape_sequences_never_panic() {
        let mut term = Emulator::new(10, 4);
        term.feed("가나다라마바사아자차\r\n1234567890\r\nhello");
        term.resize(1, 1);
        assert_eq!(term.size(), (2, 1));
        let _ = term.frame();
        term.resize(0, 0);
        assert_eq!(term.size(), (2, 1));
        term.resize(500, 200);
        assert_eq!(term.size(), (500, 200));
        let _ = term.frame();

        // Split SGR, CSI cursor move, OSC title, and OSC 8 across calls.
        let mut term = Emulator::new(20, 3);
        let mut titles = Vec::new();
        for chunk in ["\x1b[3", "1;1", "m", "red", "\x1b[0", "m ", "\x1b]2;한글", "제목\x07"] {
            for req in term.feed(chunk) {
                if let Request::Title(t) = req {
                    titles.push(t);
                }
            }
        }
        assert_eq!(titles, [Some("한글제목".to_owned())]);
        let run = &term.frame().rows[0][0];
        assert_eq!(run.text, "red");
        assert_eq!(run.style.fg, Colour::Ansi(1));
        assert!(run.style.bold);

        // Malformed / truncated / garbage sequences.
        let garbage = "\x1b[999999;888888H\x1b[?99999h\x1b]999;bad\x1b\x1b[4:99m\x1bPgarbage\x1b\\\x1b[38;2;999;999;999m\x00\x0e\x0f\x1b[";
        let _ = term.feed(garbage);
        let _ = term.feed("after");
        let _ = term.frame();
    }
}
