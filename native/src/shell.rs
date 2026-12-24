//! The window: title bar, left bar, conversation tabs and the active conversation.
//!
//! [`Frame`] holds what the parts share. The parts are cached views that redraw on their own, so
//! streamed text only redraws the conversation.

use std::{cell::Cell, collections::HashMap, process::exit, rc::Rc};

use baton_bridge::{Backend, LoginRequest};
use baton_model::{AgentInfo, AuthPrompt, DEFAULT_PROFILE, installed_agents};
use gpui::{prelude::*, *};
use gpui_component::{
    Root, Sizable as _, TitleBar, WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogId,
    notification::Notification,
    spinner::Spinner,
};
use gpui_kit_assets::IconName;

use crate::{
    chat_pane::ChatPane,
    shell_demo,
    shell_frame::{Frame, Problem},
    shell_menu::{self, ShellAssets},
    shell_rail::{self, Rail},
    shell_saved::{self, Writer},
    shell_strip::{self, TabStrip},
    shell_title::{TRAFFIC_LIGHTS, Title},
    store::Store,
    terminal_panel::{CONTENT_MIN, DEFAULT_HEIGHT, GAP, HEAD_HEIGHT, MIN_HEIGHT, TerminalPanel, clamp_height},
    terminals::TerminalsEvent,
    theme::{self, tokens},
};

/// What the content card shows.
#[derive(Clone, Debug, PartialEq)]
enum Content {
    /// The agents aren't known yet; showing "nothing installed" would be wrong.
    Starting,
    NoAgent,
    NoFolder,
    /// Holds the agent's name.
    Connecting(SharedString),
    Chat(String),
    NoChat,
}

struct Shell {
    frame: Entity<Frame>,
    title: Entity<Title>,
    rail: Entity<Rail>,
    strip: Entity<TabStrip>,
    panel: Entity<TerminalPanel>,
    panel_open: bool,
    /// While the splitter is dragged: the panel's height plus the pointer's place from the top.
    resizing: Option<Pixels>,
    /// Where the two cards were last drawn.
    column: Rc<Cell<Bounds<Pixels>>>,
    /// One per tab shown so far, so that going back to it is instant.
    panes: HashMap<String, Entity<ChatPane>>,
    content: Content,
    auth: Option<(AuthPrompt, DialogId)>,
    _subscriptions: [Subscription; 4],
}

impl Shell {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let terminals = frame.read(cx).terminals.clone();
        let subscriptions = [
            cx.subscribe_in(&terminals, window, |this, _, event, window, cx| {
                let TerminalsEvent::LoginEnded { tab, code, .. } = event;
                if *code == 0 {
                    this.frame.update(cx, |frame, cx| frame.finish_login(tab, cx));
                } else {
                    let text = "로그인이 끝나지 않았어요. 터미널에서 Enter를 누르면 다시 시도해요.";
                    window.push_notification(Notification::warning(text), cx);
                }
            }),
            cx.observe_in(&frame, window, |this, _, window, cx| this.refresh(window, cx)),
            cx.subscribe_in(&frame, window, |_, _, Problem(message), window, cx| {
                window.push_notification(Notification::error(message.clone()), cx);
            }),
            cx.observe_window_bounds(window, |this, window, cx| {
                let bounds = window.window_bounds();
                this.frame.update(cx, |frame, cx| frame.window_moved(bounds, cx));
            }),
        ];
        let mut this = Self {
            title: cx.new(|cx| Title::new(frame.clone(), cx)),
            rail: cx.new(|cx| Rail::new(frame.clone(), cx)),
            strip: cx.new(|cx| TabStrip::new(frame.clone(), cx)),
            panel: cx.new(|cx| TerminalPanel::new(frame.clone(), cx)),
            panel_open: frame.read(cx).panel_open,
            resizing: None,
            column: Rc::default(),
            frame,
            panes: HashMap::new(),
            content: Content::Starting,
            auth: None,
            _subscriptions: subscriptions,
        };
        this.refresh(window, cx);
        this
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let frame = self.frame.read(cx);
        let store = frame.store.read(cx);
        let state = &store.state;
        let agent_name = |id: &str| state.agents.iter().find(|a| a.id == id).map_or(id, |a| &a.name).to_owned();
        let content = if !state.agents.is_empty() && installed_agents(&state.agents).is_empty() {
            Content::NoAgent
        } else if state.workspace.is_none() {
            if state.agents.is_empty() { Content::Starting } else { Content::NoFolder }
        } else if let Some(agent) = &store.connecting {
            Content::Connecting(agent_name(agent).into())
        } else {
            frame.tabs.shown(state).map_or(Content::NoChat, |key| Content::Chat(key.to_owned()))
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
        let store = frame.store.clone();
        let panel_open = frame.panel_open;

        // A conversation that got a new key keeps its pane, and with it the text being typed.
        for old in self.panes.keys().cloned().collect::<Vec<_>>() {
            let new = store.read(cx).current_key(&old).to_owned();
            if new != old && let Some(pane) = self.panes.remove(&old) {
                if matches!(&self.content, Content::Chat(key) if *key == old) {
                    // The same pane under its new key: the focus stays where it is.
                    self.content = Content::Chat(new.clone());
                }
                self.panes.insert(new, pane);
            }
        }
        self.panes.retain(|key, _| frame.tabs.has(key));
        if let Content::Chat(key) = &content
            && !self.panes.contains_key(key)
        {
            let pane = cx.new(|cx| ChatPane::new(store.clone(), key.clone(), window, cx));
            self.panes.insert(key.clone(), pane);
        }
        let moved = content != self.content;
        if panel_open != self.panel_open {
            self.panel_open = panel_open;
            self.resizing = None;
            // A conversation that opens at the same time keeps the keys.
            if !moved {
                if panel_open {
                    self.focus_panel(window, cx);
                } else {
                    self.focus_composer(window, cx);
                }
            }
            cx.notify();
        }
        if moved {
            self.content = content;
            // Typing goes to the conversation that was just opened.
            self.focus_composer(window, cx);
            cx.notify();
        }
        self.show_auth(auth, store, window, cx);
    }

    fn focus_composer(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Content::Chat(key) = &self.content
            && let Some(pane) = self.panes.get(key)
        {
            let focus = pane.focus_handle(cx);
            window.defer(cx, move |window, cx| focus.focus(window, cx));
        }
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

    fn grab_splitter(&mut self, event: &MouseDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let wanted = self.frame.read(cx).panel_height;
        if event.click_count == 2 {
            self.resizing = None;
            self.frame.update(cx, |frame, cx| frame.set_panel_height(DEFAULT_HEIGHT, cx));
        } else {
            self.resizing = Some(clamp_height(wanted, self.column.get().size.height) + event.position.y);
        }
        cx.notify();
    }

    fn drag_splitter(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(grab) = self.resizing else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            return self.drop_splitter(cx);
        }
        let height = clamp_height(grab - event.position.y, self.column.get().size.height);
        if height != self.frame.read(cx).panel_height {
            self.frame.update(cx, |frame, cx| frame.set_panel_height(height, cx));
            cx.notify();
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
            .on_mouse_down(MouseButton::Left, cx.listener(Self::grab_splitter));
        let mut head = StyleRefinement::default().flex_none();
        (head.size.width, head.size.height) = (Some(relative(1.).into()), Some(HEAD_HEIGHT.into()));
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
                    .child(self.panel.read(cx).head().clone().cached(head))
                    .child(div().flex_1().min_h_0().child(self.panel.clone().cached(StyleRefinement::default().size_full()))),
            )
            .child(splitter)
    }

    /// Measures the column and follows the splitter. Not a GPUI drag, which would redraw every view.
    fn splitter_tracker(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let (column, shell, resizing) = (self.column.clone(), cx.entity(), self.resizing.is_some());
        canvas(
            move |bounds, _, _| column.set(bounds),
            move |_, _, window, _| {
                if resizing {
                    window.set_window_cursor_style(CursorStyle::ResizeRow);
                }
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

    fn content(&self, cx: &mut Context<Self>) -> AnyElement {
        let muted = tokens(cx).muted;
        let frame = self.frame.clone();
        let middle = || {
            let column = div().flex().flex_col().size_full().items_center().justify_center();
            column.gap(px(4.)).p(px(24.)).text_center().line_height(relative(1.6))
        };
        let welcome = |title: &'static str, text: &'static str| {
            middle()
                .child(div().text_size(px(24.)).font_weight(FontWeight::SEMIBOLD).child(title))
                .child(div().text_color(muted).child(text))
        };
        match &self.content {
            Content::Starting => div().into_any_element(),
            Content::NoAgent => welcome(
                "에이전트를 하나 설치해 주세요",
                "Baton은 이 컴퓨터에 설치된 코딩 에이전트와 대화해요. 아직 찾은 에이전트가 없어요.",
            )
            .child(div().text_color(muted).child("설치한 다음 Baton을 다시 열어 주세요."))
            .into_any_element(),
            Content::NoFolder => welcome(
                "작업할 폴더를 열어 주세요",
                "에이전트는 선택한 워크스페이스 안에서 파일을 읽고 수정해요.",
            )
            .child(
                Button::new("open-folder")
                    .primary()
                    .mt(px(14.))
                    .icon(IconName::FolderPlus)
                    .label("폴더 열기")
                    .on_click(move |_, _, cx| frame.update(cx, Frame::pick_folder)),
            )
            .into_any_element(),
            Content::Connecting(agent) => middle()
                .gap(px(12.))
                .text_color(muted)
                .child(Spinner::new().large())
                .child(format!("{agent}에 연결하고 있어요…"))
                .into_any_element(),
            Content::Chat(key) => match self.panes.get(key) {
                Some(pane) => pane.clone().cached(StyleRefinement::default().size_full()).into_any_element(),
                None => div().into_any_element(),
            },
            Content::NoChat => middle()
                .gap(px(12.))
                .child(div().text_color(muted).child("열린 대화가 없어요."))
                .child(
                    Button::new("first-chat")
                        .primary()
                        .icon(IconName::Plus)
                        .label("새 대화")
                        .on_click(move |_, _, cx| frame.update(cx, |frame, cx| frame.new_chat(None, cx))),
                )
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
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let blocked = matches!(self.content, Content::Starting | Content::NoAgent | Content::NoFolder);
        let part = |width: Length, height: Length| {
            let mut style = StyleRefinement::default().flex_none();
            (style.size.width, style.size.height) = (Some(width), Some(height));
            style
        };
        let full = Length::from(relative(1.));
        let card = || div().flex().flex_col().border_1().border_color(t.border).rounded(px(10.)).overflow_hidden();
        let panel = !blocked && self.panel_open;
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(14.))
            .child(self.title.clone().cached(part(full, px(38.).into())))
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
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .relative()
                            .gap(GAP)
                            .child(
                                card()
                                    .flex_1()
                                    .min_h(if panel { CONTENT_MIN } else { px(0.) })
                                    .when(!blocked, |d| {
                                        d.child(self.strip.clone().cached(part(full, shell_strip::HEIGHT.into())))
                                    })
                                    .child(div().flex_1().min_h_0().child(self.content(cx))),
                            )
                            .when(panel, |d| d.child(self.lower_card(card(), cx)).child(self.splitter_tracker(cx))),
                    ),
            )
    }
}

fn window_options(saved: Option<WindowBounds>, cx: &App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(shell_saved::window_bounds(saved, cx)),
        window_min_size: Some(shell_saved::MIN_SIZE),
        titlebar: Some(TitlebarOptions {
            title: Some("Baton Native".into()),
            appears_transparent: true,
            traffic_light_position: Some(TRAFFIC_LIGHTS),
        }),
        window_decorations: cfg!(target_os = "linux").then_some(WindowDecorations::Client),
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
    let (backend, writer) = if demo.is_some() {
        (None, None)
    } else {
        let dirs = Backend::default_dirs().unwrap_or_else(|error| fail(error));
        let writer = Writer::new(dirs.config.join("shell.json"));
        let started = Backend::start(dirs, env!("CARGO_PKG_VERSION")).unwrap_or_else(|error| fail(error));
        (Some(started), Some(writer))
    };
    gpui_platform::application().with_assets(ShellAssets).run(move |cx: &mut App| {
        gpui_component::init(cx);
        let terminals = backend.as_ref().map(|(backend, _)| backend.terminals());
        let store = cx.new(|cx| match backend {
            Some((backend, events)) => Store::new(backend, events, cx),
            None => shell_demo::store(demo.flatten().as_deref()),
        });
        let saved = writer.as_ref().map(Writer::load).unwrap_or_default();
        let options = window_options(saved.window, cx);
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, writer, cx));
        shell_menu::install(&frame, cx);
        if let Some(backend) = terminals {
            frame.read(cx).terminals.clone().update(cx, |terminals, cx| terminals.connect(backend, cx));
        }

        let quitting = frame.clone();
        cx.on_app_quit(move |cx| {
            let saved = quitting.update(cx, |frame, cx| frame.flush(cx));
            store.update(cx, |store, _| store.shutdown());
            saved
        })
        .detach();
        cx.on_window_closed(|cx, _| cx.quit()).detach();
        #[cfg(feature = "snapshot")]
        let scripted = frame.clone();
        cx.open_window(options, move |window, cx| {
            #[cfg(feature = "snapshot")]
            crate::dev_script::run(scripted, window, cx);
            theme::apply(window, cx);
            window.observe_window_appearance(theme::apply).detach();
            let shell = cx.new(|cx| Shell::new(frame, window, cx));
            cx.new(|cx| Root::new(shell, window, cx))
        })
        .detach();
        cx.activate(true);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        shell_demo::{chunk, sample},
        shell_frame::Frame,
        shell_saved::Saved,
        store::{StoreEvent, tests as backend},
        terminals::{Status, Terminal, tests::FakeTerm},
    };
    use baton_bridge::TermEvent;
    use baton_model::{Action, AppState, AuthMethod};
    use std::{collections::BTreeMap, prelude::v1::test};

    struct Opened {
        store: Entity<Store>,
        frame: Entity<Frame>,
        shell: Entity<Shell>,
    }

    fn open(state: AppState, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(state));
        show(store, Saved::default(), cx)
    }

    fn show(store: Entity<Store>, saved: Saved, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, None, cx));
        cx.update(|cx| shell_menu::install(&frame, cx));
        let mut shell = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|cx| Shell::new(frame.clone(), window, cx));
            shell = Some(view.clone());
            Root::new(view, window, cx)
        });
        cx.run_until_parked();
        (Opened { store, frame, shell: shell.unwrap() }, cx)
    }

    impl Opened {
        /// What the store does with an action or a backend event.
        fn apply(&self, action: Action, cx: &mut VisualTestContext) {
            self.store.update(cx, |store, cx| {
                let changes = store.state.apply(action);
                cx.emit(StoreEvent::Changed(changes));
                cx.notify();
            });
            cx.run_until_parked();
        }

        fn click(&self, selector: &'static str, button: MouseButton, cx: &mut VisualTestContext) {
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

        fn renders(&self, cx: &mut VisualTestContext) -> [usize; 3] {
            self.shell.read_with(cx, |shell, cx| {
                [shell.title.read(cx).renders, shell.rail.read(cx).renders, shell.strip.read(cx).renders]
            })
        }

        fn activate(&self, key: &str, cx: &mut VisualTestContext) {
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
            assert_eq!(shell.content, Content::Chat("claude:4".into()));
            assert_eq!(shell.panes.len(), 2, "both tabs keep their pane");
        });

        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert_eq!(app.tabs(cx), ["claude:4"]);
        app.click("close-tab-claude:4", MouseButton::Left, cx);
        assert!(app.tabs(cx).is_empty());
        app.shell.read_with(cx, |shell, _| {
            assert_eq!(shell.content, Content::NoChat);
            assert!(shell.panes.is_empty());
        });
        assert!(app.store.read_with(cx, |store, _| store.state.session("claude:4").is_some()));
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
    fn the_folder_buttons_open_their_menu(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        for button in ["search", "folders"] {
            let before = cx.update(|window, cx| window.focused(cx));
            app.click(button, MouseButton::Left, cx);
            let menu = cx.update(|window, cx| window.focused(cx));
            assert!(menu.is_some() && menu != before, "{button}: an open menu has the focus");
            cx.simulate_keystrokes("escape");
            cx.run_until_parked();
            assert!(cx.update(|window, cx| window.focused(cx)) != menu, "{button}: escape closes it");
        }
    }

    #[gpui::test]
    fn the_card_says_what_is_missing(cx: &mut TestAppContext) {
        let (app, cx) = open(AppState::new(), cx);
        let content = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, _| shell.content.clone());
        assert_eq!(content(cx), Content::Starting);
        app.apply(Action::Agents { agents: vec![shell_demo::agent("claude", "Claude Code", false)] }, cx);
        assert_eq!(content(cx), Content::NoAgent);
        app.apply(Action::Agents { agents: vec![shell_demo::agent("claude", "Claude Code", true)] }, cx);
        assert_eq!(content(cx), Content::NoFolder);
        app.apply(Action::WorkspaceAdd { path: "/a".into() }, cx);
        assert_eq!(content(cx), Content::NoChat);
        app.store.update(cx, |store, cx| {
            store.connecting = Some("claude".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(content(cx), Content::Connecting("Claude Code".into()));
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
    fn open_with_backend<'a>(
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
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).head().clone());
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
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).head().clone());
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
        let head = app.shell.read_with(cx, |shell, cx| shell.panel.read(cx).head().clone());
        let renders = |cx: &mut VisualTestContext| (head.read_with(cx, |head, _| head.renders), app.renders(cx));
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
        assert_eq!(app.height(cx), (px(260.), px(260.)));
        let column = px(700. - 38. - 5.);
        let tallest = column - CONTENT_MIN - GAP;
        let drag = |by: f32, cx: &mut VisualTestContext| {
            let from = cx.debug_bounds("panel-splitter").unwrap().center();
            let to = point(from.x, from.y - px(by));
            cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            let [title, rail, _] = app.renders(cx);
            cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
            assert_eq!(app.renders(cx)[..2], [title, rail], "moving redraws only what changes size");
            cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            cx.run_until_parked();
        };
        drag(40., cx);
        assert_eq!(app.height(cx), (px(300.), px(300.)));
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
}
