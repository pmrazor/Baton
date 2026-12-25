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
        theme::apply(window, cx);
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

#[gpui::test]
fn delivered_reply_stays_visible_when_the_process_folds(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    send(&store, &key, "원래 요청", cx);
    store.update(cx, |store, cx| {
        store.apply(
            Action::InboxDelivered {
                key: key.clone(),
                items: vec![baton_model::InboxItem {
                    id: "in1".into(),
                    text: "중간 질문".into(),
                    attachments: Vec::new(),
                }],
            },
            cx,
        );
    });
    cx.run_until_parked();
    say(&store, &key, "확인했어요", cx);
    cx.run_until_parked();
    assert_eq!(rows(&pane, cx), [Row::User(0), Row::User(1), Row::Answer(1)]);
    let reply_state = pane.read_with(cx, |pane, _| pane.texts[&2].state.clone());

    stream(
        &store,
        &key,
        json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "w1",
            "title": "mcp__baton__wait",
            "status": "completed",
            "content": [],
        }),
        cx,
    );
    cx.run_until_parked();
    assert_eq!(
        rows(&pane, cx),
        [Row::User(0), Row::User(1), Row::Reply(1, 2), Row::ProcessHead(1), Row::Step(1, 3)]
    );
    assert_eq!(pane.read_with(cx, |pane, _| pane.texts[&2].state.entity_id()), reply_state.entity_id());
    assert_eq!(reply_state.read_with(cx, |state, _| state.rendered_text().source().to_string()), "확인했어요");

    say(&store, &key, "최종 답변", cx);
    finish(&api, end_turn(), cx);
    cx.run_until_parked();
    let folded = [Row::User(0), Row::User(1), Row::Reply(1, 2), Row::ProcessHead(1), Row::Answer(1)];
    assert_eq!(rows(&pane, cx), folded);

    let reply_id = store.read_with(cx, |s, _| s.state.session(&key).unwrap().items[2].id().unwrap().to_owned());
    pane.update(cx, |pane, cx| pane.reveal(&reply_id, cx));
    assert_eq!(rows(&pane, cx), folded);
    assert_eq!(pane.read_with(cx, |pane, _| pane.flash.as_ref().map(|(item, _)| *item)), Some(2));
}

// ---- the scrollbar ----

/// A long and varied conversation, always the same one.
fn long_chat(turns: usize) -> Session {
    let mut seed = 7u32;
    let mut pick = move |below: usize| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) as usize % below
    };
    let words = [
        "스크롤", "막대가", "대화를", "처음", "올릴", "때도", "거의", "움직이지", "않아야", "해요.", "먼저", "높이를",
        "`chat_pane.rs`", "the", "scrollbar", "**estimates**", "every", "row", "before", "layout", "그리고", "a", "여기서는",
    ];
    let mut prose = {
        let mut pick = pick;
        move |count: usize| (0..count).map(|_| words[pick(words.len())]).collect::<Vec<_>>().join(" ")
    };
    let mut items = Vec::new();
    for turn in 0..turns {
        let question = match pick(4) {
            0 => prose(3),
            1 => format!("{}\n\n{}", prose(20), prose(60)),
            _ => prose(12),
        };
        items.push(json!({ "kind": "user", "id": format!("u{turn}"), "text": question, "durationMs": 1200 }));
        if pick(3) > 0 {
            items.push(json!({ "kind": "thought", "id": format!("t{turn}"), "text": prose(30) }));
            items.push(json!({ "kind": "tool", "id": format!("c{turn}"), "toolCallId": "c", "title": "Read a.rs",
                "toolKind": "read", "status": "completed", "content": [], "locations": [], "rawInput": null }));
        }
        let mut answer = Vec::new();
        for _ in 0..1 + pick(7) {
            answer.push(match pick(8) {
                0 => format!("## {}", prose(4)),
                1 => (0..2 + pick(8)).map(|_| format!("- {}", { let n = 2 + pick(30); prose(n) })).collect::<Vec<_>>().join("\n"),
                2 => (1..3 + pick(5)).map(|n| format!("{n}. {}\n   - {}", prose(6), prose(25))).collect::<Vec<_>>().join("\n"),
                3 => format!("```rust\n{}```", "    let height = table.total() - viewport; // 높이\n".repeat(1 + pick(40))),
                4 => format!("| 이름 | 설명 |\n| --- | --- |\n{}", format!("| 줄 | {} |\n", prose(20)).repeat(1 + pick(6))),
                5 => format!("> {}", prose(25)),
                _ => { let n = 5 + pick(90); prose(n) }
            });
        }
        items.push(json!({ "kind": "assistant", "id": format!("a{turn}"), "text": answer.join("\n\n") }));
        if pick(9) == 0 {
            items.push(json!({ "kind": "notice", "id": format!("n{turn}"), "text": "연결이 끊겨서 다시 이었어요.", "tone": "info" }));
        }
    }
    let saved = json!({ "key": "claude:long", "agentId": "claude", "sessionId": "long", "cwd": "/w", "title": "긴 대화",
        "items": items, "updatedAt": 1 });
    Session::from_saved_str(&saved.to_string()).unwrap()
}

fn show(session: Session, cx: &mut TestAppContext) -> (Entity<ChatPane>, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let key = session.key.clone();
    let mut state = baton_model::AppState::new();
    state.sessions.push(session);
    let store = cx.new(|_| Store::offline(state));
    let (pane, cx) = window(&store, &key, cx);
    settle(cx);
    (pane, cx)
}

/// Lets rounds of estimating go by, and draws.
fn settle(cx: &mut VisualTestContext) {
    for _ in 0..200 {
        cx.executor().advance_clock(ESTIMATE_PAUSE);
        cx.run_until_parked();
    }
}

fn wheel(up: f32, cx: &mut VisualTestContext) {
    cx.simulate_event(ScrollEvent {
        position: point(px(200.), px(200.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(up))),
        ..Default::default()
    });
    cx.run_until_parked();
}

/// What the scrollbar shows: how far it is scrolled, and how far it can be.
fn thumb(pane: &Entity<ChatPane>, cx: &mut VisualTestContext) -> (f32, f32) {
    use gpui_component::scroll::ScrollbarHandle as _;
    pane.read_with(cx, |pane, _| {
        let handle = &pane.heights;
        let most = handle.content_size().height - handle.viewport_bounds().size.height;
        (-handle.offset().y.as_f32(), most.as_f32())
    })
}

/// How far off the scrollbar was while the chat was scrolled from its end to its start for the first time.
#[derive(Debug, Default)]
struct Drift {
    /// Largest error of the furthest scroll position, relative to the true one.
    most: f32,
    /// Largest error of the thumb's place, as a share of the track.
    place: f32,
    /// The same for a scrollbar that knows drawn rows only, as before there were estimates.
    drawn_most: f32,
    drawn_place: f32,
}

fn scroll_through(pane: &Entity<ChatPane>, cx: &mut VisualTestContext) -> Drift {
    // At every step: what the scrollbar shows, and the row at the top.
    let mut seen = Vec::new();
    for _ in 0..100_000 {
        let top = pane.read_with(cx, |pane, cx| pane.scroller.read(cx).logical_scroll_top());
        seen.push((thumb(pane, cx), top));
        if top.item_ix == 0 && top.offset_in_item <= px(0.) {
            break;
        }
        wheel(350., cx);
    }
    assert!(seen.len() < 100_000);
    let (heights, view) = pane.read_with(cx, |pane, _| pane.heights.drawn_heights());
    let above = |ix: usize| heights[..ix].iter().sum::<f32>();
    let total = above(heights.len());
    let mut drift = Drift::default();
    for ((position, most), top) in seen {
        let real = above(top.item_ix) + top.offset_in_item.as_f32();
        let real_most = total - view;
        drift.most = drift.most.max((most / real_most - 1.).abs());
        drift.place = drift.place.max((position / most - real / real_most).abs());
        // The list has laid out 400 px above the view.
        let (drawn, drawn_most) = (real.min(400.), total - real + real.min(400.) - view);
        drift.drawn_most = drift.drawn_most.max((drawn_most / real_most - 1.).abs());
        drift.drawn_place = drift.drawn_place.max((drawn / drawn_most.max(1.) - real / real_most).abs());
    }
    drift
}

#[gpui::test]
fn the_scrollbar_hardly_changes_while_scrolling_up_for_the_first_time(cx: &mut TestAppContext) {
    let (pane, cx) = show(long_chat(60), cx);
    let total = |heights: Vec<f32>| heights.iter().sum::<f32>();
    let estimated = total(pane.read_with(cx, |pane, _| pane.heights.heights()));
    let drift = scroll_through(&pane, cx);
    let real = total(pane.read_with(cx, |pane, _| pane.heights.drawn_heights().0));
    assert!((estimated / real - 1.).abs() < 0.05, "{estimated} for {real}");
    assert!(drift.most < 0.05 && drift.place < 0.03, "{drift:?}");
    // Without estimates it was this far off.
    assert!(drift.drawn_most > 0.9, "{drift:?}");
}

#[gpui::test]
fn heights_match_drawn_rows_at_large_font_size(cx: &mut TestAppContext) {
    let (pane, cx) = show(long_chat(60), cx);
    cx.update(|window, cx| {
        theme::apply(window, cx);
        theme::set_font_size(theme::FontSize::Large, cx);
    });
    settle(cx);
    let total = |heights: Vec<f32>| heights.iter().sum::<f32>();
    let estimated = total(pane.read_with(cx, |pane, _| pane.heights.heights()));
    let drift = scroll_through(&pane, cx);
    let real = total(pane.read_with(cx, |pane, _| pane.heights.drawn_heights().0));
    assert!((estimated / real - 1.).abs() < 0.05, "{estimated} for {real}");
    assert!(drift.most < 0.05 && drift.place < 0.03, "{drift:?}");
}

#[gpui::test]
fn scrolling_up_keeps_the_rows_in_view_where_they_are(cx: &mut TestAppContext) {
    let (pane, cx) = show(long_chat(60), cx);
    let place = |cx: &mut VisualTestContext, item: usize| {
        pane.read_with(cx, |pane, cx| {
            let top = pane.scroller.read(cx).logical_scroll_top();
            pane.heights.top_of(item, top)
        })
    };
    for _ in 0..80 {
        // This row stays in view, and moves by as much as was scrolled.
        let row = pane.read_with(cx, |pane, cx| pane.scroller.read(cx).logical_scroll_top().item_ix);
        let before = place(cx, row);
        wheel(120., cx);
        let after = place(cx, row);
        assert!((after - before - 120.).abs() < 1., "row {row}: {before} -> {after}");
        // Reading the rest and drawing again moves nothing.
        settle(cx);
        assert_eq!(place(cx, row), after);
    }
}

#[gpui::test]
fn the_scrollbar_keeps_its_end_while_the_tail_is_followed(cx: &mut TestAppContext) {
    let (Chat { api, store, key, pane }, cx) = chat(cx);
    for i in 0..30 {
        send(&store, &key, &format!("질문 {i}"), cx);
        say(&store, &key, "답", cx);
        finish(&api, end_turn(), cx);
    }
    send(&store, &key, "마지막", cx);
    let mut last = 0.;
    for _ in 0..60 {
        say(&store, &key, "- 줄\n", cx);
        settle(cx);
        let (position, most) = thumb(&pane, cx);
        assert!((position - most).abs() < 1., "{position} of {most}");
        assert!(most >= last);
        last = most;
    }
    // Away from the end, what is written below makes the thumb smaller but doesn't move the view.
    wheel(1500., cx);
    settle(cx);
    let (position, most) = thumb(&pane, cx);
    for _ in 0..60 {
        say(&store, &key, "- 줄\n", cx);
    }
    settle(cx);
    let after = thumb(&pane, cx);
    assert!((after.0 - position).abs() < 1. && after.1 > most + 1000., "{position} of {most} -> {after:?}");
}

#[gpui::test]
fn the_scrollbar_goes_where_it_is_dragged(cx: &mut TestAppContext) {
    use gpui_component::scroll::ScrollbarHandle as _;
    let (pane, cx) = show(long_chat(60), cx);
    let drag = |to: f32, cx: &mut VisualTestContext| {
        pane.update(cx, |pane, cx| {
            pane.heights.set_offset(point(px(0.), px(-to)));
            cx.notify();
        });
        cx.run_until_parked();
    };
    let heights = pane.read_with(cx, |pane, _| pane.heights.clone());
    let (_, most) = thumb(&pane, cx);
    heights.start_drag();
    for step in (0..=20).rev() {
        let to = most * step as f32 / 20.;
        drag(to, cx);
        // Neither the thumb's place nor its size change under the pointer.
        assert_eq!(thumb(&pane, cx), (to, most));
    }
    let top = pane.read_with(cx, |pane, cx| pane.scroller.read(cx).logical_scroll_top());
    assert_eq!((top.item_ix, top.offset_in_item), (0, px(0.)));
    drag(most / 2., cx);
    heights.end_drag();
    drag(most / 2., cx);
    let (position, now) = thumb(&pane, cx);
    assert!((position / now - 0.5).abs() < 0.02, "{position} of {now}");
    assert!(!pane.read_with(cx, |pane, cx| pane.scroller.read(cx).is_following_tail()));

    drag(now, cx);
    assert!(pane.read_with(cx, |pane, cx| pane.scroller.read(cx).is_following_tail()));
}

#[gpui::test]
fn a_message_never_drawn_can_be_revealed(cx: &mut TestAppContext) {
    let (pane, cx) = show(long_chat(60), cx);
    // The last one is a step of a folded process.
    let step = pane.read_with(cx, |pane, cx| {
        let session = pane.session(cx).unwrap();
        session.items.iter().filter_map(|item| item.id()).find(|id| id.starts_with('t')).unwrap().to_owned()
    });
    for id in ["u30", "a10", "u50", &step] {
        pane.update(cx, |pane, cx| pane.reveal(id, cx));
        settle(cx);
        let (row, item) = pane.read_with(cx, |pane, cx| {
            let row = pane.scroller.read(cx).logical_scroll_top().item_ix;
            let item = pane.row_item(pane.rows[row]).unwrap();
            (row, pane.session(cx).unwrap().items[item].id().unwrap().to_owned())
        });
        assert_eq!(item, id, "row {row}");
    }
}

#[gpui::test]
fn heights_follow_the_width_of_the_pane(cx: &mut TestAppContext) {
    let (pane, cx) = show(long_chat(60), cx);
    let (_, wide) = thumb(&pane, cx);
    cx.simulate_resize(size(px(420.), px(700.)));
    settle(cx);
    let (_, narrow) = thumb(&pane, cx);
    assert!(narrow > wide * 1.3, "{wide} -> {narrow}");
    let drift = scroll_through(&pane, cx);
    assert!(drift.most < 0.05 && drift.place < 0.03, "{drift:?}");
}

#[gpui::test]
fn long_answers_are_not_skipped_while_scrolling_up(cx: &mut TestAppContext) {
    // Long texts are parsed in the background, after the list has laid out rows without their text.
    let text = "긴 답이에요. ".repeat(400) + &"\n\n문단".repeat(200);
    let items: Vec<Value> = (0..20).map(|n| json!({ "kind": if n % 2 == 0 { "user" } else { "assistant" }, "id": format!("{n}"),
        "text": if n % 2 == 0 { "질문" } else { &text } })).collect();
    let saved = json!({ "key": "claude:long", "agentId": "claude", "sessionId": "long", "cwd": "/w", "title": "긴 답",
        "items": items, "updatedAt": 1 });
    let (pane, cx) = show(Session::from_saved_str(&saved.to_string()).unwrap(), cx);
    let mut last = thumb(&pane, cx).0;
    while last > 350. {
        wheel(350., cx);
        let position = thumb(&pane, cx).0;
        let moved = last - position;
        // The estimate of an answer of 8,300 px that comes into view is replaced by its real height.
        assert!((moved - 350.).abs() < 100., "{moved} at {position}");
        last = position;
    }
}

/// `cargo test --release -- --ignored --nocapture measure_a_very_long_chat`
#[gpui::test]
#[ignore = "prints numbers"]
fn measure_a_very_long_chat(cx: &mut TestAppContext) {
    let session = long_chat(1500);
    let bytes: usize = session.items.iter().filter_map(|item| item.text()).map(str::len).sum();
    println!("{} messages, {:.1} MB", session.items.len(), bytes as f64 / 1e6);
    let (pane, cx) = show(session, cx);
    println!("{}", pane.read_with(cx, |pane, _| pane.heights.costs()));
    println!("{:?}", scroll_through(&pane, cx));
    let started = std::time::Instant::now();
    pane.read_with(cx, |pane, _| pane.heights.set_width(500., (28., 20.)));
    println!("another width: {:?}", started.elapsed());
}

// ---- code block language labels ----

#[test]
fn code_lang_extracts_lowercased_first_word() {
    assert_eq!(code_lang(Some("java")).as_deref(), Some("java"));
    assert_eq!(code_lang(Some("Java title=\"Main.java\"")).as_deref(), Some("java"));
    assert_eq!(code_lang(Some("PYTHON")).as_deref(), Some("python"));
    assert_eq!(code_lang(Some("  zsh -x  ")).as_deref(), Some("zsh"));
    assert_eq!(code_lang(Some("")), None);
    assert_eq!(code_lang(Some("   ")), None);
    assert_eq!(code_lang(None), None);
}

#[gpui::test]
fn code_block_language_label_sits_at_bottom_right(cx: &mut TestAppContext) {
    cx.update(gpui_component::init);
    struct BlockHost {
        state: Entity<TextViewState>,
        width: Pixels,
    }
    impl Render for BlockHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().w(self.width).child(markdown(&self.state, 15., cx))
        }
    }
    let check = |source: &str, width: f32, font: theme::FontSize, cx: &mut TestAppContext| {
        let mut host_ent = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            theme::apply(window, cx);
            theme::set_font_size(font, cx);
            let state = cx.new(|cx| TextViewState::markdown(source, cx));
            let host = cx.new(|_| BlockHost { state, width: px(width) });
            host_ent = Some(host.clone());
            Root::new(host, window, cx)
        });
        cx.run_until_parked();
        PAINTED_CODE_LANGS.with(|painted| painted.borrow_mut().clear());
        cx.update(|window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
        let host = host_ent.unwrap();
        let bounds = host.read_with(cx, |host, cx| host.state.read(cx).bounds());
        let painted = PAINTED_CODE_LANGS.with(|painted| painted.borrow().clone());
        (bounds, painted)
    };

    let long_py = format!("```python\nvalue = {}\nprint(value)\n```", "x + ".repeat(50));
    let short_java = "```java\nSystem.out.println(\"hi\");\n```";
    let unlabelled = "```\nplain output line\n```";
    let mixed = "```Java title=\"Main.java\"\nint x = 1;\n```";

    for (font, width) in [(theme::FontSize::Medium, 764.), (theme::FontSize::Large, 764.), (theme::FontSize::Medium, 380.)] {
        let (short_bounds, short_labels) = check(short_java, width, font, cx);
        assert_eq!(short_labels.len(), 1, "{font:?} w={width}");
        let (lang, label, copy) = &short_labels[0];
        assert_eq!(lang.as_ref(), "java");
        let gap_bottom = short_bounds.bottom() - label.bottom();
        let gap_right = short_bounds.right() - label.right();
        assert!(gap_bottom >= px(2.) && gap_bottom <= px(14.), "{font:?} w={width}: bottom gap {gap_bottom:?} ({short_bounds:?} vs {label:?})");
        assert!(gap_right >= px(2.) && gap_right <= px(18.), "{font:?} w={width}: right gap {gap_right:?} ({short_bounds:?} vs {label:?})");
        assert!(label.top() >= copy.bottom(), "{font:?} w={width}: label {label:?} overlaps copy {copy:?}");

        let (long_bounds, long_labels) = check(&long_py, width, font, cx);
        assert!(long_bounds.size.height > short_bounds.size.height + px(30.), "{font:?} w={width}: {short_bounds:?} vs {long_bounds:?}");
        assert_eq!(long_labels.len(), 1);
        let (lang, label, copy) = &long_labels[0];
        assert_eq!(lang.as_ref(), "python");
        let gap_bottom = long_bounds.bottom() - label.bottom();
        let gap_right = long_bounds.right() - label.right();
        assert!(gap_bottom >= px(2.) && gap_bottom <= px(14.), "{font:?} w={width}: wrapped bottom gap {gap_bottom:?} ({long_bounds:?} vs {label:?})");
        assert!(gap_right >= px(2.) && gap_right <= px(18.), "{font:?} w={width}: wrapped right gap {gap_right:?}");
        assert!(label.top() >= copy.bottom(), "{font:?} w={width}: wrapped label {label:?} overlaps copy {copy:?}");
    }

    let (_, none_labels) = check(unlabelled, 764., theme::FontSize::Medium, cx);
    assert!(none_labels.is_empty(), "unlabelled block drew {none_labels:?}");

    let (_, mixed_labels) = check(mixed, 764., theme::FontSize::Medium, cx);
    assert_eq!(mixed_labels.len(), 1);
    assert_eq!(mixed_labels[0].0.as_ref(), "java");
}
