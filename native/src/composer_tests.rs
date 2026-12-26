//! Tests for the message box below the transcript: states, buttons, attachments, pasting, queue, slash commands,
//! and keeping an unsent draft across reopening.

use std::rc::Rc;

use baton_model::{Lead, TaskParent};
use gpui_component::Root;
// `use gpui::*` brings in GPUI's `test` macro, which would then expand into itself.
use std::prelude::v1::test;

use super::*;
use crate::store::tests::{FakeApi, end_turn, fake, finish, new_chat, open, opened, send};

struct Harness {
    api: Rc<FakeApi>,
    store: Entity<Store>,
    key: String,
    composer: Entity<Composer>,
}

fn show(cx: &mut TestAppContext) -> (Harness, &mut VisualTestContext) {
    cx.update(gpui_component::init);
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    let (view_store, view_key) = (store.clone(), key.clone());
    let mut composer = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Composer::new(view_store, view_key, window, cx));
        window.focus(&view.focus_handle(cx), cx);
        composer = Some(view.clone());
        Root::new(view, window, cx)
    });
    cx.run_until_parked();
    (Harness { api, store, key, composer: composer.unwrap() }, cx)
}

fn type_text(composer: &Entity<Composer>, text: &str, cx: &mut VisualTestContext) {
    let input = composer.read_with(cx, |c, _| c.input.clone());
    input.update_in(cx, |input, window, cx| input.replace_text_in_range(None, text, window, cx));
    cx.run_until_parked();
}

fn value(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> String {
    composer.read_with(cx, |c, cx| c.input.read(cx).value().to_string())
}

fn sent(api: &FakeApi) -> Vec<String> {
    api.calls.borrow().iter().filter(|c| c.starts_with("prompt")).cloned().collect()
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let place = cx.debug_bounds(selector).unwrap_or_else(|| panic!("{selector} is not drawn")).center();
    cx.simulate_click(place, Modifiers::default());
    cx.run_until_parked();
}

#[test]
fn placeholder_matches_each_conversation_state() {
    let base = Session::default();
    assert_eq!(placeholder(&base, Some("Claude Code")), "Claude Code 연결 중…");
    assert_eq!(placeholder(&Session { archived: true, ..base.clone() }, None), "끝난 작업은 이어서 대화할 수 없어요");
    assert_eq!(
        placeholder(&Session { attach_error: Some("err".into()), ..base.clone() }, None),
        "연결되지 않은 대화예요 · 위의 [다시 시도]를 눌러 주세요"
    );
    assert_eq!(placeholder(&Session { busy: true, ..base.clone() }, None), "응답 중에도 추가 메시지를 입력할 수 있어요");
    assert_eq!(
        placeholder(&Session { parent: Some(TaskParent { key: "claude:1".into(), task_id: "t1".into() }), ..base.clone() }, None),
        "이 작업에 직접 지시하기 (총괄도 내용을 받아요)"
    );
    assert_eq!(
        placeholder(&Session { lead: Some(Lead { team_id: "auto".into() }), ..base.clone() }, None),
        "총괄에게 지시하기"
    );
    assert_eq!(placeholder(&base, None), "에이전트에게 메시지 보내기");
}

#[test]
fn send_spinner_and_stop_buttons_follow_state() {
    assert_eq!(buttons(false, false, false, true), Buttons { send: Some(false), spinner: false, stop: false });
    assert_eq!(buttons(false, false, true, true), Buttons { send: Some(true), spinner: false, stop: false });
    assert_eq!(buttons(false, false, true, false), Buttons { send: Some(false), spinner: false, stop: false });
    // While connecting, the send button holds a spinner and cannot send.
    assert_eq!(buttons(false, true, false, false), Buttons { send: Some(false), spinner: true, stop: false });
    assert_eq!(buttons(false, true, true, true), Buttons { send: Some(false), spinner: true, stop: false });
    // While busy, only stop is shown until there is something ready to queue.
    assert_eq!(buttons(true, false, false, true), Buttons { send: None, spinner: false, stop: true });
    assert_eq!(buttons(true, false, true, false), Buttons { send: None, spinner: false, stop: true });
    assert_eq!(buttons(true, false, true, true), Buttons { send: Some(true), spinner: false, stop: true });
}

#[test]
fn slash_commands_match_prefix_without_spaces_and_cap_at_eight() {
    let cmds: Vec<AgentCommand> = (0..12)
        .map(|i| AgentCommand { name: format!("cmd{i}"), description: String::new(), hint: None })
        .chain([AgentCommand { name: "Compact".into(), description: String::new(), hint: None }])
        .collect();
    assert!(matching(&cmds, "cmd").is_empty());
    assert!(matching(&cmds, "/cmd arg").is_empty());
    assert_eq!(matching(&cmds, "/").len(), MAX_COMMANDS);
    let compact: Vec<_> = matching(&cmds, "/co").into_iter().map(|c| c.name.as_str()).collect();
    assert_eq!(compact, ["Compact"]);
}

#[test]
fn paste_ignores_items_that_carry_text() {
    let image = Image::from_bytes(ImageFormat::Png, vec![1, 2, 3]);
    let mixed = ClipboardItem {
        entries: vec![ClipboardEntry::String(ClipboardString::new("hello".into())), ClipboardEntry::Image(image.clone())],
    };
    assert!(pasted(&mixed).is_none());

    let only_empty_text_and_image = ClipboardItem {
        entries: vec![ClipboardEntry::String(ClipboardString::new(String::new())), ClipboardEntry::Image(image)],
    };
    assert!(matches!(pasted(&only_empty_text_and_image), Some(Pasted::Images(imgs)) if imgs.len() == 1));

    let files = ClipboardItem { entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(vec!["/tmp/a.txt".into()].into()))] };
    assert!(matches!(pasted(&files), Some(Pasted::Files(paths)) if paths.len() == 1));
}

#[gpui::test]
fn attachments_dedupe_remove_and_send_with_or_without_text(cx: &mut TestAppContext) {
    let (Harness { api, composer, .. }, cx) = show(cx);
    composer.update(cx, |c, cx| {
        c.attach(["/tmp/a.txt".into(), "/tmp/shot.png".into(), "/tmp/a.txt".into(), "/tmp/clip.mp4".into()], cx);
        assert_eq!(c.attachments.len(), 3);
        assert!(!c.attachments[0].image && c.attachments[0].video.is_none());
        assert!(c.attachments[1].image);
        assert_eq!(c.attachments[2].video, Some(true));
    });
    cx.run_until_parked();

    click("detach-0", cx);
    composer.read_with(cx, |c, _| {
        let names: Vec<_> = c.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["shot.png", "clip.mp4"]);
    });

    // Attachments alone can be sent.
    click("send", cx);
    assert_eq!(sent(&api), [r#"prompt 1 "" ["/tmp/shot.png", "/tmp/clip.mp4"]"#]);
    composer.read_with(cx, |c, _| assert!(c.attachments.is_empty()));

    // Text and attachments are sent and cleared together.
    composer.update(cx, |c, cx| c.attach(["/tmp/notes.md".into()], cx));
    type_text(&composer, "살펴봐 주세요", cx);
    click("send", cx);
    assert_eq!(sent(&api).len(), 1, "first turn is still running so the second queues");
    assert!(value(&composer, cx).is_empty());
    composer.read_with(cx, |c, _| assert!(c.attachments.is_empty()));

    finish(&api, end_turn(), cx);
    assert_eq!(sent(&api)[1], r#"prompt 1 "살펴봐 주세요" ["/tmp/notes.md"]"#);
}

#[gpui::test]
fn files_asked_for_by_a_side_view_go_to_the_conversation_on_screen(cx: &mut TestAppContext) {
    let (Harness { composer, .. }, cx) = show(cx);
    cx.update(|_, cx| attach_to_chat(vec!["/tmp/a.txt".into()], cx));
    cx.run_until_parked();
    composer.read_with(cx, |c, _| assert_eq!(c.attachments.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["a.txt"]));
}

#[gpui::test]
fn queued_messages_show_and_remove_individually(cx: &mut TestAppContext) {
    let (Harness { api, store, key, composer }, cx) = show(cx);
    send(&store, &key, "첫 질문", cx);
    cx.run_until_parked();

    composer.update(cx, |c, cx| c.attach(["/tmp/a.txt".into()], cx));
    type_text(&composer, "두 번째", cx);
    click("send", cx);

    composer.update(cx, |c, cx| c.attach(["/tmp/only.txt".into()], cx));
    click("send", cx);

    store.read_with(cx, |s, _| {
        let queued = &s.state.session(&key).unwrap().queued;
        assert_eq!(queued.len(), 2);
        assert_eq!(queued[0].text, "두 번째");
        assert_eq!(queued[0].attachments[0].path, "/tmp/a.txt");
        assert_eq!(queued[1].text, "");
        assert_eq!(queued[1].attachments[0].path, "/tmp/only.txt");
    });

    click("unqueue-0", cx);
    store.read_with(cx, |s, _| {
        let queued = &s.state.session(&key).unwrap().queued;
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].attachments[0].name, "only.txt");
    });

    finish(&api, end_turn(), cx);
    assert_eq!(sent(&api)[1], r#"prompt 1 "" ["/tmp/only.txt"]"#);
}

#[gpui::test]
fn draft_and_attachments_stay_when_sending_is_blocked(cx: &mut TestAppContext) {
    let (Harness { api, store, key, composer }, cx) = show(cx);
    composer.update(cx, |c, cx| c.attach(["/tmp/keep.txt".into()], cx));
    type_text(&composer, "남겨 둬요", cx);

    store.update(cx, |s, cx| {
        s.state.sessions[0].attach_error = Some("끊겼어요".into());
        cx.notify();
    });
    cx.run_until_parked();

    composer.read_with(cx, |c, cx| {
        assert!(!c.can_attach(cx));
        assert!(!c.can_send(cx));
    });
    // Attaching is ignored while blocked.
    composer.update(cx, |c, cx| c.attach(["/tmp/ignored.txt".into()], cx));
    composer.update_in(cx, |c, window, cx| c.submit(window, cx));
    assert!(sent(&api).is_empty());
    assert_eq!(value(&composer, cx), "남겨 둬요");
    composer.read_with(cx, |c, _| {
        assert_eq!(c.attachments.len(), 1);
        assert_eq!(c.attachments[0].name, "keep.txt");
    });
    let _ = key;
}

#[gpui::test]
fn pasting_an_image_saves_it_or_reports_the_error(cx: &mut TestAppContext) {
    let (Harness { api, composer, .. }, cx) = show(cx);
    let image = Image::from_bytes(ImageFormat::Png, vec![137, 80, 78, 71]);
    let item = ClipboardItem::new_image(&image);
    composer.update(cx, |c, cx| assert!(c.paste(&item, cx)));
    cx.run_until_parked();
    composer.read_with(cx, |c, _| {
        assert_eq!(c.attachments.len(), 1);
        assert_eq!(c.attachments[0].path, "/saved/pasted.png");
        assert!(c.attach_error.is_none());
    });

    // External paths attach directly without calling save_attachment.
    let files = ClipboardItem { entries: vec![ClipboardEntry::ExternalPaths(ExternalPaths(vec!["/tmp/doc.rs".into()].into()))] };
    composer.update(cx, |c, cx| assert!(c.paste(&files, cx)));
    composer.read_with(cx, |c, _| assert_eq!(c.attachments.len(), 2));

    // A save failure surfaces as attach_error without adding a broken attachment.
    api.withdrawn.set(true);
    composer.update(cx, |c, cx| assert!(c.paste(&item, cx)));
    cx.run_until_parked();
    composer.read_with(cx, |c, _| {
        assert_eq!(c.attachments.len(), 2);
        assert_eq!(c.attach_error.as_deref(), Some("붙여넣은 이미지를 저장하지 못했어요: 디스크가 꽉 찼어요"));
    });
}

#[gpui::test]
fn slash_menu_moves_and_accepts_with_the_keyboard(cx: &mut TestAppContext) {
    let (Harness { store, composer, .. }, cx) = show(cx);
    store.update(cx, |s, cx| {
        s.state.sessions[0].commands = Some(vec![
            AgentCommand { name: "compact".into(), description: "요약".into(), hint: None },
            AgentCommand { name: "clear".into(), description: "초기화".into(), hint: None },
        ]);
        cx.notify();
    });
    type_text(&composer, "/c", cx);
    assert!(cx.debug_bounds("command-0").is_some());
    assert!(cx.debug_bounds("command-1").is_some());

    cx.simulate_keystrokes("down");
    cx.run_until_parked();
    composer.read_with(cx, |c, _| assert_eq!(c.command, 1));
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(value(&composer, cx), "/clear ");
    assert!(cx.debug_bounds("command-0").is_none());

    // Escape closes the menu without losing the text.
    let input = composer.read_with(cx, |c, _| c.input.clone());
    input.update_in(cx, |input, window, cx| input.set_value("/c", window, cx));
    cx.run_until_parked();
    assert!(cx.debug_bounds("command-0").is_some());
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.debug_bounds("command-0").is_none());
    assert_eq!(value(&composer, cx), "/c");
}

#[gpui::test]
fn reopening_an_unused_draft_keeps_text_and_attachments(cx: &mut TestAppContext) {
    let (Harness { api, store, composer, .. }, cx) = show(cx);
    composer.update(cx, |c, cx| c.attach(["/tmp/draft.txt".into()], cx));
    type_text(&composer, "쓰던 내용", cx);

    // Reopen the draft with another agent (simulates picking an agent in the agent chip).
    store.update(cx, |s, cx| s.new_chat(Some("codex".into()), cx));
    cx.run_until_parked();
    let opens = api.opens.borrow().len();
    api.opens.borrow()[opens - 1].give(opened("2"));
    cx.run_until_parked();

    let (view_store, view_key) = (store.clone(), "codex:2".to_owned());
    let reopened = cx.update(|window, cx| cx.new(|cx| Composer::new(view_store, view_key, window, cx)));
    assert_eq!(value(&reopened, cx), "쓰던 내용");
    reopened.read_with(cx, |c, _| {
        assert_eq!(c.attachments.len(), 1);
        assert_eq!(c.attachments[0].path, "/tmp/draft.txt");
    });
}

#[gpui::test]
fn insert_in_chat_keeps_typed_text_and_respects_ime_composition(cx: &mut TestAppContext) {
    let (Harness { api, composer, .. }, cx) = show(cx);
    let snippet = "`src/a.rs` 1번째 줄\n```rust\nfn main() {}\n```";

    // Empty composer: inserts snippet directly, cursor at end, nothing sent.
    cx.update(|_, cx| insert_in_chat(snippet.to_owned(), cx));
    cx.run_until_parked();
    assert_eq!(value(&composer, cx), snippet);
    let input = composer.read_with(cx, |c, _| c.input.clone());
    assert_eq!(input.read_with(cx, |i, _| i.cursor()), snippet.len());
    assert!(sent(&api).is_empty());

    // Existing typed text: keeps it with a blank line in between, even if cursor was at the start.
    input.update_in(cx, |i, window, cx| {
        i.set_value("살펴봐 주세요", window, cx);
        i.set_selected_range(0..0, cx);
    });
    cx.run_until_parked();
    cx.update(|_, cx| insert_in_chat(snippet.to_owned(), cx));
    cx.run_until_parked();
    let expected = format!("살펴봐 주세요\n\n{snippet}");
    assert_eq!(value(&composer, cx), expected);
    assert_eq!(input.read_with(cx, |i, _| i.cursor()), expected.len());
    assert!(sent(&api).is_empty());

    // While IME is composing: never steals or overwrites the composing text.
    input.update_in(cx, |i, window, cx| {
        i.set_value("앞 ", window, cx);
        let end = "앞 ".encode_utf16().count();
        i.replace_and_mark_text_in_range(Some(end..end), "ㅎ", None, window, cx);
    });
    cx.run_until_parked();
    assert!(input.read_with(cx, |i, _| i.is_composing()));
    cx.update(|_, cx| insert_in_chat(snippet.to_owned(), cx));
    cx.run_until_parked();
    assert_eq!(value(&composer, cx), "앞 ㅎ");
    assert!(input.read_with(cx, |i, _| i.is_composing()));
}
