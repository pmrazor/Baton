//! The conversation card on the right ("대화 옆에 보기").
//!
//! While split mode is on, conversation tabs live in its head and the active conversation's pane
//! stays here whether or not a document is open. The same pane is reused when switching back to the
//! single strip, so typed text, scroll place and focus stay.

use gpui::{prelude::*, *};
use gpui_component::{WindowExt as _, spinner::Spinner};

use super::{CONTENT_MIN_WIDTH, Shell, Splitter, clamp_side};
use crate::{
    chat_pane::{ChatPane, OpenDiff},
    shell_frame::{DOCK_MAX, DOCK_MIN},
    shell_menu::CloseTab,
    shell_strip,
    store::Store,
    terminal_panel::GAP,
    theme::tokens,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Dock {
    Chat(String),
    /// A conversation started in the dock isn't open yet, and what it replaces is gone.
    Connecting,
    /// Split mode with no open conversation tab.
    NoChat,
}

/// The width shown for the wanted one, in a row of the content and the dock this wide.
fn clamp_dock(wanted: Pixels, row: Pixels) -> Pixels {
    wanted.min(row - CONTENT_MIN_WIDTH - GAP).clamp(DOCK_MIN, DOCK_MAX)
}

impl Shell {
    /// Makes the conversation's pane if it wasn't shown yet and fits it to its place.
    pub(super) fn prepare_pane(
        &mut self,
        key: &str,
        docked: bool,
        store: &Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.panes.contains_key(key) {
            let pane = cx.new(|cx| ChatPane::new(store.clone(), key.to_owned(), window, cx));
            // Ends with the pane.
            cx.subscribe(&pane, |this, _, OpenDiff(doc), cx| {
                let code = this.frame.read(cx).code.clone();
                code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
            })
            .detach();
            self.panes.insert(key.to_owned(), pane);
        }
        self.panes[key].update(cx, |pane, cx| pane.set_docked(docked, cx));
    }

    /// Whether the keys go to something in the dock.
    pub(super) fn dock_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.dock.is_some() && self.dock_focus.contains_focused(window, cx)
    }

    /// Gives the keys to what the dock shows now, or to the document if it is gone.
    pub(super) fn focus_dock(&self, window: &mut Window, cx: &mut Context<Self>) {
        let focus = match &self.dock {
            Some(Dock::Chat(key)) => match self.panes.get(key) {
                Some(pane) => pane.focus_handle(cx),
                None => self.dock_focus.clone(),
            },
            Some(Dock::Connecting | Dock::NoChat) => self.dock_focus.clone(),
            None => return self.focus_content(window, cx),
        };
        window.defer(cx, move |window, cx| {
            if !window.has_active_dialog(cx) {
                focus.focus(window, cx);
            }
        });
    }

    /// The side bar's width for the wanted one. The dock gives way to it down to its smallest width.
    pub(super) fn shown_side(&self, wanted: Pixels) -> Pixels {
        let dock = if self.dock.is_some() { DOCK_MIN + GAP } else { px(0.) };
        clamp_side(wanted, self.row.get().size.width - dock)
    }

    /// The dock's width for the wanted one, in what the side bar leaves.
    pub(super) fn shown_dock(&self, wanted: Pixels, cx: &App) -> Pixels {
        let side = self.side.map_or(px(0.), |_| self.shown_side(self.frame.read(cx).side_width) + GAP);
        clamp_dock(wanted, self.row.get().size.width - side)
    }

    /// The dock's card with the splitter over the gap left of it.
    pub(super) fn dock_card(&self, dock: &Dock, card: Div, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let t = tokens(cx);
        let splitter = div()
            .id("dock-splitter")
            .debug_selector(|| "dock-splitter".into())
            .absolute()
            .top_0()
            .bottom_0()
            .left(-GAP / 2. - px(3.))
            .w(px(6.))
            .occlude()
            .cursor_col_resize()
            .on_mouse_down(MouseButton::Left, cx.listener(|this, event, _, cx| this.grab_splitter(Splitter::Dock, event, cx)));
        let mut head_style = StyleRefinement::default().flex_none();
        (head_style.size.width, head_style.size.height) = (Some(relative(1.).into()), Some(shell_strip::HEIGHT.into()));
        let head = self.dock_strip.clone().cached(head_style);
        let shown = match dock {
            Dock::Chat(key) => self.panes.get(key).map(|pane| {
                pane.clone().cached(StyleRefinement::default().size_full()).into_any_element()
            }),
            Dock::Connecting => Some(
                div().flex().size_full().items_center().justify_center().child(Spinner::new()).into_any_element(),
            ),
            Dock::NoChat => Some(super::no_chat_view(self.frame.clone(), cx)),
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .track_focus(&self.dock_focus)
            // A press beside the text fields leaves the focus where it is, as in the tab.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.frame.update(cx, |frame, cx| frame.close_shown(true, cx))))
            .children(shown);
        let mut place = div()
            .debug_selector(|| "chat-dock".into())
            .relative()
            .flex()
            .flex_col()
            .h_full()
            .w(self.frame.read(cx).dock_width)
            .min_w(DOCK_MIN);
        // Flexbox keeps the wanted width within what the content leaves, and takes from this before
        // it takes from the side bar.
        place.style().flex_shrink = Some(1000.);
        place.child(card.flex_1().min_h_0().bg(t.bg).child(head).child(body)).child(splitter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::{Doc, tests::TempFolder},
        shell::{
            Content,
            tests::{Opened, command, open, open_with_backend, sample_in, show},
        },
        shell_demo::{chunk, permission},
        shell_frame::{DOCK_WIDTH, SIDE_MIN, SIDE_WIDTH, SideView},
        shell_saved::Saved,
        store::tests as backend,
    };
    use baton_model::{Action, ChatItem};
    use std::prelude::v1::test;

    const CHAT: &str = "codex:2";

    impl Opened {
        fn dock(&self, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
            let docked = self.shell.read_with(cx, |shell, _| shell.dock.is_some());
            let drawn = cx.debug_bounds("chat-dock");
            assert_eq!(drawn.is_some(), docked);
            drawn
        }

        fn width(&self, cx: &mut VisualTestContext) -> Pixels {
            self.dock(cx).expect("the dock is drawn").size.width
        }

        fn toggle(&self, cx: &mut VisualTestContext) {
            self.click("toggle-chat-beside", MouseButton::Left, cx);
        }

        fn pane(&self, key: &str, cx: &mut VisualTestContext) -> Entity<ChatPane> {
            self.shell.read_with(cx, |shell, _| shell.panes[key].clone())
        }

        fn focus_chat(&self, key: &str, cx: &mut VisualTestContext) {
            let pane = self.pane(key, cx);
            cx.update(|window, cx| pane.focus_handle(cx).focus(window, cx));
            cx.run_until_parked();
        }

        /// Whether the keys go to the document and to this conversation.
        fn keys(&self, key: &str, cx: &mut VisualTestContext) -> (bool, bool) {
            let pane = self.pane(key, cx);
            cx.update(|window, cx| {
                let code = self.shell.read(cx).code.clone();
                let focused = window.focused(cx);
                (code.read(cx).has_focus(window, cx), Some(pane.focus_handle(cx)) == focused)
            })
        }
    }

    fn resize(width: f32, cx: &mut VisualTestContext) {
        cx.simulate_resize(size(px(width), px(800.)));
        cx.run_until_parked();
    }

    fn drag(selector: &'static str, by: f32, cx: &mut VisualTestContext) {
        let from = cx.debug_bounds(selector).unwrap().center();
        let to = point(from.x + px(by), from.y);
        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
    }

    fn two_files(name: &str) -> TempFolder {
        TempFolder::new(name, &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")])
    }

    #[gpui::test]
    fn the_dock_is_shown_beside_a_document_in_a_wide_window(cx: &mut TestAppContext) {
        let folder = two_files("dock-shown");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        assert_eq!(app.content(cx), Content::NoDoc);
        assert!(app.dock(cx).is_some(), "split mode keeps the dock without a file");
        app.open_file("a.rs", cx);
        let (dock, content) = (app.dock(cx).unwrap(), cx.debug_bounds("content").unwrap());
        assert_eq!((dock.left(), dock.top(), dock.bottom()), (content.right() + GAP, content.top(), content.bottom()));
        assert_eq!(dock.right(), px(1400. - 4.));

        resize(1099., cx);
        assert!(app.dock(cx).is_none(), "the window is narrow");
        resize(1100., cx);
        assert!(app.dock(cx).is_some());

        app.click("tab-codex:2", MouseButton::Left, cx);
        assert!(app.dock(cx).is_some(), "clicking a chat tab keeps the dock in split mode");
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        app.toggle(cx);
        assert!(app.dock(cx).is_none());
        app.toggle(cx);
        app.click("close-chat-beside", MouseButton::Left, cx);
        assert!(app.dock(cx).is_none());
        assert!(!app.frame.read_with(cx, |frame, _| frame.chat_beside));

        // Without an open conversation, the dock stays with the empty state.
        app.toggle(cx);
        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::NoChat));
        assert!(cx.debug_bounds("first-chat").is_some());
    }

    #[gpui::test]
    fn a_conversation_not_shown_yet_opens_in_the_dock(cx: &mut TestAppContext) {
        let folder = two_files("dock-new-pane");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        app.open_file("a.rs", cx);
        app.shell.read_with(cx, |shell, _| assert_eq!(shell.panes.len(), 1));
        // Like a link in the conversation to that of a task.
        app.focus_chat(CHAT, cx);
        app.activate("claude:4", cx);
        app.shell.read_with(cx, |shell, _| {
            assert_eq!(shell.dock, Some(Dock::Chat("claude:4".into())));
            assert_eq!((&shell.content, shell.panes.len()), (&Content::Doc(Doc::file("a.rs")), 2));
        });
        assert_eq!(app.keys("claude:4", cx), (false, true), "typing goes on in the dock");
    }

    #[gpui::test]
    fn the_same_pane_is_used_in_the_tab_and_in_the_dock(cx: &mut TestAppContext) {
        let api = backend::fake();
        let saved = Saved { chat_beside: true, ..Saved::default() };
        let (app, _, cx) = open_with_backend(&api, saved, cx);
        resize(1400., cx);
        app.frame.update(cx, |frame, cx| frame.new_chat(None, cx));
        cx.run_until_parked();
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        let key = app.store.read_with(cx, |store, _| store.state.active_key.clone()).unwrap();
        cx.simulate_input("ab");
        let pane = app.pane(&key, cx);

        app.open_file("a.rs", cx);
        assert_eq!(app.pane(&key, cx), pane);
        assert!(app.dock(cx).unwrap().contains(&cx.debug_bounds("send").unwrap().center()));
        app.focus_chat(&key, cx);
        cx.simulate_input("c");
        app.toggle(cx);
        let tab: &'static str = format!("tab-{key}").leak();
        app.click(tab, MouseButton::Left, cx);
        assert_eq!((app.pane(&key, cx), app.dock(cx)), (pane.clone(), None));
        assert_eq!(app.keys(&key, cx), (false, true));
        cx.simulate_input("d");

        app.toggle(cx);
        assert_eq!(app.pane(&key, cx), pane);
        app.click("send", MouseButton::Left, cx);
        assert!(api.calls.borrow().iter().any(|call| call.starts_with("prompt 1 \"abcd\"")), "{:?}", api.calls.borrow());
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));

        // Requests are answered there too, and a changed file opens beside it.
        let request = app.store.read_with(cx, |store, _| permission(store.state.session(&key).unwrap()));
        app.apply(Action::PermissionAdd { request }, cx);
        assert!(app.dock(cx).unwrap().contains(&cx.debug_bounds("permission-option-0").unwrap().center()));
        app.click("permission-option-0", MouseButton::Left, cx);
        assert!(api.calls.borrow().iter().any(|call| call.starts_with("permission ")));
        pane.update(cx, |_, cx| cx.emit(OpenDiff(Doc::commit("a.rs", "abc", None))));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::commit("a.rs", "abc", None)));
        assert!(app.dock(cx).is_some());
    }

    #[gpui::test]
    fn a_conversation_started_in_the_dock_opens_there(cx: &mut TestAppContext) {
        let api = backend::fake();
        let saved = Saved { chat_beside: true, ..Saved::default() };
        let (app, _, cx) = open_with_backend(&api, saved, cx);
        resize(1400., cx);
        app.frame.update(cx, |frame, cx| frame.new_chat(None, cx));
        cx.run_until_parked();
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        app.open_file("a.rs", cx);
        app.focus_chat("claude:1", cx);

        // What choosing another agent for an unused conversation does.
        app.store.update(cx, |store, cx| store.new_chat(Some("codex".into()), cx));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Connecting));
        assert!(app.dock(cx).is_some());
        api.opens.borrow()[1].give(backend::opened("2"));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat("codex:2".into())));
        assert_eq!(app.keys("codex:2", cx), (false, true));
    }

    #[gpui::test]
    fn the_dock_takes_no_focus_and_leaves_it_to_the_document(cx: &mut TestAppContext) {
        let folder = two_files("dock-focus");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        let (document, chat) = ((true, false), (false, true));
        assert_eq!(app.keys(CHAT, cx), chat);
        app.open_file("a.rs", cx);
        assert_eq!(app.keys(CHAT, cx), document);
        for _ in 0..2 {
            app.toggle(cx);
            assert_eq!(app.keys(CHAT, cx), document);
        }
        app.toggle(cx);
        // A press beside the text fields, on the empty part of the dock head and in the transcript.
        let dock = app.dock(cx).unwrap();
        for (x, y) in [(dock.right() - px(50.), 15.), (dock.left() + px(60.), 200.)] {
            cx.simulate_click(point(x, dock.top() + px(y)), Modifiers::default());
            cx.run_until_parked();
            assert_eq!(app.keys(CHAT, cx), document, "{y}");
        }
        // Clicking the conversation tab inside the dock focuses it.
        app.click("tab-codex:2", MouseButton::Left, cx);
        assert_eq!(app.keys(CHAT, cx), chat);

        app.focus_chat(CHAT, cx);
        assert_eq!(app.keys(CHAT, cx), chat);
        app.open_file("b.rs", cx);
        assert_eq!(app.keys(CHAT, cx), document, "an opened document gets the keys");
        app.focus_chat(CHAT, cx);
        app.click("close-chat-beside", MouseButton::Left, cx);
        assert_eq!(app.keys(CHAT, cx), document);

        app.toggle(cx);
        app.focus_chat(CHAT, cx);
        resize(1000., cx);
        assert_eq!(app.keys(CHAT, cx), document);
        resize(1400., cx);
        assert_eq!(app.keys(CHAT, cx), document);

        // Elsewhere the focus stays as well.
        cx.simulate_keystrokes(&command("shift-f"));
        cx.run_until_parked();
        let search = cx.update(|window, cx| window.focused(cx));
        app.toggle(cx);
        assert_eq!(cx.update(|window, cx| window.focused(cx)), search);
        assert_eq!(app.keys(CHAT, cx), (false, false));
    }

    #[gpui::test]
    fn the_dock_is_resized_within_the_window(cx: &mut TestAppContext) {
        let folder = two_files("dock-resize");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1500., cx);
        app.toggle(cx);
        app.open_file("a.rs", cx);
        assert_eq!(app.width(cx), DOCK_WIDTH);
        drag("dock-splitter", -40., cx);
        assert_eq!(app.width(cx), px(420.));
        drag("dock-splitter", 1000., cx);
        assert_eq!(app.width(cx), DOCK_MIN);
        drag("dock-splitter", -1000., cx);
        assert_eq!(app.width(cx), DOCK_MAX);

        // In a narrower window the dock gives way first; its own width is kept.
        app.frame.update(cx, |frame, cx| frame.reveal_side(SideView::Files, cx));
        resize(1100., cx);
        let near = |a: Pixels, b: Pixels| assert!((a - b).abs() < px(1.5), "{a:?} {b:?}");
        let side = |cx: &mut VisualTestContext| cx.debug_bounds("side-bar").unwrap().size.width;
        near(side(cx), SIDE_WIDTH);
        near(cx.debug_bounds("content").unwrap().size.width, CONTENT_MIN_WIDTH);
        assert_eq!(app.frame.read_with(cx, |frame, _| frame.dock_width), DOCK_MAX);
        // A wider side bar takes from it, down to its smallest width.
        let row = side(cx) + app.width(cx) + CONTENT_MIN_WIDTH + GAP * 2.;
        drag("side-splitter", 1000., cx);
        near(app.width(cx), DOCK_MIN);
        near(side(cx), row - CONTENT_MIN_WIDTH - DOCK_MIN - GAP * 2.);
        drag("side-splitter", -1000., cx);
        near(side(cx), SIDE_MIN);
        near(app.width(cx), row - CONTENT_MIN_WIDTH - SIDE_MIN - GAP * 2.);
        // A drag starts from the width that is shown.
        let before = app.width(cx);
        drag("dock-splitter", 30., cx);
        near(app.width(cx), before - px(30.));

        let place = cx.debug_bounds("dock-splitter").unwrap().center();
        cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: place, click_count: 2, ..Default::default() });
        cx.run_until_parked();
        assert_eq!(app.width(cx), DOCK_WIDTH);
    }

    #[gpui::test]
    fn the_choice_and_the_width_are_saved(cx: &mut TestAppContext) {
        let folder = two_files("dock-saved");
        cx.update(gpui_component::init);
        let store = cx.new(|_| Store::offline(sample_in(&folder)));
        let saved = Saved { chat_beside: true, dock_width: Some(px(500.)), ..Saved::default() };
        let (app, cx) = show(store, saved, cx);
        resize(1400., cx);
        app.open_file("a.rs", cx);
        assert_eq!(app.width(cx), px(500.));
        drag("dock-splitter", 40., cx);
        let saved = |cx: &mut VisualTestContext| app.frame.read_with(cx, |frame, _| frame.saved()["chat"].clone());
        assert_eq!(saved(cx), serde_json::json!({ "beside": true, "width": 460.0 }));
        drag("dock-splitter", 80., cx);
        app.toggle(cx);
        assert_eq!(saved(cx), serde_json::json!({ "beside": false }));
    }

    #[gpui::test]
    fn text_streamed_into_the_dock_redraws_nothing_else(cx: &mut TestAppContext) {
        let folder = two_files("dock-stream");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        app.open_file("a.rs", cx);
        let session = app.store.read_with(cx, |store, _| store.state.session(CHAT).unwrap().clone());
        let renders = |cx: &mut VisualTestContext| {
            let code = app.shell.read_with(cx, |shell, _| shell.code.clone());
            (app.renders(cx), code.read_with(cx, |code, _| code.renders))
        };
        // The first frame after the focus moved draws everything.
        app.apply(chunk(&session, "글 "), cx);
        let before = renders(cx);
        for _ in 0..5 {
            app.apply(chunk(&session, "글 "), cx);
        }
        assert_eq!(renders(cx), before);
        let items = app.store.read_with(cx, |store, _| store.state.session(CHAT).unwrap().items.len());
        assert_eq!(items, 1, "the text did arrive");
        assert!(app.dock(cx).is_some());
    }

    /// Searches past messages and chooses the first one.
    fn search(query: &str, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes(&command("shift-h"));
        cx.run_until_parked();
        cx.simulate_input(query);
        cx.run_until_parked();
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
    }

    #[gpui::test]
    fn a_found_message_is_scrolled_to_in_the_tab_and_in_the_dock(cx: &mut TestAppContext) {
        let folder = two_files("dock-reveal");
        let mut state = sample_in(&folder);
        let item = |i: usize| ChatItem::User {
            id: format!("m{i}"),
            text: format!("message-{i}-end"),
            started_at: None,
            duration_ms: None,
            attachments: vec![],
            tag: None,
            extra: Default::default(),
        };
        for key in [CHAT, "claude:4"] {
            state.sessions.iter_mut().find(|s| s.key == key).unwrap().items = (0..100).map(item).collect();
        }
        // Only one of them has the word.
        state.sessions.iter_mut().find(|s| s.key == "claude:4").unwrap().items.truncate(50);
        let (app, cx) = open(state, cx);
        resize(1400., cx);
        let top = |key: &str, cx: &mut VisualTestContext| app.pane(key, cx).read_with(cx, |pane, cx| pane.top_row(cx));
        assert!(top(CHAT, cx) > 60, "it starts at the end");
        search("message-60-end", cx);
        assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Chat(CHAT.into()), 60));

        // The document stays in front while the conversation is shown beside it.
        app.toggle(cx);
        app.open_file("a.rs", cx);
        search("message-70-end", cx);
        assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Doc(Doc::file("a.rs")), 70));
        // A conversation that wasn't shown yet.
        app.frame.update(cx, |frame, cx| frame.open_at("claude:4", Some("m20".into()), cx));
        cx.run_until_parked();
        assert_eq!((app.content(cx), top("claude:4", cx)), (Content::Doc(Doc::file("a.rs")), 20));

        resize(1000., cx);
        search("message-80-end", cx);
        assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Chat(CHAT.into()), 80));
    }

    #[gpui::test]
    fn split_mode_without_a_file_shows_no_doc_and_restores_behind_doc(cx: &mut TestAppContext) {
        let folder = two_files("dock-no-doc");
        let mut state = sample_in(&folder);
        let second = "/예시/website";
        state.sessions.push(crate::shell_demo::session("claude:web", second, 1));
        let (app, cx) = open(state, cx);
        resize(1400., cx);
        app.toggle(cx);
        assert_eq!(app.content(cx), Content::NoDoc);
        assert!(cx.debug_bounds("no-doc").is_some());
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat(CHAT.into())));

        // Turning split on while a conversation covers a file brings that file forward.
        app.toggle(cx);
        app.open_file("a.rs", cx);
        app.click("tab-codex:2", MouseButton::Left, cx);
        assert_eq!(app.content(cx), Content::Chat(CHAT.into()));
        app.toggle(cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat(CHAT.into())));

        // Switching folders in split mode restores a behind file in the destination folder too.
        app.frame.update(cx, |frame, cx| frame.select_folder(second.into(), cx));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::NoDoc);
        app.open_file("web.rs", cx);
        app.code(cx).update(cx, |code, cx| code.show_chat(cx));
        cx.run_until_parked();
        app.frame.update(cx, |frame, cx| frame.select_folder(folder.path().into(), cx));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        app.frame.update(cx, |frame, cx| frame.select_folder(second.into(), cx));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("web.rs")));
    }

    #[gpui::test]
    fn clicking_a_conversation_in_split_mode_keeps_the_document_and_focuses_the_chat(cx: &mut TestAppContext) {
        let folder = two_files("dock-keep-doc");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        assert_eq!(app.keys(CHAT, cx), (true, false));

        // Rail click keeps the document and focuses the clicked conversation.
        app.click("chat-claude:4", MouseButton::Left, cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("b.rs")));
        assert_eq!(app.keys("claude:4", cx), (false, true));

        // File click refocuses the editor; clicking an already-active dock tab refocuses the chat.
        app.click("doc-a.rs", MouseButton::Left, cx);
        assert_eq!(app.keys("claude:4", cx), (true, false));
        app.click("tab-claude:4", MouseButton::Left, cx);
        assert_eq!(app.keys("claude:4", cx), (false, true));

        // History back/forward keeps the document and focuses the conversation.
        app.frame.update(cx, |frame, cx| frame.step(true, cx));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.keys(CHAT, cx), (false, true));

        // Closing files while typing in the dock leaves focus in the dock.
        app.click("doc-a.rs", MouseButton::Middle, cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("b.rs")));
        assert_eq!(app.keys(CHAT, cx), (false, true));
        app.click("doc-b.rs", MouseButton::Middle, cx);
        assert_eq!(app.content(cx), Content::NoDoc);
        assert_eq!(app.keys(CHAT, cx), (false, true));
    }

    #[gpui::test]
    fn tabs_move_between_strips_when_splitting_and_unsplit(cx: &mut TestAppContext) {
        let folder = two_files("dock-strips");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        let assert_strips = |cx: &mut VisualTestContext, main: &[&str], dock: &[&str]| {
            let (got_main, got_dock) =
                app.shell.read_with(cx, |shell, cx| (shell.strip.read(cx).ids(), shell.dock_strip.read(cx).ids()));
            assert_eq!(got_main, main);
            assert_eq!(got_dock, dock);
        };
        assert_strips(cx, &["tab-codex:2", "tab-claude:4", "doc-a.rs", "doc-b.rs"], &[]);
        assert!(cx.debug_bounds("tab-divider").is_some());

        app.toggle(cx);
        assert_strips(cx, &["doc-a.rs", "doc-b.rs"], &["tab-codex:2", "tab-claude:4"]);
        assert!(cx.debug_bounds("tab-divider").is_none());

        // Each strip redraws only for its own tabs in split mode.
        let before = app.renders(cx);
        app.apply(Action::Busy { key: "codex:2".into(), busy: false }, cx);
        let after_busy = app.renders(cx);
        assert_eq!(after_busy[2], before[2], "chat change does not redraw doc strip");
        assert!(after_busy[3] > before[3], "chat change redraws dock strip");

        // Closing via Code (mouse clicks trigger window.refresh() across cached views in gpui).
        app.code(cx).update(cx, |code, cx| code.close(&Doc::file("a.rs"), cx));
        cx.run_until_parked();
        let after_close = app.renders(cx);
        assert!(after_close[2] > after_busy[2], "doc change redraws doc strip");
        assert_eq!(after_close[3], after_busy[3], "doc change does not redraw dock strip");

        // Narrowing and widening move tabs back together and split them again.
        resize(1000., cx);
        assert_strips(cx, &["tab-codex:2", "tab-claude:4", "doc-b.rs"], &[]);
        assert!(cx.debug_bounds("tab-divider").is_some());
        resize(1400., cx);
        assert_strips(cx, &["doc-b.rs"], &["tab-codex:2", "tab-claude:4"]);
        assert!(cx.debug_bounds("tab-divider").is_none());

        app.toggle(cx);
        assert_strips(cx, &["tab-codex:2", "tab-claude:4", "doc-b.rs"], &[]);
        assert!(cx.debug_bounds("tab-divider").is_some());
    }

    #[gpui::test]
    fn closing_last_conversation_and_last_file_in_split_mode(cx: &mut TestAppContext) {
        let folder = two_files("dock-close-last");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        app.open_file("a.rs", cx);

        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::NoChat));
        assert!(cx.debug_bounds("first-chat").is_some());
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));

        app.click("doc-a.rs", MouseButton::Middle, cx);
        assert_eq!(app.content(cx), Content::NoDoc);
        assert!(cx.debug_bounds("no-doc").is_some());
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::NoChat));
    }

    #[gpui::test]
    fn new_chat_in_split_mode_connects_in_the_dock_and_keeps_the_document(cx: &mut TestAppContext) {
        let api = backend::fake();
        let saved = Saved { chat_beside: true, ..Saved::default() };
        let (app, _, cx) = open_with_backend(&api, saved, cx);
        resize(1400., cx);
        app.open_file("a.rs", cx);
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::NoChat));

        // Start from the empty-dock "새 대화" button.
        app.click("first-chat", MouseButton::Left, cx);
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Connecting));
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        api.opens.borrow()[0].give(backend::opened("1"));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat("claude:1".into())));
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.keys("claude:1", cx), (false, true));

        // Start from the rail '+' button.
        app.open_file("b.rs", cx);
        assert_eq!(app.keys("claude:1", cx), (true, false));
        app.click("new-chat", MouseButton::Left, cx);
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Connecting));
        assert_eq!(app.content(cx), Content::Doc(Doc::file("b.rs")));
        api.opens.borrow()[1].give(backend::opened("2"));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat("claude:2".into())));
        assert_eq!(app.keys("claude:2", cx), (false, true));

        // Retry after login also stays in the dock and keeps the document.
        app.frame.update(cx, |frame, cx| frame.retry("codex".into(), "default".into(), cx));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Connecting));
        assert_eq!(app.content(cx), Content::Doc(Doc::file("b.rs")));
        api.opens.borrow()[2].give(backend::opened("3"));
        cx.run_until_parked();
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat("codex:3".into())));
        assert_eq!(app.keys("codex:3", cx), (false, true));
    }

    #[gpui::test]
    fn close_shortcut_closes_the_focused_side_in_split_mode(cx: &mut TestAppContext) {
        let folder = two_files("dock-close-shortcut");
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1400., cx);
        app.toggle(cx);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);

        // Focused in the editor: closes the front document.
        assert_eq!(app.keys("claude:4", cx), (true, false));
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat("claude:4".into())));

        // Focused in the dock: closes the shown conversation, keeping the document.
        app.focus_chat("claude:4", cx);
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::Chat(CHAT.into())));

        // Closing the last conversation while focused in the dock leaves the document open.
        app.focus_chat(CHAT, cx);
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert_eq!(app.shell.read_with(cx, |shell, _| shell.dock.clone()), Some(Dock::NoChat));

        // Pressing close again while focused in the empty dock must not close the document.
        let dock_focus = app.shell.read_with(cx, |shell, _| shell.dock_focus.clone());
        cx.update(|window, cx| dock_focus.focus(window, cx));
        cx.run_until_parked();
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));

        // Refocusing the editor closes the document.
        app.click("doc-a.rs", MouseButton::Left, cx);
        cx.simulate_keystrokes(&command("w"));
        cx.run_until_parked();
        assert_eq!(app.content(cx), Content::NoDoc);
    }

    fn tab_menu_pick(app: &Opened, selector: &'static str, keys: &str, cx: &mut VisualTestContext) {
        app.click(selector, MouseButton::Right, cx);
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }

    #[gpui::test]
    fn tab_menu_closes_each_group_independently_in_split_mode(cx: &mut TestAppContext) {
        let folder = TempFolder::new("dock-tab-menu", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("c.rs", "fn c() {}\n")]);
        let (app, cx) = open(sample_in(&folder), cx);
        resize(1600., cx);
        app.frame.update(cx, |frame, cx| frame.set_dock_width(px(640.), cx));
        cx.run_until_parked();
        app.toggle(cx);
        let strip_ids = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, cx| shell.strip.read(cx).ids());
        let dock_ids = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, cx| shell.dock_strip.read(cx).ids());
        let dock = |cx: &mut VisualTestContext| app.shell.read_with(cx, |shell, _| shell.dock.clone());
        let open_all_chats = |cx: &mut VisualTestContext| {
            app.click("chat-codex:2", MouseButton::Left, cx);
            app.click("chat-antigravity:3", MouseButton::Left, cx);
            app.click("chat-claude:4", MouseButton::Left, cx);
        };
        let open_all_docs = |cx: &mut VisualTestContext| {
            app.open_file("a.rs", cx);
            app.open_file("b.rs", cx);
            app.open_file("c.rs", cx);
        };

        open_all_chats(cx);
        open_all_docs(cx);
        assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
        assert_eq!(dock(cx), Some(Dock::Chat("claude:4".into())));
        assert_eq!(app.content(cx), Content::Doc(Doc::file("c.rs")));

        // Right-clicking an inactive tab in either strip does not activate it.
        tab_menu_pick(&app, "tab-codex:2", "escape", cx);
        assert_eq!(dock(cx), Some(Dock::Chat("claude:4".into())));
        tab_menu_pick(&app, "doc-a.rs", "escape", cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("c.rs")));

        // Conversation tabs in the dock strip never close docs.
        // "닫기" on middle tab.
        tab_menu_pick(&app, "tab-antigravity:3", "down enter", cx);
        assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-claude:4"]);
        assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        // "다른 탭 모두 닫기" on inactive tab-codex:2 keeps and activates it.
        tab_menu_pick(&app, "tab-codex:2", "down down enter", cx);
        assert_eq!(dock_ids(cx), ["tab-codex:2"]);
        assert_eq!(dock(cx), Some(Dock::Chat("codex:2".into())));
        assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        // "왼쪽 닫기" is disabled on first chat tab, so down down down hits "오른쪽 닫기".
        open_all_chats(cx);
        app.click("tab-claude:4", MouseButton::Left, cx);
        tab_menu_pick(&app, "tab-codex:2", "down down down enter", cx);
        assert_eq!(dock_ids(cx), ["tab-codex:2"]);
        assert_eq!(dock(cx), Some(Dock::Chat("codex:2".into())));
        // "오른쪽 닫기" is disabled on last chat tab, so up up hits "왼쪽 닫기".
        open_all_chats(cx);
        app.click("tab-codex:2", MouseButton::Left, cx);
        tab_menu_pick(&app, "tab-claude:4", "up up enter", cx);
        assert_eq!(dock_ids(cx), ["tab-claude:4"]);
        assert_eq!(dock(cx), Some(Dock::Chat("claude:4".into())));
        // Single chat tab: down down hits "모두 닫기", showing Dock::NoChat while docs stay.
        tab_menu_pick(&app, "tab-claude:4", "down down enter", cx);
        assert!(dock_ids(cx).is_empty());
        assert_eq!(dock(cx), Some(Dock::NoChat));
        assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("c.rs")));

        // File tabs in the main strip never close chats.
        open_all_chats(cx);
        tab_menu_pick(&app, "doc-b.rs", "down enter", cx);
        assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-c.rs"]);
        assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
        tab_menu_pick(&app, "doc-a.rs", "down down enter", cx);
        assert_eq!(strip_ids(cx), ["doc-a.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        open_all_docs(cx);
        // "왼쪽 닫기" is disabled on doc-a.rs, so down down down hits "오른쪽 닫기".
        tab_menu_pick(&app, "doc-a.rs", "down down down enter", cx);
        assert_eq!(strip_ids(cx), ["doc-a.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        open_all_docs(cx);
        app.click("doc-a.rs", MouseButton::Left, cx);
        // "오른쪽 닫기" is disabled on doc-c.rs, so up up hits "왼쪽 닫기".
        tab_menu_pick(&app, "doc-c.rs", "up up enter", cx);
        assert_eq!(strip_ids(cx), ["doc-c.rs"]);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("c.rs")));
        // Single doc tab: down down hits "모두 닫기", showing Content::NoDoc while chats stay.
        tab_menu_pick(&app, "doc-c.rs", "down down enter", cx);
        assert!(strip_ids(cx).is_empty());
        assert_eq!(app.content(cx), Content::NoDoc);
        assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
        assert_eq!(dock(cx), Some(Dock::Chat("claude:4".into())));
    }
}
