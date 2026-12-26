use super::*;
use crate::{
    code::{Doc, tests::TempFolder},
    panes::{GroupId, Item, Kind, Layout, Zone},
    shell::tests::{Content, Opened, command, open, open_with_backend, sample_in, show},
    shell_demo::{chunk, permission},
    shell_frame::{DOCK_WIDTH, PANE_MIN_W, SideView},
    shell_saved::Saved,
    store::tests as backend,
};
use baton_model::{Action, ChatItem};
use std::{collections::BTreeMap, prelude::v1::test};

const CHAT: &str = "codex:2";

fn bounds_of(selector: String, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
    let leaked: &'static str = selector.leak();
    cx.debug_bounds(leaked)
}

impl Opened {
    fn group_ids(&self, cx: &mut VisualTestContext) -> Vec<GroupId> {
        self.frame.read_with(cx, |frame, _| {
            frame.layout().map(|l| l.groups().into_iter().map(|g| g.id).collect()).unwrap_or_default()
        })
    }

    fn is_collapsed(&self, cx: &mut VisualTestContext) -> bool {
        self.shell.read_with(cx, |shell, _| shell.collapsed)
    }

    fn group_bounds(&self, gid: GroupId, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
        bounds_of(format!("pane-group-{gid}"), cx)
    }

    fn body_bounds(&self, gid: GroupId, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
        bounds_of(format!("pane-body-{gid}"), cx)
    }

    fn group_body(&self, gid: GroupId, cx: &mut VisualTestContext) -> Option<PaneBody> {
        self.shell.read_with(cx, |shell, _| shell.pane_bodies.get(&Some(gid)).cloned())
    }

    fn chat_home(&self, cx: &mut VisualTestContext) -> Option<GroupId> {
        self.frame.read_with(cx, |frame, _| frame.layout()?.home(Kind::Chat))
    }

    fn doc_home(&self, cx: &mut VisualTestContext) -> Option<GroupId> {
        self.frame.read_with(cx, |frame, _| frame.layout()?.home(Kind::Doc))
    }

    fn dock(&self, cx: &mut VisualTestContext) -> Option<Bounds<Pixels>> {
        if self.is_collapsed(cx) {
            return None;
        }
        let chats = self.chat_home(cx)?;
        self.group_bounds(chats, cx)
    }

    fn dock_body(&self, cx: &mut VisualTestContext) -> Option<PaneBody> {
        if self.is_collapsed(cx) {
            return None;
        }
        let chats = self.chat_home(cx)?;
        self.group_body(chats, cx)
    }

    fn doc_home_body(&self, cx: &mut VisualTestContext) -> Option<PaneBody> {
        if self.is_collapsed(cx) {
            return None;
        }
        let docs = self.doc_home(cx)?;
        self.group_body(docs, cx)
    }

    fn toggle(&self, cx: &mut VisualTestContext) {
        self.click("toggle-chat-beside", MouseButton::Left, cx);
    }

    fn pane(&self, key: &str, cx: &mut VisualTestContext) -> Entity<ChatPane> {
        self.shell.read_with(cx, |shell, _| shell.panes[key].clone())
    }

    fn doc_pane_of(&self, gid: GroupId, cx: &mut VisualTestContext) -> Entity<DocPane> {
        self.shell.read_with(cx, |shell, _| shell.doc_panes[&Some(gid)].clone())
    }

    fn focus_chat(&self, key: &str, cx: &mut VisualTestContext) {
        let pane = self.pane(key, cx);
        cx.update(|window, cx| pane.focus_handle(cx).focus(window, cx));
        cx.run_until_parked();
    }

    fn focus_group_doc(&self, gid: GroupId, cx: &mut VisualTestContext) {
        let pane = self.doc_pane_of(gid, cx);
        pane.update_in(cx, |pane, window, cx| pane.focus(window, cx));
        cx.run_until_parked();
    }

    /// Whether the keys go to any visible document and to this conversation.
    fn keys(&self, key: &str, cx: &mut VisualTestContext) -> (bool, bool) {
        let pane = self.pane(key, cx);
        cx.update(|window, cx| {
            let focused = window.focused(cx);
            let doc_focused = self.shell.read(cx).doc_panes.values().any(|dp| dp.read(cx).has_focus(window, cx));
            (doc_focused, Some(pane.focus_handle(cx)) == focused)
        })
    }
}

fn resize(width: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(size(px(width), px(800.)));
    cx.run_until_parked();
}

fn drag_divider(selector: &'static str, dx: f32, dy: f32, cx: &mut VisualTestContext) {
    let from = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
    let to = point(from.x + px(dx), from.y + px(dy));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn drag_tab_to_point(tab_selector: &'static str, to: Point<Pixels>, cx: &mut VisualTestContext) {
    let from = cx.debug_bounds(tab_selector).unwrap_or_else(|| panic!("{tab_selector} is not drawn")).center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(from + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
}

fn two_files(name: &str) -> TempFolder {
    TempFolder::new(name, &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")])
}

fn tab_menu_pick(app: &Opened, selector: &'static str, keys: &str, cx: &mut VisualTestContext) {
    app.click(selector, MouseButton::Right, cx);
    cx.simulate_keystrokes(keys);
    cx.run_until_parked();
}

fn near(a: Pixels, b: Pixels) {
    assert!((a - b).abs() < px(2.0), "{a:?} vs {b:?}");
}

// ---- ported from shell_dock.rs ----

#[gpui::test]
fn the_dock_is_shown_beside_a_document_in_a_wide_window(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-shown");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.toggle(cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    assert!(app.dock(cx).is_some(), "beside mode keeps the chat home without a file");
    app.open_file("a.rs", cx);
    let docs_id = app.doc_home(cx).unwrap();
    let (dock, left) = (app.dock(cx).unwrap(), app.group_bounds(docs_id, cx).unwrap());
    near(dock.left(), left.right() + GAP);
    assert_eq!((dock.top(), dock.bottom()), (left.top(), left.bottom()));
    near(dock.right(), px(1400. - 4.));

    resize(1099., cx);
    assert!(app.is_collapsed(cx), "the window is narrow");
    assert!(app.dock(cx).is_none());
    resize(1100., cx);
    assert!(!app.is_collapsed(cx));
    assert!(app.dock(cx).is_some());

    app.click("tab-codex:2", MouseButton::Left, cx);
    assert!(app.dock(cx).is_some(), "clicking a chat tab keeps beside mode");
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    app.toggle(cx);
    assert!(app.dock(cx).is_none());
    app.toggle(cx);
    app.click("close-chat-beside", MouseButton::Left, cx);
    assert!(app.dock(cx).is_none());
    assert!(!app.frame.read_with(cx, |frame, _| frame.is_beside()));

    // Without an open conversation, the chat home stays with the empty state.
    app.toggle(cx);
    app.click("tab-codex:2", MouseButton::Middle, cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));
    assert!(cx.debug_bounds("first-chat").is_some());
}

#[gpui::test]
fn a_conversation_not_shown_yet_opens_in_the_dock(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-new-pane");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    app.shell.read_with(cx, |shell, _| assert_eq!(shell.panes.len(), 1));
    app.focus_chat(CHAT, cx);
    app.activate("claude:4", cx);
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:4".into())));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    app.shell.read_with(cx, |shell, _| assert_eq!(shell.panes.len(), 2));
    assert_eq!(app.keys("claude:4", cx), (false, true), "typing goes on in the chat home");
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
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));

    // Requests are answered there too, and a changed file opens beside it.
    let request = app.store.read_with(cx, |store, _| permission(store.state.session(&key).unwrap()));
    app.apply(Action::PermissionAdd { request }, cx);
    assert!(app.dock(cx).unwrap().contains(&cx.debug_bounds("permission-option-0").unwrap().center()));
    app.click("permission-option-0", MouseButton::Left, cx);
    assert!(api.calls.borrow().iter().any(|call| call.starts_with("permission ")));
    pane.update(cx, |_, cx| cx.emit(OpenDiff(Doc::commit("a.rs", "abc", None))));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::commit("a.rs", "abc", None))));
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

    app.store.update(cx, |store, cx| store.new_chat(Some("codex".into()), cx));
    cx.run_until_parked();
    assert!(matches!(app.dock_body(cx), Some(PaneBody::Connecting { compact: true, .. })));
    assert!(app.dock(cx).is_some());
    api.opens.borrow()[1].give(backend::opened("2"));
    cx.run_until_parked();
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("codex:2".into())));
    assert_eq!(app.keys("codex:2", cx), (false, true));
}

#[gpui::test]
fn the_dock_takes_no_focus_and_leaves_it_to_the_document(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-focus");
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
    // A press beside the text fields activates the group without stealing keyboard focus from the editor.
    let dock = app.dock(cx).unwrap();
    for (x, y) in [(dock.right() - px(50.), 15.), (dock.left() + px(60.), 200.)] {
        cx.simulate_click(point(x, dock.top() + px(y)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(app.keys(CHAT, cx), document, "{y}");
    }
    // Clicking the conversation tab inside the chat home focuses it.
    app.click("tab-codex:2", MouseButton::Left, cx);
    assert_eq!(app.keys(CHAT, cx), chat);

    app.focus_chat(CHAT, cx);
    assert_eq!(app.keys(CHAT, cx), chat);
    app.open_file("b.rs", cx);
    assert_eq!(app.keys(CHAT, cx), document, "an opened document gets the keys");
    app.click("close-chat-beside", MouseButton::Left, cx);
    assert_eq!(app.keys(CHAT, cx), document);

    // Narrowing while focused in the document keeps the document; narrowing while focused in chat keeps chat.
    app.toggle(cx);
    assert_eq!(app.keys(CHAT, cx), document);
    resize(1000., cx);
    assert_eq!(app.keys(CHAT, cx), document);
    resize(1400., cx);
    assert_eq!(app.keys(CHAT, cx), document);
    app.focus_chat(CHAT, cx);
    resize(1000., cx);
    assert_eq!(app.keys(CHAT, cx), chat);
    resize(1400., cx);
    assert_eq!(app.keys(CHAT, cx), chat);

    // Elsewhere the focus stays as well.
    cx.simulate_keystrokes(&command("shift-f"));
    cx.run_until_parked();
    let search = cx.update(|window, cx| window.focused(cx));
    app.toggle(cx);
    assert_eq!(cx.update(|window, cx| window.focused(cx)), search);
    assert_eq!(app.keys(CHAT, cx), (false, false));
}

#[gpui::test]
fn divider_drag_and_double_click_equalize(cx: &mut TestAppContext) {
    let folder = two_files("panes-divider-resize");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1500., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    let docs_id = app.doc_home(cx).unwrap();
    let chats_id = app.chat_home(cx).unwrap();
    let chat_w = |cx: &mut VisualTestContext| app.group_bounds(chats_id, cx).unwrap().size.width;
    let doc_w = |cx: &mut VisualTestContext| app.group_bounds(docs_id, cx).unwrap().size.width;

    near(chat_w(cx), DOCK_WIDTH);
    drag_divider("pane-divider-0", -40., 0., cx);
    near(chat_w(cx), px(420.));
    // Drag far right: chats home clamps at PANE_MIN_W (280 px).
    drag_divider("pane-divider-0", 1000., 0., cx);
    near(chat_w(cx), px(PANE_MIN_W));
    // Drag far left: docs home clamps at PANE_MIN_W (280 px).
    drag_divider("pane-divider-0", -1000., 0., cx);
    near(doc_w(cx), px(PANE_MIN_W));

    // Double-clicking the divider equalizes the two neighbours (50/50).
    let place = cx.debug_bounds("pane-divider-0").unwrap().center();
    cx.simulate_event(MouseDownEvent { button: MouseButton::Left, position: place, click_count: 2, ..Default::default() });
    cx.run_until_parked();
    near(doc_w(cx), chat_w(cx));
}

#[gpui::test]
fn text_streamed_into_the_dock_redraws_nothing_else(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-stream");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    let docs_id = app.doc_home(cx).unwrap();
    let chats_id = app.chat_home(cx).unwrap();
    let session = app.store.read_with(cx, |store, _| store.state.session(CHAT).unwrap().clone());
    let renders = |cx: &mut VisualTestContext| {
        let doc_pane = app.doc_pane_of(docs_id, cx);
        let doc_strip = app.strip_of(docs_id, cx);
        let chat_strip = app.strip_of(chats_id, cx);
        app.shell.read_with(cx, |shell, cx| {
            (
                shell.title.read(cx).renders,
                shell.rail.read(cx).renders,
                doc_strip.read(cx).renders,
                chat_strip.read(cx).renders,
                doc_pane.read(cx).renders,
            )
        })
    };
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
    let folder = two_files("panes-dock-reveal");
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
    state.sessions.iter_mut().find(|s| s.key == "claude:4").unwrap().items.truncate(50);
    let (app, cx) = open(state, cx);
    resize(1400., cx);
    let top = |key: &str, cx: &mut VisualTestContext| app.pane(key, cx).read_with(cx, |pane, cx| pane.top_row(cx));
    assert!(top(CHAT, cx) > 60, "it starts at the end");
    search("message-60-end", cx);
    assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Chat(CHAT.into()), 60));

    // The document stays in front on the left while the conversation is shown beside it.
    app.toggle(cx);
    app.open_file("a.rs", cx);
    search("message-70-end", cx);
    assert_eq!((app.doc_home_body(cx), top(CHAT, cx)), (Some(PaneBody::Doc(Doc::file("a.rs"))), 70));
    app.frame.update(cx, |frame, cx| frame.open_at("claude:4", Some("m20".into()), cx));
    cx.run_until_parked();
    assert_eq!((app.doc_home_body(cx), top("claude:4", cx)), (Some(PaneBody::Doc(Doc::file("a.rs"))), 20));

    resize(1000., cx);
    search("message-80-end", cx);
    assert_eq!((app.content(cx), top(CHAT, cx)), (Content::Chat(CHAT.into()), 80));
}

#[gpui::test]
fn split_mode_without_a_file_shows_no_doc_and_restores_behind_doc(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-no-doc");
    let mut state = sample_in(&folder);
    let second = "/예시/website";
    state.sessions.push(crate::shell_demo::session("claude:web", second, 1));
    let (app, cx) = open(state, cx);
    resize(1400., cx);
    app.toggle(cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    assert!(cx.debug_bounds("no-doc").is_some());
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat(CHAT.into())));

    // Turning beside on while a conversation covers a file brings that file into the doc home.
    app.toggle(cx);
    app.open_file("a.rs", cx);
    app.click("tab-codex:2", MouseButton::Left, cx);
    assert_eq!(app.content(cx), Content::Chat(CHAT.into()));
    app.toggle(cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat(CHAT.into())));

    // Switching folders preserves each folder's layout and open document.
    app.frame.update(cx, |frame, cx| frame.select_folder(second.into(), cx));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    app.open_file("web.rs", cx);
    app.frame.update(cx, |frame, cx| frame.select_folder(folder.path().into(), cx));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    app.frame.update(cx, |frame, cx| frame.select_folder(second.into(), cx));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("web.rs"))));
}

#[gpui::test]
fn clicking_a_conversation_in_split_mode_keeps_the_document_and_focuses_the_chat(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-keep-doc");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    assert_eq!(app.keys(CHAT, cx), (true, false));

    // Rail click keeps the document and focuses the clicked conversation.
    app.click("chat-claude:4", MouseButton::Left, cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    assert_eq!(app.keys("claude:4", cx), (false, true));

    // File click refocuses the editor; clicking an already-active chat tab refocuses the chat.
    app.click("doc-a.rs", MouseButton::Left, cx);
    assert_eq!(app.keys("claude:4", cx), (true, false));
    app.click("tab-claude:4", MouseButton::Left, cx);
    assert_eq!(app.keys("claude:4", cx), (false, true));

    // History back/forward keeps the document and focuses the conversation.
    app.frame.update(cx, |frame, cx| frame.step(true, cx));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.keys(CHAT, cx), (false, true));

    // Middle-closing files while typing in the chat home leaves focus in the chat home.
    app.click("doc-a.rs", MouseButton::Middle, cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    assert_eq!(app.keys(CHAT, cx), (false, true));
    app.click("doc-b.rs", MouseButton::Middle, cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    assert_eq!(app.keys(CHAT, cx), (false, true));
}

#[gpui::test]
fn tabs_move_between_strips_when_splitting_and_unsplit(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-strips");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.click("chat-claude:4", MouseButton::Left, cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    assert_eq!(app.strip(cx).read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-claude:4", "doc-a.rs", "doc-b.rs"]);
    assert!(cx.debug_bounds("tab-divider").is_some());

    app.toggle(cx);
    let docs_id = app.doc_home(cx).unwrap();
    let chats_id = app.chat_home(cx).unwrap();
    let doc_strip = app.strip_of(docs_id, cx);
    let chat_strip = app.strip_of(chats_id, cx);
    assert_eq!(doc_strip.read_with(cx, |s, _| s.ids()), ["doc-a.rs", "doc-b.rs"]);
    assert_eq!(chat_strip.read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-claude:4"]);
    assert!(cx.debug_bounds("tab-divider").is_none());

    // Each strip redraws only for its own tabs.
    let before = (doc_strip.read_with(cx, |s, _| s.renders), chat_strip.read_with(cx, |s, _| s.renders));
    app.apply(Action::Busy { key: "codex:2".into(), busy: false }, cx);
    let after_busy = (doc_strip.read_with(cx, |s, _| s.renders), chat_strip.read_with(cx, |s, _| s.renders));
    assert_eq!(after_busy.0, before.0, "chat change does not redraw doc strip");
    assert!(after_busy.1 > before.1, "chat change redraws chat strip");

    app.code(cx).update(cx, |code, cx| code.close(&Doc::file("a.rs"), cx));
    cx.run_until_parked();
    let after_close = (doc_strip.read_with(cx, |s, _| s.renders), chat_strip.read_with(cx, |s, _| s.renders));
    assert!(after_close.0 > after_busy.0, "doc change redraws doc strip");
    assert_eq!(after_close.1, after_busy.1, "doc change does not redraw chat strip");

    // Narrowing collapses to one strip with divider; widening restores separate strips.
    resize(1000., cx);
    assert!(app.is_collapsed(cx));
    assert_eq!(app.strip(cx).read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-claude:4", "doc-b.rs"]);
    assert!(cx.debug_bounds("tab-divider").is_some());
    resize(1400., cx);
    assert!(!app.is_collapsed(cx));
    assert_eq!(app.strip_of(docs_id, cx).read_with(cx, |s, _| s.ids()), ["doc-b.rs"]);
    assert_eq!(app.strip_of(chats_id, cx).read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-claude:4"]);
    assert!(cx.debug_bounds("tab-divider").is_none());

    app.toggle(cx);
    assert_eq!(app.strip(cx).read_with(cx, |s, _| s.ids()), ["tab-codex:2", "tab-claude:4", "doc-b.rs"]);
    assert!(cx.debug_bounds("tab-divider").is_some());
}

#[gpui::test]
fn closing_last_conversation_and_last_file_in_split_mode(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-close-last");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);

    app.click("tab-codex:2", MouseButton::Middle, cx);
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));
    assert!(cx.debug_bounds("first-chat").is_some());
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));

    app.click("doc-a.rs", MouseButton::Middle, cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    assert!(cx.debug_bounds("no-doc").is_some());
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));
}

#[gpui::test]
fn new_chat_in_split_mode_connects_in_the_dock_and_keeps_the_document(cx: &mut TestAppContext) {
    let api = backend::fake();
    let saved = Saved { chat_beside: true, ..Saved::default() };
    let (app, _, cx) = open_with_backend(&api, saved, cx);
    resize(1400., cx);
    app.open_file("a.rs", cx);
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));

    // Start from the empty-dock "새 대화" button.
    app.click("first-chat", MouseButton::Left, cx);
    assert!(matches!(app.dock_body(cx), Some(PaneBody::Connecting { compact: true, .. })));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    api.opens.borrow()[0].give(backend::opened("1"));
    cx.run_until_parked();
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:1".into())));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.keys("claude:1", cx), (false, true));

    // Start from the rail '+' button.
    app.open_file("b.rs", cx);
    assert_eq!(app.keys("claude:1", cx), (true, false));
    app.click("new-chat", MouseButton::Left, cx);
    assert!(matches!(app.dock_body(cx), Some(PaneBody::Connecting { compact: true, .. })));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    api.opens.borrow()[1].give(backend::opened("2"));
    cx.run_until_parked();
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:2".into())));
    assert_eq!(app.keys("claude:2", cx), (false, true));

    // Retry after login also stays in the chat home and keeps the document.
    app.frame.update(cx, |frame, cx| frame.retry("codex".into(), "default".into(), cx));
    cx.run_until_parked();
    assert!(matches!(app.dock_body(cx), Some(PaneBody::Connecting { compact: true, .. })));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    api.opens.borrow()[2].give(backend::opened("3"));
    cx.run_until_parked();
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("codex:3".into())));
    assert_eq!(app.keys("codex:3", cx), (false, true));
}

#[gpui::test]
fn close_shortcut_closes_the_focused_side_in_split_mode(cx: &mut TestAppContext) {
    let folder = two_files("panes-dock-close-shortcut");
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
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:4".into())));

    // Focused in the chat home: closes the shown conversation, keeping the document.
    app.focus_chat("claude:4", cx);
    cx.simulate_keystrokes(&command("w"));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat(CHAT.into())));

    // Closing the last conversation while focused in the chat home leaves the document open.
    app.focus_chat(CHAT, cx);
    cx.simulate_keystrokes(&command("w"));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));

    // Pressing close again while focused in the empty chat home must not close the document.
    cx.simulate_keystrokes(&command("w"));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("a.rs"))));

    // Refocusing the editor closes the document.
    app.click("doc-a.rs", MouseButton::Left, cx);
    cx.simulate_keystrokes(&command("w"));
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
}

#[gpui::test]
fn tab_menu_closes_each_group_independently_in_split_mode(cx: &mut TestAppContext) {
    let folder = TempFolder::new("panes-dock-tab-menu", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n"), ("c.rs", "fn c() {}\n")]);
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1600., cx);
    app.toggle(cx);
    // Widen chat home so all 3 chat tabs are visible for right-clicking.
    drag_divider("pane-divider-0", -240., 0., cx);
    let docs_id = app.doc_home(cx).unwrap();
    let chats_id = app.chat_home(cx).unwrap();
    let strip_ids = |cx: &mut VisualTestContext| app.strip_of(docs_id, cx).read_with(cx, |s, _| s.ids());
    let dock_ids = |cx: &mut VisualTestContext| app.strip_of(chats_id, cx).read_with(cx, |s, _| s.ids());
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
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:4".into())));
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("c.rs"))));

    // Right-clicking an inactive tab in either strip does not activate it.
    tab_menu_pick(&app, "tab-codex:2", "escape", cx);
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:4".into())));
    tab_menu_pick(&app, "doc-a.rs", "escape", cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("c.rs"))));

    // Conversation tabs in chat home never close docs.
    tab_menu_pick(&app, "tab-antigravity:3", "down enter", cx);
    assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-claude:4"]);
    assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
    tab_menu_pick(&app, "tab-codex:2", "down down enter", cx);
    assert_eq!(dock_ids(cx), ["tab-codex:2"]);
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("codex:2".into())));
    assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);
    open_all_chats(cx);
    app.click("tab-claude:4", MouseButton::Left, cx);
    tab_menu_pick(&app, "tab-codex:2", "down down down enter", cx);
    assert_eq!(dock_ids(cx), ["tab-codex:2"]);
    open_all_chats(cx);
    app.click("tab-codex:2", MouseButton::Left, cx);
    tab_menu_pick(&app, "tab-claude:4", "down down down enter", cx);
    assert_eq!(dock_ids(cx), ["tab-claude:4"]);
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat("claude:4".into())));
    tab_menu_pick(&app, "tab-claude:4", "down down enter", cx);
    assert!(dock_ids(cx).is_empty());
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));
    assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-b.rs", "doc-c.rs"]);

    // File tabs in doc home never close chats.
    open_all_chats(cx);
    tab_menu_pick(&app, "doc-b.rs", "down enter", cx);
    assert_eq!(strip_ids(cx), ["doc-a.rs", "doc-c.rs"]);
    assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
    tab_menu_pick(&app, "doc-a.rs", "down down enter", cx);
    assert_eq!(strip_ids(cx), ["doc-a.rs"]);
    open_all_docs(cx);
    tab_menu_pick(&app, "doc-a.rs", "down down down enter", cx);
    assert_eq!(strip_ids(cx), ["doc-a.rs"]);
    open_all_docs(cx);
    app.click("doc-a.rs", MouseButton::Left, cx);
    tab_menu_pick(&app, "doc-c.rs", "down down down enter", cx);
    assert_eq!(strip_ids(cx), ["doc-c.rs"]);
    tab_menu_pick(&app, "doc-c.rs", "down down enter", cx);
    assert!(strip_ids(cx).is_empty());
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::NoDoc));
    assert_eq!(dock_ids(cx), ["tab-codex:2", "tab-antigravity:3", "tab-claude:4"]);
}

#[gpui::test]
fn send_to_chat_works_in_single_strip_docked_and_warns_without_chat(cx: &mut TestAppContext) {
    let key = if cfg!(target_os = "macos") { "cmd-l" } else { "ctrl-l" };
    let folder = two_files("panes-send-to-chat");
    let (app, cx) = open(sample_in(&folder), cx);
    let problems = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let sink = problems.clone();
    cx.update(|_, cx| {
        cx.subscribe(&app.frame, move |_, crate::shell_frame::Problem(msg), _| {
            sink.borrow_mut().push(msg.clone());
        })
        .detach();
    });

    let composer = app.pane(CHAT, cx).read_with(cx, |p, _| p.composer.clone());
    let input = composer.read_with(cx, |c, _| c.input.clone());
    input.update_in(cx, |i, window, cx| i.set_value("확인해 주세요", window, cx));
    cx.run_until_parked();

    app.open_file("a.rs", cx);
    assert_eq!(app.content(cx), Content::Doc(Doc::file("a.rs")));
    cx.simulate_keystrokes(key);
    cx.run_until_parked();
    assert_eq!(app.content(cx), Content::Chat(CHAT.into()));
    let expected_first = "확인해 주세요\n\n`a.rs` 1번째 줄\n```rust\nfn a() {}\n```";
    assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), expected_first);
    assert_eq!(input.read_with(cx, |i, _| i.cursor()), expected_first.len());
    assert_eq!(app.keys(CHAT, cx), (false, true));

    resize(1400., cx);
    app.toggle(cx);
    app.open_file("b.rs", cx);
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    assert_eq!(app.dock_body(cx), Some(PaneBody::Chat(CHAT.into())));
    cx.simulate_keystrokes(key);
    cx.run_until_parked();
    assert_eq!(app.doc_home_body(cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    let expected_second = format!("{expected_first}\n\n`b.rs` 1번째 줄\n```rust\nfn b() {{}}\n```");
    assert_eq!(input.read_with(cx, |i, _| i.value().to_string()), expected_second);
    assert_eq!(input.read_with(cx, |i, _| i.cursor()), expected_second.len());
    assert_eq!(app.keys(CHAT, cx), (false, true));

    app.click("tab-codex:2", MouseButton::Middle, cx);
    assert_eq!(app.dock_body(cx), Some(PaneBody::NoChat));
    app.open_file("b.rs", cx);
    cx.simulate_keystrokes(key);
    cx.run_until_parked();
    assert_eq!(problems.borrow().as_slice(), ["채팅을 먼저 열어 주세요."]);
}

// ---- new split-pane tests ----

#[gpui::test]
fn split_by_dropping_on_each_edge_and_center_with_simulated_mouse(cx: &mut TestAppContext) {
    let folder = two_files("panes-drop-edges");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    let g1 = app.group_ids(cx)[0];

    // Check drop zone highlight appears during drag over Right edge, then drop splits right.
    let body = app.body_bounds(g1, cx).unwrap();
    let right_pt = point(body.right() - px(20.), body.center().y);
    let from = cx.debug_bounds("doc-b.rs").unwrap().center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(from + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(bounds_of(format!("drop-zone-{g1}-right"), cx).is_some(), "right zone overlay shown");
    cx.simulate_mouse_up(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    let (left, right) = (app.group_bounds(groups[0], cx).unwrap(), app.group_bounds(groups[1], cx).unwrap());
    assert!(left.right() < right.left(), "dropped right sits right of original");
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));

    // Drop b.rs onto Center of group 0 -> merges back to 1 group.
    let g0_body = app.body_bounds(groups[0], cx).unwrap();
    drag_tab_to_point("doc-b.rs", g0_body.center(), cx);
    assert_eq!(app.group_ids(cx).len(), 1);

    // Drop onto Left edge -> new group sits left of original.
    let g = app.group_ids(cx)[0];
    let body = app.body_bounds(g, cx).unwrap();
    drag_tab_to_point("doc-b.rs", point(body.left() + px(20.), body.center().y), cx);
    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    let (l, r) = (app.group_bounds(groups[0], cx).unwrap(), app.group_bounds(groups[1], cx).unwrap());
    assert!(l.right() < r.left());

    // Merge back via Center, then drop onto Top edge.
    let r_body = app.body_bounds(groups[1], cx).unwrap();
    drag_tab_to_point("doc-b.rs", r_body.center(), cx);
    let g = app.group_ids(cx)[0];
    let body = app.body_bounds(g, cx).unwrap();
    drag_tab_to_point("doc-b.rs", point(body.center().x, body.top() + px(20.)), cx);
    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    let (top, bot) = (app.group_bounds(groups[0], cx).unwrap(), app.group_bounds(groups[1], cx).unwrap());
    assert!(top.bottom() < bot.top(), "dropped top sits above original");

    // Merge back via Center, then drop onto Bottom edge.
    let bot_body = app.body_bounds(groups[1], cx).unwrap();
    drag_tab_to_point("doc-b.rs", bot_body.center(), cx);
    let g = app.group_ids(cx)[0];
    let body = app.body_bounds(g, cx).unwrap();
    drag_tab_to_point("doc-b.rs", point(body.center().x, body.bottom() - px(20.)), cx);
    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    let (top, bot) = (app.group_bounds(groups[0], cx).unwrap(), app.group_bounds(groups[1], cx).unwrap());
    assert!(top.bottom() < bot.top(), "dropped bottom sits below original");
}

#[gpui::test]
fn three_columns_file1_file2_chat1_from_beside_mode(cx: &mut TestAppContext) {
    let folder = two_files("panes-three-cols");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1500., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    assert_eq!(app.group_ids(cx).len(), 2);

    // Split b.rs to the right of the doc home -> file1 | file2 | chat1.
    let docs_id = app.doc_home(cx).unwrap();
    let body = app.body_bounds(docs_id, cx).unwrap();
    drag_tab_to_point("doc-b.rs", point(body.right() - px(20.), body.center().y), cx);

    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 3);
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));
    assert_eq!(app.group_body(groups[2], cx), Some(PaneBody::Chat(CHAT.into())));
    let b0 = app.group_bounds(groups[0], cx).unwrap();
    let b1 = app.group_bounds(groups[1], cx).unwrap();
    let b2 = app.group_bounds(groups[2], cx).unwrap();
    assert!(b0.right() < b1.left() && b1.right() < b2.left());
    // Active group's strip is active; others are muted.
    assert!(app.strip_of(groups[1], cx).read_with(cx, |s, _| s.is_group_active()));
    assert!(!app.strip_of(groups[0], cx).read_with(cx, |s, _| s.is_group_active()));
    assert!(!app.strip_of(groups[2], cx).read_with(cx, |s, _| s.is_group_active()));
}

#[gpui::test]
fn two_chats_visible_both_streaming_typing_and_render_counts(cx: &mut TestAppContext) {
    let folder = two_files("panes-two-chats");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.click("chat-claude:4", MouseButton::Left, cx);
    let g1 = app.group_ids(cx)[0];
    let body = app.body_bounds(g1, cx).unwrap();
    drag_tab_to_point("tab-claude:4", point(body.right() - px(20.), body.center().y), cx);
    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Chat(CHAT.into())));
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Chat("claude:4".into())));

    // Typing into each composer goes only to that conversation.
    app.focus_chat(CHAT, cx);
    cx.simulate_input("first");
    app.focus_chat("claude:4", cx);
    cx.simulate_input("second");
    let text_of = |key: &str, cx: &mut VisualTestContext| {
        let composer = app.pane(key, cx).read_with(cx, |p, _| p.composer.clone());
        composer.read_with(cx, |c, cx| c.input.read(cx).value().to_string())
    };
    assert_eq!(text_of(CHAT, cx), "first");
    assert_eq!(text_of("claude:4", cx), "second");

    // Streaming into one chat does not redraw the other chat or any strip/title/rail.
    let s1 = app.store.read_with(cx, |s, _| s.state.session(CHAT).unwrap().clone());
    let s2 = app.store.read_with(cx, |s, _| s.state.session("claude:4").unwrap().clone());
    app.apply(chunk(&s1, "a"), cx);
    app.apply(chunk(&s2, "b"), cx);

    let p1 = app.pane(CHAT, cx);
    let p2 = app.pane("claude:4", cx);
    let before_p2 = p2.read_with(cx, |p, _| p.renders);
    let before_strips = (
        app.strip_of(groups[0], cx).read_with(cx, |s, _| s.renders),
        app.strip_of(groups[1], cx).read_with(cx, |s, _| s.renders),
    );
    for _ in 0..4 {
        app.apply(chunk(&s1, "x "), cx);
    }
    assert_eq!(p2.read_with(cx, |p, _| p.renders), before_p2, "streaming chat 1 must not redraw chat 2");
    assert_eq!(
        (
            app.strip_of(groups[0], cx).read_with(cx, |s, _| s.renders),
            app.strip_of(groups[1], cx).read_with(cx, |s, _| s.renders),
        ),
        before_strips
    );

    let before_p1 = p1.read_with(cx, |p, _| p.renders);
    for _ in 0..4 {
        app.apply(chunk(&s2, "y "), cx);
    }
    assert_eq!(p1.read_with(cx, |p, _| p.renders), before_p1, "streaming chat 2 must not redraw chat 1");
}

#[gpui::test]
fn two_docs_visible_edit_save_keys_and_render_counts(cx: &mut TestAppContext) {
    let folder = two_files("panes-two-docs");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    // Split b.rs right via palette command.
    app.frame.update(cx, |frame, cx| {
        assert!(frame.split_active(Zone::Right, cx));
    });
    cx.run_until_parked();

    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Doc(Doc::file("b.rs"))));

    let dp_a = app.doc_pane_of(groups[0], cx);
    let dp_b = app.doc_pane_of(groups[1], cx);

    // Edit in a.rs, verify b.rs does not redraw on subsequent typing, and Cmd+S saves only a.rs.
    app.focus_group_doc(groups[0], cx);
    cx.simulate_input("X");
    cx.run_until_parked();
    let b_renders_before = dp_b.read_with(cx, |dp, _| dp.renders);
    for ch in ["1", "2", "3"] {
        cx.simulate_input(ch);
        cx.run_until_parked();
    }
    assert_eq!(dp_b.read_with(cx, |dp, _| dp.renders), b_renders_before, "typing in doc A must not redraw doc B");

    cx.simulate_keystrokes(&command("s"));
    cx.run_until_parked();
    assert_eq!(folder.read("a.rs"), "X123fn a() {}\n");
    assert_eq!(folder.read("b.rs"), "fn b() {}\n");

    // Edit in b.rs and save only b.rs; verify a.rs does not redraw.
    app.focus_group_doc(groups[1], cx);
    cx.simulate_input("Y");
    cx.run_until_parked();
    let a_renders_before = dp_a.read_with(cx, |dp, _| dp.renders);
    cx.simulate_input("9");
    cx.run_until_parked();
    assert_eq!(dp_a.read_with(cx, |dp, _| dp.renders), a_renders_before, "typing in doc B must not redraw doc A");

    cx.simulate_keystrokes(&command("s"));
    cx.run_until_parked();
    assert_eq!(folder.read("a.rs"), "X123fn a() {}\n");
    assert_eq!(folder.read("b.rs"), "Y9fn b() {}\n");
}

#[gpui::test]
fn closing_last_tab_removes_group_and_focuses_neighbour(cx: &mut TestAppContext) {
    let folder = two_files("panes-close-group");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    app.frame.update(cx, |frame, cx| {
        assert!(frame.split_active(Zone::Right, cx));
    });
    cx.run_until_parked();
    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2);

    // Focused in right group (b.rs): Cmd+W closes b.rs, removes group 2, focuses a.rs in group 1.
    cx.simulate_keystrokes(&command("w"));
    cx.run_until_parked();
    let after = app.group_ids(cx);
    assert_eq!(after.len(), 1);
    assert_eq!(app.group_body(after[0], cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
    let dp = app.doc_pane_of(after[0], cx);
    assert!(cx.update(|window, cx| dp.read(cx).has_focus(window, cx)));
}

#[gpui::test]
fn narrow_window_and_sidebar_collapse_and_restore(cx: &mut TestAppContext) {
    let folder = two_files("panes-collapse-restore");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1200., cx);
    app.toggle(cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    app.frame.update(cx, |frame, cx| {
        assert!(frame.split_active(Zone::Right, cx));
    });
    cx.run_until_parked();
    assert_eq!(app.group_ids(cx).len(), 3);
    assert!(!app.is_collapsed(cx));

    // Opening a wide side bar leaves < 3*280+16 = 856 px even though window >= 1100 -> collapses!
    app.frame.update(cx, |frame, cx| {
        frame.set_side_width(px(400.), cx);
        frame.reveal_side(SideView::Files, cx);
    });
    cx.run_until_parked();
    assert!(app.is_collapsed(cx), "3 columns cannot fit beside 400 px side bar at 1200 px");
    assert!(cx.debug_bounds("pane-collapsed").is_some());
    assert!(cx.debug_bounds("tab-divider").is_some());

    // Hiding side bar restores all 3 columns.
    app.frame.update(cx, |frame, cx| frame.toggle_side(cx));
    cx.run_until_parked();
    assert!(!app.is_collapsed(cx));
    assert_eq!(app.group_ids(cx).len(), 3);
    assert!(cx.debug_bounds("pane-collapsed").is_none());

    // Narrowing below DOCK_WINDOW collapses and widening restores.
    resize(1050., cx);
    assert!(app.is_collapsed(cx));
    resize(1200., cx);
    assert!(!app.is_collapsed(cx));
    assert_eq!(app.group_ids(cx).len(), 3);
}

#[gpui::test]
fn save_and_restore_layouts_lazy_files_and_old_format(cx: &mut TestAppContext) {
    let folder_a = TempFolder::new("panes-save-a", &[("a.rs", "fn a() {}\n"), ("b.rs", "fn b() {}\n")]);
    let folder_b = TempFolder::new("panes-save-b", &[("other.rs", "fn o() {}\n")]);
    let mut state = sample_in(&folder_a);
    state.workspaces.push(folder_b.path().to_owned());

    let saved_json = {
        let (app, cx) = open(state.clone(), cx);
        resize(1400., cx);
        app.open_file("a.rs", cx);
        app.open_file("b.rs", cx);
        app.code(cx).update(cx, |code, cx| code.open(Doc::diff("a.rs", false), None, cx));
        cx.run_until_parked();
        app.click("doc-b.rs", MouseButton::Left, cx);
        app.frame.update(cx, |frame, cx| {
            assert!(frame.split_active(Zone::Right, cx));
        });
        cx.run_until_parked();
        app.frame.read_with(cx, |frame, _| frame.saved().clone())
    };

    // Diffs must not be saved; files and split layout must be saved.
    let parsed_val: serde_json::Value = {
        let mut v = saved_json;
        // Inject a missing file in folder_a and a saved file in unselected folder_b.
        v["docs"][folder_a.path()].as_array_mut().unwrap().push(serde_json::json!("missing.rs"));
        v["docs"][folder_b.path()] = serde_json::json!(["other.rs"]);
        v
    };
    let dir = std::env::temp_dir().join(format!("baton-panes-save-test-{}", std::process::id()));
    let path = dir.join("shell.json");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(&path, serde_json::to_vec(&parsed_val).unwrap()).unwrap();
    let parsed = Saved::load(&path);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(parsed.docs[folder_a.path()], ["a.rs", "b.rs", "missing.rs"]);
    assert!(parsed.layouts.contains_key(folder_a.path()));

    let store = cx.new(|_| Store::offline(state));
    let (app, cx) = show(store, parsed, cx);
    resize(1400., cx);
    // folder_a restored its 2 split groups and dropped missing.rs silently; folder_b was NOT loaded yet!
    assert_eq!(app.group_ids(cx).len(), 2);
    let open_a: Vec<String> = app.code(cx).read_with(cx, |c, _| c.folder_files(folder_a.path()));
    assert_eq!(open_a, ["a.rs", "b.rs"]);
    assert!(app.code(cx).read_with(cx, |c, _| c.folder_files(folder_b.path())).is_empty(), "unselected folder not read");

    // Selecting folder_b lazily restores other.rs.
    app.frame.update(cx, |frame, cx| frame.select_folder(folder_b.path().to_owned(), cx));
    cx.run_until_parked();
    assert_eq!(app.code(cx).read_with(cx, |c, _| c.folder_files(folder_b.path())), ["other.rs"]);

    // Old format with chat.beside = true and chat.width = 480 opens in beside mode at ~480 px.
    let old_saved = Saved { chat_beside: true, dock_width: Some(px(480.)), ..Saved::default() };
    let store2 = cx.new(|_| Store::offline(sample_in(&folder_a)));
    let (app2, cx) = show(store2, old_saved, cx);
    assert!(app2.dock(cx).is_some());
    near(app2.dock(cx).unwrap().size.width, px(480.));
}

#[gpui::test]
fn mixed_group_divider_and_zone_highlight_absent_when_too_small(cx: &mut TestAppContext) {
    let folder = two_files("panes-mixed-and-small");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1120., cx);
    app.open_file("a.rs", cx);
    app.open_file("b.rs", cx);
    // Split b.rs right -> Group 0 has [codex:2, a.rs] (mixed!), Group 1 has [b.rs].
    app.frame.update(cx, |frame, cx| {
        assert!(frame.split_active(Zone::Right, cx));
    });
    cx.run_until_parked();
    assert_eq!(app.group_ids(cx).len(), 2);
    assert!(cx.debug_bounds("tab-divider").is_some(), "mixed group draws divider between chats and docs");

    // Open a 300 px side bar: panes area is ~760 px wide (< 3*280 + 16 = 856 px),
    // so splitting a third column horizontally cannot fit -> no right zone highlight!
    app.frame.update(cx, |frame, cx| {
        frame.set_side_width(px(300.), cx);
        frame.reveal_side(SideView::Files, cx);
    });
    cx.run_until_parked();
    let g0 = app.group_ids(cx)[0];
    let body = app.body_bounds(g0, cx).unwrap();
    let right_pt = point(body.right() - px(15.), body.center().y);
    let from = cx.debug_bounds("doc-a.rs").unwrap().center();
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(from + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(bounds_of(format!("drop-zone-{g0}-right"), cx).is_none(), "no highlight when split won't fit");
    cx.simulate_mouse_up(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert_eq!(app.group_ids(cx).len(), 2, "drop did not create a 3rd column");
}

#[gpui::test]
fn key_rename_keeps_place_and_folder_switch_keeps_layouts(cx: &mut TestAppContext) {
    let folder_a = two_files("panes-rename-a");
    let folder_b = two_files("panes-rename-b");
    let mut state = sample_in(&folder_a);
    state.workspaces.push(folder_b.path().to_owned());
    state.sessions.push(crate::shell_demo::session("claude:b1", folder_b.path(), 50));
    let (app, cx) = open(state, cx);
    resize(1400., cx);

    // Folder A: split codex:2 | claude:4, then rekey claude:4 -> claude:rekeyed.
    app.click("chat-claude:4", MouseButton::Left, cx);
    app.frame.update(cx, |frame, cx| {
        assert!(frame.split_active(Zone::Right, cx));
    });
    cx.run_until_parked();
    let groups_a = app.group_ids(cx);
    assert_eq!(groups_a.len(), 2);
    assert_eq!(app.group_body(groups_a[1], cx), Some(PaneBody::Chat("claude:4".into())));

    app.apply(
        Action::Rekey { key: "claude:4".into(), session_id: "rekeyed".into(), config_options: vec![], modes: None },
        cx,
    );
    assert_eq!(app.group_ids(cx), groups_a, "group structure stays intact");
    assert_eq!(app.group_body(groups_a[1], cx), Some(PaneBody::Chat("claude:rekeyed".into())));

    // Folder B: turn beside mode on and open a.rs.
    app.frame.update(cx, |frame, cx| frame.select_folder(folder_b.path().to_owned(), cx));
    cx.run_until_parked();
    app.toggle(cx);
    app.open_file("a.rs", cx);
    assert!(app.frame.read_with(cx, |frame, _| frame.is_beside()));

    // Switching back to Folder A restores its non-beside 2-chat split.
    app.frame.update(cx, |frame, cx| frame.select_folder(folder_a.path().to_owned(), cx));
    cx.run_until_parked();
    assert!(!app.frame.read_with(cx, |frame, _| frame.is_beside()));
    assert_eq!(app.group_ids(cx), groups_a);
    assert_eq!(app.group_body(groups_a[0], cx), Some(PaneBody::Chat(CHAT.into())));
    assert_eq!(app.group_body(groups_a[1], cx), Some(PaneBody::Chat("claude:rekeyed".into())));
}

#[gpui::test]
fn visible_chats_both_reconnect_when_restored_in_split(cx: &mut TestAppContext) {
    let api = backend::fake();
    let k1 = backend::put(&api, "1", serde_json::json!({}));
    let k2 = backend::put(&api, "2", serde_json::json!({}));
    let mut layout = Layout::single();
    layout.sync(&[k1.clone(), k2.clone()], &[]);
    let g1 = layout.active();
    assert!(layout.drop_item(&Item::Chat(k2.clone()), g1, Zone::Right));
    let saved = Saved {
        tabs: BTreeMap::from([(api.folder(), vec![k1.clone(), k2.clone()])]),
        last_shown: BTreeMap::from([(api.folder(), k2.clone())]),
        layouts: BTreeMap::from([(api.folder(), layout)]),
        ..Saved::default()
    };
    let (app, _, cx) = open_with_backend(&api, saved, cx);
    resize(1400., cx);
    assert_eq!(app.group_ids(cx).len(), 2);

    // First resume finishes for k2 (active), then k1 (other visible chat) automatically resumes too!
    assert_eq!(api.opens.borrow().len(), 1);
    api.opens.borrow()[0].give(backend::opened("2"));
    cx.run_until_parked();
    assert_eq!(api.opens.borrow().len(), 2, "second visible chat also reconnects");
    api.opens.borrow()[1].give(backend::opened("1"));
    cx.run_until_parked();
    assert!(app.store.read_with(cx, |s, _| s.state.session(&k1).unwrap().attached));
    assert!(app.store.read_with(cx, |s, _| s.state.session(&k2).unwrap().attached));
}

#[gpui::test]
fn tab_menu_and_palette_split_right_and_down(cx: &mut TestAppContext) {
    let folder = two_files("panes-menu-palette-split");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    let has_cmd = |id: &str, cx: &mut VisualTestContext| {
        cx.update(|_, cx| crate::commands::find(&app.frame, "", cx).into_iter().any(|(c, _)| c.id == id))
    };
    // Only one tab open: cannot split.
    assert!(!has_cmd("tab.splitRight", cx));
    assert!(!has_cmd("tab.splitDown", cx));

    app.open_file("a.rs", cx);
    assert!(has_cmd("tab.splitRight", cx));
    assert!(has_cmd("tab.splitDown", cx));

    // Split right via palette command.
    let run_cmd = |id: &str, cx: &mut VisualTestContext| {
        let cmd = cx
            .update(|_, cx| crate::commands::find(&app.frame, "", cx).into_iter().find(|(c, _)| c.id == id).map(|(c, _)| c))
            .unwrap();
        cx.update(|window, cx| cmd.execute(&app.frame, window, cx));
        cx.run_until_parked();
    };
    run_cmd("tab.splitRight", cx);
    assert_eq!(app.group_ids(cx).len(), 2);
    // Active group now has only a.rs -> split commands disabled.
    assert!(!has_cmd("tab.splitRight", cx));
    assert!(!has_cmd("tab.splitDown", cx));

    // Open b.rs in the active doc group, then use the tab menu "아래로 나누기" (last enabled item: 6 downs, since 오른쪽 닫기 is disabled).
    app.open_file("b.rs", cx);
    tab_menu_pick(&app, "doc-b.rs", "down down down down down down enter", cx);
    assert_eq!(app.group_ids(cx).len(), 3);
    let g_a = app.frame.read_with(cx, |f, _| f.layout().unwrap().group_of(&Item::Doc(Doc::file("a.rs"))).unwrap());
    let g_b = app.frame.read_with(cx, |f, _| f.layout().unwrap().group_of(&Item::Doc(Doc::file("b.rs"))).unwrap());
    let rect_a = app.group_bounds(g_a, cx).unwrap();
    let rect_b = app.group_bounds(g_b, cx).unwrap();
    assert!(rect_b.top() > rect_a.top(), "b.rs split below a.rs");
}

#[gpui::test]
fn dragging_file_from_tree_onto_body_opens_and_splits(cx: &mut TestAppContext) {
    let folder = two_files("panes-drag-from-tree");
    let (app, cx) = open(sample_in(&folder), cx);
    resize(1400., cx);
    app.frame.update(cx, |frame, cx| frame.reveal_side(SideView::Files, cx));
    cx.run_until_parked();

    let g0 = app.group_ids(cx)[0];
    let body = app.body_bounds(g0, cx).unwrap();
    let right_pt = point(body.right() - px(20.), body.center().y);
    let from = cx.debug_bounds("tree-row-a.rs").expect("a.rs row in file tree").center();

    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(from + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();
    assert!(bounds_of(format!("drop-zone-{g0}-right"), cx).is_some(), "file drag shows drop zone preview");
    cx.simulate_mouse_up(right_pt, MouseButton::Left, Modifiers::default());
    cx.run_until_parked();

    let groups = app.group_ids(cx);
    assert_eq!(groups.len(), 2, "dropping file on right edge splits the group");
    assert_eq!(app.group_body(groups[0], cx), Some(PaneBody::Chat(CHAT.into())));
    assert_eq!(app.group_body(groups[1], cx), Some(PaneBody::Doc(Doc::file("a.rs"))));
}

#[gpui::test]
fn saved_conversations_keep_their_group_until_they_are_loaded(cx: &mut TestAppContext) {
    let folder = two_files("panes-late-chats");
    let state = sample_in(&folder);
    let before = {
        let (app, cx) = open(state.clone(), cx);
        resize(1400., cx);
        app.open_file("a.rs", cx);
        app.click("chat-claude:4", MouseButton::Left, cx);
        app.frame.update(cx, |frame, cx| assert!(frame.split_active(Zone::Right, cx)));
        cx.run_until_parked();
        // The document's group is active, as it would take in conversations without a place.
        app.click("doc-a.rs", MouseButton::Left, cx);
        app.frame.read_with(cx, |frame, _| frame.saved().clone())
    };

    let mut unread = state.clone();
    let sessions = std::mem::take(&mut unread.sessions);
    unread.active_key = None;
    let store = cx.new(|_| Store::offline(unread));
    let (app, cx) = show(store, Saved::parse(&before), cx);
    resize(1400., cx);
    assert_eq!(app.group_ids(cx).len(), 2, "the conversation's group waits for it");
    app.apply(Action::Restore { sessions, active_key: state.active_key.clone() }, cx);
    cx.run_until_parked();
    let after = app.frame.read_with(cx, |frame, _| frame.saved().clone());
    assert_eq!(after["layouts"], before["layouts"]);
}
