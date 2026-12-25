//! The conversation beside the document in front ("대화 옆에 보기"), in a card right of the content.
//!
//! It is the pane of the conversation's tab, so typed text, scroll place and focus stay when it goes
//! from one place to the other. The content shows a document while this is shown, so a pane is never
//! drawn twice.

use gpui::{prelude::*, *};
use gpui_component::spinner::Spinner;
use gpui_kit_assets::IconName;

use super::{CONTENT_MIN_WIDTH, Content, Shell, Splitter, clamp_side};
use crate::{
    chat_pane::{ChatPane, OpenDiff},
    shell_frame::{DOCK_MAX, DOCK_MIN, Frame},
    shell_menu::icon_button,
    store::Store,
    terminal_panel::GAP,
    theme::tokens,
};

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Dock {
    Chat(String),
    /// A conversation started in the dock isn't open yet, and what it replaces is gone.
    Connecting,
}

/// The width shown for the wanted one, in a row of the content and the dock this wide.
fn clamp_dock(wanted: Pixels, row: Pixels) -> Pixels {
    wanted.min(row - CONTENT_MIN_WIDTH - GAP).clamp(DOCK_MIN, DOCK_MAX)
}

impl Shell {
    /// What belongs beside this content.
    pub(super) fn wanted_dock(&self, content: &Content, window: &Window, cx: &App) -> Option<Dock> {
        let frame = self.frame.read(cx);
        if !(frame.is_chat_beside(window) && matches!(content, Content::Doc(_))) {
            return None;
        }
        let store = frame.store.read(cx);
        match frame.tabs.shown(&store.state) {
            Some(key) => Some(Dock::Chat(key.to_owned())),
            None => store.connecting.is_some().then_some(Dock::Connecting),
        }
    }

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
            Some(Dock::Chat(key)) => self.panes[key].focus_handle(cx),
            Some(Dock::Connecting) => self.dock_focus.clone(),
            None => return self.focus_content(window, cx),
        };
        window.defer(cx, move |window, cx| focus.focus(window, cx));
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
        let close = icon_button("close-chat-beside", IconName::Close, 14., 26., cx)
            .cursor_pointer()
            .named("대화 옆에 보기 닫기")
            .on_click(cx.listener(|this, _, _, cx| this.frame.update(cx, Frame::toggle_chat_beside)));
        // Lines up with the tabs beside it, like `.pro-pane-head`.
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .h(px(30.))
            .pl(px(12.))
            .pr(px(8.))
            .border_b_1()
            .border_color(t.border)
            .text_size(px(12.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(t.text_2)
            .child("대화")
            .child(close);
        let shown = match dock {
            Dock::Chat(key) => self.panes.get(key).map(|pane| {
                pane.clone().cached(StyleRefinement::default().size_full()).into_any_element()
            }),
            Dock::Connecting => Some(
                div().flex().size_full().items_center().justify_center().child(Spinner::new()).into_any_element(),
            ),
        };
        let body = div()
            .flex_1()
            .min_h_0()
            .track_focus(&self.dock_focus)
            // A press beside the text fields leaves the focus where it is, as in the tab.
            .on_any_mouse_down(|_, window, _| window.prevent_default())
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
        shell::tests::{Opened, command, open, open_with_backend, sample_in, show},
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
        assert!(app.dock(cx).is_none(), "the conversation is in front");
        app.open_file("a.rs", cx);
        let (dock, content) = (app.dock(cx).unwrap(), cx.debug_bounds("content").unwrap());
        assert_eq!((dock.left(), dock.top(), dock.bottom()), (content.right() + GAP, content.top(), content.bottom()));
        assert_eq!(dock.right(), px(1400. - 4.));

        resize(1099., cx);
        assert!(app.dock(cx).is_none(), "the window is narrow");
        resize(1100., cx);
        assert!(app.dock(cx).is_some());

        app.click("tab-codex:2", MouseButton::Left, cx);
        assert!(app.dock(cx).is_none());
        app.click("doc-a.rs", MouseButton::Left, cx);
        assert!(app.dock(cx).is_some());
        app.toggle(cx);
        assert!(app.dock(cx).is_none());
        app.toggle(cx);
        app.click("close-chat-beside", MouseButton::Left, cx);
        assert!(app.dock(cx).is_none());
        assert!(!app.frame.read_with(cx, |frame, _| frame.chat_beside));

        // Without an open conversation there is nothing to show.
        app.toggle(cx);
        app.click("tab-codex:2", MouseButton::Middle, cx);
        assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
        assert!(app.dock(cx).is_none());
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
        let tab: &'static str = format!("tab-{key}").leak();
        app.click(tab, MouseButton::Left, cx);
        assert_eq!((app.pane(&key, cx), app.dock(cx)), (pane.clone(), None));
        assert_eq!(app.keys(&key, cx), (false, true));
        cx.simulate_input("d");

        app.open_file("a.rs", cx);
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
        // A press beside the text fields, on the card's head and in the transcript.
        let dock = app.dock(cx).unwrap();
        for y in [15., 200.] {
            cx.simulate_click(point(dock.left() + px(60.), dock.top() + px(y)), Modifiers::default());
            cx.run_until_parked();
            assert_eq!(app.keys(CHAT, cx), document, "{y}");
        }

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
        app.frame.update(cx, |frame, cx| frame.open_at("claude:4", Some("m20".into()), true, cx));
        cx.run_until_parked();
        assert_eq!((app.content(cx), top("claude:4", cx)), (Content::Doc(Doc::file("a.rs")), 20));

        resize(1000., cx);
        search("message-80-end", cx);
        assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Chat(CHAT.into()), 80));
    }
}
