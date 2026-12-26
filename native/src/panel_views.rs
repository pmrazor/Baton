//! The bottom panel's own tabs and what 활동 and 로그 show; 터미널 is in `terminal_panel.rs`.
//!
//! [`PanelHead`] is the row of tabs, [`PanelPage`] the body of the other two. The page makes the view
//! of a tab when that tab is shown and drops it afterwards, so a hidden one costs nothing.

use std::{cell::RefCell, collections::HashMap, ops::Range, rc::Rc};

use baton_model::{ChatItem, ItemChange, Session};
use gpui::{prelude::*, *};
use gpui_component::{
    ActiveTheme as _, Theme, h_flex, input,
    scroll::{AutoScroll, ScrollableElement as _},
};
use gpui_kit_assets::IconName;

use crate::{
    chat_pane::{COLUMN, OpenDiff},
    chat_tool::{Details, ToolHost, details, has_details, tool_row},
    lsp::{Lsp, LspUpdate},
    problems_view::{self, ProblemsView},
    shell_frame::{Frame, PanelTab},
    shell_menu::icon_button,
    shell_strip::RADIUS,
    store::{Store, StoreEvent},
    theme::{text, tokens},
};

pub const HEAD_HEIGHT: Pixels = px(30.);
/// What is measured beyond the edges of a list.
const OVERDRAW: Pixels = px(200.);

/// The conversation the panel is about; a draft has nothing to show yet.
fn started<'a>(frame: &Frame, cx: &'a App) -> Option<&'a Session> {
    let state = &frame.store.read(cx).state;
    state.session(state.active_key.as_deref()?).filter(|session| !session.draft)
}

// ---- the tabs ----

pub struct PanelHead {
    frame: Entity<Frame>,
    tab: PanelTab,
    started: bool,
    /// Errors and warnings in the folder.
    problems: usize,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: Vec<Subscription>,
}

impl PanelHead {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let follow = cx.observe(&frame, |this, frame, cx| {
            let frame = frame.read(cx);
            let now = (frame.panel_tab, started(frame, cx).is_some());
            if now != (this.tab, this.started) {
                (this.tab, this.started) = now;
                cx.notify();
            }
        });
        let code = frame.read(cx).code.clone();
        let mut _subscriptions = vec![follow, cx.observe(&code, |this, _, cx| this.count_problems(cx))];
        _subscriptions.extend(Lsp::global(cx).map(|lsp| {
            cx.subscribe(&lsp, |this, _, update: &LspUpdate, cx| {
                if matches!(update, LspUpdate::Problems { .. }) {
                    this.count_problems(cx);
                }
            })
        }));
        let problems = problems_view::count(code.read(cx).folder(), cx);
        let (tab, started) = (frame.read(cx).panel_tab, started(frame.read(cx), cx).is_some());
        Self {
            frame,
            tab,
            started,
            problems,
            #[cfg(test)]
            renders: 0,
            _subscriptions,
        }
    }

    fn count_problems(&mut self, cx: &mut Context<Self>) {
        let now = problems_view::count(self.frame.read(cx).code.read(cx).folder(), cx);
        if std::mem::replace(&mut self.problems, now) != now {
            cx.notify();
        }
    }
}

impl Render for PanelHead {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let t = tokens(cx);
        let tabs = PanelTab::ALL.map(|tab| {
            let (active, disabled) = (tab == self.tab, tab.needs_chat() && !self.started);
            let label = match tab {
                PanelTab::Terminal => "터미널",
                PanelTab::Activity => "활동",
                PanelTab::Logs => "로그",
                PanelTab::Problems => "문제",
            };
            div()
                .id(tab.id())
                .debug_selector(move || format!("panel-{}", tab.id()))
                .role(accesskit::Role::Tab)
                .aria_selected(active)
                .aria_label(label)
                .flex()
                .flex_none()
                .items_center()
                .h_full()
                .px(px(14.))
                .text_size(text(12.))
                .text_color(if active { t.text } else { t.muted })
                .when(active, |d| d.rounded_t(RADIUS).bg(t.bg))
                .when(!active && !disabled, |d| d.hover(|style| style.text_color(t.text_2)))
                .map(|d| match disabled {
                    true => d.opacity(0.45),
                    false => d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| {
                        this.frame.update(cx, |frame, cx| frame.open_panel(tab, cx));
                    })),
                })
                .child(label)
                .when(tab == PanelTab::Problems && self.problems > 0, |d| {
                    let count = div().ml(px(5.)).px(px(5.)).rounded(px(999.)).bg(t.surface_2).text_size(text(11.));
                    d.child(count.child(self.problems.to_string()))
                })
        });
        let close = icon_button("close-panel", IconName::Close, 14., 26., cx)
            .cursor_pointer()
            .named("하단 패널 닫기")
            .on_click(cx.listener(|this, _, _, cx| this.frame.update(cx, Frame::toggle_panel)));
        div()
            .flex()
            .size_full()
            .items_center()
            .pr(px(8.))
            .rounded_t(RADIUS)
            .bg(t.sidebar)
            .children(tabs)
            .child(div().flex_1())
            .child(close)
    }
}

// ---- 활동 and 로그 ----

enum Shown {
    /// The tab isn't on screen.
    Nothing,
    NoChat,
    /// The view and what forwards the files clicked in it.
    Activity { view: Entity<ActivityView>, _clicks: Subscription },
    Logs(Entity<LogsView>),
    Problems(Entity<ProblemsView>),
}

pub struct PanelPage {
    frame: Entity<Frame>,
    shown: Shown,
    /// Of whatever is shown; outlives the views.
    focus: FocusHandle,
    _subscription: Subscription,
}

impl PanelPage {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let _subscription = cx.observe(&frame, |this, _, cx| this.refresh(cx));
        let mut this = Self { frame, shown: Shown::Nothing, focus: cx.focus_handle(), _subscription };
        this.refresh(cx);
        this
    }

    /// Whether the keys go to the logs.
    pub fn has_focus(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let (store, code) = (frame.store.clone(), frame.code.clone());
        let tab = Some(frame.panel_tab).filter(|tab| frame.panel_open && *tab != PanelTab::Terminal);
        let session = started(frame, cx).map(|session| (session.key.clone(), session.agent_id.clone()));
        let next = match (tab, session) {
            (None, _) => match self.shown {
                Shown::Nothing => return,
                _ => Shown::Nothing,
            },
            (Some(PanelTab::Problems), _) => match self.shown {
                Shown::Problems(_) => return,
                _ => Shown::Problems(cx.new(|cx| ProblemsView::new(code, cx))),
            },
            (Some(_), None) => match self.shown {
                Shown::NoChat => return,
                _ => Shown::NoChat,
            },
            (Some(PanelTab::Logs), Some((_, agent))) => match &self.shown {
                Shown::Logs(view) if view.read(cx).agent == agent => return,
                _ => Shown::Logs(cx.new(|cx| LogsView::new(store, agent, self.focus.clone(), cx))),
            },
            (Some(_), Some((key, _))) => match &self.shown {
                // The conversation may go on under a new key.
                Shown::Activity { view, .. } if store.read(cx).current_key(&view.read(cx).key) == key => return,
                _ => {
                    let view = cx.new(|cx| ActivityView::new(store, key, cx));
                    let _clicks = cx.subscribe(&view, move |_, _, OpenDiff(doc), cx| {
                        code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
                    });
                    Shown::Activity { view, _clicks }
                }
            },
        };
        self.shown = next;
        cx.notify();
    }
}

impl Render for PanelPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let page = div().size_full().bg(t.bg);
        match &self.shown {
            Shown::Nothing => page,
            Shown::NoChat => page
                .debug_selector(|| "panel-no-chat".into())
                .flex()
                .items_center()
                .justify_center()
                .p(px(24.))
                .text_size(text(13.))
                .text_color(t.muted)
                .child("표시할 대화가 없어요."),
            Shown::Activity { view, .. } => page.child(view.clone()),
            Shown::Logs(view) => page.child(view.clone()),
            Shown::Problems(view) => page.child(view.clone()),
        }
    }
}

/// A row of a list in the text column, like `.thread` in `.scroll`.
fn in_column(row: Div) -> Div {
    h_flex().w_full().px(px(28.)).justify_center().child(row.w_full().max_w(px(COLUMN)))
}

/// The tool calls of a conversation, oldest first.
struct ActivityView {
    store: Entity<Store>,
    key: String,
    /// The transcript's items that are tool calls, and how many items were looked at.
    tools: Vec<usize>,
    items: usize,
    /// How often "더 보기" was pressed in the expanded calls, and what they show; by item.
    open: HashMap<usize, (usize, Option<Rc<Details>>)>,
    list: ListState,
    font_sizes: (Pixels, Pixels),
    #[cfg(test)]
    renders: usize,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<OpenDiff> for ActivityView {}

impl ActivityView {
    fn new(store: Entity<Store>, key: String, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe(&store, |this, store, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            let key = store.read(cx).current_key(&this.key);
            if key != this.key {
                this.key = key.to_owned();
            }
            if let Some(change) = changes.sessions.get(&this.key) {
                this.update_items(change.items, cx);
            }
        });
        let fonts = cx.observe_global::<Theme>(|this, cx| {
            let now = (cx.theme().font_size, cx.theme().mono_font_size);
            if now != this.font_sizes {
                this.font_sizes = now;
                this.list.remeasure();
                cx.notify();
            }
        });
        let mut this = Self {
            store,
            key,
            tools: Vec::new(),
            items: 0,
            open: HashMap::new(),
            list: ListState::new(0, ListAlignment::Top, OVERDRAW),
            font_sizes: (cx.theme().font_size, cx.theme().mono_font_size),
            #[cfg(test)]
            renders: 0,
            _subscriptions: [sub, fonts],
        };
        this.update_items(ItemChange::From(0), cx);
        this
    }

    fn update_items(&mut self, change: ItemChange, cx: &mut Context<Self>) {
        let Some(session) = self.store.read(cx).state.session(&self.key) else { return };
        let items = &session.items;
        let from = match change {
            ItemChange::None if items.len() == self.items => return,
            ItemChange::None => self.items.min(items.len()),
            // Mostly streamed text, which isn't shown here.
            ItemChange::One(ix) if items.len() == self.items => {
                if let Ok(row) = self.tools.binary_search(&ix) {
                    self.forget_details(ix..ix + 1);
                    self.remeasure(row..row + 1, cx);
                }
                return;
            }
            ItemChange::One(ix) | ItemChange::From(ix) => ix.min(self.items),
        };
        let start = self.tools.partition_point(|&ix| ix < from);
        let is_tool = |ix: &usize| matches!(items[*ix], ChatItem::Tool { .. });
        let new: Vec<usize> = (from..items.len()).filter(is_tool).collect();
        self.items = items.len();
        self.forget_details(from..usize::MAX);
        let old = self.tools.split_off(start);
        if old.is_empty() && new.is_empty() {
            return;
        }
        let same = old.iter().zip(&new).take_while(|(old, new)| old == new).count();
        self.list.splice(start + same..start + old.len(), new.len() - same);
        self.tools.extend(new);
        // The row that was the last one has its distance to the end.
        self.remeasure(start.saturating_sub(1)..start + same, cx);
    }

    fn forget_details(&mut self, items: Range<usize>) {
        for (_, (_, shown)) in self.open.iter_mut().filter(|(ix, _)| items.contains(*ix)) {
            *shown = None;
        }
    }

    fn remeasure(&mut self, rows: Range<usize>, cx: &mut Context<Self>) {
        self.list.remeasure_items(rows);
        cx.notify();
    }

    fn row(&mut self, row: usize, cx: &mut Context<Self>) -> AnyElement {
        let store = self.store.clone();
        let session = store.read(cx).state.session(&self.key);
        let Some((ix, session)) = self.tools.get(row).copied().zip(session) else { return Empty.into_any_element() };
        let Some(item) = session.items.get(ix) else { return Empty.into_any_element() };
        let opened = self.open.get_mut(&ix).filter(|_| has_details(item)).map(|(level, shown)| {
            (*level, shown.get_or_insert_with(|| Rc::new(details(item, *level, &session.cwd))).clone())
        });
        // The height of a line in the React app, where the row is a button.
        in_column(div().line_height(text(20.)).child(tool_row(row, ix, item, opened, cx)))
            .debug_selector(|| format!("activity-{row}"))
            .pt(px(if row == 0 { 28. } else { 14. }))
            .when(row + 1 == self.tools.len(), |d| d.pb(px(20.)))
            .into_any_element()
    }
}

impl ToolHost for ActivityView {
    fn toggle_item(&mut self, row: usize, item: usize, open: bool, cx: &mut Context<Self>) {
        if open {
            self.open.insert(item, (0, None));
        } else {
            self.open.remove(&item);
        }
        self.remeasure(row..row + 1, cx);
    }

    fn show_more(&mut self, row: usize, item: usize, cx: &mut Context<Self>) {
        if let Some((level, shown)) = self.open.get_mut(&item) {
            (*level, *shown) = (*level + 1, None);
        }
        self.remeasure(row..row + 1, cx);
    }
}

impl Render for ActivityView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let page = div().id("activity").relative().size_full();
        if self.tools.is_empty() {
            let text = div().pt(px(42.)).text_center().text_color(tokens(cx).muted);
            return page.child(text.child("아직 실행된 도구가 없어요."));
        }
        let this = cx.entity();
        let rows = list(self.list.clone(), move |row, _, cx| this.update(cx, |this, cx| this.row(row, cx)));
        page.child(rows.size_full()).vertical_scrollbar(&self.list)
    }
}

/// A place in the log: a line, counted from the first one seen, and a byte in it.
type Place = (usize, usize);

/// What an agent's process logs. The text can be selected across lines, also those scrolled away,
/// which is why the selection is kept here.
struct LogsView {
    store: Entity<Store>,
    agent: String,
    focus: FocusHandle,
    /// The lines the list has, and how many were dropped before them.
    lines: usize,
    dropped: usize,
    list: ListState,
    /// Where the selection began and where it ends.
    selection: Option<(Place, Place)>,
    /// The pointer while it selects.
    dragging: Option<Point<Pixels>>,
    autoscroll: AutoScroll,
    /// The lines drawn last, to find what is under the pointer.
    layouts: Rc<RefCell<HashMap<usize, TextLayout>>>,
    font_sizes: (Pixels, Pixels),
    _subscriptions: [Subscription; 2],
}

impl LogsView {
    fn new(store: Entity<Store>, agent: String, focus: FocusHandle, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            let StoreEvent::Changed(changes) = event;
            if let Some(added) = changes.logs.get(&this.agent) {
                this.add(*added, cx);
            }
        });
        let fonts = cx.observe_global::<Theme>(|this, cx| {
            let now = (cx.theme().font_size, cx.theme().mono_font_size);
            if now != this.font_sizes {
                this.font_sizes = now;
                this.list.remeasure();
                cx.notify();
            }
        });
        let mut this = Self {
            store,
            agent,
            focus,
            lines: 0,
            dropped: 0,
            list: ListState::new(1, ListAlignment::Top, OVERDRAW),
            selection: None,
            dragging: None,
            autoscroll: AutoScroll::default(),
            layouts: Rc::default(),
            font_sizes: (cx.theme().font_size, cx.theme().mono_font_size),
            _subscriptions: [sub, fonts],
        };
        this.lines = this.log(cx).len();
        this.list.reset(this.lines.max(1));
        this
    }

    fn log<'a>(&self, cx: &'a App) -> &'a [String] {
        self.store.read(cx).state.logs.get(&self.agent).map_or(&[], Vec::as_slice)
    }

    fn add(&mut self, added: usize, cx: &mut Context<Self>) {
        let now = self.log(cx).len();
        let dropped = (self.lines + added).saturating_sub(now);
        let kept = self.lines.saturating_sub(dropped);
        if kept == 0 {
            self.list.reset(now.max(1));
        } else {
            self.list.splice(0..self.lines - kept, 0);
            self.list.splice(kept..kept, now - kept);
            // The box ends below the last line and begins above the first one.
            self.list.remeasure_items(0..1);
            self.list.remeasure_items(kept - 1..kept);
        }
        self.dropped += dropped;
        self.lines = now;
        cx.notify();
    }

    // ---- selecting ----

    /// The selected bytes of each line on screen or not, from its first line on.
    fn selected(&self) -> Option<Range<Place>> {
        let (from, to) = self.selection?;
        let range = from.min(to).max((self.dropped, 0))..from.max(to);
        (!range.is_empty()).then_some(range)
    }

    /// The nearest place to the pointer.
    fn place_at(&self, at: Point<Pixels>, cx: &App) -> Option<Place> {
        let shown = self.list.viewport_bounds();
        let at = point(at.x, at.y.clamp(shown.top(), shown.bottom() - px(1.)));
        let log = self.log(cx);
        for (row, text) in log.iter().enumerate().skip(self.list.logical_scroll_top().item_ix) {
            let Some(bounds) = self.list.bounds_for_item(row) else { break };
            if at.y < bounds.bottom() {
                let (Ok(byte) | Err(byte)) = self.layouts.borrow().get(&(row + self.dropped))?.index_for_position(at);
                return Some((row + self.dropped, text.floor_char_boundary(byte)));
            }
        }
        Some((self.dropped + log.len().checked_sub(1)?, log.last()?.len()))
    }

    fn press(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) {
        let Some(place) = self.place_at(event.position, cx) else { return };
        let (line, byte) = place;
        self.selection = Some(match (event.click_count, self.selection) {
            (1, Some((from, _))) if event.modifiers.shift => (from, place),
            (1, _) => (place, place),
            (clicks, _) => {
                let text = &self.log(cx)[line - self.dropped];
                let part = if clicks == 2 { word_at(text, byte) } else { 0..text.len() };
                ((line, part.start), (line, part.end))
            }
        });
        // A word or line stays as it is.
        self.dragging = (event.click_count == 1).then_some(event.position);
        cx.notify();
    }

    fn drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        if event.pressed_button != Some(MouseButton::Left) {
            return self.release(cx);
        }
        self.dragging = Some(event.position);
        self.select_to_pointer(cx);
        let bounds = self.list.viewport_bounds();
        let outside = event.position.y < bounds.top() || event.position.y > bounds.bottom();
        let delta = AutoScroll::compute_delta(event.position.y, bounds).filter(|_| outside);
        self.autoscroll.set(delta, cx, |delta, this: &mut Self, cx| {
            // First: the lines that scroll in have no place before they are drawn.
            this.select_to_pointer(cx);
            this.list.scroll_by(delta);
        });
    }

    fn select_to_pointer(&mut self, cx: &mut Context<Self>) {
        let to = self.dragging.and_then(|at| self.place_at(at, cx));
        if let (Some((_, end)), Some(to)) = (&mut self.selection, to) {
            *end = to;
        }
        cx.notify();
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        self.select_to_pointer(cx);
        self.dragging = None;
        self.autoscroll.set(None, cx, |_, _: &mut Self, _| {});
        cx.notify();
    }

    fn select_all(&mut self, cx: &mut Context<Self>) {
        let log = self.log(cx);
        let end = log.last().map(|last| (self.dropped + log.len() - 1, last.len()));
        self.selection = end.map(|end| ((self.dropped, 0), end));
        cx.notify();
    }

    fn selected_text(&self, cx: &App) -> Option<String> {
        let (from, to) = self.selected().map(|range| (range.start, range.end))?;
        let log = self.log(cx).get(from.0 - self.dropped..=to.0 - self.dropped)?;
        let lines = log.iter().zip(from.0..).map(|(text, line)| {
            let start = if line == from.0 { from.1 } else { 0 };
            &text[start..if line == to.0 { to.1 } else { text.len() }]
        });
        Some(lines.collect::<Vec<_>>().join("\n"))
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// For the keys the menu bar doesn't take.
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let m = event.keystroke.modifiers;
        if !m.secondary(cx) || m.alt || m.shift {
            return;
        }
        match event.keystroke.key.as_str() {
            "c" => self.copy(cx),
            "a" => self.select_all(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    // ---- drawing ----

    /// One line with its part of the box around the log.
    fn row(&self, row: usize, cx: &App) -> AnyElement {
        let t = tokens(cx);
        let log = self.log(cx);
        let line = row + self.dropped;
        let text = log.get(row).map_or_else(|| "로그 없음".into(), |text| SharedString::from(text.clone()));
        let marked = self.selected().filter(|range| (range.start.0..=range.end.0).contains(&line)).map(|range| {
            let start = if line == range.start.0 { range.start.1 } else { 0 };
            start..if line == range.end.0 { range.end.1 } else { text.len() }
        });
        let style = HighlightStyle { background_color: Some(t.selection.into()), ..Default::default() };
        let text = StyledText::new(text).with_highlights(marked.filter(|range| !range.is_empty()).map(|range| (range, style)));
        // Only once it has its place: the list also measures lines it doesn't draw.
        let (layouts, layout) = (self.layouts.clone(), text.layout().clone());
        let placed = canvas(move |_, _, _| drop(layouts.borrow_mut().insert(line, layout)), |_, _, _, _| {});
        let (first, last) = (row == 0, row + 1 >= log.len());
        let part = div()
            .debug_selector(|| format!("log-{row}"))
            .px(px(14.))
            .border_x_1()
            .border_color(t.border)
            .bg(t.code_bg)
            .cursor_text()
            .when(first, |d| d.pt(px(12.)).border_t_1().rounded_t(px(10.)))
            .when(last, |d| d.pb(px(12.)).border_b_1().rounded_b(px(10.)))
            .child(text)
            .child(placed.absolute().size_0());
        // The padding of the page and the margin of the box.
        in_column(part).when(first, |d| d.pt(px(36.))).when(last, |d| d.pb(px(28.))).into_any_element()
    }
}

/// The word around a byte, or the one character there if it isn't part of a word.
fn word_at(text: &str, byte: usize) -> Range<usize> {
    let in_word = |c: char| c.is_alphanumeric() || c == '_';
    let (before, after) = text.split_at(byte);
    let start = before.rfind(|c| !in_word(c)).map_or(0, |at| at + before[at..].chars().next().map_or(0, char::len_utf8));
    let end = byte + after.find(|c| !in_word(c)).unwrap_or(after.len());
    if start < end { start..end } else { byte..byte + after.chars().next().map_or(0, char::len_utf8) }
}

impl Render for LogsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.layouts.borrow_mut().clear();
        let (this, dragged, dragging) = (cx.entity(), cx.entity(), self.dragging.is_some());
        // Follows the pointer out of the view.
        let tracker = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let moved = dragged.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |this, cx| this.drag(event, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        dragged.update(cx, Self::release);
                    }
                });
            },
        );
        let rows = list(self.list.clone(), move |row, _, cx| this.read(cx).row(row, cx));
        div()
            .id("logs")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &input::Copy, _, cx| this.copy(cx)))
            .on_action(cx.listener(|this, _: &input::SelectAll, _, cx| this.select_all(cx)))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event, _, cx| this.press(event, cx)))
            .relative()
            .size_full()
            .font_family(cx.theme().mono_font_family.clone())
            .text_size(text(11.5))
            // 1.55 of the text's size, rounded down as WebKit does.
            .line_height(text(17.))
            .child(rows.size_full())
            .child(tracker.absolute().size_0())
            .vertical_scrollbar(&self.list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat_tool::Block,
        shell_demo::{chunk, sample},
        shell_saved::Saved,
    };
    use baton_model::Action;
    use gpui_component::Root;
    use serde_json::json;
    use std::prelude::v1::test;

    /// The conversation shown in the sample.
    const KEY: &str = "codex:2";

    /// Caches the page like the window does.
    struct Host(Entity<PanelPage>);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone().cached(StyleRefinement::default().size_full()))
        }
    }

    fn open(tab: PanelTab, cx: &mut TestAppContext) -> (Entity<Store>, Entity<PanelPage>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample()));
        let saved = Saved { panel_open: true, panel_tab: tab, ..Saved::default() };
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, None, cx));
        let mut page = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| PanelPage::new(frame, cx));
            page = Some(view.clone());
            Root::new(cx.new(|_| Host(view)), window, cx)
        });
        cx.run_until_parked();
        (store, page.unwrap(), cx)
    }

    fn apply(store: &Entity<Store>, action: Action, cx: &mut VisualTestContext) {
        store.update(cx, |store, cx| store.apply(action, cx));
        cx.run_until_parked();
    }

    fn activity(page: &Entity<PanelPage>, cx: &mut VisualTestContext) -> Entity<ActivityView> {
        page.read_with(cx, |page, _| match &page.shown {
            Shown::Activity { view, .. } => view.clone(),
            _ => panic!("활동 is not shown"),
        })
    }

    fn tool(store: &Entity<Store>, id: &str, status: &str, output: &str, cx: &mut VisualTestContext) {
        let update = json!({
            "sessionUpdate": "tool_call_update", "toolCallId": id, "title": format!("Read {id}"), "status": status,
            "content": [{ "type": "content", "content": { "type": "text", "text": output } }],
        });
        let (agent_id, session_id) = ("codex".to_owned(), "2".to_owned());
        let update = baton_model::AgentUpdate { agent_id, profile_id: "default".into(), session_id, update };
        apply(store, Action::Update(update), cx);
    }

    #[gpui::test]
    fn problems_are_counted_and_shown_without_a_chat(cx: &mut TestAppContext) {
        use crate::lsp::tests::{install, problem, tell};
        use baton_bridge::lsp::types::DiagnosticSeverity;

        cx.update(gpui_component::init);
        let (lsp, _) = install(cx);
        let mut state = baton_model::AppState::default();
        state.workspace = Some("/work".into());
        let store = cx.new(|_| Store::offline(state));
        let frame = cx.new(|cx| Frame::new(store, Saved { panel_open: true, ..Saved::default() }, None, cx));
        frame.update(cx, |frame, cx| frame.code.update(cx, |code, cx| code.set_folder(Some("/work".into()), cx)));
        let (head, cx) = cx.add_window_view(|_, cx| PanelHead::new(frame.clone(), cx));
        cx.run_until_parked();
        let error = || vec![problem((0, 0), (0, 1), DiagnosticSeverity::ERROR, "bad")];
        tell(&lsp, "/work", "a.rs", error(), cx);
        tell(&lsp, "/elsewhere", "a.rs", error(), cx);
        assert_eq!(head.read_with(cx, |head, _| head.problems), 1);

        let mut click = |name| {
            let bounds = cx.debug_bounds(name).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::default());
            frame.read_with(cx, |frame, _| frame.panel_tab)
        };
        assert_eq!(click("panel-activity"), PanelTab::Terminal, "needs a chat");
        assert_eq!(click("panel-problems"), PanelTab::Problems);
    }

    #[gpui::test]
    fn activity_follows_the_tool_calls_and_nothing_else(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Activity, cx);
        let view = activity(&page, cx);
        let tools = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                assert_eq!(view.list.item_count(), view.tools.len());
                view.tools.len()
            })
        };
        let renders = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.renders);
        let before = tools(cx);
        tool(&store, "a", "in_progress", "하나", cx);
        assert_eq!(tools(cx), before + 1);
        assert!(cx.debug_bounds("activity-0").is_some());

        let session = store.read_with(cx, |store, _| store.state.session(KEY).unwrap().clone());
        apply(&store, chunk(&session, "글 "), cx);
        let drawn = renders(cx);
        for _ in 0..5 {
            apply(&store, chunk(&session, "글 "), cx);
        }
        assert_eq!((renders(cx), tools(cx)), (drawn, before + 1), "text isn't shown here");

        // An expanded call follows its output.
        let item = view.read_with(cx, |view, _| view.tools[before]);
        view.update(cx, |view, cx| view.toggle_item(before, item, true, cx));
        cx.run_until_parked();
        let output = |cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| match &view.open[&item].1.as_ref().unwrap().blocks[0] {
                Block::Text(text) => text.to_string(),
                other => panic!("{other:?}"),
            })
        };
        assert_eq!(output(cx), "하나");
        tool(&store, "a", "completed", "둘", cx);
        assert_eq!(output(cx), "둘");
        assert!(renders(cx) > drawn);
        tool(&store, "b", "completed", "", cx);
        assert_eq!((tools(cx), output(cx)), (before + 2, "둘".into()));
    }

    #[gpui::test]
    fn only_the_calls_on_screen_are_drawn(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Activity, cx);
        cx.simulate_resize(size(px(900.), px(240.)));
        for i in 0..200 {
            tool(&store, &format!("t{i}"), "completed", "", cx);
        }
        assert!(cx.debug_bounds("activity-0").is_some(), "it stays at the start");
        assert!(cx.debug_bounds("activity-150").is_none());
        let list = activity(&page, cx).read_with(cx, |view, _| view.list.clone());
        list.scroll_to_end();
        page.update(cx, |_, cx| cx.notify());
        activity(&page, cx).update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert!(cx.debug_bounds("activity-199").is_some());
    }

    #[gpui::test]
    fn another_conversation_gets_its_own_view_and_none_a_note(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Activity, cx);
        let first = activity(&page, cx);
        apply(&store, Action::Activate { key: Some("claude:4".into()) }, cx);
        let second = activity(&page, cx);
        assert!(first != second && second.read_with(cx, |view, _| view.key == "claude:4"));
        store.update(cx, |store, cx| {
            store.state.sessions.iter_mut().for_each(|session| session.draft = true);
            cx.emit(StoreEvent::Changed(baton_model::Changes { session_list_changed: true, ..Default::default() }));
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("panel-no-chat").is_some());
        let frame = page.read_with(cx, |page, _| page.frame.clone());
        frame.update(cx, |frame, cx| frame.open_panel(PanelTab::Terminal, cx));
        cx.run_until_parked();
        assert!(page.read_with(cx, |page, _| matches!(page.shown, Shown::Nothing)));
    }

    fn logs(page: &Entity<PanelPage>, cx: &mut VisualTestContext) -> Entity<LogsView> {
        page.read_with(cx, |page, _| match &page.shown {
            Shown::Logs(view) => view.clone(),
            _ => panic!("로그 is not shown"),
        })
    }

    fn log(store: &Entity<Store>, agent: &str, line: &str, cx: &mut VisualTestContext) {
        apply(store, Action::Log { agent_id: agent.into(), line: line.into() }, cx);
    }

    #[gpui::test]
    fn logs_grow_and_drop_their_oldest_lines(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Logs, cx);
        let view = logs(&page, cx);
        let count = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| (view.lines, view.list.item_count(), view.dropped));
        assert_eq!(count(cx), (0, 1, 0), "one row says that there is nothing");
        log(&store, "claude", "남의 줄", cx);
        assert_eq!(count(cx), (0, 1, 0));
        log(&store, "codex", "줄 0", cx);
        log(&store, "codex", "줄 1", cx);
        assert_eq!(count(cx), (2, 2, 0));
        assert!(cx.debug_bounds("log-1").is_some());
        for i in 2..503 {
            log(&store, "codex", &format!("줄 {i}"), cx);
        }
        assert_eq!(count(cx), (500, 500, 3));

        // Many at once, more than are kept.
        store.update(cx, |store, cx| {
            let mut changes = baton_model::Changes::default();
            for i in 0..600 {
                changes.merge(store.state.apply(Action::Log { agent_id: "codex".into(), line: i.to_string() }));
            }
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();
        assert_eq!(count(cx), (500, 500, 603));
    }

    #[gpui::test]
    fn the_log_is_selected_with_the_mouse_and_copied(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Logs, cx);
        for line in ["first line", "", "한글 줄", "last"] {
            log(&store, "codex", line, cx);
        }
        let view = logs(&page, cx);
        let copied = |cx: &mut VisualTestContext| {
            cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-c" } else { "ctrl-c" });
            cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default()
        };
        let none = Modifiers::default();
        let spot = |byte: usize, line: usize, cx: &mut VisualTestContext| {
            view.read_with(cx, |view, _| {
                let layouts = view.layouts.borrow();
                let layout = &layouts[&line];
                layout.position_for_index(byte).unwrap() + point(px(1.), layout.line_height() / 2.)
            })
        };
        let (from, to) = (spot(6, 0, cx), spot(6, 2, cx));
        cx.simulate_mouse_down(from, MouseButton::Left, none);
        cx.run_until_parked();
        cx.simulate_mouse_move(to, MouseButton::Left, none);
        cx.simulate_mouse_up(to, MouseButton::Left, none);
        cx.run_until_parked();
        assert_eq!(copied(cx), "line\n\n한글");

        // New lines leave the selection alone, dropped ones shorten it.
        log(&store, "codex", "more", cx);
        assert_eq!(copied(cx), "line\n\n한글");
        for i in 5..502 {
            log(&store, "codex", &i.to_string(), cx);
        }
        assert_eq!(copied(cx), "한글");
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-a" } else { "ctrl-a" });
        assert_eq!(copied(cx).lines().count(), 500);
        assert!(copied(cx).starts_with("한글 줄\nlast\nmore\n5\n"));
    }

    #[gpui::test]
    fn dragging_out_of_the_log_scrolls_it(cx: &mut TestAppContext) {
        let (store, page, cx) = open(PanelTab::Logs, cx);
        cx.simulate_resize(size(px(900.), px(240.)));
        for i in 0..200 {
            log(&store, "codex", &format!("line {i}"), cx);
        }
        let view = logs(&page, cx);
        view.update(cx, |view, cx| {
            view.list.scroll_to(ListOffset { item_ix: 100, offset_in_item: px(0.) });
            cx.notify();
        });
        cx.run_until_parked();
        let none = Modifiers::default();
        cx.simulate_mouse_down(point(px(200.), px(100.)), MouseButton::Left, none);
        cx.run_until_parked();
        let mut selected = |y: f32| {
            cx.simulate_mouse_move(point(px(200.), px(y)), MouseButton::Left, none);
            for _ in 0..60 {
                cx.executor().advance_clock(std::time::Duration::from_millis(16));
                cx.run_until_parked();
            }
            view.read_with(cx, |view, _| view.selected().unwrap())
        };
        let up = selected(-40.);
        assert!(up.start.0 < 80 && (100..115).contains(&up.end.0), "{up:?}");
        let down = selected(300.);
        assert!((100..115).contains(&down.start.0) && down.end.0 > 125, "{down:?}");
    }

    #[test]
    fn words_are_found_around_a_byte() {
        let text = "[agent] 한글_a, b";
        assert_eq!(&text[word_at(text, 3)], "agent");
        assert_eq!(&text[word_at(text, 11)], "한글_a");
        assert_eq!(&text[word_at(text, 0)], "[");
        assert_eq!(word_at("", 0), 0..0);
    }
}
