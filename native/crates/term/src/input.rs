//! Keys, pasted text and mouse actions as the bytes a program expects (xterm's encoding).

use alacritty_terminal::term::TermMode;

use crate::{Cell, Emulator};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// The key's character without modifiers, lower case (`c` for ctrl-shift-c).
    Char(char),
    Enter,
    Tab,
    Backspace,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// F1–F24.
    F(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyInput {
    pub key: Key,
    pub mods: Modifiers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press(MouseButton),
    Release(MouseButton),
    /// With the button held, if any.
    Move(Option<MouseButton>),
    WheelUp,
    WheelDown,
}

impl Emulator {
    /// What to send for a key. `None` when the key is plain text, which comes through the text
    /// input (IME) instead: characters without ctrl or alt.
    pub fn key(&self, input: KeyInput) -> Option<String> {
        let mods = input.mods;
        let m = xterm_mod(mods);
        let app_cursor = self.term.mode().contains(TermMode::APP_CURSOR);

        let text = match input.key {
            Key::Char(c) => {
                if !mods.ctrl && !mods.alt {
                    return None;
                }
                if mods.ctrl {
                    let b = ctrl_byte(c)?;
                    let mut out = String::with_capacity(2);
                    if mods.alt {
                        out.push('\x1b');
                    }
                    out.push(char::from(b));
                    out
                } else {
                    let ch = if mods.shift { c.to_ascii_uppercase() } else { c };
                    format!("\x1b{ch}")
                }
            }
            // Shift+Enter sends ESC+CR, accepted as newline by Claude Code and other agent CLIs.
            Key::Enter => if mods.alt || mods.shift { "\x1b\r" } else { "\r" }.into(),
            Key::Tab => if mods.shift {
                "\x1b[Z"
            } else if mods.alt {
                "\x1b\t"
            } else {
                "\t"
            }
            .into(),
            Key::Backspace => match (mods.alt, mods.ctrl) {
                (false, false) => "\x7f",
                (false, true) => "\x08",
                (true, false) => "\x1b\x7f",
                (true, true) => "\x1b\x08",
            }
            .into(),
            Key::Escape => "\x1b".into(),
            Key::Up => ss3_or_csi('A', m, app_cursor),
            Key::Down => ss3_or_csi('B', m, app_cursor),
            Key::Right => ss3_or_csi('C', m, app_cursor),
            Key::Left => ss3_or_csi('D', m, app_cursor),
            Key::Home => ss3_or_csi('H', m, app_cursor),
            Key::End => ss3_or_csi('F', m, app_cursor),
            Key::Insert => csi_tilde(2, m),
            Key::Delete => csi_tilde(3, m),
            Key::PageUp => csi_tilde(5, m),
            Key::PageDown => csi_tilde(6, m),
            Key::F(n @ 1..=4) => {
                let code = ['P', 'Q', 'R', 'S'][usize::from(n - 1)];
                ss3_or_csi(code, m, true)
            }
            Key::F(n @ 5..=20) => {
                const CODES: [u8; 16] =
                    [15, 17, 18, 19, 20, 21, 23, 24, 25, 26, 28, 29, 31, 32, 33, 34];
                csi_tilde(CODES[usize::from(n - 5)], m)
            }
            Key::F(_) => return None,
        };
        Some(text)
    }

    /// Pasted text, ready to send: line ends as the enter key, in brackets if the program asked for them.
    pub fn paste(&self, text: &str) -> String {
        let bracketed = self.term.mode().contains(TermMode::BRACKETED_PASTE);
        let mut out = String::with_capacity(text.len() + if bracketed { 12 } else { 0 });
        if bracketed {
            out.push_str("\x1b[200~");
        }
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    out.push('\r');
                }
                '\n' => out.push('\r'),
                // Strip ESC so pasted text cannot close the bracketed paste sequence.
                '\x1b' => {}
                c if !bracketed && c.is_control() && c != '\t' => {}
                c => out.push(c),
            }
        }
        if bracketed {
            out.push_str("\x1b[201~");
        }
        out
    }

    /// What to send for a mouse action, or `None` when the program doesn't want it.
    pub fn mouse(&self, action: MouseAction, at: Cell, mods: Modifiers) -> Option<String> {
        let mode = *self.term.mode();
        if !mode.intersects(TermMode::MOUSE_MODE) {
            return None;
        }
        let sgr = mode.contains(TermMode::SGR_MOUSE);
        let mut b = match action {
            MouseAction::Press(btn) => button_code(btn),
            MouseAction::Release(btn) => if sgr { button_code(btn) } else { 3 },
            MouseAction::Move(Some(btn)) => {
                if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                    return None;
                }
                32 + button_code(btn)
            }
            MouseAction::Move(None) => {
                if !mode.contains(TermMode::MOUSE_MOTION) {
                    return None;
                }
                35
            }
            MouseAction::WheelUp => 64,
            MouseAction::WheelDown => 65,
        };
        if mods.shift {
            b += 4;
        }
        if mods.alt {
            b += 8;
        }
        if mods.ctrl {
            b += 16;
        }
        let x = at.col.checked_add(1)?;
        let y = at.row.checked_add(1)?;
        if sgr {
            let suffix = if matches!(action, MouseAction::Release(_)) { 'm' } else { 'M' };
            return Some(format!("\x1b[<{b};{x};{y}{suffix}"));
        }
        let max = if mode.contains(TermMode::UTF8_MOUSE) { 2047 } else { 127 };
        let cx = x.checked_add(32).filter(|&v| v <= max).and_then(|v| char::from_u32(v as u32))?;
        let cy = y.checked_add(32).filter(|&v| v <= max).and_then(|v| char::from_u32(v as u32))?;
        let mut out = String::with_capacity(7);
        out.push_str("\x1b[M");
        out.push(char::from(32 + b));
        out.push(cx);
        out.push(cy);
        Some(out)
    }

    /// What to send for `lines` of wheel (up is positive) in a full-screen program that doesn't take
    /// the mouse, such as less: arrow keys. `None`: scroll the view instead.
    pub fn wheel_keys(&self, lines: i32) -> Option<String> {
        let mode = *self.term.mode();
        if !mode.contains(TermMode::ALT_SCREEN | TermMode::ALTERNATE_SCROLL)
            || mode.intersects(TermMode::MOUSE_MODE)
            || lines == 0
        {
            return None;
        }
        let seq = match (lines > 0, mode.contains(TermMode::APP_CURSOR)) {
            (true, true) => "\x1bOA",
            (true, false) => "\x1b[A",
            (false, true) => "\x1bOB",
            (false, false) => "\x1b[B",
        };
        let count = (lines.unsigned_abs() as usize).min(10_000);
        Some(seq.repeat(count))
    }

    /// What to send when the terminal gets or loses the keyboard focus.
    pub fn focus(&self, focused: bool) -> Option<String> {
        self.term
            .mode()
            .contains(TermMode::FOCUS_IN_OUT)
            .then(|| if focused { "\x1b[I" } else { "\x1b[O" }.into())
    }
}

fn xterm_mod(m: Modifiers) -> u8 {
    1 + u8::from(m.shift) + 2 * u8::from(m.alt) + 4 * u8::from(m.ctrl)
}

fn ctrl_byte(c: char) -> Option<u8> {
    match c {
        'a'..='z' | 'A'..='Z' => Some((c.to_ascii_uppercase() as u8) & 0x1f),
        ' ' | '@' | '2' => Some(0x00),
        '[' | '3' => Some(0x1b),
        '\\' | '4' => Some(0x1c),
        ']' | '5' => Some(0x1d),
        '^' | '6' => Some(0x1e),
        '_' | '/' | '7' => Some(0x1f),
        '8' | '?' => Some(0x7f),
        _ => None,
    }
}

fn ss3_or_csi(code: char, m: u8, ss3: bool) -> String {
    if m > 1 {
        format!("\x1b[1;{m}{code}")
    } else if ss3 {
        format!("\x1bO{code}")
    } else {
        format!("\x1b[{code}")
    }
}

fn csi_tilde(n: u8, m: u8) -> String {
    if m > 1 { format!("\x1b[{n};{m}~") } else { format!("\x1b[{n}~") }
}

fn button_code(btn: MouseButton) -> u8 {
    match btn {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers { shift: false, alt: false, ctrl: false };
    const SHIFT: Modifiers = Modifiers { shift: true, alt: false, ctrl: false };
    const ALT: Modifiers = Modifiers { shift: false, alt: true, ctrl: false };
    const CTRL: Modifiers = Modifiers { shift: false, alt: false, ctrl: true };
    const CTRL_ALT: Modifiers = Modifiers { shift: false, alt: true, ctrl: true };
    const ALT_SHIFT: Modifiers = Modifiers { shift: true, alt: true, ctrl: false };

    fn key(term: &Emulator, key: Key, mods: Modifiers) -> Option<String> {
        term.key(KeyInput { key, mods })
    }

    #[test]
    fn char_keys_and_modifiers() {
        let term = Emulator::new(80, 24);
        assert_eq!(key(&term, Key::Char('a'), NONE), None);
        assert_eq!(key(&term, Key::Char('a'), SHIFT), None);
        assert_eq!(key(&term, Key::Char('한'), NONE), None);
        assert_eq!(key(&term, Key::Char('한'), CTRL), None);
        assert_eq!(key(&term, Key::Char('1'), CTRL), None);
        assert_eq!(key(&term, Key::Char('9'), CTRL), None);

        assert_eq!(key(&term, Key::Char('c'), CTRL).as_deref(), Some("\x03"));
        assert_eq!(key(&term, Key::Char('Z'), CTRL).as_deref(), Some("\x1a"));
        assert_eq!(key(&term, Key::Char(' '), CTRL).as_deref(), Some("\x00"));
        assert_eq!(key(&term, Key::Char('@'), CTRL).as_deref(), Some("\x00"));
        assert_eq!(key(&term, Key::Char('2'), CTRL).as_deref(), Some("\x00"));
        assert_eq!(key(&term, Key::Char('['), CTRL).as_deref(), Some("\x1b"));
        assert_eq!(key(&term, Key::Char('3'), CTRL).as_deref(), Some("\x1b"));
        assert_eq!(key(&term, Key::Char('\\'), CTRL).as_deref(), Some("\x1c"));
        assert_eq!(key(&term, Key::Char('4'), CTRL).as_deref(), Some("\x1c"));
        assert_eq!(key(&term, Key::Char(']'), CTRL).as_deref(), Some("\x1d"));
        assert_eq!(key(&term, Key::Char('5'), CTRL).as_deref(), Some("\x1d"));
        assert_eq!(key(&term, Key::Char('^'), CTRL).as_deref(), Some("\x1e"));
        assert_eq!(key(&term, Key::Char('6'), CTRL).as_deref(), Some("\x1e"));
        assert_eq!(key(&term, Key::Char('_'), CTRL).as_deref(), Some("\x1f"));
        assert_eq!(key(&term, Key::Char('/'), CTRL).as_deref(), Some("\x1f"));
        assert_eq!(key(&term, Key::Char('7'), CTRL).as_deref(), Some("\x1f"));
        assert_eq!(key(&term, Key::Char('8'), CTRL).as_deref(), Some("\x7f"));
        assert_eq!(key(&term, Key::Char('?'), CTRL).as_deref(), Some("\x7f"));

        assert_eq!(key(&term, Key::Char('a'), ALT).as_deref(), Some("\x1ba"));
        assert_eq!(key(&term, Key::Char('a'), ALT_SHIFT).as_deref(), Some("\x1bA"));
        assert_eq!(key(&term, Key::Char('c'), CTRL_ALT).as_deref(), Some("\x1b\x03"));
    }

    #[test]
    fn special_and_function_keys() {
        let mut term = Emulator::new(80, 24);
        assert_eq!(key(&term, Key::Enter, NONE).as_deref(), Some("\r"));
        assert_eq!(key(&term, Key::Enter, ALT).as_deref(), Some("\x1b\r"));
        assert_eq!(key(&term, Key::Enter, SHIFT).as_deref(), Some("\x1b\r"));
        assert_eq!(key(&term, Key::Tab, NONE).as_deref(), Some("\t"));
        assert_eq!(key(&term, Key::Tab, SHIFT).as_deref(), Some("\x1b[Z"));
        assert_eq!(key(&term, Key::Tab, ALT).as_deref(), Some("\x1b\t"));
        assert_eq!(key(&term, Key::Backspace, NONE).as_deref(), Some("\x7f"));
        assert_eq!(key(&term, Key::Backspace, CTRL).as_deref(), Some("\x08"));
        assert_eq!(key(&term, Key::Backspace, ALT).as_deref(), Some("\x1b\x7f"));
        assert_eq!(key(&term, Key::Backspace, CTRL_ALT).as_deref(), Some("\x1b\x08"));
        assert_eq!(key(&term, Key::Escape, NONE).as_deref(), Some("\x1b"));

        assert_eq!(key(&term, Key::Up, NONE).as_deref(), Some("\x1b[A"));
        assert_eq!(key(&term, Key::Down, NONE).as_deref(), Some("\x1b[B"));
        assert_eq!(key(&term, Key::Right, NONE).as_deref(), Some("\x1b[C"));
        assert_eq!(key(&term, Key::Left, NONE).as_deref(), Some("\x1b[D"));
        assert_eq!(key(&term, Key::Home, NONE).as_deref(), Some("\x1b[H"));
        assert_eq!(key(&term, Key::End, NONE).as_deref(), Some("\x1b[F"));
        assert_eq!(key(&term, Key::Up, CTRL).as_deref(), Some("\x1b[1;5A"));
        assert_eq!(key(&term, Key::Home, ALT_SHIFT).as_deref(), Some("\x1b[1;4H"));

        term.feed("\x1b[?1h");
        assert_eq!(key(&term, Key::Up, NONE).as_deref(), Some("\x1bOA"));
        assert_eq!(key(&term, Key::Home, NONE).as_deref(), Some("\x1bOH"));
        assert_eq!(key(&term, Key::End, NONE).as_deref(), Some("\x1bOF"));
        assert_eq!(key(&term, Key::Up, SHIFT).as_deref(), Some("\x1b[1;2A"));

        assert_eq!(key(&term, Key::Insert, NONE).as_deref(), Some("\x1b[2~"));
        assert_eq!(key(&term, Key::Delete, CTRL).as_deref(), Some("\x1b[3;5~"));
        assert_eq!(key(&term, Key::PageUp, NONE).as_deref(), Some("\x1b[5~"));
        assert_eq!(key(&term, Key::PageDown, ALT).as_deref(), Some("\x1b[6;3~"));

        assert_eq!(key(&term, Key::F(1), NONE).as_deref(), Some("\x1bOP"));
        assert_eq!(key(&term, Key::F(4), NONE).as_deref(), Some("\x1bOS"));
        assert_eq!(key(&term, Key::F(1), CTRL).as_deref(), Some("\x1b[1;5P"));
        assert_eq!(key(&term, Key::F(5), NONE).as_deref(), Some("\x1b[15~"));
        assert_eq!(key(&term, Key::F(12), SHIFT).as_deref(), Some("\x1b[24;2~"));
        assert_eq!(key(&term, Key::F(20), NONE).as_deref(), Some("\x1b[34~"));
        assert_eq!(key(&term, Key::F(0), NONE), None);
        assert_eq!(key(&term, Key::F(21), NONE), None);
    }

    #[test]
    fn paste_normalizes_and_sanitizes() {
        let mut term = Emulator::new(80, 24);
        assert_eq!(term.paste("a\r\nb\nc\t\x1b[201~\x07\x7f\u{0085}한글"), "a\rb\rc\t[201~한글");

        term.feed("\x1b[?2004h");
        assert_eq!(
            term.paste("a\r\nb\nc\t\x1b[201~한글\x07"),
            "\x1b[200~a\rb\rc\t[201~한글\x07\x1b[201~"
        );
    }

    #[test]
    fn mouse_sgr_x10_and_utf8() {
        let mut term = Emulator::new(80, 24);
        let at = Cell { row: 4, col: 9 };
        assert_eq!(term.mouse(MouseAction::Press(MouseButton::Left), at, NONE), None);

        // X10 click mode (1000).
        term.feed("\x1b[?1000h");
        assert_eq!(
            term.mouse(MouseAction::Press(MouseButton::Left), at, NONE).as_deref(),
            Some("\x1b[M *%")
        );
        assert_eq!(
            term.mouse(MouseAction::Release(MouseButton::Right), at, NONE).as_deref(),
            Some("\x1b[M#*%")
        );
        assert_eq!(term.mouse(MouseAction::Move(Some(MouseButton::Left)), at, NONE), None);
        assert_eq!(term.mouse(MouseAction::Move(None), at, NONE), None);
        assert_eq!(
            term.mouse(MouseAction::Press(MouseButton::Left), Cell { row: 0, col: 94 }, NONE).as_deref(),
            Some("\x1b[M \x7f!")
        );
        assert_eq!(term.mouse(MouseAction::Press(MouseButton::Left), Cell { row: 0, col: 95 }, NONE), None);

        // UTF-8 mouse encoding (1005) allows coordinates up to 32 + pos <= 2047.
        term.feed("\x1b[?1005h");
        assert_eq!(
            term.mouse(MouseAction::Press(MouseButton::Left), Cell { row: 0, col: 95 }, NONE).as_deref(),
            Some("\x1b[M \u{80}!")
        );
        assert_eq!(term.mouse(MouseAction::Press(MouseButton::Left), Cell { row: 0, col: 2015 }, NONE), None);

        // Drag mode (1002) with SGR (1006).
        term.feed("\x1b[?1002h\x1b[?1006h");
        assert_eq!(
            term.mouse(MouseAction::Press(MouseButton::Right), at, CTRL_ALT).as_deref(),
            Some("\x1b[<26;10;5M")
        );
        assert_eq!(
            term.mouse(MouseAction::Release(MouseButton::Right), at, SHIFT).as_deref(),
            Some("\x1b[<6;10;5m")
        );
        assert_eq!(
            term.mouse(MouseAction::Move(Some(MouseButton::Middle)), at, NONE).as_deref(),
            Some("\x1b[<33;10;5M")
        );
        assert_eq!(term.mouse(MouseAction::Move(None), at, NONE), None);
        assert_eq!(term.mouse(MouseAction::WheelUp, at, NONE).as_deref(), Some("\x1b[<64;10;5M"));
        assert_eq!(term.mouse(MouseAction::WheelDown, at, SHIFT).as_deref(), Some("\x1b[<69;10;5M"));

        // All motion mode (1003).
        term.feed("\x1b[?1003h");
        assert_eq!(term.mouse(MouseAction::Move(None), at, NONE).as_deref(), Some("\x1b[<35;10;5M"));
    }

    #[test]
    fn wheel_keys_and_focus() {
        let mut term = Emulator::new(80, 24);
        assert_eq!(term.wheel_keys(3), None);
        assert_eq!(term.focus(true), None);

        term.feed("\x1b[?1049h");
        assert_eq!(term.wheel_keys(0), None);
        assert_eq!(term.wheel_keys(2).as_deref(), Some("\x1b[A\x1b[A"));
        assert_eq!(term.wheel_keys(-2).as_deref(), Some("\x1b[B\x1b[B"));

        term.feed("\x1b[?1h");
        assert_eq!(term.wheel_keys(2).as_deref(), Some("\x1bOA\x1bOA"));
        assert_eq!(term.wheel_keys(-1).as_deref(), Some("\x1bOB"));

        term.feed("\x1b[?1000h");
        assert_eq!(term.wheel_keys(1), None);
        term.feed("\x1b[?1000l\x1b[?1007l");
        assert_eq!(term.wheel_keys(1), None);

        term.feed("\x1b[?1004h");
        assert_eq!(term.focus(true).as_deref(), Some("\x1b[I"));
        assert_eq!(term.focus(false).as_deref(), Some("\x1b[O"));
        term.feed("\x1b[?1004l");
        assert_eq!(term.focus(true), None);
    }
}
