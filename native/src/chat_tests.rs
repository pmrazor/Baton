//! The chat pane in a test window, fed through a store with a pretend backend.

use baton_model::{Action, PermissionRequest, TaskStatus};
use gpui_component::Root;
use serde_json::{Value, json};
// `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
use std::prelude::v1::test;

use super::*;
use crate::chat_tool::Block;
use crate::store::tests::{FakeApi, end_turn, fake, finish, hub_error, new_chat, open, opened, say, send, stream};

struct Chat {
    api: Rc<FakeApi>,
    store: Entity<Store>,
    key: String,
    pane: Entity<ChatPane>,
}

/// Opens a window with one new, empty chat; its input is focused.
fn chat(cx: &mut TestAppContext) -> (Chat, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    let (pane, cx) = window(&store, &key, cx);
    (Chat { api, store, key, pane }, cx)
}

fn window<'a>(store: &Entity<Store>, key: &str, cx: &'a mut TestAppContext) -> (Entity<ChatPane>, &'a mut VisualTestContext) {
    let mut pane = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| ChatPane::new(store.clone(), key.into(), window, cx));
        window.focus(&view.focus_handle(cx), cx);
        pane = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.run_until_parked();
    (pane.unwrap(), cx)
}

/// What macOS does while a syllable is composed: the marked text is replaced in place.
fn mark(pane: &Entity<ChatPane>, text: &str, cx: &mut VisualTestContext) {
    let input = pane.read_with(cx, |pane, cx| pane.composer.read(cx).input.clone());
    input.update_in(cx, |c, window, cx| c.replace_and_mark_text_in_range(None, text, None, window, cx));
}

fn commit(pane: &Entity<ChatPane>, text: &str, cx: &mut VisualTestContext) {
    let input = pane.read_with(cx, |pane, cx| pane.composer.read(cx).input.clone());
    input.update_in(cx, |c, window, cx| c.replace_text_in_range(None, text, window, cx));
}

fn typed(pane: &Entity<ChatPane>, cx: &mut VisualTestContext) -> String {
    pane.read_with(cx, |pane, cx| pane.composer.read(cx).input.read(cx).value().to_string())
}

fn sent(api: &FakeApi) -> Vec<String> {
    api.calls.borrow().iter().filter(|c| c.starts_with("prompt")).cloned().collect()
}

fn rows(pane: &Entity<ChatPane>, cx: &mut VisualTestContext) -> Vec<Row> {
    pane.read_with(cx, |pane, cx| {
        assert_eq!(pane.rows.len(), pane.scroller.read(cx).item_count());
        pane.rows.clone()
    })
}

fn tool(id: &str, status: &str, output: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update", "toolCallId": id, "title": format!("Read {id}"), "status": status,
        "content": [{ "type": "content", "content": { "type": "text", "text": output } }],
    })
}

#[gpui::test]
fn enter_sends_only_after_the_syllable_is_committed(cx: &mut TestAppContext) {
    let (Chat { api, pane, .. }, cx) = chat(cx);
    for step in ["ㅎ", "하", "한"] {
        mark(&pane, step, cx);
    }
    cx.simulate_keystrokes("enter");
    assert!(sent(&api).is_empty());

    commit(&pane, "한", cx);
    for step in ["ㄱ", "그", "글"] {
        mark(&pane, step, cx);
    }
    commit(&pane, "글", cx);
    cx.simulate_keystrokes("enter");
    assert_eq!(sent(&api), ["prompt 1 \"한글\" []"]);
    assert_eq!(typed(&pane, cx), "");
}

#[gpui::test]
fn shift_enter_makes_a_new_line(cx: &mut TestAppContext) {
    let (Chat { api, pane, .. }, cx) = chat(cx);
    commit(&pane, "하나", cx);
    cx.simulate_keystrokes("shift-enter");
    commit(&pane, "둘", cx);
    assert!(sent(&api).is_empty());
    cx.simulate_keystrokes("enter");
    assert_eq!(sent(&api), ["prompt 1 \"하나\\n둘\" []"]);
}

#[gpui::test]
fn enter_queues_and_escape_cancels_while_the_agent_works(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    cx.simulate_keystrokes("escape");
    for text in ["하나", "둘"] {
        commit(&pane, text, cx);
        cx.simulate_keystrokes("enter");
    }
    assert_eq!(sent(&api).len(), 1);
    assert_eq!(store.read_with(cx, |s, _| s.state.session(&key).unwrap().queued[0].text.clone()), "둘");
    mark(&pane, "ㅎ", cx);
    cx.simulate_keystrokes("escape");
    assert!(!api.calls.borrow().iter().any(|c| c.starts_with("cancel")));
    commit(&pane, "", cx);
    cx.simulate_keystrokes("escape");
    assert_eq!(api.calls.borrow().last().unwrap(), "cancel 1");
    finish(&api, Ok(json!({ "stopReason": "cancelled" })), cx);
    assert_eq!(sent(&api)[1], "prompt 1 \"둘\" []");
}

#[gpui::test]
fn a_streamed_chunk_touches_only_the_answer(cx: &mut TestAppContext) {
    let (Chat { store, key, pane, .. }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::Typing(0)]);
    say(&store, &key, "안녕", cx);
    cx.run_until_parked();
    let before = rows(&pane, cx);
    assert_eq!(before, [Row::User(0), Row::Answer(0)]);
    let answer = |cx: &mut VisualTestContext| pane.read_with(cx, |pane, _| pane.texts[&1].state.clone());
    let state = answer(cx);
    let splices = Rc::new(std::cell::Cell::new(0));
    let count = splices.clone();
    let scroller = pane.read_with(cx, |pane, _| pane.scroller.clone());
    cx.update(|_, cx| cx.observe(&scroller, move |_, _| count.set(count.get() + 1)).detach());
    for _ in 0..10 {
        say(&store, &key, "하세요 ", cx);
    }
    cx.run_until_parked();
    assert_eq!((rows(&pane, cx), splices.get()), (before, 0));
    assert_eq!(answer(cx).entity_id(), state.entity_id());
    let source = state.read_with(cx, |state, _| state.rendered_text().source().to_string());
    assert_eq!(source, format!("안녕{}", "하세요 ".repeat(10)));
}

#[gpui::test]
fn a_task_adds_its_card_and_streamed_chunks_leave_it_alone(cx: &mut TestAppContext) {
    let (Chat { store, key, pane, .. }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    let changes = Rc::new(std::cell::Cell::new(0));
    let count = changes.clone();
    let scroller = pane.read_with(cx, |pane, _| pane.scroller.clone());
    cx.update(|_, cx| cx.observe(&scroller, move |_, _| count.set(count.get() + 1)).detach());

    let task = TaskInfo {
        id: "t1".into(),
        lead_agent_id: "claude".into(),
        lead_session_id: "1".into(),
        title: "작업".into(),
        agent_id: "codex".into(),
        session_id: Some("t1".into()),
        status: TaskStatus::Running,
        ..TaskInfo::default()
    };
    store.update(cx, |store, cx| store.apply(Action::TaskUpdate { task }, cx));
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::Tasks(0), Row::Typing(0)]);
    say(&store, &key, "안녕", cx);
    cx.run_until_parked();
    let shown = [Row::User(0), Row::Tasks(0), Row::Answer(0)];
    assert_eq!(rows(&pane, cx), shown);

    changes.set(0);
    for _ in 0..10 {
        say(&store, &key, "하세요 ", cx);
    }
    cx.run_until_parked();
    assert_eq!((rows(&pane, cx), changes.get()), (shown.to_vec(), 0));

    // A request of the task's chat makes the card taller.
    let request = crate::shell_demo::permission(&crate::shell_demo::session("codex:t1", "/x", 0));
    let request = PermissionRequest { agent_id: "codex".into(), ..request };
    store.update(cx, |store, cx| store.apply(Action::PermissionAdd { request }, cx));
    cx.run_until_parked();
    assert!(changes.get() > 0);
    assert_eq!(rows(&pane, cx), shown);
}

#[gpui::test]
fn streaming_follows_the_tail_until_the_user_scrolls_up(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    for i in 0..30 {
        send(&store, &key, &format!("질문 {i}"), cx);
        say(&store, &key, "답", cx);
        finish(&api, end_turn(), cx);
    }
    send(&store, &key, "마지막", cx);
    let top = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        pane.read_with(cx, |pane, cx| pane.scroller.read(cx).logical_scroll_top())
    };
    let stream = |cx: &mut VisualTestContext| {
        for _ in 0..40 {
            say(&store, &key, "- 줄\n", cx);
            cx.run_until_parked();
        }
    };
    let before = top(cx);
    stream(cx);
    let followed = top(cx);
    assert!(followed.item_ix > before.item_ix, "{before:?} -> {followed:?}");

    cx.simulate_event(ScrollEvent {
        position: point(px(200.), px(200.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(300.))),
        ..Default::default()
    });
    let scrolled = top(cx);
    assert!(scrolled.item_ix < followed.item_ix, "{followed:?} -> {scrolled:?}");
    stream(cx);
    let after = top(cx);
    assert_eq!((scrolled.item_ix, scrolled.offset_in_item), (after.item_ix, after.offset_in_item));
}

#[gpui::test]
fn the_process_is_open_while_running_and_folds_afterwards(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    say(&store, &key, "먼저 볼게요", cx);
    stream(&store, &key, tool("a", "in_progress", ""), cx);
    stream(&store, &key, tool("b", "completed", "내용"), cx);
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1), Row::Step(0, 2), Row::Step(0, 3)]);
    say(&store, &key, "답", cx);
    finish(&api, end_turn(), cx);
    let folded = [Row::User(0), Row::ProcessHead(0), Row::Answer(0)];
    assert_eq!(rows(&pane, cx), folded);

    pane.update(cx, |pane, cx| pane.toggle_process(0, cx));
    assert_eq!(rows(&pane, cx).len(), 6);
    pane.update(cx, |pane, cx| pane.toggle_process(0, cx));
    assert_eq!(rows(&pane, cx), folded);
}

#[gpui::test]
fn an_expanded_tool_call_follows_its_output(cx: &mut TestAppContext) {
    let (Chat { store, key, pane, .. }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    stream(&store, &key, tool("a", "in_progress", &"한 줄\n".repeat(100)), cx);
    pane.update(cx, |pane, cx| pane.toggle_item(2, 1, true, cx));
    cx.run_until_parked();
    let shown = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        pane.read_with(cx, |pane, _| match &pane.details[&1].blocks[0] {
            Block::Text(text) => (text.lines().count(), pane.details[&1].cut),
            other => panic!("{other:?}"),
        })
    };
    assert_eq!(shown(cx), (60, true));
    pane.update(cx, |pane, cx| pane.show_more(2, 1, cx));
    assert_eq!(shown(cx), (100, false));
    stream(&store, &key, tool("a", "completed", "끝"), cx);
    assert_eq!(shown(cx), (1, false));
}

#[gpui::test]
fn a_read_only_chat_keeps_what_is_typed(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    let mut state = baton_model::AppState::new();
    let saved = json!({
        "key": "claude:7", "agentId": "claude", "sessionId": "7", "cwd": "/x", "lead": { "teamId": "auto" },
        "items": [{ "kind": "brief", "id": "1", "text": "해 주세요", "label": "총괄" }],
    });
    state.sessions.push(Session::from_saved_value(saved).unwrap());
    let store = cx.new(|_| Store::offline(state));
    let (pane, cx) = window(&store, "claude:7", cx);
    assert_eq!(rows(&pane, cx), [Row::User(0)]);
    commit(&pane, "안녕", cx);
    let composer = pane.read_with(cx, |pane, _| pane.composer.clone());
    composer.update_in(cx, |composer, window, cx| composer.submit(window, cx));
    assert_eq!(typed(&pane, cx), "안녕");
    assert!(!composer.read_with(cx, |composer, cx| composer.can_send(cx)));
}

#[gpui::test]
fn a_chat_that_changes_its_key_stays_open_with_its_draft(cx: &mut TestAppContext) {
    let (Chat { api, store, key, .. }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    finish(&api, end_turn(), cx);
    store.update(cx, |store, _| store.shutdown());
    let store = open(&api, Some(&key), cx);
    let (pane, cx) = window(&store, &key, cx);
    commit(&pane, "쓰던 글", cx);
    let opens = api.opens.borrow().len();
    api.opens.borrow()[opens - 1].give(Err(hub_error("없는 세션")));
    cx.run_until_parked();
    api.opens.borrow()[opens].give(opened("2"));
    cx.run_until_parked();
    assert_eq!(pane.read_with(cx, |pane, _| pane.key.clone()), "claude:2");
    assert_eq!(typed(&pane, cx), "쓰던 글");
    assert_eq!(rows(&pane, cx).last(), Some(&Row::Notice(0, 1)));
}

#[gpui::test]
fn pending_cards_appear_at_the_end_even_in_an_empty_chat_and_remeasure(cx: &mut TestAppContext) {
    let (Chat { store, key, pane, .. }, cx) = chat(cx);
    assert!(rows(&pane, cx).is_empty());

    let changes = Rc::new(std::cell::Cell::new(0));
    let count = changes.clone();
    let scroller = pane.read_with(cx, |pane, _| pane.scroller.clone());
    cx.update(|_, cx| cx.observe(&scroller, move |_, _| count.set(count.get() + 1)).detach());

    let request = crate::shell_demo::permission(&crate::shell_demo::session(&key, "/work", 0));
    let perm_key = request.key.clone();
    store.update(cx, |store, cx| store.apply(Action::PermissionAdd { request }, cx));
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::Pending]);
    assert!(changes.get() > 0);

    changes.set(0);
    let elicit = baton_model::ElicitationRequest {
        key: "claude:q1".into(),
        agent_id: "claude".into(),
        session_id: "1".into(),
        tool_call_id: None,
        message: "어느 쪽으로 할까요?".into(),
        requested_schema: baton_model::ElicitationSchema {
            schema_type: Some("object".into()),
            properties: serde_json::Map::new(),
            required: None,
            extra: serde_json::Map::new(),
        },
        meta: None,
        late: false,
    };
    store.update(cx, |store, cx| store.apply(Action::ElicitationAdd { request: elicit }, cx));
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::Pending]);
    assert!(changes.get() > 0);

    store.update(cx, |store, cx| {
        store.apply(Action::PermissionRemove { key: perm_key.clone() }, cx);
        store.apply(Action::ElicitationRemove { key: "claude:q1".into() }, cx);
    });
    cx.run_until_parked();
    assert!(rows(&pane, cx).is_empty());

    send(&store, &key, "질문", cx);
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::Typing(0)]);
    let request = crate::shell_demo::permission(&crate::shell_demo::session(&key, "/work", 0));
    store.update(cx, |store, cx| store.apply(Action::PermissionAdd { request }, cx));
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::Pending]);
}

#[gpui::test]
fn tool_locations_resolve_inside_the_chat_folder_only(cx: &mut TestAppContext) {
    let (Chat { store, key, pane, .. }, cx) = chat(cx);
    let cwd = store.read_with(cx, |s, _| s.state.session(&key).unwrap().cwd.clone());
    let inside = format!("{cwd}/src/a.rs");
    let outside = "/elsewhere/secret.rs";
    let item = json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "edit1",
        "title": "Edit src/a.rs",
        "kind": "edit",
        "status": "completed",
        "locations": [{ "path": inside, "line": 4 }, { "path": outside, "line": 1 }],
        "content": [{ "type": "diff", "path": inside, "oldText": "a", "newText": "b" }],
    });
    send(&store, &key, "고쳐 주세요", cx);
    stream(&store, &key, item, cx);
    pane.update(cx, |pane, cx| pane.toggle_item(2, 1, true, cx));
    cx.run_until_parked();
    pane.read_with(cx, |pane, _| {
        let shown = &pane.details[&1];
        assert!(shown.edit);
        assert_eq!(shown.locations.len(), 2);
        assert_eq!(shown.locations[0].inside.as_deref(), Some("src/a.rs"));
        assert_eq!(shown.locations[1].inside, None);
    });
}

#[gpui::test]
fn a_revealed_step_opens_its_process_and_is_highlighted_for_a_moment(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    send(&store, &key, "질문", cx);
    say(&store, &key, "먼저 찾아볼게요", cx);
    stream(&store, &key, tool("t1", "completed", "결과"), cx);
    say(&store, &key, "답이에요", cx);
    finish(&api, end_turn(), cx);
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::ProcessHead(0), Row::Answer(0)]);
    let id = |ix: usize, cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| s.state.session(&key).unwrap().items[ix].id().unwrap().to_owned())
    };
    let note = id(1, cx);
    pane.update(cx, |pane, cx| pane.reveal(&note, cx));
    assert_eq!(rows(&pane, cx)[..3], [Row::User(0), Row::ProcessHead(0), Row::Step(0, 1)]);
    let flash = |cx: &mut VisualTestContext| pane.read_with(cx, |pane, _| pane.flash.as_ref().map(|(item, _)| *item));
    assert_eq!(flash(cx), Some(1));
    cx.executor().advance_clock(FLASH);
    cx.run_until_parked();
    assert_eq!(flash(cx), None);

    let answer = id(3, cx);
    pane.update(cx, |pane, cx| pane.reveal(&answer, cx));
    assert_eq!(flash(cx), Some(3));
    pane.update(cx, |pane, cx| pane.reveal("gone", cx));
    assert_eq!(flash(cx), Some(3), "a message that is gone changes nothing");
}
