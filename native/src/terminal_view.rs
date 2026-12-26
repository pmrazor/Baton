//! One terminal on screen: draws its emulator and turns keys, composed text and mouse actions into
//! input. The drawing itself is in `terminal_paint.rs`.

use std::{ops::Range, time::Duration};

use baton_term::{
    Cell, CellStyle, Key, KeyInput, Link, Modifiers as TermModifiers, MouseAction, MouseButton as TermButton, ReportedColours,
    SelectionKind, Underline,
};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Theme, input,
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};

use crate::{
    shell_menu::tip,
    terminal_paint::{Metrics, Painter, Row, columns, runs_of},
    terminals::{Status, Terminal},
    theme::{terminal_colours, tokens},
};

const MAC: bool = cfg!(target_os = "macos");
/// Around the grid.
const PADDING: Edges<Pixels> = Edges { top: px(12.), right: px(8.), bottom: px(10.), left: px(20.) };
const BLINK: Duration = Duration::from_millis(530);
const AUTOSCROLL: Duration = Duration::from_millis(50);
const MIN_THUMB: Pixels = px(24.);
const LINK_HINT: &str = if MAC { "⌘-클릭으로 링크를 열어요." } else { "Ctrl-클릭으로 링크를 열어요." };

actions!(baton_terminal, [Clear, ScrollToTop, ScrollToBottom]);

/// Keys that mean something else while a terminal has the focus. Must come after the app's own.
pub fn bind_keys(cx: &mut App) {
    let context = Some("Terminal");
    // Otherwise they move the focus.
    cx.bind_keys(["tab", "shift-tab"].map(|key| KeyBinding::new(key, NoAction, context)));
    // gpui-base copies with it in the whole window (not on macOS); here it interrupts, see `key_action`.
    cx.bind_keys([KeyBinding::new("ctrl-c", NoAction, context)]);
    if MAC {
        cx.bind_keys([
            KeyBinding::new("cmd-c", input::Copy, context),
            KeyBinding::new("cmd-v", input::Paste, context),
            KeyBinding::new("cmd-a", input::SelectAll, context),
            KeyBinding::new("cmd-k", Clear, context),
            KeyBinding::new("cmd-home", ScrollToTop, context),
            KeyBinding::new("cmd-end", ScrollToBottom, context),
        ]);
    } else {
        // The app's shortcuts, which shells and editors need themselves.
        cx.bind_keys(["ctrl-n", "ctrl-o", "ctrl-w", "ctrl-q", "ctrl-b", "ctrl-p", "ctrl-t", "alt-left", "alt-right"].map(|key| KeyBinding::new(key, NoAction, context)));
    }
}

/// What a key press does.
#[derive(Clone, Copy, Debug, PartialEq)]
enum KeyAction {
    /// Text, which arrives through the input handler, or a shortcut of the app.
    PassOn,
    Send(KeyInput),
    Copy,
    /// Copies and drops the selection.
    CopyOnce,
    Paste,
    Scroll(ScrollTo),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum ScrollTo {
    Top,
    Bottom,
    PageUp,
    PageDown,
}

/// `selected`: there is a selection; `full_screen`: a program without scrollback runs.
fn key_action(event: &KeyDownEvent, mac: bool, selected: bool, full_screen: bool) -> KeyAction {
    let (keystroke, m) = (&event.keystroke, event.keystroke.modifiers);
    let name = keystroke.key.as_str();
    if m.platform {
        return KeyAction::PassOn;
    }
    if !mac {
        // AltGr is reported as ctrl+alt.
        if event.prefer_character_input || (m.control && m.alt && keystroke.key_char.is_some()) {
            return KeyAction::PassOn;
        }
        match name {
            "c" if m.control && m.shift && !m.alt => return KeyAction::Copy,
            "c" if m.control && !m.alt && selected => return KeyAction::CopyOnce,
            "v" if m.control && !m.alt => return KeyAction::Paste,
            "insert" if m.shift && !m.control && !m.alt => return KeyAction::Paste,
            _ => {}
        }
    }
    if m.shift && !m.control && !m.alt && !full_screen {
        match name {
            "pageup" => return KeyAction::Scroll(ScrollTo::PageUp),
            "pagedown" => return KeyAction::Scroll(ScrollTo::PageDown),
            "home" => return KeyAction::Scroll(ScrollTo::Top),
            "end" => return KeyAction::Scroll(ScrollTo::Bottom),
            _ => {}
        }
    }
    let key = match name {
        "enter" => Key::Enter,
        "tab" => Key::Tab,
        "backspace" => Key::Backspace,
        "escape" => Key::Escape,
        "up" => Key::Up,
        "down" => Key::Down,
        "left" => Key::Left,
        "right" => Key::Right,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        "insert" => Key::Insert,
        "delete" => Key::Delete,
        "space" => Key::Char(' '),
        _ => {
            let mut chars = name.chars();
            match (chars.next(), chars.as_str()) {
                (Some(c), "") => Key::Char(c),
                (Some('f'), number) if number.parse::<u8>().is_ok_and(|n| (1..=24).contains(&n)) => Key::F(number.parse().unwrap_or(1)),
                _ => return KeyAction::PassOn,
            }
        }
    };
    // Option composes characters on macOS (å, ´e).
    if matches!(key, Key::Char(_)) && !m.control && (mac || !m.alt) {
        return KeyAction::PassOn;
    }
    KeyAction::Send(KeyInput { key, mods: modifiers(m) })
}

fn modifiers(m: Modifiers) -> TermModifiers {
    TermModifiers { shift: m.shift, alt: m.alt, ctrl: m.control }
}

fn term_button(button: MouseButton) -> Option<TermButton> {
    match button {
        MouseButton::Left => Some(TermButton::Left),
        MouseButton::Middle => Some(TermButton::Middle),
        MouseButton::Right => Some(TermButton::Right),
        _ => None,
    }
}

/// Text the IME is composing. It isn't sent yet.
#[derive(Debug, PartialEq)]
struct Marked {
    text: String,
    /// The caret or selection in it, in UTF-16 units like all ranges of the input handler.
    selected: Range<usize>,
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The byte position of a UTF-16 one; inside a character, that character's start.
fn byte_at(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > utf16 {
            return at;
        }
    }
    text.len()
}

/// Where the grid was last drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Layout {
    /// The whole view.
    bounds: Bounds<Pixels>,
    /// Of the grid.
    origin: Point<Pixels>,
    cell: Size<Pixels>,
    cols: u16,
    rows: u16,
}

impl Layout {
    /// `None` when there is no room, as in a panel being hidden.
    fn new(bounds: Bounds<Pixels>, metrics: &Metrics, window: &Window) -> Option<Self> {
        let cell = metrics.cell;
        let count = |space: Pixels, cell: Pixels| (f32::from(space) / f32::from(cell) + 0.001).floor().max(0.) as u16;
        let cols = count(bounds.size.width - PADDING.left - PADDING.right, cell.width);
        let rows = count(bounds.size.height - PADDING.top - PADDING.bottom, cell.height);
        let origin = window.pixel_snap_point(bounds.origin + point(PADDING.left, PADDING.top));
        (cols >= 2 && rows >= 1).then_some(Self { bounds, origin, cell, cols, rows })
    }

    /// The nearest cell, and whether the point is on its right half.
    fn cell_at(&self, at: Point<Pixels>) -> (Cell, bool) {
        let (x, y) = ((at.x - self.origin.x) / self.cell.width, (at.y - self.origin.y) / self.cell.height);
        let (last_col, last_row) = (f32::from(self.cols - 1), f32::from(self.rows - 1));
        let cell = Cell { row: y.floor().clamp(0., last_row) as usize, col: x.floor().clamp(0., last_col) as usize };
        (cell, x - cell.col as f32 >= 0.5)
    }

    /// Lines to scroll each time the pointer is dragged past the top (positive) or bottom edge.
    fn overshoot(&self, at: Point<Pixels>) -> i32 {
        let bottom = self.origin.y + self.cell.height * f32::from(self.rows);
        let lines = |distance: Pixels| 1 + ((distance / self.cell.height) as i32).min(9);
        if at.y < self.origin.y {
            lines(self.origin.y - at.y)
        } else if at.y > bottom {
            -lines(at.y - bottom)
        } else {
            0
        }
    }

    /// The scroll thumb for `(lines scrolled up, lines above the screen)`.
    fn thumb(&self, (offset, history): (usize, usize)) -> Option<Bounds<Pixels>> {
        if history == 0 {
            return None;
        }
        let track = self.bounds.size.height;
        let rows = f32::from(self.rows);
        let height = (track * (rows / (rows + history as f32))).max(MIN_THUMB).min(track);
        let top = (track - height) * ((history - offset.min(history)) as f32 / history as f32);
        Some(Bounds::new(point(self.bounds.right() - px(6.), self.bounds.top() + top), size(px(4.), height)))
    }

    /// The inverse: lines scrolled up when the thumb starts at `top`.
    fn offset_for(&self, top: Pixels, thumb_height: Pixels, history: usize) -> usize {
        let room = self.bounds.size.height - thumb_height;
        if room <= px(0.) {
            return 0;
        }
        let part = ((top - self.bounds.top()) / room).clamp(0., 1.);
        ((1. - part) * history as f32).round() as usize
    }

    fn on_thumb_track(&self, at: Point<Pixels>) -> bool {
        self.bounds.contains(&at) && at.x >= self.bounds.right() - PADDING.right
    }
}

/// What the held mouse button does.
enum Drag {
    Select { at: Point<Pixels> },
    /// The program gets the mouse; the cell it was told last.
    Report(TermButton, Cell),
    /// Where the thumb was grabbed, from its top.
    Thumb(Pixels),
    /// Opens it when released on it.
    Link(String),
}

pub struct TerminalView {
    terminal: Entity<Terminal>,
    focus: FocusHandle,
    painter: Option<Painter>,
    /// The emulator changed since the painter saw it.
    stale: bool,
    layout: Option<Layout>,
    marked: Option<Marked>,
    /// Where composed text goes: the program's cursor, even a hidden one.
    cursor: Cell,
    /// Has the keyboard focus in the active window.
    focused: bool,
    /// The blinking cursor is visible.
    caret_on: bool,
    /// Runs only until the next blink, and is started by drawing: none runs while not on screen.
    blink: Option<Task<()>>,
    drag: Option<Drag>,
    autoscroll: Option<Task<()>>,
    /// Wheel movement that didn't make a whole line yet.
    wheel: Pixels,
    /// The cell under the pointer.
    pointer: Option<Cell>,
    link: Option<Link>,
    /// The key that opens links is held.
    armed: bool,
    subscriptions: Vec<Subscription>,
    #[cfg(test)]
    sent: Vec<String>,
}

impl TerminalView {
    pub fn new(terminal: Entity<Terminal>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&terminal, |this, _, cx| {
                this.stale = true;
                this.show_caret();
                cx.notify();
            }),
            cx.observe_global::<Theme>(|this, cx| {
                this.painter = None;
                this.report_colours(cx);
                cx.notify();
            }),
        ];
        let this = Self {
            terminal,
            focus: cx.focus_handle(),
            painter: None,
            stale: true,
            layout: None,
            marked: None,
            cursor: Cell { row: 0, col: 0 },
            focused: false,
            caret_on: true,
            blink: None,
            drag: None,
            autoscroll: None,
            wheel: px(0.),
            pointer: None,
            link: None,
            armed: false,
            subscriptions,
            #[cfg(test)]
            sent: Vec::new(),
        };
        this.report_colours(cx);
        this
    }

    fn report_colours(&self, cx: &mut Context<Self>) {
        let colours = terminal_colours(cx);
        let hex = |colour: Rgba| u32::from(colour) >> 8;
        let colours = ReportedColours { foreground: hex(colours.foreground), background: hex(colours.background) };
        self.terminal.update(cx, |terminal, _| terminal.emulator.set_colours(colours));
    }

    fn show_caret(&mut self) {
        self.caret_on = true;
        self.blink = None;
    }

    /// Sends what the user typed or pasted.
    fn input(&mut self, data: String, cx: &mut Context<Self>) {
        if data.is_empty() {
            return;
        }
        self.show_caret();
        self.terminal.update(cx, |terminal, _| terminal.emulator.clear_selection());
        self.changed(cx);
        self.report(data, cx);
    }

    /// Sends something the program asked to be told, such as mouse actions.
    fn report(&mut self, data: String, cx: &mut Context<Self>) {
        #[cfg(test)]
        self.sent.push(data.clone());
        self.terminal.update(cx, |terminal, cx| terminal.send(data, cx));
    }

    /// The view changed the emulator itself (selection, scrolling).
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.stale = true;
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.platform {
            return;
        }
        // The key belongs to the IME, which commits the text first when it lets the key through.
        if self.marked.is_some() {
            return cx.stop_propagation();
        }
        let emulator = &self.terminal.read(cx).emulator;
        match key_action(event, MAC, emulator.selected_text().is_some(), emulator.is_full_screen()) {
            KeyAction::PassOn => return,
            KeyAction::Send(input) => {
                if let Some(data) = emulator.key(input) {
                    self.input(data, cx);
                }
            }
            KeyAction::Copy => self.copy(false, cx),
            KeyAction::CopyOnce => self.copy(true, cx),
            KeyAction::Paste => self.paste_clipboard(cx),
            KeyAction::Scroll(to) => self.scroll_to(to, cx),
        }
        cx.stop_propagation();
    }

    fn copy(&mut self, once: bool, cx: &mut Context<Self>) {
        let Some(text) = self.terminal.read(cx).emulator.selected_text() else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        if once {
            self.terminal.update(cx, |terminal, _| terminal.emulator.clear_selection());
            self.changed(cx);
        }
    }

    fn paste_clipboard(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.paste_text(&text, cx);
        }
    }

    fn paste_text(&mut self, text: &str, cx: &mut Context<Self>) {
        self.commit_marked(cx);
        if !text.is_empty() {
            let data = self.terminal.read(cx).emulator.paste(text);
            self.input(data, cx);
        }
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, _| terminal.emulator.select_all());
        self.changed(cx);
    }

    fn clear(&mut self, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, _| terminal.emulator.clear());
        self.changed(cx);
    }

    fn scroll_by(&mut self, lines: i32, cx: &mut Context<Self>) {
        self.terminal.update(cx, |terminal, _| terminal.emulator.scroll(lines));
        self.changed(cx);
    }

    fn scroll_to(&mut self, to: ScrollTo, cx: &mut Context<Self>) {
        let emulator = &self.terminal.read(cx).emulator;
        let page = i32::from(emulator.size().1);
        let lines = match to {
            ScrollTo::Top => emulator.scrolled().1 as i32,
            ScrollTo::Bottom => -(emulator.scrolled().0 as i32),
            ScrollTo::PageUp => page,
            ScrollTo::PageDown => -page,
        };
        self.scroll_by(lines, cx);
    }

    /// Sends what is being composed as it is.
    fn commit_marked(&mut self, cx: &mut Context<Self>) {
        if let Some(marked) = self.marked.take() {
            self.input(marked.text, cx);
            cx.notify();
        }
    }

    fn check_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self.focus.is_focused(window) && window.is_window_active();
        if focused == self.focused {
            return;
        }
        self.focused = focused;
        self.show_caret();
        if !focused {
            self.commit_marked(cx);
        }
        if let Some(data) = self.terminal.read(cx).emulator.focus(focused) {
            self.report(data, cx);
        }
        cx.notify();
    }

    /// Brings everything up to date before drawing.
    fn prepare(&mut self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let mono = font(cx.theme().mono_font_family.clone());
        let font_size = crate::terminal_paint::font_size(crate::theme::font_scale(cx));
        let metrics = Metrics::new(&mono, font_size, window);
        let painter = match &mut self.painter {
            Some(painter) if painter.metrics == metrics => painter,
            painter => {
                self.stale = true;
                painter.insert(Painter::new(mono, metrics, terminal_colours(cx)))
            }
        };
        let layout = Layout::new(bounds, &metrics, window);
        if let Some(Layout { cols, rows, .. }) = layout {
            self.layout = layout;
            let terminal = self.terminal.read(cx);
            if terminal.emulator.size() != (cols, rows) || terminal.status == Status::Idle {
                // Later: this may start the shell, and drawing must not change what is drawn.
                let this = cx.weak_entity();
                cx.defer(move |cx| {
                    let _ = this.update(cx, |this, cx| {
                        let before = this.terminal.read(cx).emulator.size();
                        this.terminal.update(cx, |terminal, cx| terminal.resize(cols, rows, cx));
                        if before != (cols, rows) {
                            this.changed(cx);
                        }
                    });
                });
            }
        }
        if std::mem::take(&mut self.stale) {
            let emulator = &self.terminal.read(cx).emulator;
            painter.update(emulator.frame(), window);
            self.link = self.pointer.and_then(|at| emulator.link_at(at));
            // Many agent CLIs hide the cursor but leave it where text goes.
            if let Some(at) = emulator.cursor_cell()
                && at != self.cursor
            {
                self.cursor = at;
                if self.focused {
                    // The IME's own window follows the cursor.
                    window.invalidate_character_coordinates();
                }
            }
        }
        let blinks = self.focused && self.marked.is_none() && painter.frame.cursor.is_some_and(|cursor| cursor.blinking);
        if !blinks {
            self.show_caret();
        } else if self.blink.is_none() {
            self.blink = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(BLINK).await;
                let _ = this.update(cx, |this, cx| {
                    this.caret_on = !this.caret_on;
                    this.blink = None;
                    cx.notify();
                });
            }));
        }
    }

    /// The composed text as a row, the columns it takes, and its first cell.
    fn composed(&mut self, window: &Window) -> Option<(Row, usize, Cell)> {
        let marked = self.marked.as_ref()?;
        let (runs, cols) = runs_of(&marked.text, CellStyle { underline: Underline::Single, ..CellStyle::default() });
        let row = self.painter.as_mut()?.shape(&runs, window);
        Some((row, cols, self.composed_at()?))
    }

    /// Where composed text starts: at the cursor, or before it to fit in the row.
    fn composed_at(&self) -> Option<Cell> {
        let layout = self.layout?;
        let cols: usize = self.marked.as_ref().map_or(0, |marked| marked.text.chars().map(columns).sum());
        let (last_row, width) = (usize::from(layout.rows) - 1, usize::from(layout.cols));
        Some(Cell { row: self.cursor.row.min(last_row), col: self.cursor.col.min(width.saturating_sub(cols.max(1))) })
    }

    fn paint(&mut self, bounds: Bounds<Pixels>, hitbox: &Hitbox, window: &mut Window, cx: &mut Context<Self>) {
        let composed = self.composed(window);
        let (Some(painter), Some(layout)) = (&self.painter, self.layout) else { return };
        let link = self.link.as_ref().filter(|_| self.armed);
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            painter.paint(layout.origin, link.map_or(&[], |link| &link.cells), window);
            if let Some((row, cols, at)) = &composed {
                painter.paint_over(row, *cols, painter.metrics.area(layout.origin, at.row, at.col, 0).origin, window);
            } else if let Some(cursor) = painter.frame.cursor.filter(|_| self.caret_on) {
                painter.paint_cursor(cursor, self.focused, layout.origin, window);
            }
            let emulator = &self.terminal.read(cx).emulator;
            if !emulator.is_full_screen()
                && let Some(thumb) = layout.thumb(emulator.scrolled())
            {
                let held = matches!(self.drag, Some(Drag::Thumb(_)));
                let colour = tokens(cx).text.opacity(if held { 0.4 } else { 0.2 });
                window.paint_quad(fill(thumb, colour).corner_radii(px(2.)));
            }
        });
        let on_track = matches!(self.drag, Some(Drag::Thumb(_))) || layout.on_thumb_track(window.mouse_position());
        let style = if link.is_some() {
            CursorStyle::PointingHand
        } else if on_track || self.terminal.read(cx).emulator.wants_mouse() {
            CursorStyle::Arrow
        } else {
            CursorStyle::IBeam
        };
        window.set_cursor_style(style, hitbox);
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let Some(layout) = self.layout else { return };
        let (at, right_half) = layout.cell_at(event.position);
        let m = event.modifiers;
        self.autoscroll = None;
        self.drag = None;
        let left = event.button == MouseButton::Left;
        if left && layout.on_thumb_track(event.position) {
            let emulator = &self.terminal.read(cx).emulator;
            if let Some(thumb) = layout.thumb(emulator.scrolled()).filter(|_| !emulator.is_full_screen()) {
                let grabbed = event.position.y >= thumb.top() && event.position.y < thumb.bottom();
                let grab = if grabbed { event.position.y - thumb.top() } else { thumb.size.height / 2. };
                self.drag = Some(Drag::Thumb(grab));
                return self.drag_to(event.position, cx);
            }
        }
        if left && m.secondary(cx)
            && let Some(link) = self.terminal.read(cx).emulator.link_at(at)
        {
            self.drag = Some(Drag::Link(link.url));
            return;
        }
        if !m.shift
            && let Some(button) = term_button(event.button)
            && let Some(data) = self.terminal.read(cx).emulator.mouse(MouseAction::Press(button), at, modifiers(m))
        {
            self.drag = Some(Drag::Report(button, at));
            self.report(data, cx);
            // No menu on right click.
            return cx.stop_propagation();
        }
        if !left {
            return;
        }
        let kind = match (event.click_count.max(1) - 1) % 3 {
            0 if m.alt => SelectionKind::Block,
            0 => SelectionKind::Simple,
            1 => SelectionKind::Word,
            _ => SelectionKind::Line,
        };
        self.terminal.update(cx, |terminal, _| {
            let emulator = &mut terminal.emulator;
            if m.shift {
                // From where the last selection, or just click, began.
                emulator.select_to(at, right_half);
            }
            if !m.shift || emulator.selected_text().is_none() {
                emulator.select_start(kind, at, right_half);
            }
        });
        self.drag = Some(Drag::Select { at: event.position });
        self.changed(cx);
    }

    fn drag_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        let (at, right_half) = layout.cell_at(position);
        match &mut self.drag {
            Some(Drag::Select { at: last }) => {
                *last = position;
                self.terminal.update(cx, |terminal, _| terminal.emulator.select_to(at, right_half));
                self.changed(cx);
                if layout.overshoot(position) == 0 {
                    self.autoscroll = None;
                } else if self.autoscroll.is_none() {
                    self.autoscroll = Some(cx.spawn(async move |this, cx| {
                        loop {
                            cx.background_executor().timer(AUTOSCROLL).await;
                            if !this.update(cx, Self::autoscroll).unwrap_or(false) {
                                break;
                            }
                        }
                    }));
                }
            }
            Some(Drag::Thumb(grab)) => {
                let grab = *grab;
                let (offset, history) = self.terminal.read(cx).emulator.scrolled();
                if let Some(thumb) = layout.thumb((offset, history)) {
                    let wanted = layout.offset_for(position.y - grab, thumb.size.height, history);
                    self.scroll_by(wanted as i32 - offset as i32, cx);
                }
            }
            _ => {}
        }
    }

    /// Scrolls while the pointer is held above or below the grid. `false` ends it.
    fn autoscroll(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(Drag::Select { at }), Some(layout)) = (&self.drag, self.layout) else { return false };
        let (lines, (cell, right_half)) = (layout.overshoot(*at), layout.cell_at(*at));
        self.terminal.update(cx, |terminal, _| {
            terminal.emulator.scroll(lines);
            terminal.emulator.select_to(cell, right_half);
        });
        self.changed(cx);
        lines != 0
    }

    /// `over`: nothing covers the view where the pointer is.
    fn mouse_move(&mut self, event: &MouseMoveEvent, over: bool, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        if self.drag.is_some() && event.pressed_button.is_none() {
            // The button was released outside the window.
            self.drag = None;
            self.autoscroll = None;
        }
        let (at, _) = layout.cell_at(event.position);
        let report = match &mut self.drag {
            Some(Drag::Report(button, last)) if *last != at => {
                *last = at;
                Some(Some(*button))
            }
            None if over && self.pointer != Some(at) && !event.modifiers.shift => Some(None),
            _ => None,
        };
        if let Some(button) = report
            && let Some(data) = self.terminal.read(cx).emulator.mouse(MouseAction::Move(button), at, modifiers(event.modifiers))
        {
            self.report(data, cx);
        }
        if self.drag.is_some() {
            return self.drag_to(event.position, cx);
        }
        let pointer = (over && !layout.on_thumb_track(event.position)).then_some(at);
        self.arm(event.modifiers, cx);
        if pointer != self.pointer {
            self.pointer = pointer;
            let link = pointer.and_then(|at| self.terminal.read(cx).emulator.link_at(at));
            if link != self.link {
                self.link = link;
                cx.notify();
            }
        }
    }

    /// Notices the key that opens links.
    fn arm(&mut self, m: Modifiers, cx: &mut Context<Self>) {
        let armed = m.secondary(cx);
        if std::mem::replace(&mut self.armed, armed) != armed && self.link.is_some() {
            cx.notify();
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        let (at, _) = layout.cell_at(event.position);
        match &self.drag {
            Some(Drag::Report(button, _)) if term_button(event.button) == Some(*button) => {
                let action = MouseAction::Release(*button);
                if let Some(data) = self.terminal.read(cx).emulator.mouse(action, at, modifiers(event.modifiers)) {
                    self.report(data, cx);
                }
            }
            Some(Drag::Report(..)) | None => return,
            Some(_) if event.button != MouseButton::Left => return,
            Some(Drag::Link(url)) => {
                let here = self.terminal.read(cx).emulator.link_at(at);
                if layout.bounds.contains(&event.position) && here.is_some_and(|link| link.url == *url) {
                    cx.open_url(url);
                }
            }
            Some(_) => {}
        }
        self.drag = None;
        self.autoscroll = None;
        cx.notify();
    }

    fn scroll_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let Some(layout) = self.layout else { return };
        if event.touch_phase == TouchPhase::Started {
            self.wheel = px(0.);
        }
        self.wheel += event.delta.pixel_delta(layout.cell.height).y;
        let lines = (self.wheel / layout.cell.height) as i32;
        if lines == 0 {
            return;
        }
        self.wheel -= layout.cell.height * lines as f32;
        let (at, _) = layout.cell_at(event.position);
        let emulator = &self.terminal.read(cx).emulator;
        if emulator.wants_mouse() && !event.modifiers.shift {
            let action = if lines > 0 { MouseAction::WheelUp } else { MouseAction::WheelDown };
            if let Some(data) = emulator.mouse(action, at, modifiers(event.modifiers)) {
                self.report(data.repeat(lines.unsigned_abs() as usize), cx);
            }
        } else if let Some(keys) = emulator.wheel_keys(lines) {
            self.report(keys, cx);
        } else {
            self.scroll_by(lines, cx);
        }
    }

    /// The mouse is followed here rather than with element listeners, because a drag goes on outside.
    fn listen_to_mouse(view: &Entity<Self>, hitbox: Hitbox, window: &mut Window) {
        let (this, over) = (view.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase.bubble() && over.is_hovered(window) {
                this.update(cx, |this, cx| this.mouse_down(event, window, cx));
            }
        });
        let this = view.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
            if phase.bubble() {
                this.update(cx, |this, cx| this.mouse_up(event, cx));
            }
        });
        let (this, over) = (view.clone(), hitbox.clone());
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase.bubble() {
                let over = over.is_hovered(window);
                this.update(cx, |this, cx| this.mouse_move(event, over, cx));
            }
        });
        let this = view.clone();
        window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
            if phase.bubble() && hitbox.should_handle_scroll(window) {
                this.update(cx, |this, cx| this.scroll_wheel(event, cx));
                cx.stop_propagation();
            }
        });
    }

    fn menu(view: &Entity<Self>, menu: PopupMenu, cx: &App) -> PopupMenu {
        let item = |label: &str, run: fn(&mut Self, &mut Context<Self>)| {
            let view = view.clone();
            PopupMenuItem::new(label.to_owned()).on_click(move |_, _, cx| view.update(cx, run))
        };
        let selected = view.read(cx).terminal.read(cx).emulator.selected_text().is_some();
        menu.item(item("복사", |this, cx| this.copy(false, cx)).disabled(!selected))
            .item(item("붙여넣기", Self::paste_clipboard))
            .item(item("모두 선택", Self::select_all))
            .item(PopupMenuItem::separator())
            .item(item("지우기", Self::clear))
    }
}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The first two are made without a window.
        if self.subscriptions.len() == 2 {
            let focus = self.focus.clone();
            self.subscriptions.extend([
                cx.on_focus(&focus, window, Self::check_focus),
                cx.on_blur(&focus, window, Self::check_focus),
                cx.observe_window_activation(window, Self::check_focus),
            ]);
            // It may have got the focus before it was first drawn.
            cx.defer_in(window, Self::check_focus);
        }
        let (view, painted, menu) = (cx.entity(), cx.entity(), cx.entity());
        let focus = self.focus.clone();
        let screen = canvas(
            move |bounds, window, cx| {
                view.update(cx, |this, cx| this.prepare(bounds, window, cx));
                window.insert_hitbox(bounds, HitboxBehavior::Normal)
            },
            move |bounds, hitbox, window, cx| {
                window.handle_input(&focus, Input(ElementInputHandler::new(bounds, painted.clone())), cx);
                painted.update(cx, |this, cx| this.paint(bounds, &hitbox, window, cx));
                Self::listen_to_mouse(&painted, hitbox, window);
            },
        )
        .size_full();
        div()
            .id("terminal")
            .key_context("Terminal")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(|this, event: &ModifiersChangedEvent, _, cx| this.arm(event.modifiers, cx)))
            .on_action(cx.listener(|this, _: &input::Copy, _, cx| this.copy(false, cx)))
            .on_action(cx.listener(|this, _: &input::Paste, _, cx| this.paste_clipboard(cx)))
            .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &Clear, _, cx| this.clear(cx)))
            .on_action(cx.listener(|this, _: &ScrollToTop, _, cx| this.scroll_to(ScrollTo::Top, cx)))
            .on_action(cx.listener(|this, _: &ScrollToBottom, _, cx| this.scroll_to(ScrollTo::Bottom, cx)))
            .size_full()
            .bg(terminal_colours(cx).background)
            .when(self.link.is_some() && !self.armed && self.drag.is_none(), |view| view.tooltip(tip(LINK_HINT)))
            .child(screen)
            .context_menu(move |popup, _, cx| Self::menu(&menu, popup, cx))
    }
}

impl EntityInputHandler for TerminalView {
    // The only text there is for the IME is what it is composing.
    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        let text = &self.marked.as_ref()?.text;
        let (start, end) = (byte_at(text, range.start), byte_at(text, range.end.max(range.start)));
        let part = &text[start..end];
        let first = utf16_len(&text[..start]);
        *adjusted = Some(first..first + utf16_len(part));
        Some(part.to_owned())
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let range = self.marked.as_ref().map_or(0..0, |marked| marked.selected.clone());
        Some(UTF16Selection { range, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|marked| 0..utf16_len(&marked.text))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.commit_marked(cx);
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        self.paste_text(&item.text().unwrap_or_default(), cx);
    }

    /// Typed text, or the end of composing.
    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.take().is_some() {
            cx.notify();
        }
        self.input(text.replace("\r\n", "\r").replace('\n', "\r"), cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.marked.is_none() && !text.is_empty() {
            // Composing happens at the cursor, which must be in view.
            self.scroll_to(ScrollTo::Bottom, cx);
        }
        let mut whole = String::new();
        let mut start = 0;
        if let (Some(marked), Some(range)) = (&self.marked, range) {
            // A part of what is being composed is replaced.
            let (from, to) = (byte_at(&marked.text, range.start), byte_at(&marked.text, range.end.max(range.start)));
            whole = [&marked.text[..from], text, &marked.text[to..]].concat();
            start = utf16_len(&marked.text[..from]);
        } else {
            whole.push_str(text);
        }
        let length = utf16_len(text);
        let selected = selected.map_or(length..length, |s| s.start.min(length)..s.end.min(length));
        self.marked = (!whole.is_empty()).then(|| Marked { text: whole, selected: start + selected.start..start + selected.end });
        cx.notify();
    }

    fn bounds_for_range(&mut self, range: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        let (layout, at) = (self.layout?, self.composed_at()?);
        let before = self.marked.as_ref().map_or(0, |marked| marked.text[..byte_at(&marked.text, range.start)].chars().map(columns).sum());
        let origin = layout.origin + point(layout.cell.width * (at.col + before) as f32, layout.cell.height * at.row as f32);
        Some(Bounds::new(origin, layout.cell))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

/// GPUI's handler, except that holding a key repeats it instead of offering accents (macOS).
struct Input(ElementInputHandler<TerminalView>);

impl InputHandler for Input {
    fn selected_text_range(&mut self, ignore_disabled: bool, window: &mut Window, cx: &mut App) -> Option<UTF16Selection> {
        self.0.selected_text_range(ignore_disabled, window, cx)
    }

    fn marked_text_range(&mut self, window: &mut Window, cx: &mut App) -> Option<Range<usize>> {
        self.0.marked_text_range(window, cx)
    }

    fn text_for_range(&mut self, range: Range<usize>, adjusted: &mut Option<Range<usize>>, window: &mut Window, cx: &mut App) -> Option<String> {
        self.0.text_for_range(range, adjusted, window, cx)
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, window: &mut Window, cx: &mut App) {
        self.0.replace_text_in_range(range, text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.0.replace_and_mark_text_in_range(range, text, selected, window, cx);
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut App) {
        self.0.unmark_text(window, cx);
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut App) {
        self.0.paste(item, window, cx);
    }

    fn bounds_for_range(&mut self, range: Range<usize>, window: &mut Window, cx: &mut App) -> Option<Bounds<Pixels>> {
        self.0.bounds_for_range(range, window, cx)
    }

    fn character_index_for_point(&mut self, at: Point<Pixels>, window: &mut Window, cx: &mut App) -> Option<usize> {
        self.0.character_index_for_point(at, window, cx)
    }

    fn element_bounds(&mut self, window: &mut Window, cx: &mut App) -> Option<Bounds<Pixels>> {
        self.0.element_bounds(window, cx)
    }

    fn apple_press_and_hold_enabled(&mut self) -> bool {
        false
    }

    fn prefers_ime_for_printable_keys(&mut self, window: &mut Window, cx: &mut App) -> bool {
        self.0.prefers_ime_for_printable_keys(window, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminals::Terminals;
    use gpui_component::Root;
    use std::prelude::v1::test;

    fn open<'a>(output: &str, cx: &'a mut TestAppContext) -> (Entity<TerminalView>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            // As the app does, which `bind_keys` must win over.
            cx.bind_keys([KeyBinding::new(if MAC { "cmd-a" } else { "ctrl-w" }, crate::shell_menu::CloseTab, None)]);
            // What gpui-base does on Windows and Linux.
            cx.bind_keys([KeyBinding::new("ctrl-c", input::Copy, Some("Root"))]);
            bind_keys(cx);
        });
        let terminals = cx.new(|_| Terminals::default());
        let terminal = terminals.update(cx, |terminals, cx| terminals.add("/a", baton_bridge::TermKind::Shell, cx));
        let mut view = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let made = cx.new(|cx| TerminalView::new(terminal, cx));
            window.focus(&made.focus_handle(cx), cx);
            view = Some(made.clone());
            Root::new(made, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        let view = view.unwrap();
        feed(&view, output, cx);
        (view, cx)
    }

    fn feed(view: &Entity<TerminalView>, output: &str, cx: &mut VisualTestContext) {
        view.update(cx, |view, cx| {
            view.terminal.update(cx, |terminal, cx| {
                terminal.emulator.feed(output);
                cx.notify();
            });
        });
        cx.run_until_parked();
    }

    fn sent(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> Vec<String> {
        view.update(cx, |view, _| std::mem::take(&mut view.sent))
    }

    fn mark(view: &Entity<TerminalView>, text: &str, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, window, cx| view.replace_and_mark_text_in_range(None, text, None, window, cx));
        cx.run_until_parked();
    }

    fn commit(view: &Entity<TerminalView>, text: &str, cx: &mut VisualTestContext) {
        view.update_in(cx, |view, window, cx| view.replace_text_in_range(None, text, window, cx));
        cx.run_until_parked();
    }

    fn selected(view: &Entity<TerminalView>, cx: &mut VisualTestContext) -> Option<String> {
        view.read_with(cx, |view, cx| view.terminal.read(cx).emulator.selected_text())
    }

    /// The middle of a cell's left quarter.
    fn place(view: &Entity<TerminalView>, row: usize, col: usize, cx: &mut VisualTestContext) -> Point<Pixels> {
        let layout = view.read_with(cx, |view, _| view.layout.unwrap());
        layout.origin + point(layout.cell.width * (col as f32 + 0.25), layout.cell.height * (row as f32 + 0.5))
    }

    fn press(keys: &'static str) -> KeyDownEvent {
        KeyDownEvent { keystroke: Keystroke::parse(keys).unwrap(), is_held: false, prefer_character_input: false }
    }

    #[test]
    fn keys_do_what_the_platform_expects() {
        let action = |keys: &'static str, mac| key_action(&press(keys), mac, false, false);
        let send = |key, shift, alt, ctrl| KeyAction::Send(KeyInput { key, mods: TermModifiers { shift, alt, ctrl } });
        for mac in [true, false] {
            for (name, key) in [
                ("enter", Key::Enter),
                ("tab", Key::Tab),
                ("backspace", Key::Backspace),
                ("escape", Key::Escape),
                ("home", Key::Home),
                ("end", Key::End),
                ("pageup", Key::PageUp),
                ("pagedown", Key::PageDown),
                ("insert", Key::Insert),
                ("delete", Key::Delete),
                ("f1", Key::F(1)),
                ("f12", Key::F(12)),
            ] {
                assert_eq!(action(name, mac), send(key, false, false, false), "{name}");
            }
            assert_eq!(action("ctrl-space", mac), send(Key::Char(' '), false, false, true));
            assert_eq!(action("alt-left", mac), send(Key::Left, false, true, false));
            assert_eq!(action("ctrl-c", mac), send(Key::Char('c'), false, false, true));
            for text in ["a", "shift-a", "space", "f", "가"] {
                assert_eq!(action(text, mac), KeyAction::PassOn, "{text}");
            }
            assert_eq!(action("shift-pageup", mac), KeyAction::Scroll(ScrollTo::PageUp));
            assert_eq!(key_action(&press("shift-pageup"), mac, false, true), send(Key::PageUp, true, false, false));
        }
        assert_eq!(action("alt-b", true), KeyAction::PassOn);
        assert_eq!(action("alt-b", false), send(Key::Char('b'), false, true, false));
        assert_eq!(action("ctrl-v", true), send(Key::Char('v'), false, false, true));
        assert_eq!(key_action(&press("ctrl-c"), true, true, false), send(Key::Char('c'), false, false, true));
        assert_eq!(key_action(&press("ctrl-c"), false, true, false), KeyAction::CopyOnce);
        assert_eq!(action("ctrl-shift-c", false), KeyAction::Copy);
        for paste in ["ctrl-v", "ctrl-shift-v", "shift-insert"] {
            assert_eq!(action(paste, false), KeyAction::Paste);
        }
        let mut altgr = press("ctrl-alt-q");
        altgr.keystroke.key_char = Some("@".into());
        assert_eq!(key_action(&altgr, false, false, false), KeyAction::PassOn);
    }

    #[test]
    fn utf16_positions_become_bytes() {
        assert_eq!([0, 1, 2, 3, 4, 9].map(|at| byte_at("한👍a", at)), [0, 3, 3, 7, 8, 8]);
    }

    #[test]
    fn the_thumb_follows_the_scrollback() {
        let bounds = Bounds::new(point(px(0.), px(100.)), size(px(200.), px(100.)));
        let layout = Layout { bounds, origin: bounds.origin, cell: size(px(8.), px(10.)), cols: 20, rows: 10 };
        assert_eq!(layout.thumb((0, 0)), None);
        for offset in [0, 13, 30] {
            let thumb = layout.thumb((offset, 30)).unwrap();
            assert!(thumb.top() >= bounds.top() && thumb.bottom() <= bounds.bottom() + px(0.01));
            assert_eq!(layout.offset_for(thumb.top(), thumb.size.height, 30), offset);
        }
        assert_eq!(layout.overshoot(point(px(5.), px(150.))), 0);
        assert_eq!(layout.overshoot(point(px(5.), px(75.))), 3);
        assert_eq!(layout.overshoot(point(px(5.), px(201.))), -1);
    }

    #[gpui::test]
    fn typing_reaches_the_shell(cx: &mut TestAppContext) {
        let (view, cx) = open("", cx);
        cx.simulate_keystrokes("l s space enter tab shift-tab ctrl-c up");
        assert_eq!(sent(&view, cx), ["l", "s", " ", "\r", "\t", "\x1b[Z", "\x03", "\x1b[A"]);
        if !MAC {
            cx.simulate_keystrokes("ctrl-w ctrl-n alt-left");
            assert_eq!(sent(&view, cx), ["\x17", "\x0e", "\x1b[1;3D"]);
        }
    }

    #[gpui::test]
    fn a_syllable_is_sent_once_and_before_enter(cx: &mut TestAppContext) {
        let (view, cx) = open("$ ", cx);
        for step in ["ㅎ", "하", "한"] {
            mark(&view, step, cx);
        }
        assert!(sent(&view, cx).is_empty(), "still being composed");
        view.update_in(cx, |view, window, cx| {
            assert_eq!(view.marked_text_range(window, cx), Some(0..1));
            assert_eq!(view.selected_text_range(false, window, cx).unwrap().range, 1..1);
            let mut adjusted = None;
            assert_eq!(view.text_for_range(0..5, &mut adjusted, window, cx).as_deref(), Some("한"));
            assert_eq!(adjusted, Some(0..1));
            let layout = view.layout.unwrap();
            let bounds = view.bounds_for_range(0..1, layout.bounds, window, cx).unwrap();
            assert_eq!(bounds, Bounds::new(layout.origin + point(layout.cell.width * 2., px(0.)), layout.cell));
        });
        // The IME has the key first: nothing goes out until it commits, then the key comes through.
        cx.simulate_keystrokes("enter");
        assert!(sent(&view, cx).is_empty());
        commit(&view, "한", cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(sent(&view, cx), ["한", "\r"]);

        mark(&view, "그", cx);
        mark(&view, "", cx);
        assert!(view.read_with(cx, |view, _| view.marked.is_none()), "deleted while composing");
        mark(&view, "글", cx);
        view.update_in(cx, |view, window, cx| view.unmark_text(window, cx));
        assert_eq!(sent(&view, cx), ["글"]);
        mark(&view, "끝", cx);
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(sent(&view, cx), ["끝"], "losing the focus commits");
    }

    #[gpui::test]
    fn copy_needs_a_selection(cx: &mut TestAppContext) {
        let (view, cx) = open("hello world\r\nsecond", cx);
        let copy = if MAC { "cmd-c" } else { "ctrl-shift-c" };
        cx.write_to_clipboard(ClipboardItem::new_string("before".into()));
        cx.simulate_keystrokes(copy);
        let clipboard = |cx: &mut VisualTestContext| cx.read_from_clipboard().and_then(|item| item.text()).unwrap();
        assert_eq!(clipboard(cx), "before");
        view.update(cx, |view, cx| view.select_all(cx));
        cx.simulate_keystrokes(copy);
        assert_eq!(clipboard(cx), "hello world\nsecond");
        assert!(sent(&view, cx).is_empty());
        cx.simulate_keystrokes(if MAC { "cmd-v" } else { "ctrl-v" });
        assert_eq!(sent(&view, cx), ["hello world\rsecond"]);
        assert_eq!(selected(&view, cx), None, "input drops the selection");
        if MAC {
            cx.simulate_keystrokes("cmd-a");
            assert!(selected(&view, cx).is_some());
        }
    }

    #[gpui::test]
    fn the_grid_fills_the_view(cx: &mut TestAppContext) {
        let (view, cx) = open("", cx);
        let size_now = |cx: &mut VisualTestContext| view.read_with(cx, |view, cx| view.terminal.read(cx).emulator.size());
        let cell = view.read_with(cx, |view, _| view.layout.unwrap().cell);
        let (width, height) = (PADDING.left + PADDING.right, PADDING.top + PADDING.bottom);
        let window = |cols: f32, rows: f32| size(cell.width * cols + width, cell.height * rows + height);
        cx.simulate_resize(window(50.5, 20.9));
        cx.run_until_parked();
        assert_eq!(size_now(cx), (50, 20));
        cx.simulate_resize(size(px(400.), px(3.)));
        cx.run_until_parked();
        assert_eq!(size_now(cx), (50, 20), "a hidden panel changes nothing");
    }

    #[gpui::test]
    fn the_mouse_selects_scrolls_and_opens_links(cx: &mut TestAppContext) {
        let (view, cx) = open("hello world\r\nsee https://a.example/x now", cx);
        let none = Modifiers::default();
        let (from, to) = (place(&view, 0, 1, cx), place(&view, 0, 4, cx));
        cx.simulate_mouse_down(from, MouseButton::Left, none);
        cx.simulate_mouse_move(to, MouseButton::Left, none);
        cx.simulate_mouse_up(to, MouseButton::Left, none);
        assert_eq!(selected(&view, cx).as_deref(), Some("ell"));
        let further = place(&view, 0, 8, cx);
        cx.simulate_click(further, Modifiers { shift: true, ..none });
        assert_eq!(selected(&view, cx).as_deref(), Some("ello wo"));
        for (click_count, expected) in [(2, "world"), (3, "hello world")] {
            cx.simulate_event(MouseDownEvent { position: further, button: MouseButton::Left, modifiers: none, click_count, first_mouse: false });
            cx.simulate_mouse_up(further, MouseButton::Left, none);
            assert_eq!(selected(&view, cx).unwrap().trim_end(), expected);
        }

        let link = place(&view, 1, 8, cx);
        cx.simulate_mouse_move(link, None, none);
        assert!(view.read_with(cx, |view, _| view.link.is_some() && !view.armed));
        let held = cx.update(|_, cx| Modifiers::secondary_key(cx));
        cx.simulate_modifiers_change(held);
        assert!(view.read_with(cx, |view, _| view.armed), "without moving the mouse");
        cx.simulate_click(link, none);
        assert_eq!(cx.opened_url(), None);
        cx.simulate_click(link, held);
        assert_eq!(cx.opened_url().as_deref(), Some("https://a.example/x"));

        feed(&view, &"line\r\n".repeat(200), cx);
        let cell = view.read_with(cx, |view, _| view.layout.unwrap().cell.height);
        let wheel = |delta: Pixels| ScrollEvent { position: link, delta: ScrollDelta::Pixels(point(px(0.), delta)), ..Default::default() };
        for _ in 0..4 {
            cx.simulate_event(wheel(cell * 0.75));
        }
        let scrolled = |cx: &mut VisualTestContext| view.read_with(cx, |view, cx| view.terminal.read(cx).emulator.scrolled().0);
        assert_eq!(scrolled(cx), 3, "parts of lines add up");
        assert!(sent(&view, cx).is_empty());
    }

    #[gpui::test]
    fn programs_get_the_mouse_and_focus_they_ask_for(cx: &mut TestAppContext) {
        let (view, cx) = open("text\x1b[?1002h\x1b[?1006h\x1b[?1004h", cx);
        let (none, at, next) = (Modifiers::default(), place(&view, 0, 1, cx), place(&view, 1, 2, cx));
        cx.simulate_mouse_down(at, MouseButton::Left, none);
        cx.simulate_mouse_move(at, MouseButton::Left, none);
        cx.simulate_mouse_move(next, MouseButton::Left, none);
        cx.simulate_mouse_up(next, MouseButton::Left, none);
        assert_eq!(sent(&view, cx), ["\x1b[<0;2;1M", "\x1b[<32;3;2M", "\x1b[<0;3;2m"]);
        let shift = Modifiers { shift: true, ..none };
        let end = place(&view, 0, 3, cx);
        cx.simulate_mouse_down(at, MouseButton::Left, shift);
        cx.simulate_mouse_move(end, MouseButton::Left, shift);
        cx.simulate_mouse_up(end, MouseButton::Left, shift);
        assert_eq!(selected(&view, cx).as_deref(), Some("ex"));
        assert!(sent(&view, cx).is_empty());
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(sent(&view, cx), ["\x1b[O"]);
    }

    #[gpui::test]
    fn the_cursor_blinks_only_with_the_focus(cx: &mut TestAppContext) {
        let (view, cx) = open("$ ", cx);
        let state = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| (view.caret_on, view.blink.is_some()));
        assert_eq!(state(cx), (true, true));
        cx.executor().advance_clock(BLINK);
        cx.run_until_parked();
        assert_eq!(state(cx), (false, true));
        cx.simulate_keystrokes("a");
        assert!(state(cx).0, "typing shows it again");
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(state(cx), (true, false));
    }

    #[gpui::test]
    fn only_changed_rows_are_shaped(cx: &mut TestAppContext) {
        let (view, cx) = open("one\r\ntwo", cx);
        let rows = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.painter.as_ref().unwrap().rows.clone());
        let before = rows(cx);
        feed(&view, "!", cx);
        let after = rows(cx);
        assert!(std::rc::Rc::ptr_eq(&before[0], &after[0]));
        assert!(!std::rc::Rc::ptr_eq(&before[1], &after[1]));
    }

    #[gpui::test]
    fn cell_and_grid_follow_the_font_size(cx: &mut TestAppContext) {
        let (view, cx) = open("hello\r\nworld", cx);
        cx.update(|_, cx| crate::theme::set_font_size(crate::theme::FontSize::Medium, cx));
        cx.run_until_parked();
        let read = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, cx| (view.layout.unwrap().cell, view.terminal.read(cx).emulator.size()))
        };
        let (cell_med, grid_med) = read(cx);

        cx.update(|_, cx| crate::theme::set_font_size(crate::theme::FontSize::Large, cx));
        cx.run_until_parked();
        let (cell_large, grid_large) = read(cx);
        assert!(cell_large.width > cell_med.width && cell_large.height > cell_med.height, "{cell_med:?} -> {cell_large:?}");
        assert!(grid_large.0 < grid_med.0 && grid_large.1 < grid_med.1, "{grid_med:?} -> {grid_large:?}");

        cx.update(|_, cx| crate::theme::set_font_size(crate::theme::FontSize::Small, cx));
        cx.run_until_parked();
        let (cell_small, grid_small) = read(cx);
        assert!(cell_small.width < cell_med.width && cell_small.height < cell_med.height, "{cell_med:?} -> {cell_small:?}");
        assert!(grid_small.0 > grid_med.0 && grid_small.1 > grid_med.1, "{grid_med:?} -> {grid_small:?}");
    }
}
