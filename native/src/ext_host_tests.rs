//! Tests for [`ExtHost`] and its integration with `Frame`, `Code`, `SideView`, and `commands`.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    prelude::v1::test,
    rc::Rc,
    time::{Duration, Instant},
};

use baton_bridge::{ExtEvent, Work};
use baton_core::extensions::InstalledExtension;
use baton_ext::{
    page::{Body, Tone},
    protocol::{Call, Level},
};
use baton_model::AppState;
use gpui::{Entity, TestAppContext};
use serde_json::{Value, json};

use super::*;
use crate::{
    code::{Doc, DocKind, tests::TempFolder},
    commands,
    prefs::Prefs,
    shell_frame::{ExtViewId, Frame, SideView},
    shell_saved::Saved,
    store::{Store, tests::Later},
    store_api::Reply,
};

type StartRecord = (String, String, Option<String>, Later<Result<(), String>>);
type CallRecord = (String, Call, Later<Result<Value, String>>);

#[derive(Default)]
struct FakeExtApi {
    starts: RefCell<Vec<StartRecord>>,
    stops: RefCell<Vec<String>>,
    folders: RefCell<Vec<Option<String>>>,
    calls: RefCell<Vec<CallRecord>>,
    replies: RefCell<Vec<(u64, Result<Value, String>)>>,
}

impl FakeExtApi {
    fn start_count(&self, ext: &str) -> usize {
        self.starts.borrow().iter().filter(|(e, _, _, _)| e == ext).count()
    }

    fn call_count(&self) -> usize {
        self.calls.borrow().len()
    }

    fn resolve_last_start(&self, result: Result<(), String>) {
        self.starts.borrow().last().expect("no start call").3.give(result);
    }

    fn resolve_call(&self, index: usize, result: Result<Value, String>) {
        self.calls.borrow()[index].2.give(result);
    }

    fn reply_counts(&self) -> HashMap<u64, usize> {
        let mut counts = HashMap::new();
        for (id, _) in self.replies.borrow().iter() {
            *counts.entry(*id).or_insert(0) += 1;
        }
        counts
    }

    fn reply_for(&self, id: u64) -> Option<Result<Value, String>> {
        self.replies.borrow().iter().find(|(rid, _)| *rid == id).map(|(_, res)| res.clone())
    }
}

impl ExtHostApi for FakeExtApi {
    fn start(&self, ext: String, main: String, folder: Option<String>) -> Reply<Result<(), String>> {
        let later = Later::new();
        self.starts.borrow_mut().push((ext, main, folder, later.clone()));
        Box::pin(later)
    }

    fn stop(&self, ext: &str) {
        self.stops.borrow_mut().push(ext.to_owned());
    }

    fn set_folder(&self, folder: Option<String>) {
        self.folders.borrow_mut().push(folder);
    }

    fn call(&self, ext: &str, call: Call) -> Reply<Result<Value, String>> {
        let later = Later::new();
        self.calls.borrow_mut().push((ext.to_owned(), call, later.clone()));
        Box::pin(later)
    }

    fn reply(&self, id: u64, result: Result<Value, String>) {
        self.replies.borrow_mut().push((id, result));
    }
}

struct FakeClock {
    now: Rc<Cell<Instant>>,
}

impl FakeClock {
    fn new() -> Self {
        Self { now: Rc::new(Cell::new(Instant::now())) }
    }

    fn clock(&self) -> Clock {
        let now = self.now.clone();
        Rc::new(move || now.get())
    }

    fn advance(&self, by: Duration) {
        self.now.set(self.now.get() + by);
    }
}

fn todo_ext(enabled: bool) -> InstalledExtension {
    let manifest = json!({
        "id": "todo-ext",
        "name": "TODO 모아보기",
        "version": "1.0.0",
        "contributes": {
            "code": { "api": 1, "main": "main.js" },
            "views": [
                { "id": "todos", "title": "TODO", "icon": "list-checks", "place": "side" },
                { "id": "detail", "title": "상세", "icon": "file-text", "place": "tab" }
            ],
            "commands": [
                { "id": "todos.refresh", "title": "TODO 새로고침" }
            ]
        }
    });
    InstalledExtension {
        manifest: serde_json::from_value(manifest).unwrap(),
        enabled,
        installed_at: 1,
        source: String::new(),
    }
}

fn other_ext() -> InstalledExtension {
    let manifest = json!({
        "id": "other-ext",
        "name": "다른 확장",
        "version": "1.0.0",
        "contributes": {
            "code": { "api": 1, "main": "other.js" },
            "views": [
                { "id": "panel", "title": "다른 탭", "place": "tab" }
            ]
        }
    });
    InstalledExtension {
        manifest: serde_json::from_value(manifest).unwrap(),
        enabled: true,
        installed_at: 1,
        source: String::new(),
    }
}

fn list_page(title: Option<&str>, row_title: &str) -> Value {
    json!({
        "title": title,
        "body": {
            "type": "list",
            "rows": [{ "id": "1", "title": row_title }]
        }
    })
}

struct Harness {
    frame: Entity<Frame>,
    host: Entity<ExtHost>,
    api: Rc<FakeExtApi>,
    clock: FakeClock,
    events: Rc<RefCell<Vec<ExtHostEvent>>>,
}

fn setup(folder: Option<&str>, installed: Vec<InstalledExtension>, cx: &mut TestAppContext) -> Harness {
    let mut state = AppState::default();
    if let Some(folder) = folder {
        state.workspaces.push(folder.to_owned());
        state.workspace = Some(folder.to_owned());
    }
    let store = cx.new(|_| Store::offline(state));
    let frame = cx.new(|cx| Frame::new(store, Saved::default(), None, cx));
    let api = Rc::new(FakeExtApi::default());
    let clock = FakeClock::new();
    let events = Rc::new(RefCell::new(Vec::new()));
    let host = frame.read_with(cx, |frame, _| frame.ext_host.clone());
    let events_sub = events.clone();
    cx.update(|cx| {
        cx.subscribe(&host, move |_, event: &ExtHostEvent, _| {
            events_sub.borrow_mut().push(event.clone());
        })
        .detach();
    });
    host.update(cx, |host, cx| {
        host.connect_fake(api.clone(), Work::inline());
        host.set_clock(clock.clock());
        host.sync_installed(&installed, true, cx);
    });
    cx.run_until_parked();
    Harness { frame, host, api, clock, events }
}

#[gpui::test]
fn lazy_start_runs_only_when_view_shown_or_command_invoked(cx: &mut TestAppContext) {
    let Harness { host, api, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);

    // Installed and enabled, but not shown: must remain Idle with zero starts.
    assert_eq!(host.read_with(cx, |h, _| h.state("todo-ext")), ExtState::Idle);
    assert_eq!(api.start_count("todo-ext"), 0);

    // Showing a side view lazily starts the extension and requests the page once Started arrives.
    host.update(cx, |h, cx| h.set_visible(HashSet::from([PageKey::side("todo-ext", "todos")]), cx));
    cx.run_until_parked();
    assert_eq!(api.start_count("todo-ext"), 1);
    assert_eq!(host.read_with(cx, |h, _| h.state("todo-ext")), ExtState::Starting);
    assert_eq!(api.call_count(), 0);

    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    assert_eq!(host.read_with(cx, |h, _| h.state("todo-ext")), ExtState::Running);
    assert_eq!(api.call_count(), 1);

    api.resolve_call(0, Ok(list_page(None, "첫 항목")));
    cx.run_until_parked();
    let snap = host.read_with(cx, |h, _| h.page("todo-ext", "todos", ""));
    assert!(!snap.loading);
    assert!(matches!(&snap.page.as_ref().unwrap().body, Body::List { rows, .. } if rows[0].title == "첫 항목"));
}

#[gpui::test]
fn a_page_of_the_wrong_form_is_logged_once(cx: &mut TestAppContext) {
    let Harness { host, api, clock, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);
    host.update(cx, |h, cx| h.set_visible(HashSet::from([PageKey::side("todo-ext", "todos")]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    let wrong = json!({ "body": { "type": "list", "rows": [{ "id": "1", "title": "a", "tone": "loud" }] } });
    api.resolve_call(0, Ok(wrong.clone()));
    cx.run_until_parked();
    clock.advance(Duration::from_secs(1));
    let params = json!({ "view": "todos" });
    let refresh = ExtEvent::Request { id: 1, ext: "todo-ext".into(), method: "views.refresh".into(), params };
    host.update(cx, |h, cx| h.on_event(refresh, cx));
    cx.run_until_parked();
    api.resolve_call(1, Ok(wrong));
    cx.run_until_parked();
    host.read_with(cx, |host, _| {
        let error = host.page("todo-ext", "todos", "").error.unwrap();
        assert!(error.starts_with("화면의 형식이 맞지 않아요: ") && error.contains("loud"), "{error}");
        let logs = host.logs("todo-ext");
        assert_eq!(logs.len(), 1, "{logs:?}");
        assert_eq!(logs[0].text, format!("todos: {error}"));
    });
}

#[gpui::test]
fn refresh_throttling_dedupes_in_flight_and_defers_hidden_pages(cx: &mut TestAppContext) {
    let Harness { host, api, clock, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);
    let key = PageKey::side("todo-ext", "todos");
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key.clone()]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    assert_eq!(api.call_count(), 1);

    // Three refreshes while call 0 is in flight coalesce into at most one waiting request.
    for id in 1..=3_u64 {
        host.update(cx, |h, cx| {
            h.on_event(
                ExtEvent::Request { id, ext: "todo-ext".into(), method: "views.refresh".into(), params: json!({ "view": "todos" }) },
                cx,
            );
        });
    }
    cx.run_until_parked();
    assert_eq!(api.call_count(), 1, "still only 1 in flight");

    // Resolve call 0 before 100 ms has elapsed: waiting request is throttled, not fired immediately.
    api.resolve_call(0, Ok(list_page(None, "버전 1")));
    cx.run_until_parked();
    assert_eq!(api.call_count(), 1, "must wait >= 100 ms before next refresh");
    // Old page stays visible.
    let snap = host.read_with(cx, |h, _| h.page("todo-ext", "todos", ""));
    assert!(matches!(&snap.page.as_ref().unwrap().body, Body::List { rows, .. } if rows[0].title == "버전 1"));

    // Advance clock past 100 ms and fire timer -> second call runs once (not three times).
    clock.advance(Duration::from_millis(120));
    cx.executor().advance_clock(Duration::from_millis(120));
    cx.run_until_parked();
    assert_eq!(api.call_count(), 2);

    // While call 1 is in flight, old page ("버전 1") remains visible.
    let snap = host.read_with(cx, |h, _| h.page("todo-ext", "todos", ""));
    assert!(snap.loading);
    assert!(matches!(&snap.page.as_ref().unwrap().body, Body::List { rows, .. } if rows[0].title == "버전 1"));

    api.resolve_call(1, Ok(list_page(None, "버전 2")));
    cx.run_until_parked();

    // Hide the view, trigger refresh -> marked stale only, no backend call.
    host.update(cx, |h, cx| h.set_visible(HashSet::new(), cx));
    clock.advance(Duration::from_millis(200));
    host.update(cx, |h, cx| {
        h.on_event(
            ExtEvent::Request { id: 4, ext: "todo-ext".into(), method: "views.refresh".into(), params: json!({ "view": "todos" }) },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(api.call_count(), 2, "hidden page must not request now");

    // Show again -> stale page is now requested.
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key]), cx));
    cx.run_until_parked();
    assert_eq!(api.call_count(), 3);
}

#[gpui::test]
fn folder_change_drops_side_pages_re_requests_visible_and_ignores_late_old_pages(cx: &mut TestAppContext) {
    let Harness { host, api, clock, .. } = setup(Some("/ws-a"), vec![todo_ext(true)], cx);
    let key = PageKey::side("todo-ext", "todos");
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    assert_eq!(api.call_count(), 1);

    // Switch folder while call 0 for /ws-a is still in flight.
    clock.advance(Duration::from_millis(200));
    host.update(cx, |h, cx| h.set_folder(Some("/ws-b".into()), cx));
    cx.run_until_parked();
    assert_eq!(*api.folders.borrow().last().unwrap(), Some("/ws-b".to_owned()));
    assert_eq!(api.call_count(), 2, "re-requested visible page for new folder");

    // Old folder's page arrives late -> must be dropped!
    api.resolve_call(0, Ok(list_page(None, "오래된 폴더")));
    cx.run_until_parked();
    assert!(host.read_with(cx, |h, _| h.page("todo-ext", "todos", "").page.is_none()));

    // New folder's page arrives -> stored.
    api.resolve_call(1, Ok(list_page(None, "새 폴더")));
    cx.run_until_parked();
    let snap = host.read_with(cx, |h, _| h.page("todo-ext", "todos", ""));
    assert!(matches!(&snap.page.as_ref().unwrap().body, Body::List { rows, .. } if rows[0].title == "새 폴더"));
}

#[gpui::test]
fn three_stops_within_five_minutes_block_auto_start_until_manual_restart(cx: &mut TestAppContext) {
    let Harness { host, api, clock, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);
    let key = PageKey::side("todo-ext", "todos");

    // 1st start -> stop
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key.clone()]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Stopped { ext: "todo-ext".into(), error: "boom 1".into() }, cx));
    cx.run_until_parked();
    assert_eq!(host.read_with(cx, |h, _| h.state("todo-ext")), ExtState::Failed("boom 1".into()));
    assert!(!host.read_with(cx, |h, _| h.auto_start_blocked("todo-ext")));

    // 2nd trigger (hide & show) -> allowed since < 3 stops
    clock.advance(Duration::from_secs(30));
    host.update(cx, |h, cx| h.set_visible(HashSet::new(), cx));
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key.clone()]), cx));
    cx.run_until_parked();
    assert_eq!(api.start_count("todo-ext"), 2);
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Stopped { ext: "todo-ext".into(), error: "boom 2".into() }, cx));
    assert!(!host.read_with(cx, |h, _| h.auto_start_blocked("todo-ext")));

    // 3rd trigger -> 3rd stop within 5 minutes blocks further auto-starts.
    clock.advance(Duration::from_secs(30));
    host.update(cx, |h, cx| h.set_visible(HashSet::new(), cx));
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key.clone()]), cx));
    cx.run_until_parked();
    assert_eq!(api.start_count("todo-ext"), 3);
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Stopped { ext: "todo-ext".into(), error: "boom 3".into() }, cx));
    assert!(host.read_with(cx, |h, _| h.auto_start_blocked("todo-ext")));

    // Subsequent hide & show or command MUST NOT auto-start.
    host.update(cx, |h, cx| h.set_visible(HashSet::new(), cx));
    host.update(cx, |h, cx| h.set_visible(HashSet::from([key]), cx));
    let cmd_res = host.update(cx, |h, cx| h.run_command("todo-ext", "todos.refresh", Value::Null, false, cx));
    let out = Rc::new(RefCell::new(None));
    let out_c = out.clone();
    cx.spawn(async move |_| {
        *out_c.borrow_mut() = Some(cmd_res.await);
    })
    .detach();
    cx.run_until_parked();
    assert_eq!(api.start_count("todo-ext"), 3, "auto-start must be blocked");
    assert!(out.borrow().as_ref().unwrap().is_err());

    // Pressing "다시 시작" clears the block and starts again.
    host.update(cx, |h, cx| h.restart("todo-ext", cx));
    cx.run_until_parked();
    assert_eq!(api.start_count("todo-ext"), 4);
    assert!(!host.read_with(cx, |h, _| h.auto_start_blocked("todo-ext")));
}

#[gpui::test]
fn disabling_extension_stops_it_drops_pages_closes_tabs_and_falls_back_side_view(cx: &mut TestAppContext) {
    let Harness { frame, host, api, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);
    let side_view = SideView::Extension(ExtViewId::new("todo-ext", "todos"));

    frame.update(cx, |f, cx| f.reveal_side(side_view.clone(), cx));
    host.update(cx, |h, cx| h.set_visible(HashSet::from([PageKey::side("todo-ext", "todos")]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    api.resolve_call(0, Ok(list_page(None, "할 일")));
    cx.run_until_parked();

    // Open a tab view from the extension.
    host.update(cx, |h, cx| {
        h.on_event(
            ExtEvent::Request {
                id: 10,
                ext: "todo-ext".into(),
                method: "views.open".into(),
                params: json!({ "view": "detail", "key": "k1", "title": "1번" }),
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert_eq!(frame.read_with(cx, |f, _| f.side.clone()), Some(side_view));
    assert_eq!(frame.read_with(cx, |f, cx| f.code.read(cx).docs().len()), 1);

    // Disable the extension -> stopped, page dropped, side view falls back to Files, tab closed.
    host.update(cx, |h, cx| h.sync_installed(&[todo_ext(false)], true, cx));
    cx.run_until_parked();
    assert_eq!(*api.stops.borrow(), vec!["todo-ext"]);
    assert!(host.read_with(cx, |h, _| h.page("todo-ext", "todos", "").page.is_none()));
    assert_eq!(frame.read_with(cx, |f, _| f.side.clone()), Some(SideView::Files));
    assert!(frame.read_with(cx, |f, cx| f.code.read(cx).docs().is_empty()));
}

#[gpui::test]
fn requests_are_each_answered_once_and_foreign_views_and_bad_paths_refused(cx: &mut TestAppContext) {
    let folder = TempFolder::new("ext-host-req", &[("ok.rs", "fn ok() {}\n")]);
    let Harness { frame, host, api, clock, events } = setup(Some(folder.path()), vec![todo_ext(true), other_ext()], cx);
    host.update(cx, |h, cx| {
        h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx);
        h.on_event(ExtEvent::Started { ext: "other-ext".into() }, cx);
    });

    // 1. Foreign view refused (both refresh and open) + side view refused for views.open.
    host.update(cx, |h, cx| {
        h.on_event(
            ExtEvent::Request {
                id: 1,
                ext: "todo-ext".into(),
                method: "views.open".into(),
                params: json!({ "view": "panel", "key": "a" }),
            },
            cx,
        );
        h.on_event(
            ExtEvent::Request {
                id: 2,
                ext: "todo-ext".into(),
                method: "views.open".into(),
                params: json!({ "view": "todos", "key": "a" }),
            },
            cx,
        );
        h.on_event(
            ExtEvent::Request {
                id: 3,
                ext: "todo-ext".into(),
                method: "views.refresh".into(),
                params: json!({ "view": "panel" }),
            },
            cx,
        );
    });
    assert!(api.reply_for(1).unwrap().is_err());
    assert!(api.reply_for(2).unwrap().is_err());
    assert!(api.reply_for(3).unwrap().is_err());

    // 2. Toast prefixed by extension name, max 3 in 10 s.
    for id in 10..=13_u64 {
        host.update(cx, |h, cx| {
            h.on_event(
                ExtEvent::Request {
                    id,
                    ext: "todo-ext".into(),
                    method: "ui.toast".into(),
                    params: json!({ "text": format!("알림 {id}"), "tone": "warn" }),
                },
                cx,
            );
        });
    }
    assert!(api.reply_for(10).unwrap().is_ok());
    assert!(api.reply_for(12).unwrap().is_ok());
    assert!(api.reply_for(13).unwrap().is_ok(), "a toast too many is left out without failing the command");
    host.read_with(cx, |host, _| {
        let logs = host.logs("todo-ext");
        assert!(logs.last().unwrap().text.starts_with("알림을 너무 자주 보내서"), "{logs:?}");
    });
    assert!(events.borrow().iter().any(|ev| matches!(ev, ExtHostEvent::Toast { text, tone: Tone::Warn } if text == "TODO 모아보기: 알림 10")));
    clock.advance(Duration::from_secs(11));
    host.update(cx, |h, cx| {
        h.on_event(
            ExtEvent::Request { id: 14, ext: "todo-ext".into(), method: "ui.toast".into(), params: json!({ "text": "다시" }) },
            cx,
        );
    });
    assert!(api.reply_for(14).unwrap().is_ok());

    // 3. Dialog queue: 1 active + 5 waiting; 7th fails immediately; stopping ext closes & fails its dialogs.
    for id in 20..=26_u64 {
        host.update(cx, |h, cx| {
            h.on_event(
                ExtEvent::Request {
                    id,
                    ext: "todo-ext".into(),
                    method: "ui.confirm".into(),
                    params: json!({ "title": format!("확인 {id}") }),
                },
                cx,
            );
        });
    }
    assert!(api.reply_for(20).is_none(), "active dialog waits for user");
    assert!(api.reply_for(25).is_none(), "5th waiting dialog queued");
    assert!(api.reply_for(26).unwrap().is_err(), "6th waiting exceeds limit");

    // Answer active dialog twice -> only replied once, and dialog 21 becomes active.
    host.update(cx, |h, cx| {
        h.answer_dialog(20, Ok(Value::Bool(true)), cx);
        h.answer_dialog(20, Ok(Value::Bool(false)), cx);
    });
    assert_eq!(api.reply_for(20), Some(Ok(Value::Bool(true))));

    // Stop extension -> closes active (21) and rejects remaining queued (22..=25).
    host.update(cx, |h, cx| h.on_event(ExtEvent::Stopped { ext: "todo-ext".into(), error: "stop".into() }, cx));
    for id in 21..=25_u64 {
        assert!(api.reply_for(id).unwrap().is_err(), "dialog {id} must be rejected on stop");
    }

    // 4. editor.open validates path inside open folder and rejects traversal/missing; unknown method -> Err.
    host.update(cx, |h, cx| {
        h.on_event(
            ExtEvent::Request {
                id: 30,
                ext: "other-ext".into(),
                method: "editor.open".into(),
                params: json!({ "path": "ok.rs", "line": 1 }),
            },
            cx,
        );
        h.on_event(
            ExtEvent::Request {
                id: 31,
                ext: "other-ext".into(),
                method: "editor.open".into(),
                params: json!({ "path": "../secret.txt" }),
            },
            cx,
        );
        h.on_event(
            ExtEvent::Request {
                id: 32,
                ext: "other-ext".into(),
                method: "no.such.method".into(),
                params: json!({}),
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert!(api.reply_for(30).unwrap().is_ok());
    assert!(api.reply_for(31).unwrap().is_err());
    assert!(api.reply_for(32).unwrap().is_err());
    assert_eq!(frame.read_with(cx, |f, cx| f.code.read(cx).front().cloned()), Some(Doc::file("ok.rs")));

    // Every single request id was answered strictly once.
    let counts = api.reply_counts();
    for id in [1, 2, 3, 10, 11, 12, 13, 14, 20, 21, 22, 23, 24, 25, 26, 30, 31, 32] {
        assert_eq!(counts.get(&id), Some(&1), "request {id} must be answered once");
    }
}

#[gpui::test]
fn tab_identity_title_precedence_and_commands_in_palette(cx: &mut TestAppContext) {
    let Harness { frame, host, api, .. } = setup(Some("/ws"), vec![todo_ext(true)], cx);

    // Tab identity: same key reuses the same tab; different key opens another tab.
    host.update(cx, |h, cx| {
        h.open_own_view("todo-ext", OpenView { view: "detail".into(), key: "a".into(), title: Some("초기 제목".into()), params: json!({"n": 1}) }, cx).unwrap();
        h.open_own_view("todo-ext", OpenView { view: "detail".into(), key: "b".into(), title: None, params: Value::Null }, cx).unwrap();
        h.open_own_view("todo-ext", OpenView { view: "detail".into(), key: "a".into(), title: None, params: json!({"n": 1}) }, cx).unwrap();
    });
    cx.run_until_parked();
    let docs: Vec<Doc> = frame.read_with(cx, |f, cx| f.code.read(cx).docs().iter().map(|o| o.doc.clone()).collect());
    assert_eq!(docs, [Doc::ext_view("todo-ext", "detail", "a"), Doc::ext_view("todo-ext", "detail", "b")]);
    assert_eq!(frame.read_with(cx, |f, cx| f.code.read(cx).front().cloned()), Some(Doc::ext_view("todo-ext", "detail", "a")));
    // Title fallback: open_title -> ViewSpec.title; Page.title wins once loaded.
    assert_eq!(host.read_with(cx, |h, _| h.tab_title("todo-ext", "detail", "a")), "초기 제목");
    assert_eq!(host.read_with(cx, |h, _| h.tab_title("todo-ext", "detail", "b")), "상세");
    assert!(docs[0].is_virtual());
    assert!(!docs[0].is_file());
    assert!(matches!(docs[0].kind, DocKind::ExtView { .. }));

    // Page.title overrides open_title once loaded.
    host.update(cx, |h, cx| h.set_visible(HashSet::from([PageKey::tab("todo-ext", "detail", "a")]), cx));
    api.resolve_last_start(Ok(()));
    host.update(cx, |h, cx| h.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
    api.resolve_call(0, Ok(list_page(Some("페이지 제목"), "x")));
    cx.run_until_parked();
    assert_eq!(host.read_with(cx, |h, _| h.tab_title("todo-ext", "detail", "a")), "페이지 제목");

    // Commands in palette: includes enabled ext command under extension's name, ignores stale recent ids.
    cx.update(|cx| {
        Prefs::set(commands::RECENT, json!(["ext:gone/old-cmd", "ext:todo-ext/todos.refresh"]), cx);
        let found = commands::find(&frame, "TODO", cx);
        let (cmd, _) = found.iter().find(|(c, _)| c.id == "ext:todo-ext/todos.refresh").expect("ext command in palette");
        assert_eq!(cmd.category.as_ref(), "TODO 모아보기");
        assert_eq!(cmd.title, "TODO 새로고침");
    });

    // Logs capped at MAX_LOGS (200).
    host.update(cx, |h, cx| {
        for i in 0..(MAX_LOGS + 25) {
            h.on_event(ExtEvent::Log { ext: "todo-ext".into(), level: Level::Info, text: format!("line {i}") }, cx);
        }
    });
    let logs = host.read_with(cx, |h, _| h.logs("todo-ext"));
    assert_eq!(logs.len(), MAX_LOGS);
    assert_eq!(logs.last().unwrap().text, format!("line {}", MAX_LOGS + 24));
}

#[gpui::test]
fn an_update_keeps_tabs_and_an_extension_cannot_open_dialogs_without_end(cx: &mut TestAppContext) {
    let h = setup(Some("/ws"), vec![todo_ext(true)], cx);
    let key = PageKey::tab("todo-ext", "detail", "k");
    h.host.update(cx, |host, cx| {
        host.restore_tab_meta("todo-ext", "detail", "k", Some("하나".into()), json!({ "id": 1 }));
        host.set_visible([key.clone()].into(), cx);
        let mut newer = todo_ext(true);
        newer.manifest.version = "9.0.0".into();
        host.sync_installed(&[newer], true, cx);
        assert_eq!(host.tab_saved_meta("todo-ext", "detail", "k"), Some((Some("하나".into()), json!({ "id": 1 }))));
    });
    cx.run_until_parked();
    assert!(!h.events.borrow().iter().any(|event| matches!(event, ExtHostEvent::Removed { .. })));

    h.host.update(cx, |host, cx| {
        for id in 0..(MAX_OPENS as u64 + 3) {
            host.on_event(
                ExtEvent::Request { id: 1000 + id, ext: "todo-ext".into(), method: "ui.confirm".into(), params: json!({ "title": "?" }) },
                cx,
            );
            host.answer_dialog(1000 + id, Ok(json!(false)), cx);
        }
    });
    assert_eq!(h.api.reply_for(1000), Some(Ok(json!(false))));
    assert!(matches!(h.api.reply_for(1000 + MAX_OPENS as u64), Some(Err(_))));
}

/// The extension as its author has it after the save number `at`.
fn dev_ext(at: u64) -> InstalledExtension {
    InstalledExtension { installed_at: at, source: "dev:/made/todo".into(), ..todo_ext(true) }
}

fn started(h: &Harness, cx: &mut TestAppContext) {
    h.api.resolve_last_start(Ok(()));
    h.host.update(cx, |host, cx| host.on_event(ExtEvent::Started { ext: "todo-ext".into() }, cx));
    cx.run_until_parked();
}

fn stopped(h: &Harness, error: &str, cx: &mut TestAppContext) {
    h.host.update(cx, |host, cx| host.on_event(ExtEvent::Stopped { ext: "todo-ext".into(), error: error.into() }, cx));
    cx.run_until_parked();
}

fn save(h: &Harness, one: InstalledExtension, cx: &mut TestAppContext) {
    h.host.update(cx, |host, cx| host.sync_installed(&[one], true, cx));
    cx.run_until_parked();
}

/// The first row of the side view, and whether an error is shown instead of or above it.
fn side(h: &Harness, cx: &mut TestAppContext) -> (Option<String>, bool) {
    h.host.read_with(cx, |host, _| {
        let page = host.page("todo-ext", "todos", "");
        let row = page.page.as_ref().and_then(|page| match &page.body {
            Body::List { rows, .. } => rows.first().map(|row| row.title.clone()),
            _ => None,
        });
        (row, page.error.is_some() || matches!(host.state("todo-ext"), ExtState::Failed(_)))
    })
}

#[gpui::test]
fn a_saved_extension_restarts_with_its_old_page_until_the_new_one_is_there(cx: &mut TestAppContext) {
    let h = setup(Some("/ws"), vec![dev_ext(1)], cx);
    let view = SideView::Extension(ExtViewId::new("todo-ext", "todos"));
    h.frame.update(cx, |frame, cx| frame.reveal_side(view.clone(), cx));
    h.host.update(cx, |host, cx| {
        host.set_visible([PageKey::side("todo-ext", "todos")].into(), cx);
        host.open_own_view("todo-ext", OpenView { view: "detail".into(), key: "k".into(), title: None, params: Value::Null }, cx).unwrap();
    });
    started(&h, cx);
    h.api.resolve_call(0, Ok(list_page(None, "예전")));
    cx.run_until_parked();
    let docs = h.frame.read_with(cx, |frame, cx| frame.code.read(cx).docs().len());

    save(&h, dev_ext(2), cx);
    assert_eq!((h.api.start_count("todo-ext"), h.api.stops.borrow().len()), (2, 1));
    assert_eq!(side(&h, cx), (Some("예전".into()), false), "while it starts");
    // The answer to the run before comes late.
    h.api.starts.borrow()[0].3.give(Err("확장이 중지됐어요.".into()));
    cx.run_until_parked();
    assert_eq!(side(&h, cx), (Some("예전".into()), false));
    started(&h, cx);
    assert_eq!(side(&h, cx), (Some("예전".into()), false), "while the page is asked for");
    h.api.resolve_call(1, Ok(list_page(None, "새것")));
    cx.run_until_parked();
    assert_eq!(side(&h, cx), (Some("새것".into()), false));
    assert_eq!(h.frame.read_with(cx, |frame, _| frame.side.clone()), Some(view.clone()));
    assert_eq!(h.frame.read_with(cx, |frame, cx| frame.code.read(cx).docs().len()), docs);

    // Saved again before the last start was over: its answer counts for nothing.
    save(&h, dev_ext(3), cx);
    save(&h, dev_ext(4), cx);
    h.api.starts.borrow()[2].3.give(Err("확장이 중지됐어요.".into()));
    cx.run_until_parked();
    assert_eq!(h.host.read_with(cx, |host, _| host.state("todo-ext")), ExtState::Starting);
    started(&h, cx);

    // A mistake in the manifest leaves everything as it is, and the next save goes on.
    let starts = h.api.start_count("todo-ext");
    let mut wrong = dev_ext(5);
    wrong.manifest.contributes.insert("views".into(), json!("x"));
    save(&h, wrong, cx);
    assert!(h.host.read_with(cx, |host, _| host.manifest_error("todo-ext").is_some() && host.state("todo-ext") == ExtState::Running));
    assert_eq!(h.frame.read_with(cx, |frame, _| frame.side.clone()), Some(view));
    save(&h, dev_ext(6), cx);
    assert_eq!(h.api.start_count("todo-ext"), starts + 1);
    assert!(h.host.read_with(cx, |host, _| host.manifest_error("todo-ext").is_none()));
    assert!(!h.events.borrow().iter().any(|event| matches!(event, ExtHostEvent::Removed { .. })));

    let logs = h.host.read_with(cx, |host, _| host.logs("todo-ext"));
    assert_eq!(logs.iter().filter(|entry| entry.divider && entry.text == RELOAD_LOG_MARKER).count(), 4);
    assert_eq!(logs.len(), 4, "a reload is no error");
}

#[gpui::test]
fn saves_do_not_count_as_stops_and_a_fix_starts_a_blocked_extension(cx: &mut TestAppContext) {
    let h = setup(Some("/ws"), vec![dev_ext(1)], cx);
    h.host.update(cx, |host, cx| host.set_visible([PageKey::side("todo-ext", "todos")].into(), cx));
    for at in 2..7 {
        started(&h, cx);
        stopped(&h, "boom", cx);
        assert!(side(&h, cx).1, "a script error is shown");
        assert!(!h.host.read_with(cx, |host, _| host.auto_start_blocked("todo-ext")));
        save(&h, dev_ext(at), cx);
    }

    for _ in 0..MAX_CRASHES {
        stopped(&h, "boom", cx);
    }
    assert!(h.host.read_with(cx, |host, _| host.auto_start_blocked("todo-ext")));
    // Also when it isn't on screen.
    h.host.update(cx, |host, cx| host.set_visible(HashSet::new(), cx));
    let starts = h.api.start_count("todo-ext");
    save(&h, dev_ext(9), cx);
    assert_eq!(h.api.start_count("todo-ext"), starts + 1);
    assert!(!h.host.read_with(cx, |host, _| host.auto_start_blocked("todo-ext")));
    started(&h, cx);
    assert_eq!(h.host.read_with(cx, |host, _| host.state("todo-ext")), ExtState::Running);

    // One from the registry still waits until it is needed.
    h.host.update(cx, |host, cx| host.sync_installed(&[InstalledExtension { installed_at: 10, ..todo_ext(true) }], true, cx));
    cx.run_until_parked();
    assert_eq!(h.api.start_count("todo-ext"), starts + 1);
}

#[gpui::test]
fn logs_keep_their_lines_and_a_failed_start_is_logged_once(cx: &mut TestAppContext) {
    let h = setup(Some("/ws"), vec![dev_ext(1)], cx);
    let log = |text: &str, cx: &mut TestAppContext| {
        let text = text.to_owned();
        h.host.update(cx, |host, cx| host.on_event(ExtEvent::Log { ext: "todo-ext".into(), level: Level::Error, text }, cx));
    };
    log("Error: x\r\n    at a (main.js:1:2)\n    at b (main.js:3:4)", cx);
    log(&"가".repeat(MAX_LOG_CHARS + 5), cx);
    let logs = h.host.read_with(cx, |host, _| host.logs("todo-ext"));
    assert_eq!(logs[0].text, "Error: x\n    at a (main.js:1:2)\n    at b (main.js:3:4)");
    assert_eq!(logs[1].text.chars().count(), MAX_LOG_CHARS + 1, "cut, with a mark");
    assert!(logs[0].seq < logs[1].seq);
    let time: Vec<_> = logs[0].time.split(':').collect();
    assert!(time.len() == 3 && time.iter().all(|part| part.len() == 2 && part.parse::<u32>().is_ok()), "{time:?}");

    h.host.update(cx, |host, cx| host.clear_logs("todo-ext", cx));
    h.host.update(cx, |host, cx| host.set_visible([PageKey::side("todo-ext", "todos")].into(), cx));
    // The helper tells it as the answer and as an event, in this order or the other.
    h.api.resolve_last_start(Err("SyntaxError".into()));
    cx.run_until_parked();
    stopped(&h, "SyntaxError", cx);
    let texts = |cx: &mut TestAppContext| h.host.read_with(cx, |host, _| host.logs("todo-ext").into_iter().map(|entry| entry.text).collect::<Vec<_>>());
    assert_eq!(texts(cx), ["SyntaxError"]);
    h.host.update(cx, |host, cx| host.restart("todo-ext", cx));
    stopped(&h, "SyntaxError", cx);
    h.api.resolve_last_start(Err("SyntaxError".into()));
    cx.run_until_parked();
    assert_eq!(texts(cx), ["SyntaxError", "SyntaxError"]);
    // One that the helper logged with its place isn't told again.
    h.host.update(cx, |host, cx| host.restart("todo-ext", cx));
    log("SyntaxError\n    at main.js:1:2\n", cx);
    stopped(&h, "SyntaxError", cx);
    assert_eq!(texts(cx).last().unwrap(), "SyntaxError\n    at main.js:1:2");
}
