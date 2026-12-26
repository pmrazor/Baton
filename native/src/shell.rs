//! The window: title bar, left bar, side bar, tabs, and the active conversation or document.
//!
//! [`Frame`] holds what the parts share. The parts are cached views that redraw on their own, so
//! streamed text only redraws the conversation.

use std::{cell::{Cell, RefCell}, collections::{HashMap, HashSet}, process::exit, rc::Rc};

use baton_bridge::{Backend, LoginRequest, Updater};
use baton_ext::page::Tone;
use baton_model::{AgentInfo, AuthPrompt, DEFAULT_PROFILE, installed_agents};
use gpui::{prelude::*, *};
use gpui_component::{
    Root, TitleBar, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogId,
    input::{Input, InputState},
    notification::Notification,
};
use gpui_kit_assets::IconName;
use serde_json::Value;

use crate::{
    chat_pane::ChatPane,
    code::{Code, CodeEvent, DocKind, is_within},
    code_view::{CodeView, DocPane},
    edition,
    ext_host::{ExtDialogKind, ExtDialogRequest, ExtHostEvent, PageKey},
    ext_view::{self, ExtView},
    extension_page::ExtensionPage,
    extensions_panel::{self, ExtensionsView},
    file_tree::FileTree,
    git_panel::GitPanel,
    history_panel::HistoryPanel,
    import_dialog,
    import_offer,
    move_in,
    notify,
    panes::{Axis, DragLimits, GroupId, Kind, Rect, SplitPath, Zone},
    prefs::Prefs,
    panel_views::{HEAD_HEIGHT, PanelHead, PanelPage},
    search_panel::SearchPanel,
    shell_demo,
    shell_frame::{DOCK_WINDOW, ExtViewId, FocusSide, Frame, PanelTab, Problem, RunAction, SIDE_MAX, SIDE_MIN, SIDE_WIDTH, SideView},
    shell_menu::{self, ShellAssets},
    shell_rail::{self, Rail},
    shell_saved::{self, Writer},
    shell_strip::TabStrip,
    shell_title::{self, TRAFFIC_LIGHTS, Title},
    store::Store,
    terminal_panel::{CONTENT_MIN, DEFAULT_HEIGHT, GAP, MIN_HEIGHT, TABS_HEIGHT, TerminalPanel, clamp_height},
    terminals::TerminalsEvent,
    theme::{self, text, tokens},
    toast,
    update,
};

#[path = "shell_panes.rs"]
mod panes;
use panes::PaneBody;

/// What the content column keeps when the side bar gets wide.
const CONTENT_MIN_WIDTH: Pixels = px(360.);

/// The width shown for the wanted one, in a row of the side bar and the content this wide.
fn clamp_side(wanted: Pixels, row: Pixels) -> Pixels {
    wanted.min(row - CONTENT_MIN_WIDTH - GAP).clamp(SIDE_MIN, SIDE_MAX)
}

#[derive(Clone, Debug)]
enum ResizeDrag {
    /// Above the bottom panel: panel height + pointer y.
    Panel(Pixels),
    /// Right of the side bar: side width - pointer x.
    Side(Pixels),
    /// Between two children of a split pane.
    Pane {
        split: SplitPath,
        index: usize,
        axis: Axis,
        start: Point<Pixels>,
        limits: DragLimits,
    },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Splitter {
    /// Above the bottom panel.
    Panel,
    /// Right of the side bar.
    Side,
}

/// Top-level state of the window's content area.
#[derive(Clone, Debug, PartialEq)]
enum WindowMode {
    /// The agents aren't known yet; showing "nothing installed" would be wrong.
    Starting,
    NoAgent,
    NoFolder {
        /// The shipping app has something to import from.
        can_import: bool,
    },
    /// A folder is selected and split panes (or a single card) are shown.
    Panes,
}

/// Faint app logo shown in empty cards.
pub(super) fn empty_logo(cx: &App) -> Svg {
    svg().path(shell_menu::LOGO).size(px(144.)).text_color(tokens(cx).muted).opacity(0.18)
}

/// Empty state for no open conversation, shared by the content card and the right dock.
pub(super) fn no_chat_view(frame: Entity<Frame>, cx: &App) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .p(px(24.))
        .text_center()
        .line_height(relative(1.6))
        .child(empty_logo(cx))
        .child(
            Button::new("first-chat")
                .debug_selector(|| "first-chat".into())
                .primary()
                .icon(IconName::Plus)
                .label("새 대화")
                .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.new_chat(None, cx))),
        )
        .into_any_element()
}

struct Shell {
    frame: Entity<Frame>,
    title: Entity<Title>,
    rail: Entity<Rail>,
    /// One cached tab strip per leaf group, plus `None` for the collapsed single-card strip.
    strips: HashMap<Option<GroupId>, Entity<TabStrip>>,
    /// Light per-group views over the single [`CodeView`], plus `None` for the collapsed card.
    doc_panes: HashMap<Option<GroupId>, Entity<DocPane>>,
    /// In the place of a [`DocPane`] where an extension's page is shown.
    extension_pages: HashMap<Option<GroupId>, Entity<ExtensionPage>>,
    /// In the place of a [`DocPane`] where a code extension's tab view is shown.
    ext_views: HashMap<Option<GroupId>, Entity<ExtView>>,
    /// Focus handle and `on_focus_in` subscription per group slot.
    group_focus: HashMap<Option<GroupId>, (FocusHandle, Subscription)>,
    /// What each group slot currently shows, to avoid unnecessary shell redraws.
    pane_bodies: HashMap<Option<GroupId>, PaneBody>,
    collapsed: bool,
    active_group: Option<GroupId>,
    pane_groups: Vec<GroupId>,
    /// Active drag-over drop zone highlight, if any.
    drop_preview: Option<(GroupId, Zone)>,
    panel_head: Entity<PanelHead>,
    /// The body of the panel's 터미널 tab and that of the others.
    panel: Entity<TerminalPanel>,
    page: Entity<PanelPage>,
    panel_open: bool,
    panel_tab: PanelTab,
    code: Entity<CodeView>,
    files: Entity<FileTree>,
    search: Entity<SearchPanel>,
    git: Entity<GitPanel>,
    history: Entity<HistoryPanel>,
    extensions: Entity<ExtensionsView>,
    /// Active extension view in the side bar, created lazily when shown.
    ext_side: Option<(ExtViewId, Entity<ExtView>)>,
    side: Option<SideView>,
    /// Active splitter drag (panel, side bar, or pane divider).
    resizing: Option<ResizeDrag>,
    /// Where the content column (panes + panel) was last drawn.
    column: Rc<Cell<Bounds<Pixels>>>,
    /// Where the side bar and content column were last drawn.
    row: Rc<Cell<Bounds<Pixels>>>,
    /// Where the panes area was last drawn.
    panes_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// The panes area size used during the last `render`.
    last_rendered_panes: Rc<Cell<Size<Pixels>>>,
    /// Local body rectangles per group inside `panes_bounds`, for drop-zone hit testing.
    group_body_rects: Rc<RefCell<HashMap<GroupId, Rect>>>,
    /// One per tab shown so far, so that going back to it is instant.
    panes: HashMap<String, Entity<ChatPane>>,
    mode: WindowMode,
    auth: Option<(AuthPrompt, DialogId)>,
    ext_dialog: Option<(u64, DialogId)>,
    _subscriptions: [Subscription; 14],
}

impl Shell {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::new_with(frame, crate::shell_menus::has_menu_bar(), window, cx)
    }

    fn new_with(frame: Entity<Frame>, show_menu_bar: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let wide = window.viewport_size().width >= DOCK_WINDOW;
        frame.update(cx, |frame, cx| frame.set_wide(wide, cx));
        let terminals = frame.read(cx).terminals.clone();
        let code = frame.read(cx).code.clone();
        let history = frame.read(cx).history.clone();
        let extensions = frame.read(cx).extensions.clone();
        let ext_host = frame.read(cx).ext_host.clone();
        let updates = frame.read(cx).updates.clone();
        let import_offer = frame.read(cx).import_offer.clone();
        let closing = frame.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            closing.upgrade().is_none_or(|frame| shell_menu::may_discard(&frame, None, window, cx, |cx| cx.quit()))
        });
        let subscriptions = [
            cx.subscribe_in(&code, window, Self::on_code),
            cx.subscribe_in(&frame, window, |this, _, FocusSide(view), window, cx| this.focus_side(view, window, cx)),
            cx.observe(&ext_host, |this, _, cx| {
                if matches!(this.side, Some(SideView::Extension(_))) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&ext_host, window, Self::on_ext_host),
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() {
                    this.frame.update(cx, Frame::disk_changed);
                }
            }),
            // An extension that is being made is not looked after while nobody can see it.
            cx.observe_window_visibility(window, |this, visibility, _, cx| {
                let extensions = this.frame.read(cx).extensions.clone();
                extensions.update(cx, |extensions, cx| extensions.set_window_visible(visibility.is_visible(), cx));
            }),
            cx.subscribe_in(&terminals, window, |this, _, event, window, cx| match event {
                TerminalsEvent::LoginEnded { tab, code } => {
                    if *code == 0 {
                        this.frame.update(cx, |frame, cx| frame.finish_login(tab, cx));
                    } else {
                        let text = "로그인이 끝나지 않았어요. 터미널에서 Enter를 누르면 다시 시도해요.";
                        toast::push(window, Notification::warning(text), cx);
                    }
                }
                TerminalsEvent::RunStarted { folder } => {
                    if this.frame.read(cx).store.read(cx).state.workspace.as_deref() == Some(folder.as_str()) {
                        this.frame.update(cx, |frame, cx| frame.open_panel(PanelTab::Terminal, cx));
                    }
                }
            }),
            cx.subscribe_in(&frame, window, |this, _, action: &RunAction, window, cx| match action {
                RunAction::Run => this.code.update(cx, |code, cx| code.run_front_or_saved(window, cx)),
                RunAction::Manage => this.code.update(cx, |code, cx| code.open_manage_run_dialog(window, cx)),
            }),
            cx.observe_in(&frame, window, |this, _, window, cx| this.refresh(window, cx)),
            cx.subscribe_in(&frame, window, |_, _, Problem(message), window, cx| {
                toast::push(window, Notification::error(message.clone()), cx);
            }),
            cx.observe(&updates, |_, _, cx| cx.notify()),
            cx.observe(&import_offer, |_, _, cx| cx.notify()),
            cx.subscribe_in(&updates, window, |this, _, event, window, cx| update::on_event(&this.frame, event, window, cx)),
            cx.observe_window_bounds(window, |this, window, cx| {
                let bounds = window.window_bounds();
                let wide = window.viewport_size().width >= DOCK_WINDOW;
                this.frame.update(cx, |frame, cx| {
                    frame.window_moved(bounds, cx);
                    frame.set_wide(wide, cx);
                });
            }),
        ];
        let mut this = Self {
            title: cx.new(|cx| Title::new_with(frame.clone(), show_menu_bar, cx)),
            rail: cx.new(|cx| Rail::new(frame.clone(), cx)),
            strips: HashMap::new(),
            doc_panes: HashMap::new(),
            extension_pages: HashMap::new(),
            ext_views: HashMap::new(),
            group_focus: HashMap::new(),
            pane_bodies: HashMap::new(),
            collapsed: false,
            active_group: None,
            pane_groups: Vec::new(),
            drop_preview: None,
            panel_head: cx.new(|cx| PanelHead::new(frame.clone(), cx)),
            panel: cx.new(|cx| TerminalPanel::new(frame.clone(), cx)),
            page: cx.new(|cx| PanelPage::new(frame.clone(), cx)),
            panel_open: frame.read(cx).panel_open,
            panel_tab: frame.read(cx).panel_tab,
            code: cx.new(|cx| CodeView::with_terminals(code.clone(), terminals.clone(), window, cx)),
            files: cx.new(|cx| FileTree::new(code.clone(), Some(frame.clone()), window, cx)),
            search: cx.new(|cx| SearchPanel::new(code.clone(), window, cx)),
            git: cx.new(|cx| GitPanel::new(code.clone(), window, cx)),
            history: cx.new(|cx| HistoryPanel::new(history, code.clone(), cx)),
            extensions: cx.new(|cx| ExtensionsView::new(extensions, code, window, cx)),
            ext_side: None,
            side: frame.read(cx).side.clone(),
            resizing: None,
            column: Rc::default(),
            row: Rc::default(),
            panes_bounds: Rc::default(),
            last_rendered_panes: Rc::default(),
            group_body_rects: Rc::default(),
            frame,
            panes: HashMap::new(),
            mode: WindowMode::Starting,
            auth: None,
            ext_dialog: None,
            _subscriptions: subscriptions,
        };
        let estimated = this.estimate_panes_size(window, cx);
        this.frame.update(cx, |frame, cx| frame.set_pane_size(estimated, cx));
        this.refresh(window, cx);
        this
    }

    fn on_code(&mut self, _code: &Entity<Code>, event: &CodeEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            CodeEvent::Problem(message) => toast::push(window, Notification::error(message.clone()), cx),
            CodeEvent::Note(message) => toast::push(window, Notification::info(message.clone()), cx),
            CodeEvent::Places(places) => crate::quick_open::open_places(&self.frame, places.clone(), window, cx),
            CodeEvent::RevealInTree { .. } => self.frame.update(cx, |frame, cx| frame.reveal_side(SideView::Files, cx)),
            CodeEvent::Moved { from, to, .. } => {
                // Keep matching docs recognized as the same open document so focus stays where it is.
                for body in self.pane_bodies.values_mut() {
                    if let PaneBody::Doc(doc) = body
                        && doc.is_file()
                        && is_within(&doc.path, from)
                    {
                        doc.path = format!("{to}{}", &doc.path[from.len()..]);
                    }
                }
            }
            CodeEvent::SendToChat(snippet) => {
                let has_chat = {
                    let frame = self.frame.read(cx);
                    let store = frame.store.read(cx);
                    frame.layout().is_some_and(|l| l.last_holding(Kind::Chat).is_some())
                        || frame.tabs.shown(&store.state).is_some()
                };
                if has_chat {
                    self.frame.update(cx, Frame::show_chat);
                    crate::composer::insert_in_chat(snippet.clone(), cx);
                } else {
                    self.frame.update(cx, |_, cx| cx.emit(Problem("채팅을 먼저 열어 주세요.".into())));
                }
            }
            _ => {}
        }
    }

    fn on_ext_host(
        &mut self,
        _host: &Entity<crate::ext_host::ExtHost>,
        event: &ExtHostEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            ExtHostEvent::Toast { text, tone } => {
                let note = match tone {
                    Tone::Danger => Notification::error(text.clone()),
                    Tone::Warn => Notification::warning(text.clone()),
                    Tone::Ok => Notification::success(text.clone()),
                    _ => Notification::info(text.clone()),
                };
                toast::push(window, note, cx);
            }
            ExtHostEvent::ShowDialog(req) => self.open_ext_dialog(req.clone(), window, cx),
            ExtHostEvent::CloseDialog { request_id } => {
                if let Some((id, dialog_id)) = self.ext_dialog
                    && id == *request_id
                {
                    self.ext_dialog = None;
                    window.defer(cx, move |window, cx| window.close_dialog_by_id(dialog_id, cx));
                }
            }
            _ => {}
        }
    }

    fn open_ext_dialog(&mut self, req: ExtDialogRequest, window: &mut Window, cx: &mut Context<Self>) {
        let request_id = req.request_id;
        let ext_host = self.frame.read(cx).ext_host.clone();
        let shell = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let dialog_id = match req.kind {
                ExtDialogKind::Confirm { title, text, ok, danger } => {
                    let full_title = format!("{} · {title}", req.ext_name);
                    let ok_label = ok.unwrap_or_else(|| "확인".into());
                    let host_ok = ext_host.clone();
                    let host_close = ext_host.clone();
                    let shell_close = shell.clone();
                    window.open_alert_dialog(cx, move |dialog, _, _| {
                        let (host_ok, host_close, shell_close) = (host_ok.clone(), host_close.clone(), shell_close.clone());
                        let dialog = dialog
                            .centered()
                            .title(full_title.clone())
                            .confirm()
                            .ok_text(ok_label.clone())
                            .cancel_text("취소")
                            .when(danger, |d| d.ok_variant(ButtonVariant::Danger))
                            .on_ok(move |_, _, cx| {
                                host_ok.update(cx, |host, cx| host.answer_dialog(request_id, Ok(Value::Bool(true)), cx));
                                true
                            })
                            .on_close(move |_, _, cx| {
                                let _ = shell_close.update(cx, |shell, _| {
                                    if shell.ext_dialog.is_some_and(|(id, _)| id == request_id) {
                                        shell.ext_dialog = None;
                                    }
                                });
                                host_close.update(cx, |host, cx| host.answer_dialog(request_id, Ok(Value::Bool(false)), cx));
                            });
                        match &text {
                            Some(desc) if !desc.is_empty() => dialog.description(desc.clone()),
                            _ => dialog,
                        }
                    })
                }
                ExtDialogKind::Input { title, value, placeholder } => {
                    let full_title = format!("{} · {title}", req.ext_name);
                    let input = cx.new(|cx| {
                        let mut state = InputState::new(window, cx);
                        if let Some(placeholder) = placeholder {
                            state = state.placeholder(placeholder);
                        }
                        if let Some(value) = value {
                            state = state.default_value(value);
                        }
                        state
                    });
                    let focused = input.clone();
                    window.defer(cx, move |window, cx| {
                        focused.update(cx, |state, cx| {
                            state.focus(window, cx);
                            state.select_all(window, cx);
                        });
                    });
                    let host_ok = ext_host.clone();
                    let host_close = ext_host.clone();
                    let shell_close = shell.clone();
                    let input_ok = input.clone();
                    window.open_alert_dialog(cx, move |dialog, _, _| {
                        let (input, input_ok) = (input.clone(), input_ok.clone());
                        let (host_ok, host_close, shell_close) = (host_ok.clone(), host_close.clone(), shell_close.clone());
                        dialog
                            .centered()
                            .title(full_title.clone())
                            .description(div().pt(px(4.)).child(Input::new(&input).focus_bordered(false)))
                            .confirm()
                            .ok_text("확인")
                            .cancel_text("취소")
                            .on_ok(move |_, _, cx| {
                                let entered = input_ok.read(cx).value().to_string();
                                host_ok.update(cx, |host, cx| {
                                    host.answer_dialog(request_id, Ok(Value::String(entered)), cx);
                                });
                                true
                            })
                            .on_close(move |_, _, cx| {
                                let _ = shell_close.update(cx, |shell, _| {
                                    if shell.ext_dialog.is_some_and(|(id, _)| id == request_id) {
                                        shell.ext_dialog = None;
                                    }
                                });
                                host_close.update(cx, |host, cx| host.answer_dialog(request_id, Ok(Value::Null), cx));
                            })
                    })
                }
            };
            let _ = shell.update(cx, |shell, _| shell.ext_dialog = Some((request_id, dialog_id)));
        });
    }

    pub(super) fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused_before: Option<(Option<GroupId>, PaneBody)> = self
            .pane_bodies
            .iter()
            .find(|&(slot, _)| self.slot_has_focus(*slot, window, cx))
            .map(|(slot, body)| (*slot, body.clone()));
        let want_focus = self.frame.update(cx, |frame, _| frame.take_focus_request());

        let (mode, auth, store, panel_open, panel_tab, side, folder, visible_chats, visible_docs) = {
            let frame = self.frame.read(cx);
            let store = frame.store.read(cx);
            let state = &store.state;
            let agent_name = |id: &str| state.agents.iter().find(|a| a.id == id).map_or(id, |a| &a.name).to_owned();
            let mode = if !state.agents.is_empty() && installed_agents(&state.agents).is_empty() {
                WindowMode::NoAgent
            } else if state.workspace.is_none() {
                if state.agents.is_empty() {
                    WindowMode::Starting
                } else {
                    WindowMode::NoFolder { can_import: store.can_import }
                }
            } else {
                WindowMode::Panes
            };
            let auth = state.auth_prompt.clone().map(|prompt| {
                let agent = state.agents.iter().find(|a| a.id == prompt.agent_id).cloned();
                let profile = state.profiles.iter().find(|p| p.id == prompt.profile_id && prompt.profile_id != DEFAULT_PROFILE);
                let mut title = agent_name(&prompt.agent_id);
                if let Some(profile) = profile {
                    title = format!("{title} · {}", profile.name);
                }
                (title, agent, prompt)
            });
            (
                mode,
                auth,
                frame.store.clone(),
                frame.panel_open,
                frame.panel_tab,
                frame.side.clone(),
                state.workspace.clone(),
                frame.visible_chats(),
                frame.visible_docs(),
            )
        };

        // Follow conversation renames in existing panes and `pane_bodies` so typed text and focus stay.
        for old in self.panes.keys().cloned().collect::<Vec<_>>() {
            let new = store.read(cx).current_key(&old).to_owned();
            if new != old
                && let Some(pane) = self.panes.remove(&old)
            {
                for body in self.pane_bodies.values_mut() {
                    if matches!(body, PaneBody::Chat(k) if *k == old) {
                        *body = PaneBody::Chat(new.clone());
                    }
                }
                self.panes.insert(new, pane);
            }
        }
        {
            let frame = self.frame.read(cx);
            self.panes.retain(|key, _| frame.tabs.has(key));
        }

        let (next_collapsed, next_active, next_groups, next_bodies) = if mode == WindowMode::Panes {
            self.compute_pane_bodies(cx)
        } else {
            (false, None, Vec::new(), HashMap::new())
        };

        // Keep Store, CodeView, and ExtHost informed about every visible conversation, document, and extension view.
        let mut visible_ext_pages = HashSet::new();
        if mode == WindowMode::Panes {
            if let Some(SideView::Extension(id)) = &side {
                visible_ext_pages.insert(PageKey::side(&*id.ext, &*id.view));
            }
            for (_, doc) in &visible_docs {
                if let DocKind::ExtView { ext, view, key } = &doc.kind {
                    visible_ext_pages.insert(PageKey::tab(ext, view, key));
                }
            }
        }
        store.update(cx, |store, cx| store.set_visible(visible_chats, cx));
        self.code.update(cx, |code, cx| code.set_visible(visible_docs, window, cx));
        let ext_host = self.frame.read(cx).ext_host.clone();
        ext_host.update(cx, |host, cx| host.set_visible(visible_ext_pages, cx));

        // Keep side extension view entity up to date when an extension side view is shown.
        if let Some(SideView::Extension(id)) = &side {
            match &mut self.ext_side {
                Some((cur, view)) if cur == id => {
                    view.update(cx, |view, cx| view.set_target(id.ext.to_string(), id.view.to_string(), String::new(), cx));
                }
                _ => {
                    let frame = self.frame.clone();
                    let (ext, view_id) = (id.ext.to_string(), id.view.to_string());
                    let view = cx.new(|cx| ExtView::new(frame, ext, view_id, String::new(), false, cx));
                    self.ext_side = Some((id.clone(), view));
                }
            }
        }

        let slots: Vec<Option<GroupId>> = next_bodies.keys().copied().collect();
        self.sync_group_entities(&slots, &next_groups, window, cx);
        let docked = !next_collapsed && next_groups.len() > 1;
        for (&slot, body) in &next_bodies {
            match body {
                PaneBody::Chat(key) => self.prepare_pane(key, docked, &store, window, cx),
                PaneBody::Doc(doc) => {
                    if let Some(folder) = &folder {
                        self.prepare_doc_pane(slot, folder, doc, window, cx);
                    }
                }
                _ => {}
            }
        }

        if let Some((key, item)) = self.frame.update(cx, |frame, _| frame.take_reveal()) {
            let visible = next_bodies.values().any(|b| matches!(b, PaneBody::Chat(k) if *k == key));
            if visible && let Some(pane) = self.panes.get(&key) {
                pane.update(cx, |pane, cx| pane.reveal(&item, cx));
            }
        }

        let mode_changed = mode != self.mode;
        let layout_changed = next_collapsed != self.collapsed
            || next_groups != self.pane_groups
            || next_bodies != self.pane_bodies
            || next_active != self.active_group;

        if (panel_open, panel_tab) != (self.panel_open, self.panel_tab) {
            if panel_open != self.panel_open {
                self.resizing = None;
            }
            if !mode_changed && !want_focus {
                if panel_open && panel_tab == PanelTab::Terminal {
                    self.focus_panel(window, cx);
                } else if (!panel_open && panel_tab == PanelTab::Terminal) || self.panel_has_focus(window, cx) {
                    self.focus_active_group(window, cx);
                }
            }
            (self.panel_open, self.panel_tab) = (panel_open, panel_tab);
            cx.notify();
        }
        if side != self.side {
            self.side = side.clone();
            self.resizing = None;
            if !mode_changed && !want_focus {
                match &side {
                    Some(view) => self.focus_side(view, window, cx),
                    None => self.focus_active_group(window, cx),
                }
            }
            cx.notify();
        }
        if mode_changed || layout_changed {
            if next_groups != self.pane_groups || next_collapsed != self.collapsed {
                self.resizing = None;
                self.drop_preview = None;
            }
            self.mode = mode;
            self.collapsed = next_collapsed;
            self.active_group = next_active;
            self.pane_groups = next_groups;
            self.pane_bodies = next_bodies;
            cx.notify();
        }

        let focus_still_visible = focused_before.as_ref().is_some_and(|(old_slot, old_body)| match old_body {
            PaneBody::Chat(k) => self.pane_bodies.values().any(|b| matches!(b, PaneBody::Chat(nk) if nk == k)),
            PaneBody::Doc(d) => self.pane_bodies.values().any(|b| matches!(b, PaneBody::Doc(nd) if nd == d)),
            other => self.pane_bodies.get(old_slot) == Some(other),
        });
        let focus_lost = focused_before.is_some() && !focus_still_visible;
        let unfocused_pane = self.mode == WindowMode::Panes
            && window.focused(cx).is_none()
            && self.active_slot_body().is_some_and(|b| matches!(b, PaneBody::Chat(_) | PaneBody::Doc(_)));
        if want_focus || focus_lost || unfocused_pane {
            self.focus_active_group(window, cx);
        }
        self.show_auth(auth, store, window, cx);
    }

    fn shown_side(&self, wanted: Pixels) -> Pixels {
        clamp_side(wanted, self.row.get().size.width)
    }

    fn focus_side(&self, view: &SideView, window: &mut Window, cx: &mut Context<Self>) {
        let (files, search, git, history) =
            (self.files.clone(), self.search.clone(), self.git.clone(), self.history.clone());
        let extensions = self.extensions.clone();
        let ext_side = self.ext_side.as_ref().map(|(_, v)| v.clone());
        let view = view.clone();
        window.defer(cx, move |window, cx| match view {
            SideView::Files => files.update(cx, |files, cx| files.focus(window, cx)),
            SideView::Search => search.update(cx, |search, cx| search.focus(window, cx)),
            SideView::Git => git.update(cx, |git, cx| git.focus(window, cx)),
            SideView::History => history.update(cx, |history, cx| history.focus(window, cx)),
            SideView::Extensions => extensions.update(cx, |extensions, cx| extensions.focus(window, cx)),
            SideView::Extension(_) => {
                if let Some(view) = ext_side {
                    view.update(cx, |view, cx| view.focus(window, cx));
                }
            }
        });
    }

    /// Whether the keys go to something in the panel that is about to be hidden.
    fn panel_has_focus(&self, window: &Window, cx: &App) -> bool {
        let panel = self.panel.read(cx);
        panel.has_focus(window, cx) || panel.tabs().read(cx).is_renaming() || self.page.read(cx).has_focus(window)
    }

    fn focus_panel(&self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.panel.clone();
        window.defer(cx, move |window, cx| panel.update(cx, |panel, cx| panel.focus(window, cx)));
    }

    /// Opens, replaces or closes the login dialog. `auth` holds its title and the agent.
    fn show_auth(
        &mut self,
        auth: Option<(String, Option<AgentInfo>, AuthPrompt)>,
        store: Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if auth.as_ref().map(|(_, _, prompt)| prompt) == self.auth.as_ref().map(|(prompt, _)| prompt) {
            return;
        }
        let old = self.auth.take();
        let Some((title, agent, prompt)) = auth else {
            if let Some((_, dialog)) = old {
                window.close_dialog_by_id(dialog, cx);
            }
            return;
        };
        let view = auth_view(&prompt, agent.as_ref());
        let actions = AuthActions {
            login_title: format!("{} 로그인", agent.map_or_else(|| prompt.agent_id.clone(), |agent| agent.name)),
            agent_id: prompt.agent_id.clone(),
            profile_id: prompt.profile_id.clone(),
            store,
            frame: self.frame.clone(),
            panel: self.panel.clone(),
        };
        let shell = cx.weak_entity();
        // The dialog opens later: this may run while the window's root is being built or updated.
        window.defer(cx, move |window, cx| {
            if let Some((_, dialog)) = old {
                window.close_dialog_by_id(dialog, cx);
            }
            let dialog = window.open_alert_dialog(cx, move |dialog, _, cx| {
                let store = actions.store.clone();
                let muted = tokens(cx).muted;
                let note = (!view.note.is_empty()).then(|| div().text_color(muted).child(view.note.clone()));
                dialog
                    .centered()
                    .title(title.clone())
                    .description(div().flex().flex_col().gap(px(8.)).child(view.message.clone()).children(note))
                    .footer(actions.buttons(&view))
                    .on_close(move |_, _, cx| store.update(cx, |store, cx| store.dismiss_auth(cx)))
            });
            let _ = shell.update(cx, |shell, _| shell.auth = Some((prompt, dialog)));
        });
    }

    fn grab_splitter(&mut self, splitter: Splitter, event: &MouseDownEvent, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let frame = self.frame.read(cx);
        let (height, side) = (frame.panel_height, frame.side_width);
        self.resizing = match splitter {
            _ if event.click_count == 2 => {
                self.frame.update(cx, |frame, cx| match splitter {
                    Splitter::Panel => frame.set_panel_height(DEFAULT_HEIGHT, cx),
                    Splitter::Side => frame.set_side_width(SIDE_WIDTH, cx),
                });
                None
            }
            Splitter::Panel => Some(ResizeDrag::Panel(clamp_height(height, self.column.get().size.height) + event.position.y)),
            Splitter::Side => Some(ResizeDrag::Side(self.shown_side(side) - event.position.x)),
        };
        cx.notify();
    }

    fn drag_splitter(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = self.resizing.clone() else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.drop_splitter(cx);
        }
        let frame = self.frame.read(cx);
        match drag {
            ResizeDrag::Panel(grab) => {
                let height = clamp_height(grab - event.position.y, self.column.get().size.height);
                if height != frame.panel_height {
                    self.frame.update(cx, |frame, cx| frame.set_panel_height(height, cx));
                    cx.notify();
                }
            }
            ResizeDrag::Side(grab) => {
                let width = self.shown_side(grab + event.position.x);
                if width != frame.side_width {
                    self.frame.update(cx, |frame, cx| frame.set_side_width(width, cx));
                    cx.notify();
                }
            }
            ResizeDrag::Pane { split, index, axis, start, limits } => {
                let delta_px = match axis {
                    Axis::Row => f32::from(event.position.x - start.x),
                    Axis::Column => f32::from(event.position.y - start.y),
                };
                let delta_share = delta_px / limits.px_per_weight;
                let changed = self
                    .frame
                    .update(cx, |frame, cx| frame.resize_pane(&split, index, limits, delta_share, cx));
                if changed {
                    cx.notify();
                }
            }
        }
    }

    fn drop_splitter(&mut self, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            cx.notify();
        }
    }

    /// The panel's card with the splitter over the gap above it.
    fn lower_card(&self, card: Div, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let splitter = div()
            .id("panel-splitter")
            .debug_selector(|| "panel-splitter".into())
            .absolute()
            .left_0()
            .right_0()
            .top(-GAP / 2. - px(3.))
            .h(px(6.))
            .occlude()
            .cursor_row_resize()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event, _, cx| this.grab_splitter(Splitter::Panel, event, cx)));
        let row = |height: Pixels| {
            let mut style = StyleRefinement::default().flex_none();
            (style.size.width, style.size.height) = (Some(relative(1.).into()), Some(height.into()));
            style
        };
        let terminals = (self.panel_tab == PanelTab::Terminal).then(|| self.panel.read(cx).tabs().clone());
        let body: AnyView = if terminals.is_some() { self.panel.clone().into() } else { self.page.clone().into() };
        // Flexbox keeps the wanted height within what the conversation leaves.
        div()
            .debug_selector(|| "terminal-panel".into())
            .relative()
            .flex()
            .flex_col()
            .h(self.frame.read(cx).panel_height)
            .min_h(MIN_HEIGHT)
            .child(
                card.flex_1()
                    .min_h_0()
                    .child(self.panel_head.clone().cached(row(HEAD_HEIGHT)))
                    .children(terminals.map(|tabs| tabs.cached(row(TABS_HEIGHT))))
                    .child(div().flex_1().min_h_0().child(body.cached(StyleRefinement::default().size_full()))),
            )
            .child(splitter)
    }

    /// The side bar's card with the splitter over the gap right of it.
    fn side_card(&self, view: &SideView, card: Div, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let splitter = div()
            .id("side-splitter")
            .debug_selector(|| "side-splitter".into())
            .absolute()
            .top_0()
            .bottom_0()
            .right(-GAP / 2. - px(3.))
            .w(px(6.))
            .occlude()
            .cursor_col_resize()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event, _, cx| this.grab_splitter(Splitter::Side, event, cx)));
        let shown: Option<AnyView> = match view {
            SideView::Files => Some(self.files.clone().into()),
            SideView::Search => Some(self.search.clone().into()),
            SideView::Git => Some(self.git.clone().into()),
            SideView::History => Some(self.history.clone().into()),
            SideView::Extensions => Some(self.extensions.clone().into()),
            SideView::Extension(id) => self
                .ext_side
                .as_ref()
                .filter(|(cur, _)| cur == id)
                .map(|(_, v)| v.clone().into()),
        };
        let t = tokens(cx);
        let title: SharedString = match view {
            SideView::Files => "익스플로러".into(),
            SideView::Search => "찾기".into(),
            SideView::Git => "깃".into(),
            SideView::History => "히스토리".into(),
            SideView::Extensions => "확장".into(),
            SideView::Extension(id) => self
                .frame
                .read(cx)
                .ext_host
                .read(cx)
                .view_spec(&id.ext, &id.view)
                .map_or_else(|| id.view.to_string(), |s| s.title.clone())
                .into(),
        };
        let head_right = match view {
            SideView::Extensions => Some(extensions_panel::head_buttons(&self.frame, cx)),
            SideView::Extension(id) => Some(ext_view::head_buttons(&self.frame, &id.ext, &id.view, cx)),
            _ => None,
        };
        // Lines up with the tabs beside it, like `.pro-pane-head`.
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(30.))
            .pl(px(12.))
            .pr(px(8.))
            .border_b_1()
            .border_color(t.border)
            .bg(t.sidebar)
            .text_size(text(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_2)
            .child(div().flex_1().min_w_0().truncate().child(title))
            .children(head_right);
        let view = div()
            .flex_1()
            .min_h_0()
            .children(shown.map(|shown| shown.cached(StyleRefinement::default().size_full())));
        // Flexbox keeps the wanted width within what the content leaves.
        div()
            .debug_selector(|| "side-bar".into())
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .w(self.frame.read(cx).side_width)
            .min_w(SIDE_MIN)
            .child(card.flex().flex_col().flex_1().min_h_0().child(head).child(view))
            .child(splitter)
    }

    /// Measures the area a splitter divides and follows the splitter. Not a GPUI drag, which would
    /// redraw every view.
    fn splitter_tracker(&self, splitter: Splitter, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (area, cursor, resizing) = match splitter {
            Splitter::Panel => (
                self.column.clone(),
                CursorStyle::ResizeRow,
                matches!(self.resizing, Some(ResizeDrag::Panel(_))),
            ),
            Splitter::Side => (
                self.row.clone(),
                CursorStyle::ResizeColumn,
                matches!(self.resizing, Some(ResizeDrag::Side(_))),
            ),
        };
        let shell = cx.entity();
        canvas(
            move |bounds, _, _| area.set(bounds),
            move |_, _, window, _| {
                if !resizing {
                    return;
                }
                window.set_window_cursor_style(cursor);
                let moved = shell.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |shell, cx| shell.drag_splitter(event, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        shell.update(cx, Shell::drop_splitter);
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    /// Follows a dragged pane divider in capture phase without redrawing unrelated views.
    fn pane_divider_tracker(&self, axis: Axis, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let cursor = match axis {
            Axis::Row => CursorStyle::ResizeColumn,
            Axis::Column => CursorStyle::ResizeRow,
        };
        let shell = cx.entity();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                window.set_window_cursor_style(cursor);
                let moved = shell.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        moved.update(cx, |shell, cx| shell.drag_splitter(event, cx));
                    }
                });
                window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        shell.update(cx, Shell::drop_splitter);
                    }
                });
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full()
    }

    fn blocked_content(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = tokens(cx).muted;
        let frame = self.frame.clone();
        let middle = || {
            let column = div().flex().flex_col().size_full().items_center().justify_center();
            column.gap(px(4.)).p(px(24.)).text_center().line_height(relative(1.6))
        };
        let welcome = |title: &'static str, text: &'static str| {
            middle()
                .child(div().text_size(crate::theme::text(24.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(muted).child(text))
        };
        match &self.mode {
            WindowMode::Starting | WindowMode::Panes => div().into_any_element(),
            WindowMode::NoAgent => welcome(
                "에이전트를 하나 설치해 주세요",
                "Baton은 이 컴퓨터에 설치된 코딩 에이전트와 대화해요. 아직 찾은 에이전트가 없어요.",
            )
            .child(div().text_color(muted).child("설치한 다음 Baton을 다시 열어 주세요."))
            .into_any_element(),
            &WindowMode::NoFolder { can_import } => welcome(
                "작업할 폴더를 열어 주세요",
                "에이전트는 선택한 워크스페이스 안에서 파일을 읽고 수정해요.",
            )
            .child(
                Button::new("open-folder")
                    .primary()
                    .mt(px(14.))
                    .icon(IconName::FolderPlus)
                    .label("폴더 열기")
                    .on_click({
                        let frame = frame.clone();
                        move |_, _, cx| frame.update(cx, Frame::pick_folder)
                    }),
            )
            .when(can_import, |column| {
                column.child(
                    Button::new("open-import")
                        .debug_selector(|| "open-import".into())
                        .mt(px(4.))
                        .label("기존 Baton에서 가져오기")
                        .on_click(move |_, window, cx| import_dialog::open(&frame, window, cx)),
                )
            })
            .into_any_element(),
        }
    }
}

/// What the login dialog shows.
#[derive(Clone, Debug, PartialEq)]
struct AuthView {
    message: String,
    /// Muted text under it.
    note: String,
    logins: Vec<LoginChoice>,
    /// Not for other failures, such as a missing folder, which only say what happened.
    retry: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct LoginChoice {
    label: String,
    tip: Option<String>,
    args: Option<Vec<String>>,
}

/// Follows `AuthBanner` of the React app.
fn auth_view(prompt: &AuthPrompt, agent: Option<&AgentInfo>) -> AuthView {
    let message = prompt.message.clone();
    let mut view = AuthView { message, note: String::new(), logins: Vec::new(), retry: false };
    // The same prompt also reports other failures.
    if prompt.methods.is_empty() && !prompt.message.contains("로그인") {
        return view;
    }
    view.retry = true;
    let terminal = prompt.methods.iter().filter(|method| method.method_type.as_deref() == Some("terminal"));
    view.logins = terminal
        .filter_map(|method| {
            let args = Some(method.args.clone()?);
            Some(LoginChoice { label: format!("{} 로그인", method.name), tip: method.description.clone(), args })
        })
        .collect();
    if let Some(agent) = agent.filter(|_| view.logins.is_empty()) {
        if agent.can_login {
            view.logins.push(LoginChoice { label: "로그인".into(), tip: None, args: None });
            view.note = agent.login_note.clone();
        } else {
            view.note = agent.login_hint.clone();
        }
    }
    view
}

/// What the dialog's buttons act on.
struct AuthActions {
    agent_id: String,
    profile_id: String,
    /// The label of the login's terminal tab.
    login_title: String,
    store: Entity<Store>,
    frame: Entity<Frame>,
    panel: Entity<TerminalPanel>,
}

impl AuthActions {
    /// Each button closes the dialog first: that gives the focus back, which must not come last.
    fn buttons(&self, view: &AuthView) -> Div {
        let logins = view.logins.iter().enumerate().map(|(i, choice)| {
            let login = LoginRequest {
                agent_id: self.agent_id.clone(),
                profile_id: self.profile_id.clone(),
                args: choice.args.clone(),
            };
            let (store, frame, panel) = (self.store.clone(), self.frame.clone(), self.panel.clone());
            let title = self.login_title.clone();
            Button::new(("auth-login", i))
                .debug_selector(move || format!("auth-login-{i}"))
                .label(choice.label.clone())
                .when_some(choice.tip.clone(), |button, tip| button.tooltip(tip))
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    store.update(cx, |store, cx| store.dismiss_auth(cx));
                    frame.update(cx, |frame, cx| frame.login(login.clone(), title.clone(), cx));
                    let panel = panel.clone();
                    window.defer(cx, move |window, cx| panel.update(cx, |panel, cx| panel.focus(window, cx)));
                })
        });
        let retry = view.retry.then(|| {
            let (frame, agent, profile) = (self.frame.clone(), self.agent_id.clone(), self.profile_id.clone());
            Button::new("auth-retry")
                .debug_selector(|| "auth-retry".into())
                .primary()
                .label("다시 시도")
                .on_click(move |_, window, cx| {
                    window.close_dialog(cx);
                    frame.update(cx, |frame, cx| frame.retry(agent.clone(), profile.clone(), cx));
                })
        });
        let store = self.store.clone();
        let close = Button::new("auth-close").debug_selector(|| "auth-close".into()).label("닫기").on_click(
            move |_, window, cx| {
                window.close_dialog(cx);
                store.update(cx, |store, cx| store.dismiss_auth(cx));
            },
        );
        div().flex().flex_wrap().justify_end().gap(px(8.)).children(logins).children(retry).child(close)
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let blocked = self.mode != WindowMode::Panes;
        let part = |width: Length, height: Length| {
            let mut style = StyleRefinement::default().flex_none();
            (style.size.width, style.size.height) = (Some(width), Some(height));
            style
        };
        let full = Length::from(relative(1.));
        let card = || div().flex().flex_col().border_1().border_color(t.border).rounded(px(10.)).overflow_hidden();
        let panel = !blocked && self.panel_open;
        // The extensions need no folder.
        let folderless = self.mode != WindowMode::Starting;
        let side = self.side.clone().filter(|view| !blocked || (folderless && *view == SideView::Extensions));
        let pane_drag_axis = match &self.resizing {
            Some(ResizeDrag::Pane { axis, .. }) => Some(*axis),
            _ => None,
        };
        let center = if blocked {
            card().flex_1().min_h_0().child(div().flex_1().min_h_0().child(self.blocked_content(cx))).into_any_element()
        } else {
            self.render_panes(window, cx)
                .min_h(if panel { CONTENT_MIN } else { px(0.) })
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(text(14.))
            .child(shell_title::title_bar(&self.title, window, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .pr(px(4.))
                    .pb(px(5.))
                    .child(self.rail.clone().cached(part(shell_rail::WIDTH.into(), full)))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .gap(GAP)
                            .children(side.as_ref().map(|view| self.side_card(view, card(), cx)))
                            .child(
                                div()
                                    .debug_selector(|| "content".into())
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w(if side.is_some() { CONTENT_MIN_WIDTH } else { px(0.) })
                                    .relative()
                                    .gap(GAP)
                                    .children(update::card(&self.frame, cx))
                                    .children(import_offer::card(&self.frame, cx).filter(|_| !blocked))
                                    .child(center)
                                    .when(panel, |d| {
                                        d.child(self.lower_card(card(), cx)).child(self.splitter_tracker(Splitter::Panel, cx))
                                    }),
                            )
                            .when(side.is_some(), |d| d.child(self.splitter_tracker(Splitter::Side, cx)))
                            .when_some(pane_drag_axis, |d, axis| d.child(self.pane_divider_tracker(axis, cx))),
                    ),
            )
    }
}

fn window_options(saved: Option<WindowBounds>, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(shell_saved::window_bounds(saved, cx)),
        window_min_size: Some(shell_saved::MIN_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some(edition::APP_NAME.into()),
            appears_transparent: true,
            traffic_light_position: Some(TRAFFIC_LIGHTS),
        }),
        window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
        // Wayland app id / X11 WM_CLASS: the .desktop file's StartupWMClass (packaging/main.desktop).
        app_id: Some(edition::APP_ID.into()),
        ..TitleBar::window_options()
    }
}

/// `--demo` and the word after it.
fn demo_args(args: impl IntoIterator<Item = String>) -> Option<Option<String>> {
    let mut args = args.into_iter().skip_while(|arg| arg != "--demo");
    args.next().map(|_| args.next())
}

pub fn run() {
    let demo = demo_args(std::env::args());
    let fail = |error| -> ! {
        eprintln!("백엔드를 시작할 수 없어요: {error}");
        exit(1)
    };
    let (backend, writer, prefs) = if demo.is_some() {
        let prefs = std::env::var_os(baton_bridge::HOME_ENV)
            .and_then(|_| Backend::default_dirs().ok())
            .map(|dirs| dirs.config.join("prefs.json"));
        (None, None, prefs)
    } else {
        let dirs = Backend::default_dirs().unwrap_or_else(|error| fail(error));
        let writer = Writer::new(dirs.config.join("shell.json"));
        let prefs = dirs.config.join("prefs.json");
        move_in::before_backend(baton_bridge::desktop_source(), &dirs);
        let started = Backend::start(dirs, env!("CARGO_PKG_VERSION")).unwrap_or_else(|error| fail(error));
        (Some(started), Some(writer), Some(prefs))
    };
    gpui_platform::application().with_assets(ShellAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        crate::korean::install();
        theme::register_fonts(cx);
        cx.set_app_identity(edition::APP_ID, edition::APP_NAME);
        let terminals = backend.as_ref().map(|(backend, _)| backend.terminals());
        let work = backend.as_ref().map(|(backend, _)| backend.work()).unwrap_or_default();
        let admin = backend.as_ref().map(|(backend, _)| backend.admin());
        let servers = backend.as_ref().map(|(backend, _)| backend.lsp());
        let ext = backend.as_ref().map(|(backend, _)| backend.extensions());
        if let Some(path) = prefs {
            Prefs::load(path, cx);
        }
        theme::apply_font_size(cx);
        let store = cx.new(|cx| match backend {
            Some((backend, events)) => Store::new(backend, events, cx),
            None => shell_demo::store(demo.flatten().as_deref()),
        });
        let saved = writer.as_ref().map(Writer::load).unwrap_or_default();
        let options = window_options(saved.window, cx);
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, writer, cx));
        // Before the views are made, which look for it, and before the extensions are read.
        if let Some(servers) = servers {
            crate::lsp::start(servers, work.clone(), &frame, cx);
        }
        if let Some((ext_api, ext_rx)) = ext {
            let ext_host = frame.read(cx).ext_host.clone();
            ext_host.update(cx, |host, cx| host.connect(Rc::new(ext_api), work.clone(), ext_rx, cx));
        }
        if let Some(admin) = admin.clone() {
            // In the background; until it is done, the colours come from the cache.
            let extensions = frame.read(cx).extensions.clone();
            extensions.update(cx, |extensions, cx| extensions.connect(Rc::new(admin), cx));
        }
        frame.update(cx, |frame, _| frame.admin = admin);
        shell_menu::install(&frame, cx);
        frame.update(cx, |frame, cx| frame.set_work(work, cx));
        if let Some(backend) = terminals {
            frame.read(cx).terminals.clone().update(cx, |terminals, cx| terminals.connect(backend, cx));
            let updater = Rc::new(Updater::new(env!("CARGO_PKG_VERSION"), edition::UPDATES));
            frame.read(cx).updates.clone().update(cx, |updates, cx| updates.connect(updater, cx));
            notify::install(&frame, cx);
        }

        let quitting = frame.clone();
        cx.on_app_quit(move |cx| quitting.update(cx, Frame::shutdown)).detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        #[cfg(feature = "snapshot")]
        let scripted = frame.clone();
        cx.open_window(options, move |window, cx| {
            #[cfg(feature = "snapshot")]
            crate::dev_script::run(scripted, window, cx);
            theme::apply(window, cx);
            window.observe_window_appearance(theme::apply).detach();
            move_in::with_window(&frame, window, cx);
            let shell = cx.new(|cx| Shell::new(frame, window, cx));
            cx.new(|cx| Root::new(shell, window, cx))
        })
        .detach();
        cx.activate(true);
    });
}

/// The whole window's content, for tests of its parts.
#[cfg(test)]
pub fn test_view(frame: Entity<Frame>, window: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| Shell::new(frame, window, cx)).into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        chat_pane::OpenDiff,
        code::{Doc, tests::TempFolder},
        shell_demo::{chunk, sample},
        shell_frame::Frame,
        shell_saved::Saved,
        store::{StoreEvent, tests as backend},
        terminals::{Status, Terminal, tests::FakeTerm},
    };
    use baton_bridge::TermEvent;
    use baton_model::{Action, AppState, AuthMethod};
    use std::{collections::BTreeMap, prelude::v1::test};

    /// What the active card shows in single-card / window-blocked tests.
    #[derive(Clone, Debug, PartialEq)]
    pub(super) enum Content {
        Starting,
        NoAgent,
        NoFolder { can_import: bool },
        Connecting(SharedString),
        Chat(String),
        Doc(Doc),
        NoDoc,
        NoChat,
    }

    pub(super) struct Opened {
        pub(super) store: Entity<Store>,
        pub(super) frame: Entity<Frame>,
        pub(super) shell: Entity<Shell>,
    }

    pub(super) fn open(state: AppState, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(state));
        show(store, Saved::default(), cx)
    }

    pub(super) fn show(store: Entity<Store>, saved: Saved, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        show_with(store, saved, false, cx)
    }

    fn show_with(
        store: Entity<Store>,
        saved: Saved,
        show_menu_bar: bool,
        cx: &mut TestAppContext,
    ) -> (Opened, &mut VisualTestContext) {
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, None, cx));
        cx.update(|cx| shell_menu::install_with(&frame, show_menu_bar, cx));
        let mut shell = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Shell::new_with(frame.clone(), show_menu_bar, window, cx));
            shell = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        (Opened { store, frame, shell: shell.unwrap() }, cx)
    }

    impl Opened {
        /// What the store does with an action or a backend event.
        pub(super) fn apply(&self, action: Action, cx: &mut VisualTestContext) {
            self.store.update(cx, |store, cx| {
                let changes = store.state.apply(action);
                cx.emit(StoreEvent::Changed(changes));
                cx.notify();
            });
            cx.run_until_parked();
        }

        pub(super) fn click(&self, selector: &'static str, button: MouseButton, cx: &mut VisualTestContext) {
            let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
            cx.simulate_mouse_down(place, button, Modifiers::default());
            cx.simulate_mouse_up(place, button, Modifiers::default());
            cx.run_until_parked();
        }

        fn tabs(&self, cx: &mut VisualTestContext) -> Vec<String> {
            self.frame.read_with(cx, |frame, cx| {
                frame.tabs.list(&frame.store.read(cx).state).iter().map(|s| s.key.clone()).collect()
            })
        }

        pub(super) fn strip(&self, cx: &mut VisualTestContext) -> Entity<TabStrip> {
            self.shell.read_with(cx, |shell, _| {
                let slot = shell.active_slot();
                shell.strips.get(&slot).or_else(|| shell.strips.values().next()).unwrap().clone()
            })
        }

        pub(super) fn strip_of(&self, gid: GroupId, cx: &mut VisualTestContext) -> Entity<TabStrip> {
            self.shell.read_with(cx, |shell, _| shell.strips[&Some(gid)].clone())
        }

        pub(super) fn renders(&self, cx: &mut VisualTestContext) -> [usize; 3] {
            let strip = self.strip(cx);
            self.shell.read_with(cx, |shell, cx| {
                [shell.title.read(cx).renders, shell.rail.read(cx).renders, strip.read(cx).renders]
            })
        }

        pub(super) fn activate(&self, key: &str, cx: &mut VisualTestContext) {
            self.apply(Action::Activate { key: Some(key.into()) }, cx);
        }
    }

    #[gpui::test]
    fn streamed_text_does_not_redraw_the_frame(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        let before = app.renders(cx);
        let busy = app.store.read_with(cx, |store, _| store.state.session("codex:2").unwrap().clone());
        for _ in 0..5 {
            app.apply(chunk(&busy, "글 "), cx);
        }
        let items = app.store.read_with(cx, |store, _| store.state.session("codex:2").unwrap().items.len());
        assert_eq!(items, 1, "the text did arrive");
        assert_eq!(app.renders(cx), before);

        app.apply(Action::Busy { key: "codex:2".into(), busy: false }, cx);
        let after = app.renders(cx);
        assert_eq!(after[0], before[0], "the title bar shows nothing about it");
        assert!(after[1] > before[1] && after[2] > before[2], "{before:?} -> {after:?}");
    }

    #[gpui::test]
    fn clicks_open_and_close_tabs(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        assert_eq!(app.tabs(cx), ["codex:2"]);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.activate("claude:4", cx);
        assert_eq!(app.tabs(cx), ["codex:2", "claude:4"]);
        app.shell.read_with(cx, |shell, _| {
            assert_eq!(shell.panes.len(), 2, "both tabs keep their pane");
        });
        assert_eq!(app.content(cx), Content::Chat("claude:4".into()));

        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert_eq!(app.tabs(cx), ["claude:4"]);
        app.click("close-tab-claude:4", MouseButton::Left, cx);
        assert!(app.tabs(cx).is_empty());
        assert_eq!(app.content(cx), Content::NoChat);
        app.shell.read_with(cx, |shell, _| {
            assert!(shell.panes.is_empty());
        });
        assert!(app.store.read_with(cx, |store, _| store.state.session("claude:4").is_some()));
    }

    impl Opened {
        pub(super) fn code(&self, cx: &mut VisualTestContext) -> Entity<Code> {
            self.frame.read_with(cx, |frame, _| frame.code.clone())
        }

        pub(super) fn open_file(&self, path: &str, cx: &mut VisualTestContext) {
            self.code(cx).update(cx, |code, cx| code.open(Doc::file(path), None, cx));
            cx.run_until_parked();
        }

        pub(super) fn content(&self, cx: &mut VisualTestContext) -> Content {
            self.shell.read_with(cx, |shell, _| match &shell.mode {
                WindowMode::Starting => Content::Starting,
                WindowMode::NoAgent => Content::NoAgent,
                WindowMode::NoFolder { can_import } => Content::NoFolder { can_import: *can_import },
                WindowMode::Panes => match shell.active_slot_body() {
                    Some(PaneBody::Chat(key)) => Content::Chat(key.clone()),
                    Some(PaneBody::Doc(doc)) => Content::Doc(doc.clone()),
                    Some(PaneBody::Connecting { agent, .. }) => Content::Connecting(agent.clone()),
                    Some(PaneBody::NoDoc) => Content::NoDoc,
                    Some(PaneBody::NoChat) | None => Content::NoChat,
                },
            })
        }
    }

    /// The sample with its folder's conversations in a folder that exists.
    pub(super) fn sample_in(folder: &TempFolder) -> AppState {
        let mut state = sample();
        let old = state.workspace.replace(folder.path().to_owned()).unwrap();
        state.workspaces.iter_mut().filter(|path| **path == old).for_each(|path| *path = folder.path().to_owned());
        state.sessions.iter_mut().filter(|s| s.cwd == old).for_each(|s| s.cwd = folder.path().to_owned());
        state
    }

    pub(super) fn command(keys: &str) -> String {
        format!("{}-{keys}", if cfg!(target_os = "macos") { "cmd" } else { "ctrl" })
    }

    #[gpui::test]
    fn a_changed_file_of_a_task_opens_as_a_tab(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-task-diff", &[("a.rs", "fn a() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        let doc = Doc::commit("a.rs", "abc", None);
        let pane = app.shell.read_with(cx, |shell, _| shell.panes["codex:2"].clone());
        pane.update(cx, |_, cx| cx.emit(OpenDiff(doc.clone())));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(doc));
    }

    #[gpui::test]
    fn the_shortcut_of_a_shown_view_goes_back_to_it(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-side-focus", &[("a.rs", "fn a() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        let keys = command("shift-f");
        cx.simulate_keystrokes(&keys);
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx)).unwrap();
        app.open_file("a.rs", cx);
        app.shell.update_in(cx, |shell, window, cx| shell.focus_active_group(window, cx));
        cx.run_until_parked();
        assert_ne!(cx.update(|window, cx| window.focused(cx)), Some(search.clone()));
        cx.simulate_keystrokes(&keys);
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.side.clone()), Some(SideView::Search));
        assert_eq!(cx.update(|window, cx| window.focused(cx)), Some(search));
    }

    #[gpui::test]
    fn a_document_covers_the_conversation_until_its_tab_is_clicked(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-docs", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        let chat = Content::Chat("codex:2".into());
        assert_eq!(app.content(cx), chat);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("b.rs")));
        let strip = app.strip(cx);
        assert_eq!(strip.read_with(cx, |strip, _| strip.active()), ["doc-b.rs"]);

        app.click("tab-codex:2", MouseButton::Left, cx);
        assert_eq!(app.content(cx), chat);
        assert_eq!(strip.read_with(cx, |strip, _| strip.active()), ["tab-codex:2"]);
        app.click("doc-a.rs", MouseButton::Left, cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        app.click("doc-b.rs", MouseButton::Middle, cx);
        assert_eq!(app.code(cx).read_with(cx, |code, _| code.docs().len()), 1);

        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!((app.content(cx), app.tabs(cx)), (chat, vec!["codex:2".to_owned()]));
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert!(app.tabs(cx).is_empty());
    }

    #[gpui::test]
    fn the_side_bar_toggles_and_keeps_its_width(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-side", &[("a.rs", "")]);
        let (app, cx) = open(sample_in(&folder), cx);
        cx.simulate_resize(size(px(1000.), px(700.)));
        let side = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| frame.side.clone());
        assert!(cx.debug_bounds("side-bar").is_none());
        app.click("side-search", MouseButton::Left, cx);
        assert_eq!(side(cx), Some(SideView::Search));
        app.click("side-search", MouseButton::Left, cx);
        assert_eq!(side(cx), None);
        cx.simulate_keystrokes(&command("b"));
        assert_eq!(side(cx), Some(SideView::Search), "the last one comes back");
        cx.simulate_keystrokes(&command("shift-e"));
        cx.run_until_parked();
        assert_eq!(side(cx), Some(SideView::Files));

        let width = |cx: &mut VisualTestContext| cx.debug_bounds("side-bar").unwrap().size.width;
        assert_eq!(width(cx), SIDE_WIDTH);
        let drag = |by: f32, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds("side-splitter").unwrap().center();
            let to = point(from.x + px(by), from.y);
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        };
        drag(40., cx);
        assert_eq!(width(cx), px(300.));
        drag(-1000., cx);
        assert_eq!(width(cx), SIDE_MIN);
        drag(1000., cx);
        assert_eq!(width(cx), SIDE_MAX);
        // Only what is shown gives way to a narrower window.
        cx.simulate_resize(size(px(860.), px(700.)));
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("content").unwrap().size.width, CONTENT_MIN_WIDTH);
        assert!(width(cx) < SIDE_MAX);
        let saved = app.frame.read_with(cx, |frame, _| frame.saved()["side"].clone());
        assert_eq!(saved, serde_json::json!({ "view": "files", "last": "files", "width": 480.0 }));
    }

    #[gpui::test]
    fn the_disk_is_read_again_when_an_agent_stops(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        let changed = Rc::new(Cell::new(0));
        let (code, count) = (app.code(cx), changed.clone());
        let _subscription = cx.update(|_, cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if matches!(event, CodeEvent::DiskChanged { folder } if folder == "/예시/baton") {
                    count.set(count.get() + 1);
                }
            })
        });
        app.apply(Action::Busy { key: "claude:4".into(), busy: true }, cx);
        let before = changed.get();
        app.apply(Action::Busy { key: "codex:2".into(), busy: false }, cx);
        assert_eq!(changed.get(), before + 1);
    }

    #[gpui::test]
    fn closing_the_window_with_unsaved_files_asks_first(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-unsaved", &[("a.rs", "")]);
        let (app, cx) = open(sample_in(&folder), cx);
        let closes = |cx: &mut VisualTestContext| {
            let closes = cx.simulate_close();
            cx.run_until_parked();
            (closes, cx.update(|window, cx| window.has_active_dialog(cx)))
        };
        app.open_file("a.rs", cx);
        assert_eq!(closes(cx), (true, false));
        app.code(cx).update(cx, |code, cx| code.set_dirty(folder.path(), &Doc::file("a.rs"), true, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes(&command("q"));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(app.frame.read_with(cx, |frame, _| frame.asking));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!app.frame.read_with(cx, |frame, _| frame.asking));
        assert_eq!(closes(cx), (false, true));
    }

    #[gpui::test]
    fn shortcuts_reach_the_frame(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.activate("claude:4", cx);
        let (back, close) = if cfg!(target_os = "macos") { ("ctrl--", "cmd-w") } else { ("alt-left", "ctrl-w") };
        cx.simulate_keystrokes(back);
        app.activate("codex:2", cx);
        app.frame.read_with(cx, |frame, cx| assert!(frame.tabs.can_step(false, &frame.store.read(cx).state)));
        cx.simulate_keystrokes(close);
        assert_eq!(app.tabs(cx), ["claude:4"]);
    }

    #[gpui::test]
    fn the_folder_button_opens_its_menu(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        app.click("side-files", MouseButton::Left, cx);
        let before = cx.update(|window, cx| window.focused(cx));
        app.click("folders", MouseButton::Left, cx);
        let menu = cx.update(|window, cx| window.focused(cx));
        assert!(menu.is_some() && menu != before, "an open menu has the focus");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.focused(cx)) != menu, "escape closes it");
    }

    #[gpui::test]
    fn the_card_says_what_is_missing(cx: &mut TestAppContext) {
        let (app, cx) = open(AppState::new(), cx);
        let content = |cx: &mut VisualTestContext| app.content(cx);
        assert_eq!(content(cx), Content::Starting);
        app.apply(Action::Agents { agents: vec![shell_demo::agent("claude", "Claude Code", false)] }, cx);
        assert_eq!(content(cx), Content::NoAgent);
        app.apply(Action::Agents { agents: vec![shell_demo::agent("claude", "Claude Code", true)] }, cx);
        assert_eq!(content(cx), Content::NoFolder { can_import: false });
        assert!(cx.debug_bounds("open-import").is_none());
        app.apply(Action::WorkspaceAdd { path: "/a".into() }, cx);
        assert_eq!(content(cx), Content::NoChat);
        app.store.update(cx, |store, cx| {
            store.connecting = Some("claude".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(content(cx), Content::Connecting("Claude Code".into()));
    }

    #[gpui::test]
    fn the_empty_window_offers_an_import(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let api = backend::fake();
        api.source.set(true);
        let store = backend::start(&api, cx);
        let (app, cx) = show(store, Saved::default(), cx);
        app.click("open-import", MouseButton::Left, cx);
        assert!(cx.debug_bounds("import-searching").is_some());

        // The first imported chat is shown behind the dialog, which keeps the keys.
        let folder = api.folder();
        let found = baton_bridge::Preview { folders: vec![backend::counted(&folder, 1, 0, 0)], ..Default::default() };
        api.previews.borrow()[0].1.give(Ok(found));
        cx.run_until_parked();
        app.click("import-main", MouseButton::Left, cx);
        let key = backend::put(&api, "1", serde_json::json!({ "importedAt": 1 }));
        let folders = vec![backend::counted(&folder, 1, 0, 0)];
        let done = baton_bridge::Imported { folders, changed_keys: vec![key.clone()], ..Default::default() };
        api.imports.borrow()[0].2.give(Ok(done));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Chat(key));
        assert!(cx.debug_bounds("import-done").is_some());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    fn prompt(message: &str, methods: Vec<AuthMethod>) -> AuthPrompt {
        AuthPrompt { agent_id: "codex".into(), profile_id: "default".into(), message: message.into(), methods }
    }

    fn method(name: &str, kind: &str, args: Option<&str>) -> AuthMethod {
        AuthMethod {
            id: name.into(),
            name: name.into(),
            description: Some(format!("{name}로 로그인해요")),
            method_type: Some(kind.into()),
            args: args.map(|args| vec![args.to_owned()]),
        }
    }

    /// An agent with its own login command.
    fn with_login_command(name: &str) -> AgentInfo {
        let mut agent = shell_demo::agent("codex", name, true);
        (agent.can_login, agent.login_hint, agent.login_note) = (true, "힌트".into(), "안내".into());
        agent
    }

    #[test]
    fn the_login_dialog_offers_what_the_agent_can_do() {
        let labels = |view: &AuthView| view.logins.iter().map(|l| l.label.clone()).collect::<Vec<_>>();
        let methods = vec![method("ChatGPT", "terminal", Some("login")), method("API 키", "env_var", None)];
        let view = auth_view(&prompt("로그인이 필요해요.", methods), Some(&with_login_command("Codex")));
        assert_eq!((labels(&view), view.note.as_str(), view.retry), (vec!["ChatGPT 로그인".to_owned()], "", true));
        assert_eq!(view.logins[0].args, Some(vec!["login".to_owned()]));
        assert_eq!(view.logins[0].tip.as_deref(), Some("ChatGPT로 로그인해요"));

        let asked = prompt("로그인이 필요해요.", vec![method("API 키", "env_var", None)]);
        let view = auth_view(&asked, Some(&with_login_command("Codex")));
        assert_eq!((labels(&view), view.note.as_str()), (vec!["로그인".to_owned()], "안내"));
        assert_eq!(view.logins[0].args, None);

        let mut agent = with_login_command("Codex");
        agent.can_login = false;
        let view = auth_view(&asked, Some(&agent));
        assert_eq!((labels(&view), view.note.as_str(), view.retry), (vec![], "힌트", true));

        let view = auth_view(&prompt("작업 폴더를 찾을 수 없어요: /a", vec![]), Some(&agent));
        assert_eq!((labels(&view), view.note.as_str(), view.retry), (vec![], "", false));
    }

    #[gpui::test]
    fn the_login_dialog_follows_the_prompt(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        let has_dialog = |cx: &mut VisualTestContext| cx.update(|window, cx| window.has_active_dialog(cx));
        let drawn = |cx: &mut VisualTestContext| {
            ["auth-login-0", "auth-login-1", "auth-retry", "auth-close"].map(|button| cx.debug_bounds(button).is_some())
        };

        let methods = vec![method("ChatGPT", "terminal", Some("login")), method("키", "terminal", Some("key"))];
        app.apply(Action::AuthPrompt { prompt: Some(prompt("로그인이 필요해요.", methods)) }, cx);
        assert!(has_dialog(cx));
        assert_eq!(drawn(cx), [true, true, true, true]);
        app.apply(Action::AuthPrompt { prompt: None }, cx);
        assert!(!has_dialog(cx));
    }

    #[gpui::test]
    fn a_failure_that_is_not_about_login_only_has_a_close_button(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        app.apply(Action::AuthPrompt { prompt: Some(prompt("작업 폴더를 찾을 수 없어요: /a", vec![])) }, cx);
        assert!(cx.debug_bounds("auth-close").is_some());
        assert!(cx.debug_bounds("auth-retry").is_none() && cx.debug_bounds("auth-login-0").is_none());
        app.click("auth-close", MouseButton::Left, cx);
        assert!(app.store.read_with(cx, |store, _| store.state.auth_prompt.is_none()));
    }

    /// A window on a pretend backend and pretend shells.
    pub(super) fn open_with_backend<'a>(
        api: &Rc<backend::FakeApi>,
        saved: Saved,
        cx: &'a mut TestAppContext,
    ) -> (Opened, Rc<FakeTerm>, &'a mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = backend::open(api, None, cx);
        let shells = Rc::new(FakeTerm::default());
        let (app, cx) = show(store, saved, cx);
        let terminals = app.frame.read_with(cx, |frame, _| frame.terminals.clone());
        terminals.update(cx, |terminals, _| terminals.use_api(shells.clone()));
        (app, shells, cx)
    }

    impl Opened {
        fn folder(&self, cx: &mut VisualTestContext) -> String {
            self.store.read_with(cx, |store, _| store.state.workspace.clone().unwrap())
        }

        fn terminals(&self, cx: &mut VisualTestContext) -> Vec<Entity<Terminal>> {
            let folder = self.folder(cx);
            self.frame.read_with(cx, |frame, cx| frame.terminals.read(cx).tabs(&folder).to_vec())
        }

        fn send_to_terminals(&self, events: Vec<TermEvent>, cx: &mut VisualTestContext) {
            let terminals = self.frame.read_with(cx, |frame, _| frame.terminals.clone());
            terminals.update(cx, |terminals, cx| terminals.receive(events, cx));
            cx.run_until_parked();
        }

        fn height(&self, cx: &mut VisualTestContext) -> (Pixels, Pixels) {
            let shown = cx.debug_bounds("terminal-panel").expect("the panel is drawn").size.height;
            (shown, self.frame.read_with(cx, |frame, _| frame.panel_height))
        }

        /// Whether the keys go to the conversation's text field or to a terminal.
        fn focus(&self, cx: &mut VisualTestContext) -> (bool, bool) {
            cx.update(|window, cx| {
                let focused = window.focused(cx);
                let composer = self.shell.read(cx).panes.values().any(|pane| Some(pane.focus_handle(cx)) == focused);
                let panel = self.shell.read(cx).panel.clone();
                let terminal = panel.update(cx, |panel, cx| panel.has_focus(window, cx));
                (composer, terminal)
            })
        }
    }

    fn toggle_key() -> &'static str {
        if cfg!(target_os = "macos") { "cmd-j" } else { "ctrl-j" }
    }

    #[gpui::test]
    fn the_panel_opens_with_a_shell_and_gives_the_focus_back(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = open_with_backend(&api, Saved::default(), cx);
        app.frame.update(cx, |frame, cx| frame.new_chat(None, cx));
        cx.run_until_parked();
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        assert_eq!(app.focus(cx), (true, false));
        assert!(cx.debug_bounds("terminal-panel").is_none());

        cx.simulate_keystrokes(toggle_key());
        cx.run_until_parked();
        assert_eq!(app.terminals(cx).len(), 1);
        assert!(shells.calls.borrow()[0].starts_with("open "), "the view asked for the shell");
        assert_eq!(app.focus(cx), (false, true));

        app.click("toggle-panel", MouseButton::Left, cx);
        assert!(cx.debug_bounds("terminal-panel").is_none());
        assert_eq!(app.focus(cx), (true, false));
        app.click("toggle-panel", MouseButton::Left, cx);
        assert_eq!(app.terminals(cx).len(), 1, "the same shell is shown again");
        app.click("close-panel", MouseButton::Left, cx);
        assert!(!app.frame.read_with(cx, |frame, _| frame.panel_open));
    }

    #[gpui::test]
    fn the_panel_keeps_its_tab_and_only_terminals_take_the_focus(cx: &mut TestAppContext) {
        let (app, cx) = show_sample(Saved::default(), cx);
        let tab = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| (frame.panel_open, frame.panel_tab));
        cx.simulate_keystrokes(toggle_key());
        cx.run_until_parked();
        assert_eq!((tab(cx), app.focus(cx)), ((true, PanelTab::Terminal), (false, true)));
        let [head, row, view] = ["panel-terminal", "terminal-tabs", "terminal-panel"].map(|part| cx.debug_bounds(part).unwrap());
        assert_eq!((row.top(), row.size.height), (head.bottom(), TABS_HEIGHT));
        assert!(row.bottom() < view.bottom());

        app.click("panel-activity", MouseButton::Left, cx);
        assert_eq!((tab(cx), app.focus(cx)), ((true, PanelTab::Activity), (true, false)));
        assert!(cx.debug_bounds("terminal-tabs").is_none());
        for open in [false, true] {
            cx.simulate_keystrokes(toggle_key());
            cx.run_until_parked();
            assert_eq!((tab(cx), app.focus(cx)), ((open, PanelTab::Activity), (true, false)));
        }
        app.click("panel-logs", MouseButton::Left, cx);
        let saved = app.frame.read_with(cx, |frame, _| frame.saved()["panel"].clone());
        assert_eq!(saved, serde_json::json!({ "open": true, "tab": "logs" }));
        app.click("panel-terminal", MouseButton::Left, cx);
        assert_eq!((app.focus(cx), app.terminals(cx).len()), ((false, true), 1), "the same shell");
    }

    #[gpui::test]
    fn without_a_conversation_only_the_terminals_can_be_chosen(cx: &mut TestAppContext) {
        let api = backend::fake();
        let saved = Saved { panel_open: true, panel_tab: PanelTab::Logs, ..Saved::default() };
        let (app, _, cx) = open_with_backend(&api, saved, cx);
        let tab = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| frame.panel_tab);
        assert!(cx.debug_bounds("panel-no-chat").is_some());
        assert!(app.terminals(cx).is_empty(), "no shell starts for another tab");
        app.click("panel-activity", MouseButton::Left, cx);
        assert_eq!(tab(cx), PanelTab::Logs);

        // A draft has nothing to show either.
        app.frame.update(cx, |frame, cx| frame.new_chat(None, cx));
        cx.run_until_parked();
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        app.click("panel-activity", MouseButton::Left, cx);
        assert_eq!(tab(cx), PanelTab::Logs);

        let login = LoginRequest { agent_id: "codex".into(), profile_id: "default".into(), args: None };
        app.frame.update(cx, |frame, cx| frame.login(login, "로그인".into(), cx));
        cx.run_until_parked();
        assert_eq!((tab(cx), app.terminals(cx).len()), (PanelTab::Terminal, 1));
    }

    #[gpui::test]
    fn tabs_are_added_closed_and_replaced_by_the_empty_state(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, _, cx) = open_with_backend(&api, Saved::default(), cx);
        cx.simulate_keystrokes(toggle_key());
        cx.run_until_parked();
        app.click("new-terminal", MouseButton::Left, cx);
        app.click("new-terminal", MouseButton::Left, cx);
        assert_eq!(app.terminals(cx).len(), 3);
        app.click("terminal-tab-0", MouseButton::Left, cx);
        app.click("terminal-tab-0", MouseButton::Middle, cx);
        app.click("close-terminal-tab-0", MouseButton::Left, cx);
        assert_eq!(app.terminals(cx).len(), 1);
        assert_eq!(app.focus(cx), (false, true));
        if cfg!(target_os = "macos") {
            cx.simulate_keystrokes("cmd-w");
        } else {
            app.click("close-terminal-tab-0", MouseButton::Left, cx);
        }
        cx.run_until_parked();
        assert!(app.terminals(cx).is_empty());
        assert!(cx.debug_bounds("first-terminal").is_some());
        app.click("first-terminal", MouseButton::Left, cx);
        assert_eq!(app.terminals(cx).len(), 1);
        assert_eq!(app.focus(cx), (false, true));
    }

    #[gpui::test]
    fn the_tab_menu_closes_and_renames(cx: &mut TestAppContext) {
        let saved = Saved { panel_open: true, ..Saved::default() };
        let (app, cx) = show_sample(saved, cx);
        app.click("new-terminal", MouseButton::Left, cx);
        // The first entry that can be chosen is 닫기.
        app.click("terminal-tab-0", MouseButton::Right, cx);
        cx.simulate_keystrokes("down enter");
        cx.run_until_parked();
        assert_eq!(app.terminals(cx).len(), 1);

        let label = |cx: &mut VisualTestContext| app.terminals(cx)[0].read_with(cx, |tab, _| tab.label());
        let rename = |cx: &mut VisualTestContext| {
            app.click("terminal-tab-0", MouseButton::Right, cx);
            // Up from the top wraps: 지우기, then 이름 바꾸기….
            cx.simulate_keystrokes("up up enter");
            cx.run_until_parked();
        };
        rename(cx);
        cx.simulate_input("빌드");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_eq!(label(cx), "빌드");
        assert_eq!(app.focus(cx), (false, true), "typing goes on in the terminal");

        // Enter that only finishes a syllable leaves the field open.
        rename(cx);
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).tabs().clone());
        let input = head.read_with(cx, |head, _| head.rename_input()).expect("renaming");
        input.update_in(cx, |input, window, cx| input.replace_and_mark_text_in_range(None, "한", None, window, cx));
        // The action alone: the test platform would also type "\n" over the syllable.
        cx.dispatch_action(gpui_component::input::Enter { secondary: false, shift: false });
        cx.run_until_parked();
        assert!(head.read_with(cx, |head, _| head.rename_input()).is_some());
        assert_eq!(label(cx), "빌드");
        cx.simulate_keystrokes("escape escape");
        cx.run_until_parked();

        rename(cx);
        cx.simulate_input("버림");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(label(cx), "빌드");
    }

    #[gpui::test]
    fn each_folder_has_its_terminals_until_it_is_removed(cx: &mut TestAppContext) {
        let saved = Saved { panel_open: true, ..Saved::default() };
        let (app, cx) = show_sample(saved, cx);
        assert_eq!(app.terminals(cx).len(), 1, "a restored panel has a shell");
        let first = app.folder(cx);
        app.apply(Action::WorkspaceSelect { path: "/예시/website".into() }, cx);
        assert_eq!(app.terminals(cx).len(), 1);
        app.apply(Action::WorkspaceSelect { path: first.clone() }, cx);
        assert_eq!(app.terminals(cx).len(), 1, "and it is still there");
        app.frame.update(cx, |frame, cx| frame.remove_folder(first.clone(), cx));
        app.frame.read_with(cx, |frame, cx| assert!(frame.terminals.read(cx).tabs(&first).is_empty()));
    }

    fn show_sample(saved: Saved, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample()));
        show(store, saved, cx)
    }

    #[gpui::test]
    fn closing_several_running_shells_asks_first(cx: &mut TestAppContext) {
        let saved = Saved { panel_open: true, ..Saved::default() };
        let (app, cx) = show_sample(saved, cx);
        app.click("new-terminal", MouseButton::Left, cx);
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).tabs().clone());
        cx.update(|window, cx| head.update(cx, |head, cx| head.close_all(window, cx)));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(app.terminals(cx).len(), 2);
    }

    #[gpui::test]
    fn output_redraws_neither_the_tabs_nor_the_frame(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = open_with_backend(&api, Saved::default(), cx);
        cx.simulate_keystrokes(toggle_key());
        cx.run_until_parked();
        shells.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).tabs().clone());
        let panel_head = app.shell.read_with(cx, |shell, _| shell.panel_head.clone());
        let renders = |cx: &mut VisualTestContext| {
            (head.read_with(cx, |head, _| head.renders), panel_head.read_with(cx, |head, _| head.renders), app.renders(cx))
        };
        let output = |cx: &mut VisualTestContext| {
            app.send_to_terminals(vec![TermEvent::Output { id: shells.id(0), data: "hello".into() }], cx);
        };
        // The first frame after the focus moved draws everything.
        output(cx);
        let before = renders(cx);
        output(cx);
        output(cx);
        assert_eq!(renders(cx), before);
    }

    #[gpui::test]
    fn the_splitter_resizes_within_the_window(cx: &mut TestAppContext) {
        let saved = Saved { panel_open: true, ..Saved::default() };
        let (app, cx) = show_sample(saved, cx);
        cx.simulate_resize(size(px(1000.), px(700.)));
        cx.run_until_parked();
        assert_eq!(app.height(cx), (DEFAULT_HEIGHT, DEFAULT_HEIGHT));
        let column = px(700. - 38. - 5.);
        let tallest = column - CONTENT_MIN - GAP;
        let drag = |by: f32, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds("panel-splitter").unwrap().center();
            let to = point(from.x, from.y - px(by));
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            let [title, rail, ..] = app.renders(cx);
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(app.renders(cx)[..2], [title, rail], "moving redraws only what changes size");
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        };
        drag(40., cx);
        assert_eq!(app.height(cx), (px(280.), px(280.)));
        drag(1000., cx);
        assert_eq!(app.height(cx), (tallest, tallest));
        drag(-1000., cx);
        assert_eq!(app.height(cx), (MIN_HEIGHT, MIN_HEIGHT));
        // Only what is shown gives way to a lower window.
        drag(200., cx);
        cx.simulate_resize(size(px(1000.), px(400.)));
        cx.run_until_parked();
        assert_eq!(app.height(cx), (px(400. - 43.) - CONTENT_MIN - GAP, px(320.)));
        cx.simulate_resize(size(px(1000.), px(700.)));
        cx.run_until_parked();
        assert_eq!(app.height(cx), (px(320.), px(320.)));

        let place = cx.debug_bounds("panel-splitter").unwrap().center();
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: place,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        cx.run_until_parked();
        assert_eq!(app.height(cx), (DEFAULT_HEIGHT, DEFAULT_HEIGHT));
    }

    /// Opens the panel's login tab through the dialog and lets its command start.
    fn start_login<'a>(
        api: &Rc<backend::FakeApi>,
        cx: &'a mut TestAppContext,
    ) -> (Opened, Rc<FakeTerm>, &'a mut VisualTestContext) {
        let (app, shells, cx) = open_with_backend(api, Saved::default(), cx);
        let methods = vec![method("ChatGPT", "terminal", Some("login"))];
        app.apply(Action::AuthPrompt { prompt: Some(prompt("로그인이 필요해요.", methods)) }, cx);
        app.click("auth-login-0", MouseButton::Left, cx);
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(shells.calls.borrow()[0].ends_with(r#"login codex Some(["login"])"#));
        shells.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        (app, shells, cx)
    }

    const RETRIED: &str = r#"new codex {"profile": "default"}"#;

    #[gpui::test]
    fn a_successful_login_closes_its_tab_and_tries_again(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = start_login(&api, cx);
        let tabs = app.terminals(cx);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].read_with(cx, |tab, _| tab.label()), "codex 로그인");
        assert_eq!(app.focus(cx), (false, true));
        assert!(api.calls.borrow().is_empty());

        app.send_to_terminals(vec![TermEvent::Exit { id: shells.id(0), code: 0, gone: false }], cx);
        assert!(app.terminals(cx).is_empty());
        assert_eq!(*api.calls.borrow(), [RETRIED]);
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        assert_eq!(app.focus(cx), (true, false));
    }

    #[gpui::test]
    fn a_failed_login_keeps_its_tab_and_says_so(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = start_login(&api, cx);
        app.send_to_terminals(vec![TermEvent::Exit { id: shells.id(0), code: 1, gone: false }], cx);
        let tabs = app.terminals(cx);
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].read_with(cx, |tab, _| tab.status), Status::Ended);
        assert_eq!(cx.update(|window, cx| window.notifications(cx).len()), 1);
        assert!(api.calls.borrow().is_empty());
    }

    #[gpui::test]
    fn an_agent_that_stays_after_logging_in_is_left_with_a_button(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = start_login(&api, cx);
        app.click("start-chat", MouseButton::Left, cx);
        assert!(app.terminals(cx).is_empty());
        assert_eq!(*api.calls.borrow(), [RETRIED]);
        assert_eq!(shells.calls.borrow().last().unwrap(), &format!("close {}", shells.id(0)));
    }

    #[gpui::test]
    fn closing_the_login_tab_by_hand_does_nothing_else(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, shells, cx) = start_login(&api, cx);
        app.click("close-terminal-tab-0", MouseButton::Left, cx);
        app.send_to_terminals(vec![TermEvent::Exit { id: shells.id(0), code: 0, gone: false }], cx);
        assert!(app.terminals(cx).is_empty() && api.calls.borrow().is_empty());
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    #[gpui::test]
    fn open_tabs_are_saved_after_a_moment(cx: &mut TestAppContext) {
        let dir = std::env::temp_dir().join(format!("baton-shell-{}", std::process::id()));
        let writer = Writer::new(dir.join("shell.json"));
        let store = cx.new(|_| Store::offline(sample()));
        let frame = cx.new(|cx| Frame::new(store, Saved::default(), Some(writer.clone()), cx));
        frame.update(cx, |frame, cx| frame.open("claude:4", cx));
        cx.run_until_parked();
        assert!(writer.load().tabs.is_empty(), "not yet");
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();
        let saved = writer.load();
        std::fs::remove_dir_all(&dir).unwrap();
        let expected = vec!["codex:2".to_owned(), "claude:4".to_owned()];
        assert_eq!(saved.tabs, BTreeMap::from([("/예시/baton".to_owned(), expected)]));
    }

    #[test]
    fn the_demo_flag_takes_an_optional_state() {
        let parse = |args: &str| demo_args(args.split(' ').map(str::to_owned));
        assert_eq!(parse("app"), None);
        assert_eq!(parse("app --demo"), Some(None));
        assert_eq!(parse("app --demo auth"), Some(Some("auth".into())));
    }

    fn recent_menu_state(cx: &App) -> (bool, Vec<String>) {
        let menus = cx.get_menus().unwrap_or_default();
        let file = menus.iter().find(|menu| menu.name.as_ref() == "파일").expect("파일 menu");
        let recent = file
            .items
            .iter()
            .find_map(|item| match item {
                OwnedMenuItem::Submenu(sub) if sub.name.as_ref() == "최근 폴더 열기" => Some(sub),
                _ => None,
            })
            .expect("최근 폴더 열기 submenu");
        let labels = recent
            .items
            .iter()
            .filter_map(|item| match item {
                OwnedMenuItem::Action { name, .. } => Some(name.clone()),
                _ => None,
            })
            .collect();
        (recent.disabled, labels)
    }

    #[gpui::test]
    fn recent_folders_persist_switch_clear_and_sync_menus(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let dir = std::env::temp_dir().join(format!("baton-shell-recent-{}", std::process::id()));
        let prefs_path = dir.join("prefs.json");
        cx.update(|cx| Prefs::load(prefs_path.clone(), cx));

        let store = cx.new(|_| Store::offline(sample()));
        let (app, cx) = show_with(store, Saved::default(), true, cx);

        // Initial start records open folders with the current one first.
        cx.update(|_, cx| {
            assert_eq!(
                crate::recent_folders::read(cx),
                Some(vec!["/예시/baton".into(), "/예시/website".into()])
            );
            assert_eq!(recent_menu_state(cx), (false, vec!["website".into(), "최근 기록 지우기".into()]));
        });

        // Choosing an already-open folder switches to it and moves it to the front.
        cx.dispatch_action(shell_menu::OpenRecentFolder { path: "/예시/website".into() });
        cx.run_until_parked();
        assert_eq!(app.folder(cx), "/예시/website");
        cx.update(|_, cx| {
            assert_eq!(
                crate::recent_folders::read(cx),
                Some(vec!["/예시/website".into(), "/예시/baton".into()])
            );
            assert_eq!(recent_menu_state(cx), (false, vec!["baton".into(), "최근 기록 지우기".into()]));
        });

        // Clearing writes [] and disables the submenu without re-adding open folders.
        cx.dispatch_action(shell_menu::ClearRecentFolders);
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(crate::recent_folders::read(cx), Some(Vec::new()));
            assert_eq!(recent_menu_state(cx), (true, Vec::new()));
        });

        // Reloading Prefs restores the cleared list.
        cx.update(|_, cx| {
            Prefs::load(prefs_path, cx);
            assert_eq!(crate::recent_folders::read(cx), Some(Vec::new()));
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn opening_existing_and_missing_recent_folders(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let dir = std::env::temp_dir().join(format!("baton-shell-recent-open-{}", std::process::id()));
        let prefs_path = dir.join("prefs.json");
        let existing = TempFolder::new("shell-recent-exists", &[("a.rs", "fn main() {}\n")]);
        let existing_path = existing.path().to_owned();
        let missing_path = dir.join("does-not-exist").to_string_lossy().into_owned();

        cx.update(|cx| {
            Prefs::load(prefs_path, cx);
            crate::recent_folders::write(&[existing_path.clone(), missing_path.clone(), "/예시/baton".into()], cx);
        });

        let store = cx.new(|_| Store::offline(sample()));
        let (app, cx) = show_with(store, Saved::default(), true, cx);

        // Closed existing folder opens and becomes current.
        cx.dispatch_action(shell_menu::OpenRecentFolder { path: existing_path.clone() });
        cx.run_until_parked();
        assert_eq!(app.folder(cx), existing_path);
        cx.update(|_, cx| {
            assert_eq!(
                crate::recent_folders::read(cx).unwrap().first().map(String::as_str),
                Some(existing_path.as_str())
            );
        });

        // Missing folder is checked off the UI thread, removed from Prefs and menus, and reported as a Problem.
        cx.dispatch_action(shell_menu::OpenRecentFolder { path: missing_path.clone() });
        cx.run_until_parked();
        assert_eq!(app.folder(cx), existing_path);
        cx.update(|window, cx| {
            assert_eq!(window.notifications(cx).len(), 1);
            let list = crate::recent_folders::read(cx).unwrap();
            assert!(!list.contains(&missing_path), "{list:?}");
            let (_, labels) = recent_menu_state(cx);
            assert!(!labels.iter().any(|l| l == "does-not-exist"), "{labels:?}");
        });
        let _ = std::fs::remove_dir_all(dir);
    }

    #[gpui::test]
    fn folder_menu_shows_recent_submenu_only_when_populated(cx: &mut TestAppContext) {
        let (app, cx) = open(AppState::new(), cx);
        cx.update(|_, cx| crate::recent_folders::write(&["/예시/baton".into(), "/예시/website".into()], cx));
        cx.run_until_parked();

        // When populated, "최근 폴더 열기" is the last item and opens a submenu containing "최근 기록 지우기".
        app.click("folders", MouseButton::Left, cx);
        let parent_menu = cx.update(|window, cx| window.focused(cx));
        cx.simulate_keystrokes("up right");
        cx.run_until_parked();
        let submenu = cx.update(|window, cx| window.focused(cx));
        assert!(submenu.is_some() && submenu != parent_menu, "recent folders submenu opened");
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        cx.update(|_, cx| assert_eq!(crate::recent_folders::read(cx), Some(Vec::new())));

        // When empty, "최근 폴더 열기" is a plain disabled item and does not open a submenu.
        app.click("folders", MouseButton::Left, cx);
        let parent_menu = cx.update(|window, cx| window.focused(cx));
        cx.simulate_keystrokes("up right");
        cx.run_until_parked();
        assert_eq!(cx.update(|window, cx| window.focused(cx)), parent_menu, "empty recent folders has no submenu");
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
    }

    #[gpui::test]
    fn menu_bar_is_hidden_when_disabled(cx: &mut TestAppContext) {
        let (_, cx) = open(sample(), cx);
        assert!(cx.debug_bounds("menu-bar").is_none());
    }

    #[gpui::test]
    fn menu_bar_is_interactive_when_enabled(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample()));
        let (app, cx) = show_with(store, Saved::default(), true, cx);
        assert!(cx.debug_bounds("menu-bar").is_some());
        let bar = app.shell.read_with(cx, |shell, cx| shell.title.read(cx).menu_bar().expect("menu bar"));
        assert_eq!(bar.read_with(cx, |bar, _| bar.menu_names().len()), 6);

        // Press with 1px drift on menu-0 must NOT start a window move (which panics in test platform).
        let at = cx.debug_bounds("menu-0").expect("menu-0").center();
        let drift = point(at.x + px(1.), at.y);
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(drift, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(drift, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), Some(0));

        // Keyboard right/left switches menus; escape closes.
        cx.simulate_keystrokes("right");
        cx.run_until_parked();
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), Some(1));
        cx.simulate_keystrokes("left");
        cx.run_until_parked();
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), Some(0));
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), None);

        // Clicking menu-0 opens it, clicking again closes it instead of reopening.
        app.click("menu-0", MouseButton::Left, cx);
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), Some(0));
        app.click("menu-0", MouseButton::Left, cx);
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), None);

        // Reload picks up menus changed via `cx.set_menus`.
        cx.update(|_, cx| cx.set_menus([Menu::new("임시")]));
        bar.update(cx, |bar, cx| bar.reload(cx));
        cx.run_until_parked();
        assert_eq!(bar.read_with(cx, |bar, _| bar.menu_names()), vec![SharedString::from("임시")]);
    }

    #[gpui::test]
    fn menu_bar_executes_help_about_action(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample()));
        let (app, cx) = show_with(store, Saved::default(), true, cx);
        let bar = app.shell.read_with(cx, |shell, cx| shell.title.read(cx).menu_bar().expect("menu bar"));
        // 도움말 is the last menu (index 5); its last item is 정보 (OpenAbout).
        app.click("menu-5", MouseButton::Left, cx);
        assert_eq!(bar.read_with(cx, |bar, _| bar.open_index()), Some(5));
        cx.simulate_keystrokes("up enter");
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(cx.debug_bounds("license-row-0").is_some());
    }

    #[gpui::test]
    fn menu_bar_title_layout_centers_wide_and_never_overlaps_narrow(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample()));
        let (_, cx) = show_with(store, Saved::default(), true, cx);

        cx.simulate_resize(size(px(1280.), px(820.)));
        cx.run_until_parked();
        let center = cx.debug_bounds("title-center").expect("title-center");
        let diff = (f32::from(center.center().x) - 640.).abs();
        assert!(diff <= 2., "expected centered at 640, got {} (bounds {center:?})", center.center().x);
        for i in 0..6 {
            let selector: &'static str = format!("menu-{i}").leak();
            assert!(cx.debug_bounds(selector).is_some(), "missing {selector}");
        }
        let bar = cx.debug_bounds("menu-bar").expect("menu-bar");
        assert!(bar.right() <= center.left(), "wide overlap: bar {bar:?}, center {center:?}");

        cx.simulate_resize(size(px(860.), px(560.)));
        cx.run_until_parked();
        let bar = cx.debug_bounds("menu-bar").expect("menu-bar");
        let center = cx.debug_bounds("title-center").expect("title-center");
        let back = cx.debug_bounds("back").expect("back");
        let forward = cx.debug_bounds("forward").expect("forward");
        let search = cx.debug_bounds("search").expect("search");
        let side = cx.debug_bounds("toggle-side").expect("toggle-side");
        let chat = cx.debug_bounds("toggle-chat-beside").expect("toggle-chat-beside");
        assert!(
            search.size.width < px(480.),
            "search did not shrink: search={search:?} center={center:?} bar={bar:?} side={side:?} chat={chat:?}"
        );
        assert!(bar.right() <= back.left(), "bar {bar:?} overlaps back {back:?}");
        assert!(back.right() <= forward.left(), "back {back:?} overlaps forward {forward:?}");
        assert!(forward.right() <= search.left(), "forward {forward:?} overlaps search {search:?}");
        assert!(search.right() <= side.left(), "search {search:?} overlaps side {side:?}");
        assert!(chat.right() <= px(860.), "chat button overflows 860: {chat:?}");
    }

    #[gpui::test]
    fn rail_new_chat_button_starts_a_chat_and_stays_visible(cx: &mut TestAppContext) {
        let api = backend::fake();
        let (app, _, cx) = open_with_backend(&api, Saved::default(), cx);
        cx.simulate_resize(size(px(1000.), px(500.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-tab").is_none(), "strip '+' was removed");
        assert!(cx.debug_bounds("new-chat").is_some(), "rail '+' is present with empty list");

        app.click("new-chat", MouseButton::Left, cx);
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        assert_eq!(app.tabs(cx).len(), 1);
        assert!(cx.debug_bounds("new-tab").is_none());
        assert!(cx.debug_bounds("new-chat").is_some(), "rail '+' stays present after a chat opens");

        // Long conversation list: the list scrolls while '+' stays visible right below it above settings.
        let folder = app.folder(cx);
        for i in 2..=40 {
            let session = shell_demo::session(&format!("claude:{i}"), &folder, i);
            app.store.update(cx, |store, _| store.state.sessions.push(session));
        }
        app.apply(Action::Busy { key: "claude:1".into(), busy: false }, cx);
        let chats = cx.debug_bounds("chat-claude:40").expect("first chat row");
        let add = cx.debug_bounds("new-chat").expect("rail '+' with long list");
        let gear = cx.debug_bounds("app-menu").expect("settings gear");
        assert!(add.top() > chats.top(), "add {add:?} below rows starting at {chats:?}");
        assert!(add.bottom() <= gear.top(), "add {add:?} above gear {gear:?}");

        // Without a folder, the rail '+' is hidden.
        app.frame.update(cx, |frame, cx| frame.remove_folder(folder, cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-chat").is_none());
    }

    #[gpui::test]
    fn tab_divider_appears_only_when_both_groups_share_the_strip(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-divider", &[("a.rs", "fn a() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        cx.simulate_resize(size(px(1280.), px(800.)));
        cx.run_until_parked();
        assert!(cx.debug_bounds("new-tab").is_none());
        assert!(cx.debug_bounds("tab-divider").is_none(), "only chat tab");

        app.open_file("a.rs", cx);
        let chat = cx.debug_bounds("tab-codex:2").expect("chat tab");
        let divider = cx.debug_bounds("tab-divider").expect("divider between groups");
        let doc = cx.debug_bounds("doc-a.rs").expect("doc tab");
        assert!(chat.right() < divider.left() && divider.right() < doc.left());
        assert_eq!((divider.size.width, divider.size.height), (px(1.), px(14.)));

        // Closing the only chat leaves only docs: no divider.
        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert!(cx.debug_bounds("tab-divider").is_none(), "only doc tab");

        // Reopening chat and turning split mode on separates the strips: no divider.
        app.click("chat-codex:2", MouseButton::Left, cx);
        assert!(cx.debug_bounds("tab-divider").is_some());
        app.click("toggle-chat-beside", MouseButton::Left, cx);
        assert!(cx.debug_bounds("tab-divider").is_none(), "split mode has separate strips");
    }

    fn tab_menu_pick(app: &Opened, selector: &'static str, keys: &str, cx: &mut VisualTestContext) {
        app.click(selector, MouseButton::Right, cx);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn single_strip_tab_menu_closes_within_its_own_group(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-tab-menu", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("c.rs", "fn c() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        cx.simulate_resize(size(px(1400.), px(800.)));
        cx.run_until_parked();
        let ids = |cx: &mut VisualTestContext| app.strip(cx).read_with(cx, |strip, _| strip.ids());
        let active = |cx: &mut VisualTestContext| app.strip(cx).read_with(cx, |strip, _| strip.active());
        let open_all_chats = |cx: &mut VisualTestContext| {
            app.click("chat-codex:2", MouseButton::Left, cx);
            app.click("chat-antigravity:3", MouseButton::Left, cx);
            app.click("chat-claude:4", MouseButton::Left, cx);
        };
        let open_all_docs = |cx: &mut VisualTestContext| {
            app.open_file("a.rs", cx);
            app.open_file("b.rs", cx);
            app.code(cx).update(cx, |code, cx| code.open(Doc::diff("c.rs", false), None, cx));
            cx.run_until_parked();
        };

        open_all_chats(cx);
        open_all_docs(cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        assert_eq!(active(cx), ["diff-c.rs"]);

        // Right-clicking an inactive tab does not activate it.
        tab_menu_pick(&app, "tab-antigravity:3", "escape", cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::diff("c.rs", false)));
        assert_eq!(active(cx), ["diff-c.rs"]);
        tab_menu_pick(&app, "doc-a.rs", "escape", cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::diff("c.rs", false)));
        assert_eq!(active(cx), ["diff-c.rs"]);

        // File tabs: "왼쪽 닫기" is disabled on doc-a.rs even with chats to its left,
        // so down down down hits "오른쪽 닫기".
        tab_menu_pick(&app, "doc-a.rs", "down down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));

        // Reopen docs: test "닫기", "다른 탭 모두 닫기", "왼쪽 닫기", and "모두 닫기".
        open_all_docs(cx);
        tab_menu_pick(&app, "doc-b.rs", "down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "diff-c.rs"]);
        open_all_docs(cx);
        // "다른 탭 모두 닫기" on doc-a.rs while diff-c.rs is in front keeps and shows doc-a.rs.
        tab_menu_pick(&app, "doc-a.rs", "down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        open_all_docs(cx);
        // "왼쪽 닫기" is the 3rd enabled item on diff-c.rs.
        tab_menu_pick(&app, "diff-c.rs", "down down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "diff-c.rs"]);
        // Single file tab: only "닫기" and "모두 닫기" are enabled among close items, so down down hits "모두 닫기".
        tab_menu_pick(&app, "diff-c.rs", "down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
        assert_eq!(app.content(cx), Content::Chat("claude:4".into()));

        // Conversation tabs while files stay open beside them.
        open_all_docs(cx);
        // "왼쪽 닫기" is the 3rd enabled item on tab-claude:4.
        tab_menu_pick(&app, "tab-claude:4", "down down down enter", cx);
        assert_eq!(ids(cx), ["tab-claude:4", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::diff("c.rs", false)));

        app.click("tab-claude:4", MouseButton::Middle, cx);
        open_all_chats(cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        app.click("tab-codex:2", MouseButton::Left, cx);
        // "오른쪽 닫기" on tab-codex:2 keeps all docs.
        tab_menu_pick(&app, "tab-codex:2", "down down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        assert_eq!(app.content(cx), Content::Chat("codex:2".into()));

        open_all_chats(cx);
        // "닫기" on middle chat.
        tab_menu_pick(&app, "tab-antigravity:3", "down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-claude:4", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        // "다른 탭 모두 닫기" on tab-claude:4 while tab-codex:2 is shown switches active chat to claude:4.
        tab_menu_pick(&app, "tab-claude:4", "down down enter", cx);
        assert_eq!(ids(cx), ["tab-claude:4", "doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        assert_eq!(app.content(cx), Content::Chat("claude:4".into()));
        // Single chat tab with docs open: down down hits "모두 닫기", leaving docs untouched.
        tab_menu_pick(&app, "tab-claude:4", "down down enter", cx);
        assert_eq!(ids(cx), ["doc-a.rs", "doc-b.rs", "diff-c.rs"]);
        assert!(app.tabs(cx).is_empty());
        for key in ["codex:2", "antigravity:3", "claude:4"] {
            assert!(app.store.read_with(cx, |store, _| store.state.session(key).is_some()), "{key} stayed");
        }

        // Stale identities are safe no-ops.
        let before = ids(cx);
        app.frame.update(cx, |frame, cx| frame.close_tabs("missing:1", crate::terminal_panel::Close::All, cx));
        cx.update(|window, cx| shell_menu::close_docs(&app.frame, &Doc::file("missing.rs"), crate::terminal_panel::Close::All, window, cx));
        cx.run_until_parked();
        assert_eq!(ids(cx), before);
    }

    #[gpui::test]
    fn dragging_tabs_reorders_within_group_and_keeps_active_tab(cx: &mut TestAppContext) {
        let folder = TempFolder::new("shell-tab-drag", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("c.rs", "fn c() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        cx.simulate_resize(size(px(1400.), px(800.)));
        cx.run_until_parked();
        let ids = |cx: &mut VisualTestContext| app.strip(cx).read_with(cx, |strip, _| strip.ids());
        let active = |cx: &mut VisualTestContext| app.strip(cx).read_with(cx, |strip, _| strip.active());
        let drag = |from_sel: &'static str, to_sel: &'static str, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds(from_sel).unwrap_or_else(|| panic!("{from_sel} is not drawn")).center();
            let to = cx.debug_bounds(to_sel).unwrap_or_else(|| panic!("{to_sel} is not drawn")).center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        };

        app.click("chat-codex:2", MouseButton::Left, cx);
        app.click("chat-antigravity:3", MouseButton::Left, cx);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        app.open_file("c.rs", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // Dragging an inactive chat tab right onto another chat tab reorders and keeps doc-c.rs active.
        drag("tab-codex:2", "tab-claude:4", cx);
        assert_eq!(ids(cx), ["tab-antigravity:3", "tab-claude:4", "tab-codex:2", "doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("c.rs")));

        // Dragging a chat tab left onto another chat tab reorders and keeps active tab.
        drag("tab-codex:2", "tab-antigravity:3", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // Dragging a chat tab onto a file tab (and vice versa) changes nothing.
        drag("tab-codex:2", "doc-a.rs", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);
        drag("doc-a.rs", "tab-codex:2", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // Dragging a file tab onto another file tab reorders and keeps active tab.
        drag("doc-a.rs", "doc-b.rs", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-b.rs", "doc-a.rs", "doc-c.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // Dropping a file tab on the empty trailing space moves it to the end; chat tab does nothing there.
        drag("tab-codex:2", "tabs-tail", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-b.rs", "doc-a.rs", "doc-c.rs"]);
        drag("doc-b.rs", "tabs-tail", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-c.rs", "doc-b.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // Dragging a tab out and dropping back onto itself neither reorders nor activates it.
        let from = cx.debug_bounds("tab-codex:2").unwrap().center();
        let over = cx.debug_bounds("tab-claude:4").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4", "doc-a.rs", "doc-c.rs", "doc-b.rs"]);
        assert_eq!(active(cx), ["doc-c.rs"]);

        // A plain click still opens a tab, and "왼쪽 닫기" follows the new order.
        app.click("tab-antigravity:3", MouseButton::Left, cx);
        assert_eq!(active(cx), ["tab-antigravity:3"]);
        assert_eq!(app.content(cx), Content::Chat("antigravity:3".into()));
        drag("tab-claude:4", "tab-codex:2", cx);
        assert_eq!(ids(cx), ["tab-claude:4", "tab-codex:2", "tab-antigravity:3", "doc-a.rs", "doc-c.rs", "doc-b.rs"]);
        assert_eq!(active(cx), ["tab-antigravity:3"]);
        tab_menu_pick(&app, "tab-codex:2", "down down down enter", cx);
        assert_eq!(ids(cx), ["tab-codex:2", "tab-antigravity:3", "doc-a.rs", "doc-c.rs", "doc-b.rs"]);

        // Beside mode: chat home strip also reorders chat tabs via drag.
        app.click("toggle-chat-beside", MouseButton::Left, cx);
        let chats_home = app.frame.read_with(cx, |f, _| f.layout().unwrap().home(Kind::Chat).unwrap());
        let dock_strip = app.strip_of(chats_home, cx);
        assert_eq!(dock_strip.read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-antigravity:3"]);
        drag("tab-codex:2", "tab-antigravity:3", cx);
        assert_eq!(dock_strip.read_with(cx, |s, _| s.ids()), ["tab-antigravity:3", "tab-codex:2"]);
        assert_eq!(dock_strip.read_with(cx, |s, _| s.active()), ["tab-antigravity:3"]);
    }

    #[gpui::test]
    fn dragging_side_views_reorders_and_keeps_clicks_working(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        let order = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| frame.side_order.clone());
        let side = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| frame.side.clone());
        let drawn_order = |cx: &mut VisualTestContext| {
            let mut pairs: Vec<_> = [
                (SideView::Files, "side-files"),
                (SideView::Search, "side-search"),
                (SideView::Git, "side-git"),
                (SideView::History, "side-history"),
                (SideView::Extensions, "side-extensions"),
            ]
            .into_iter()
            .map(|(view, sel)| (cx.debug_bounds(sel).unwrap_or_else(|| panic!("{sel} is not drawn")).origin.y, view))
            .collect();
            pairs.sort_by(|a, b| f32::from(a.0).total_cmp(&f32::from(b.0)));
            pairs.into_iter().map(|(_, view)| view).collect::<Vec<_>>()
        };
        let drag = |from_sel: &'static str, to_sel: &'static str, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds(from_sel).unwrap_or_else(|| panic!("{from_sel} is not drawn")).center();
            let to = cx.debug_bounds(to_sel).unwrap_or_else(|| panic!("{to_sel} is not drawn")).center();
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        };

        assert_eq!(order(cx), SideView::ALL.to_vec());
        assert_eq!(drawn_order(cx), SideView::ALL.to_vec());
        assert_eq!(side(cx), None);

        // Dragging down moves the icon to the target's place and does not open the view.
        drag("side-files", "side-git", cx);
        let after_down = vec![SideView::Search, SideView::Git, SideView::Files, SideView::History, SideView::Extensions];
        assert_eq!(order(cx), after_down);
        assert_eq!(drawn_order(cx), after_down);
        assert_eq!(side(cx), None);
        assert_eq!(
            app.frame.read_with(cx, |frame, _| frame.saved()["side"]["order"].clone()),
            serde_json::json!(["search", "git", "files", "history", "extensions"])
        );

        // Dragging up moves the icon above the target and does not open the view.
        drag("side-history", "side-search", cx);
        let after_up = vec![SideView::History, SideView::Search, SideView::Git, SideView::Files, SideView::Extensions];
        assert_eq!(order(cx), after_up);
        assert_eq!(drawn_order(cx), after_up);
        assert_eq!(side(cx), None);

        // Dragging out and dropping back onto itself neither reorders nor clicks.
        let from = cx.debug_bounds("side-git").unwrap().center();
        let over = cx.debug_bounds("side-history").unwrap().center();
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(over, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(from, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(from, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(order(cx), after_up);
        assert_eq!(side(cx), None);

        // Dropping a side icon over the chat list or a tab changes nothing, and vice versa.
        let tabs_before = app.tabs(cx);
        drag("side-git", "chat-claude:4", cx);
        assert_eq!(order(cx), after_up);
        assert_eq!(side(cx), None);
        assert_eq!(app.tabs(cx), tabs_before);
        drag("side-files", "tab-codex:2", cx);
        drag("tab-codex:2", "side-files", cx);
        assert_eq!(order(cx), after_up);
        assert_eq!(app.tabs(cx), tabs_before);

        // A plain click still toggles the view, and a no-op move does not redraw the rail.
        app.click("side-git", MouseButton::Left, cx);
        assert_eq!(side(cx), Some(SideView::Git));
        app.click("side-git", MouseButton::Left, cx);
        assert_eq!(side(cx), None);
        let renders_before = app.renders(cx);
        app.frame.update(cx, |frame, cx| frame.move_side(SideView::Git, SideView::Git, cx));
        cx.run_until_parked();
        assert_eq!(app.renders(cx), renders_before);
    }

    #[gpui::test]
    fn batch_closing_chat_tabs_connects_only_the_final_tab(cx: &mut TestAppContext) {
        let api = backend::fake();
        let keys: Vec<String> = ["1", "2", "3", "4"].into_iter().map(|id| backend::put(&api, id, serde_json::json!({}))).collect();
        let saved = Saved {
            tabs: BTreeMap::from([(api.folder(), keys.clone())]),
            last_shown: BTreeMap::from([(api.folder(), keys[0].clone())]),
            ..Saved::default()
        };
        let (app, _, cx) = open_with_backend(&api, saved, cx);
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        assert_eq!(app.tabs(cx), keys);
        assert_eq!(app.content(cx), Content::Chat(keys[0].clone()));

        api.calls.borrow_mut().clear();
        // Close tabs 1..=3 in one step by choosing "왼쪽 닫기" on tab 4.
        tab_menu_pick(&app, "tab-claude:4", "down down down enter", cx);
        assert_eq!(app.tabs(cx), [keys[3].clone()]);
        assert_eq!(app.content(cx), Content::Chat(keys[3].clone()));
        assert_eq!(*api.calls.borrow(), ["resume 4"]);
    }

    #[gpui::test]
    fn unsaved_files_ask_once_and_respect_cancel_and_agree(cx: &mut TestAppContext) {
        let folder = TempFolder::new(
            "shell-tab-unsaved",
            &[("a.rs", "a\n"), ("b.rs", "b\n"), ("c.rs", "c\n"), ("d.rs", "d\n")],
        );
        let (app, cx) = open(sample_in(&folder), cx);
        cx.simulate_resize(size(px(1400.), px(800.)));
        cx.run_until_parked();
        let paths = |cx: &mut VisualTestContext| {
            app.code(cx).read_with(cx, |code, _| code.docs().iter().map(|o| o.doc.path.clone()).collect::<Vec<_>>())
        };
        let settle = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        };

        // Single edited dirty file via context menu "닫기" uses CodeEvent::AskClose.
        app.open_file("a.rs", cx);
        cx.simulate_input("x");
        cx.run_until_parked();
        assert!(app.code(cx).read_with(cx, |code, _| code.docs()[0].dirty));
        tab_menu_pick(&app, "doc-a.rs", "down enter", cx);
        assert!(cx.debug_bounds("close-cancel").is_some() && cx.debug_bounds("close-discard").is_some());
        app.click("close-cancel", MouseButton::Left, cx);
        settle(cx);
        assert_eq!(paths(cx), ["a.rs"]);
        tab_menu_pick(&app, "doc-a.rs", "down enter", cx);
        app.click("close-discard", MouseButton::Left, cx);
        settle(cx);
        assert!(paths(cx).is_empty());

        // Several files: [dirty_a, clean_b, dirty_c, clean_d], front = dirty_a, "왼쪽 닫기" on clean_d.
        for name in ["a.rs", "b.rs", "c.rs", "d.rs"] {
            app.open_file(name, cx);
        }
        app.code(cx).update(cx, |code, cx| {
            code.set_dirty(folder.path(), &Doc::file("a.rs"), true, cx);
            code.set_dirty(folder.path(), &Doc::file("c.rs"), true, cx);
        });
        app.click("doc-a.rs", MouseButton::Left, cx);
        tab_menu_pick(&app, "doc-d.rs", "down down down enter", cx);
        // Clean b.rs closes immediately; dirty a.rs and c.rs wait on one dialog.
        assert_eq!(paths(cx), ["a.rs", "c.rs", "d.rs"]);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(app.frame.read_with(cx, |frame, _| frame.asking));

        // Second request while asking does nothing.
        cx.update(|window, cx| shell_menu::close_docs(&app.frame, &Doc::file("d.rs"), crate::terminal_panel::Close::All, window, cx));
        cx.run_until_parked();
        assert_eq!(paths(cx), ["a.rs", "c.rs", "d.rs"]);

        // Cancelling keeps all unsaved files and clears asking.
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        assert!(!app.frame.read_with(cx, |frame, _| frame.asking));
        assert_eq!(paths(cx), ["a.rs", "c.rs", "d.rs"]);

        // Repeating and agreeing closes both dirty files in one step and shows d.rs.
        tab_menu_pick(&app, "doc-d.rs", "down down down enter", cx);
        assert!(app.frame.read_with(cx, |frame, _| frame.asking));
        cx.simulate_keystrokes("tab");
        crate::dialog_keys::press_enter(cx);
        settle(cx);
        assert!(!app.frame.read_with(cx, |frame, _| frame.asking));
        assert_eq!(paths(cx), ["d.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("d.rs")));

        // [dirty_a, clean_b] + "모두 닫기" closes clean_b at once and asks once for dirty_a.
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        app.code(cx).update(cx, |code, cx| {
            code.close_now(folder.path(), &Doc::file("d.rs"), cx);
            code.set_dirty(folder.path(), &Doc::file("a.rs"), true, cx);
        });
        cx.run_until_parked();
        // On doc-b.rs ("오른쪽 닫기" disabled), "모두 닫기" is 4th enabled item.
        tab_menu_pick(&app, "doc-b.rs", "down down down down enter", cx);
        assert_eq!(paths(cx), ["a.rs"]);
        assert!(app.frame.read_with(cx, |frame, _| frame.asking));
        cx.simulate_keystrokes("escape");
        settle(cx);
        assert!(!app.frame.read_with(cx, |frame, _| frame.asking));
        assert_eq!(paths(cx), ["a.rs"]);
        app.open_file("b.rs", cx);
        tab_menu_pick(&app, "doc-b.rs", "down down down down enter", cx);
        assert!(app.frame.read_with(cx, |frame, _| frame.asking));
        assert_eq!(paths(cx), ["a.rs"]);
        cx.simulate_keystrokes("tab");
        crate::dialog_keys::press_enter(cx);
        settle(cx);
        assert!(!app.frame.read_with(cx, |frame, _| frame.asking));
        assert!(paths(cx).is_empty());
    }
}
