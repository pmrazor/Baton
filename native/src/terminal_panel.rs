//! The 터미널 tab of the bottom panel: the open folder's terminals under a row of tabs.
//!
//! [`TerminalPanel`] shows the active terminal; [`TerminalTabs`] is the row of tabs. The window places
//! them side by side as cached views: nested in the panel, the row would be redrawn with it. The
//! panel's own tabs and the other two are in `panel_views.rs`.

use std::collections::HashMap;

use gpui::{prelude::*, *};
use gpui_component::{
    Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    input::{self, Input, InputEvent, InputState},
    menu::{ContextMenuExt as _, PopupMenu, PopupMenuItem},
};
use gpui_kit_assets::IconName;

use crate::{
    shell_frame::Frame,
    shell_menu::{CloseTab, icon_button, tip},
    terminal_view::TerminalView,
    terminals::{Status, Terminal},
    theme::{text, tokens},
};

pub const DEFAULT_HEIGHT: Pixels = px(240.);
pub const MIN_HEIGHT: Pixels = px(120.);
/// What the conversation above keeps, however high the panel is wanted.
pub const CONTENT_MIN: Pixels = px(160.);
/// Between the two cards.
pub const GAP: Pixels = px(4.);
/// Of the row of terminal tabs.
pub const TABS_HEIGHT: Pixels = px(32.);

/// The height shown for the wanted one, in a column of the two cards this high.
pub fn clamp_height(wanted: Pixels, column: Pixels) -> Pixels {
    wanted.min(column - CONTENT_MIN - GAP).max(MIN_HEIGHT)
}

pub struct TerminalPanel {
    frame: Entity<Frame>,
    tabs: Entity<TerminalTabs>,
    views: HashMap<EntityId, Entity<TerminalView>>,
    /// The terminal on screen and whether it runs a login.
    on_screen: Option<(EntityId, bool)>,
    _subscriptions: [Subscription; 2],
}

impl TerminalPanel {
    pub fn new(frame: Entity<Frame>, cx: &mut Context<Self>) -> Self {
        let terminals = frame.read(cx).terminals.clone();
        let _subscriptions = [
            cx.observe(&frame, |this, _, cx| this.refresh(cx)),
            cx.observe(&terminals, |this, _, cx| this.refresh(cx)),
        ];
        let panel = cx.weak_entity();
        let tabs = cx.new(|cx| TerminalTabs::new(frame.clone(), panel, cx));
        let mut this = Self { frame, tabs, views: HashMap::new(), on_screen: None, _subscriptions };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let terminals = self.frame.read(cx).terminals.clone();
        self.views.retain(|id, _| terminals.read(cx).contains(*id));
        let on_screen = self.shown(cx).map(|t| (t.entity_id(), t.read(cx).is_login()));
        if on_screen != self.on_screen {
            self.on_screen = on_screen;
            cx.notify();
        }
    }

    fn view(&mut self, terminal: &Entity<Terminal>, cx: &mut Context<Self>) -> Entity<TerminalView> {
        self.views.entry(terminal.entity_id()).or_insert_with(|| cx.new(|cx| TerminalView::new(terminal.clone(), cx))).clone()
    }

    /// Puts the keyboard focus into the terminal shown.
    pub fn focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(terminal) = self.shown(cx) {
            let focus = self.view(&terminal, cx).focus_handle(cx);
            focus.focus(window, cx);
        }
    }

    pub fn tabs(&self) -> &Entity<TerminalTabs> {
        &self.tabs
    }

    /// Whether a terminal has the keys.
    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.views.values().any(|view| view.focus_handle(cx).is_focused(window))
    }

    fn shown(&self, cx: &App) -> Option<Entity<Terminal>> {
        let frame = self.frame.read(cx);
        let folder = frame.store.read(cx).state.workspace.clone()?;
        frame.terminals.read(cx).active(&folder).cloned()
    }

    fn close_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(terminal) = self.shown(cx) else { return };
        let terminals = self.frame.read(cx).terminals.clone();
        terminals.update(cx, |terminals, cx| terminals.close_tab(&terminal, cx));
        self.focus(window, cx);
    }

    /// Some agents stay in their own CLI after logging in, so the user says when it is done.
    fn login_bar(&self, terminal: Entity<Terminal>, cx: &App) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let frame = self.frame.clone();
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .px(px(10.))
            .py(px(4.))
            .border_b_1()
            .border_color(t.border)
            .bg(t.surface_2)
            .text_size(text(12.))
            .child(div().min_w_0().truncate().child("로그인을 마쳤으면 대화를 시작해 주세요."))
            .child(
                Button::new("start-chat")
                    .debug_selector(|| "start-chat".into())
                    .primary()
                    .small()
                    .label("대화 시작")
                    .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.finish_login(&terminal, cx))),
            )
    }

    fn body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some(terminal) = self.shown(cx) else {
            let (frame, muted) = (self.frame.clone(), tokens(cx).muted);
            let panel = cx.weak_entity();
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(div().text_color(muted).child("열린 터미널이 없어요."))
                .child(
                    Button::new("first-terminal")
                        .debug_selector(|| "first-terminal".into())
                        .primary()
                        .icon(IconName::Plus)
                        .label("새 터미널")
                        .on_click(move |_, window, cx| {
                            frame.update(cx, Frame::new_terminal);
                            let _ = panel.update(cx, |panel, cx| panel.focus(window, cx));
                        }),
                )
                .into_any_element();
        };
        let view = self.view(&terminal, cx);
        let bar = terminal.read(cx).is_login().then(|| self.login_bar(terminal.clone(), cx));
        div()
            .flex()
            .flex_col()
            .size_full()
            .children(bar)
            .child(div().flex_1().min_h_0().child(view))
            .into_any_element()
    }
}

impl Render for TerminalPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = self.body(cx);
        div()
            .size_full()
            .bg(tokens(cx).bg)
            // Elsewhere ctrl-w belongs to the shell, which the terminal view sees to.
            .when(cfg!(target_os = "macos"), |d| {
                d.on_action(cx.listener(|this, _: &CloseTab, window, cx| this.close_shown(window, cx)))
            })
            .child(body)
    }
}

/// What a tab menu entry closes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Close {
    One,
    Others,
    Left,
    Right,
    All,
}

/// The tabs `what` closes, chosen on tab `at` of `len`.
pub(crate) fn closing(len: usize, at: usize, what: Close) -> Vec<usize> {
    let tabs = 0..len;
    match what {
        Close::One => tabs.filter(|i| *i == at).collect(),
        Close::Others => tabs.filter(|i| *i != at).collect(),
        Close::Left => tabs.filter(|i| *i < at).collect(),
        Close::Right => tabs.filter(|i| *i > at).collect(),
        Close::All => tabs.collect(),
    }
}

#[derive(Clone, PartialEq)]
struct Tab {
    terminal: Entity<Terminal>,
    label: SharedString,
    is_run: bool,
    running: bool,
    ended: bool,
    active: bool,
}

struct Renaming {
    terminal: Entity<Terminal>,
    input: Entity<InputState>,
    _subscription: Subscription,
}

pub struct TerminalTabs {
    frame: Entity<Frame>,
    panel: WeakEntity<TerminalPanel>,
    folder: Option<String>,
    tabs: Vec<Tab>,
    renaming: Option<Renaming>,
    scroll: ScrollHandle,
    #[cfg(test)]
    pub renders: usize,
    _subscriptions: [Subscription; 2],
}

impl TerminalTabs {
    fn new(frame: Entity<Frame>, panel: WeakEntity<TerminalPanel>, cx: &mut Context<Self>) -> Self {
        let terminals = frame.read(cx).terminals.clone();
        let _subscriptions = [
            cx.observe(&frame, |this, _, cx| this.refresh(cx)),
            cx.observe(&terminals, |this, _, cx| this.refresh(cx)),
        ];
        let mut this = Self {
            frame,
            panel,
            folder: None,
            tabs: Vec::new(),
            renaming: None,
            scroll: ScrollHandle::new(),
            #[cfg(test)]
            renders: 0,
            _subscriptions,
        };
        this.refresh(cx);
        this
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let folder = frame.store.read(cx).state.workspace.clone();
        let terminals = frame.terminals.read(cx);
        let active = folder.as_ref().and_then(|folder| terminals.active(folder));
        let tabs = folder.as_ref().map_or(&[][..], |folder| terminals.tabs(folder)).iter().map(|terminal| {
            let state = terminal.read(cx);
            Tab {
                terminal: terminal.clone(),
                label: state.label().into(),
                is_run: state.is_run(),
                running: matches!(state.status, Status::Starting | Status::Running),
                ended: state.status == Status::Ended,
                active: active == Some(terminal),
            }
        });
        let tabs: Vec<Tab> = tabs.collect();
        if folder == self.folder && tabs == self.tabs {
            return;
        }
        let place = |tabs: &[Tab]| tabs.iter().position(|tab| tab.active).map(|at| (at, tabs.len()));
        if let Some((at, _)) = place(&tabs).filter(|now| Some(*now) != place(&self.tabs)) {
            self.scroll.scroll_to_item(at);
        }
        if self.renaming.as_ref().is_some_and(|renaming| !tabs.iter().any(|tab| tab.terminal == renaming.terminal)) {
            self.renaming = None;
        }
        (self.folder, self.tabs) = (folder, tabs);
        cx.notify();
    }

    /// Later, so that a closing menu or dialog doesn't take the focus back.
    fn focus_terminal(&self, window: &mut Window, cx: &mut App) {
        let panel = self.panel.clone();
        window.defer(cx, move |window, cx| {
            let _ = panel.update(cx, |panel, cx| panel.focus(window, cx));
        });
    }

    fn select(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else { return };
        let terminals = self.frame.read(cx).terminals.clone();
        terminals.update(cx, |terminals, cx| terminals.select(&folder, at, cx));
        self.focus_terminal(window, cx);
    }

    /// Closes what was chosen on tab `at`, asking first if that ends several running shells.
    fn close(&mut self, at: usize, what: Close, window: &mut Window, cx: &mut Context<Self>) {
        let doomed: Vec<_> =
            closing(self.tabs.len(), at, what).into_iter().map(|i| self.tabs[i].terminal.clone()).collect();
        let running = doomed.iter().filter(|terminal| terminal.read(cx).status != Status::Ended).count();
        if what == Close::One || running < 2 {
            return self.close_now(&doomed, window, cx);
        }
        let tabs = cx.weak_entity();
        window.open_alert_dialog(cx, move |dialog, _, _| {
            let (tabs, doomed) = (tabs.clone(), doomed.clone());
            dialog
                .centered()
                .title("터미널 닫기")
                .description(format!("실행 중인 터미널 {running}개를 닫을까요?"))
                .confirm()
                .ok_text("닫기")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("취소")
                .on_ok(move |_, window, cx| {
                    let _ = tabs.update(cx, |tabs, cx| tabs.close_now(&doomed, window, cx));
                    true
                })
        });
    }

    fn close_now(&mut self, doomed: &[Entity<Terminal>], window: &mut Window, cx: &mut Context<Self>) {
        let terminals = self.frame.read(cx).terminals.clone();
        terminals.update(cx, |terminals, cx| {
            for terminal in doomed {
                terminals.close_tab(terminal, cx);
            }
        });
        self.focus_terminal(window, cx);
    }

    /// Whether a tab's name is being typed.
    pub fn is_renaming(&self) -> bool {
        self.renaming.is_some()
    }

    #[cfg(test)]
    pub fn rename_input(&self) -> Option<Entity<InputState>> {
        self.renaming.as_ref().map(|renaming| renaming.input.clone())
    }

    #[cfg(test)]
    pub fn close_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(0, Close::All, window, cx);
    }

    fn rename(&mut self, terminal: Entity<Terminal>, window: &mut Window, cx: &mut Context<Self>) {
        let label = terminal.read(cx).label();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(label));
        let _subscription = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            // Enter that only finishes a Korean syllable is not meant for us.
            InputEvent::PressEnter { .. } if !input.read(cx).is_composing() => {
                this.finish_rename(true, cx);
                this.focus_terminal(window, cx);
            }
            InputEvent::Blur => this.finish_rename(true, cx),
            _ => {}
        });
        let focused = input.clone();
        window.defer(cx, move |window, cx| {
            focused.update(cx, |input, cx| {
                input.focus(window, cx);
                input.select_all(window, cx);
            });
        });
        self.renaming = Some(Renaming { terminal, input, _subscription });
        cx.notify();
    }

    fn finish_rename(&mut self, keep: bool, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else { return };
        if keep {
            let name = renaming.input.read(cx).value();
            let terminals = self.frame.read(cx).terminals.clone();
            terminals.update(cx, |terminals, cx| terminals.rename(&renaming.terminal, &name, cx));
        }
        cx.notify();
    }

    fn tab(&self, at: usize, tab: &Tab, cx: &mut Context<Self>) -> AnyElement {
        let t = tokens(cx);
        let base = div()
            .id(("terminal-tab", tab.terminal.entity_id()))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .h(px(24.))
            .pr(px(4.))
            .rounded(px(7.))
            .text_size(text(12.))
            .text_color(t.muted)
            .when(tab.active, |d| d.bg(t.surface_2).text_color(t.text));
        if let Some(renaming) = self.renaming.as_ref().filter(|renaming| renaming.terminal == tab.terminal) {
            let input = renaming.input.clone();
            return base
                .pl(px(3.))
                .capture_action(cx.listener(move |this, _: &input::Escape, window, cx| {
                    // While composing, Escape is for the input method.
                    if !input.read(cx).is_composing() {
                        cx.stop_propagation();
                        this.finish_rename(false, cx);
                        this.focus_terminal(window, cx);
                    }
                }))
                .child(div().w(px(104.)).child(Input::new(&renaming.input).xsmall()))
                .into_any_element();
        }
        let group = SharedString::from(format!("terminal-tab-{at}"));
        let tabs = cx.entity();
        let terminal = tab.terminal.clone();
        let len = self.tabs.len();
        let status_tip = if tab.is_run {
            if tab.running {
                Some("실행 중")
            } else if tab.ended {
                Some("실행이 끝났어요")
            } else {
                None
            }
        } else if tab.ended {
            Some("셸이 종료됐어요")
        } else {
            None
        };
        base.group(group.clone())
            .debug_selector(|| group.to_string())
            .role(accesskit::Role::Tab)
            .aria_selected(tab.active)
            .aria_label(tab.label.clone())
            .pl(px(10.))
            .cursor_pointer()
            .when(!tab.active, |d| d.hover(|style| style.text_color(t.text_2)))
            .when_some(status_tip, |d, note| d.tooltip(tip(note)))
            .on_click(cx.listener(move |this, _, window, cx| this.select(at, window, cx)))
            .on_aux_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                if event.is_middle_click() {
                    this.close(at, Close::One, window, cx);
                }
            }))
            .when(tab.is_run && tab.running, |d| {
                d.child(
                    div()
                        .debug_selector(|| format!("running-{group}"))
                        .flex_none()
                        .size(px(6.))
                        .mr(px(4.))
                        .rounded_full()
                        .bg(t.ok),
                )
            })
            .child(
                div()
                    .max_w(px(160.))
                    .truncate()
                    .when(tab.ended, |d| d.text_color(t.muted).opacity(0.7))
                    .child(tab.label.clone()),
            )
            .child(
                div()
                    .id("close")
                    .debug_selector(|| format!("close-{group}"))
                    .aria_label(format!("{} 닫기", tab.label))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .size(px(18.))
                    .rounded(px(5.))
                    .text_color(t.muted)
                    .when(!tab.active, |d| d.invisible().group_hover(group.clone(), |style| style.visible()))
                    .hover(|style| style.bg(t.hover).text_color(t.text))
                    .tooltip(tip("닫기"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.close(at, Close::One, window, cx);
                    }))
                    .child(Icon::new(IconName::Close).size(px(12.))),
            )
            .context_menu(move |menu, _, _| tab_menu(menu, &tabs, &terminal, at, len))
            .occlude(true)
            .into_any_element()
    }
}

fn tab_menu(menu: PopupMenu, tabs: &Entity<TerminalTabs>, terminal: &Entity<Terminal>, at: usize, len: usize) -> PopupMenu {
    let entries = [
        ("닫기", Close::One),
        ("다른 터미널 모두 닫기", Close::Others),
        ("왼쪽 닫기", Close::Left),
        ("오른쪽 닫기", Close::Right),
        ("모두 닫기", Close::All),
    ];
    let menu = entries.into_iter().fold(menu, |menu, (label, what)| {
        let tabs = tabs.clone();
        let item = PopupMenuItem::new(label).disabled(closing(len, at, what).is_empty());
        menu.item(item.on_click(move |_, window, cx| tabs.update(cx, |tabs, cx| tabs.close(at, what, window, cx))))
    });
    let (tabs, renamed, cleared) = (tabs.clone(), terminal.clone(), terminal.clone());
    menu.separator()
        .item(PopupMenuItem::new("이름 바꾸기…").on_click(move |_, window, cx| {
            tabs.update(cx, |tabs, cx| tabs.rename(renamed.clone(), window, cx));
        }))
        .item(PopupMenuItem::new("지우기").on_click(move |_, _, cx| cleared.update(cx, Terminal::clear)))
}

impl Render for TerminalTabs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let pills: Vec<_> = self.tabs.clone().iter().enumerate().map(|(at, tab)| self.tab(at, tab, cx)).collect();
        let add = icon_button("new-terminal", IconName::Plus, 14., 24., cx)
            .rounded(px(5.))
            .ml(px(6.))
            .cursor_pointer()
            .named("새 터미널")
            .on_click(cx.listener(|this, _, window, cx| {
                this.frame.update(cx, Frame::new_terminal);
                this.focus_terminal(window, cx);
            }));
        div()
            .debug_selector(|| "terminal-tabs".into())
            .flex()
            .size_full()
            .items_center()
            .px(px(8.))
            .bg(tokens(cx).bg)
            .child(
                div()
                    .id("terminal-tabs")
                    .flex()
                    .h_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&self.scroll)
                    .children(pills),
            )
            .child(add)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::prelude::v1::test;

    #[test]
    fn each_menu_entry_closes_its_tabs() {
        let all = |at| [Close::One, Close::Others, Close::Left, Close::Right, Close::All].map(|what| closing(3, at, what));
        assert_eq!(all(0), [vec![0], vec![1, 2], vec![], vec![1, 2], vec![0, 1, 2]]);
        assert_eq!(all(1), [vec![1], vec![0, 2], vec![0], vec![2], vec![0, 1, 2]]);
        assert!(closing(1, 0, Close::Others).is_empty());
    }

    #[test]
    fn the_panel_leaves_room_for_the_conversation() {
        assert_eq!(clamp_height(px(260.), px(700.)), px(260.));
        assert_eq!(clamp_height(px(20.), px(700.)), MIN_HEIGHT);
        assert_eq!(clamp_height(px(900.), px(700.)), px(700.) - CONTENT_MIN - GAP);
        assert_eq!(clamp_height(px(260.), px(200.)), MIN_HEIGHT);
    }
}
