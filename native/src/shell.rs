//! The window: title bar, left bar, conversation tabs and the active conversation.
//!
//! [`Frame`] holds what the parts share. The parts are cached views that redraw on their own, so
//! streamed text only redraws the conversation.

use std::{collections::HashMap, process::exit};

use baton_bridge::Backend;
use baton_model::{AuthPrompt, installed_agents};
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
    /// One per tab shown so far, so that going back to it is instant.
    panes: HashMap<String, Entity<ChatPane>>,
    content: Content,
    auth: Option<(AuthPrompt, DialogId)>,
    _subscriptions: [Subscription; 3],
}

impl Shell {
    fn new(frame: Entity<Frame>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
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
            let agent = state.agents.iter().find(|a| a.id == prompt.agent_id);
            (agent_name(&prompt.agent_id), agent.map(|a| a.login_hint.clone()).unwrap_or_default(), prompt)
        });
        let store = frame.store.clone();

        // A conversation that got a new key keeps its pane, and with it the text being typed.
        for old in self.panes.keys().cloned().collect::<Vec<_>>() {
            let new = store.read(cx).current_key(&old).to_owned();
            if new != old && let Some(pane) = self.panes.remove(&old) {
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
        if content != self.content {
            if let Content::Chat(key) = &content {
                // Typing goes to the conversation that was just opened.
                let focus = self.panes[key].focus_handle(cx);
                window.defer(cx, move |window, cx| focus.focus(window, cx));
            }
            self.content = content;
            cx.notify();
        }
        self.show_auth(auth, store, window, cx);
    }

    /// Opens, replaces or closes the login dialog. `auth` holds the agent's name and login hint.
    fn show_auth(
        &mut self,
        auth: Option<(String, String, AuthPrompt)>,
        store: Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if auth.as_ref().map(|(_, _, prompt)| prompt) == self.auth.as_ref().map(|(prompt, _)| prompt) {
            return;
        }
        let old = self.auth.take();
        let Some((name, hint, prompt)) = auth else {
            if let Some((_, dialog)) = old {
                window.close_dialog_by_id(dialog, cx);
            }
            return;
        };
        let lines = auth_lines(&prompt, &hint);
        let shell = cx.weak_entity();
        // The dialog opens later: this may run while the window's root is being built or updated.
        window.defer(cx, move |window, cx| {
            if let Some((_, dialog)) = old {
                window.close_dialog_by_id(dialog, cx);
            }
            let dialog = window.open_alert_dialog(cx, move |dialog, _, cx| {
                let store = store.clone();
                let muted = tokens(cx).muted;
                let lines = lines.iter().enumerate().map(|(i, line)| {
                    div().when(i > 0, |d| d.text_color(muted)).child(line.clone())
                });
                dialog
                    .centered()
                    .title(name.clone())
                    .description(div().flex().flex_col().gap(px(8.)).children(lines))
                    .ok_text("닫기")
                    .on_close(move |_, _, cx| store.update(cx, |store, cx| store.dismiss_auth(cx)))
            });
            let _ = shell.update(cx, |shell, _| shell.auth = Some((prompt, dialog)));
        });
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

/// What the login dialog says. This app can't log in yet, so it points to the agent's own CLI.
fn auth_lines(prompt: &AuthPrompt, login_hint: &str) -> Vec<String> {
    let mut lines = vec![prompt.message.clone()];
    // The same prompt also reports other failures, such as a missing folder.
    if !prompt.methods.is_empty() || prompt.message.contains("로그인") {
        lines.push("이 앱에서는 아직 로그인할 수 없어요. 터미널에서 에이전트의 CLI로 로그인한 다음 새 대화를 시작해 주세요.".into());
        lines.extend((!login_hint.is_empty()).then(|| login_hint.to_owned()));
    }
    lines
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
                            .border_1()
                            .border_color(t.border)
                            .rounded(px(10.))
                            .overflow_hidden()
                            .when(!blocked, |d| {
                                d.child(self.strip.clone().cached(part(full, shell_strip::HEIGHT.into())))
                            })
                            .child(div().flex_1().min_h_0().child(self.content(cx))),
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
        let store = cx.new(|cx| match backend {
            Some((backend, events)) => Store::new(backend, events, cx),
            None => shell_demo::store(demo.flatten().as_deref()),
        });
        let saved = writer.as_ref().map(Writer::load).unwrap_or_default();
        let options = window_options(saved.window, cx);
        let frame = cx.new(|cx| Frame::new(store.clone(), saved, writer, cx));
        shell_menu::install(&frame, cx);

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
        store::StoreEvent,
    };
    use baton_model::{Action, AppState};
    use std::{collections::BTreeMap, prelude::v1::test};

    struct Opened {
        store: Entity<Store>,
        frame: Entity<Frame>,
        shell: Entity<Shell>,
    }

    fn open(state: AppState, cx: &mut TestAppContext) -> (Opened, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(state));
        let frame = cx.new(|cx| Frame::new(store.clone(), Saved::default(), None, cx));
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

    #[gpui::test]
    fn the_login_dialog_follows_the_prompt(cx: &mut TestAppContext) {
        let (app, cx) = open(sample(), cx);
        let prompt = AuthPrompt {
            agent_id: "codex".into(),
            profile_id: "default".into(),
            message: "로그인이 필요합니다.".into(),
            methods: vec![],
        };
        assert_eq!(auth_lines(&prompt, "codex login").len(), 3);
        assert_eq!(auth_lines(&AuthPrompt { message: "작업 폴더를 찾을 수 없어요: /a".into(), ..prompt.clone() }, "x").len(), 1);
        app.apply(Action::AuthPrompt { prompt: Some(prompt) }, cx);
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        app.apply(Action::AuthPrompt { prompt: None }, cx);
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
