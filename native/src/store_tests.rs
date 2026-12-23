//! The store against a pretend backend, on GPUI's fake clock.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Context as TaskContext, Poll, Waker},
};

use baton_bridge::SessionSave;
use baton_model::{AgentInfo, ChatItem};
use gpui::{Entity, TestAppContext};
use serde_json::json;

use super::*;
use crate::store_saver::{BUSY_SAVE, IDLE_SAVE};

/// A reply the test gives when it likes.
pub struct Later<T>(Arc<Mutex<(Option<T>, Option<Waker>)>>);

impl<T> Later<T> {
    fn new() -> Self {
        Self(Arc::new(Mutex::new((None, None))))
    }

    pub fn give(&self, value: T) {
        let mut slot = self.0.lock().unwrap();
        slot.0 = Some(value);
        if let Some(waker) = slot.1.take() {
            waker.wake();
        }
    }
}

impl<T> Clone for Later<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> std::future::Future for Later<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        let mut slot = self.0.lock().unwrap();
        slot.1 = Some(cx.waker().clone());
        slot.0.take().map_or(Poll::Pending, Poll::Ready)
    }
}

type HubReply = Later<Result<Value, HubError>>;

#[derive(Default)]
pub struct FakeApi {
    dir: PathBuf,
    /// Every call that reaches an agent, in order.
    pub calls: RefCell<Vec<String>>,
    /// Sessions being opened and turns running, oldest first.
    pub opens: RefCell<Vec<HubReply>>,
    pub prompts: RefCell<Vec<HubReply>>,
    /// Files by key, and every operation on them.
    files: RefCell<BTreeMap<String, Value>>,
    disk: RefCell<Vec<String>>,
    /// When set, saves wait for the test.
    slow_disk: Cell<bool>,
    saves: RefCell<Vec<Later<Result<(), String>>>>,
    withdrawn: Cell<bool>,
}

fn now<T: Send + 'static>(value: T) -> Reply<T> {
    Box::pin(std::future::ready(value))
}

impl FakeApi {
    fn call(&self, text: String) {
        self.calls.borrow_mut().push(text);
    }

    fn open(&self) -> Reply<Result<Value, HubError>> {
        let reply = HubReply::new();
        self.opens.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }

    fn ui_file(&self) -> UiFile {
        UiFile::new(&self.dir)
    }
}

impl Drop for FakeApi {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn hub_error(message: &str) -> HubError {
    HubError { message: message.into(), auth_required: false, auth_methods: None }
}

impl Api for FakeApi {
    fn config_dir(&self) -> PathBuf {
        self.dir.clone()
    }
    fn list_agents(&self) -> Reply<Result<Vec<AgentInfo>, HubError>> {
        let agent = |id: &str| serde_json::from_value(json!({ "id": id, "name": id, "installed": true })).unwrap();
        now(Ok(vec![agent("claude"), agent("codex")]))
    }
    fn new_session(&self, agent: &str, _: &str, launch: &Launch) -> Reply<Result<Value, HubError>> {
        self.call(format!("new {agent} {launch:?}"));
        self.open()
    }
    fn resume_session(&self, _: &str, session: &str, _: &str, _: &Launch) -> Reply<Result<Value, HubError>> {
        self.call(format!("resume {session}"));
        self.open()
    }
    fn send_prompt(&self, _: &str, session: &str, text: &str, files: Vec<String>) -> Reply<Result<Value, HubError>> {
        self.call(format!("prompt {session} {text:?} {files:?}"));
        let reply = HubReply::new();
        self.prompts.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
    fn cancel_prompt(&self, _: &str, session: &str) -> Reply<Result<(), HubError>> {
        self.call(format!("cancel {session}"));
        now(Ok(()))
    }
    fn set_config_option(&self, _: &str, _: &str, id: &str, value: Value) -> Reply<Result<Value, HubError>> {
        self.call(format!("config {id}={value}"));
        let options = json!([{ "id": id, "type": "select", "currentValue": value }]);
        now(Ok(json!({ "configOptions": options })))
    }
    fn set_mode(&self, _: &str, _: &str, mode: &str) -> Reply<Result<Value, HubError>> {
        self.call(format!("mode {mode}"));
        now(Err(hub_error("바꿀 수 없어요")))
    }
    fn respond_permission(&self, key: &str, option: Option<String>) -> Reply<Result<(), HubError>> {
        self.call(format!("permission {key} {option:?}"));
        now(Ok(()))
    }
    fn respond_elicitation(&self, key: &str, action: &str, _: Option<Value>) -> Reply<Result<(), HubError>> {
        self.call(format!("question {key} {action}"));
        now(if self.withdrawn.get() { Err(hub_error("closed")) } else { Ok(()) })
    }
    fn delete_agent_session(&self, _: &str, session: &str, _: &str, _: &Launch) -> Reply<Result<bool, HubError>> {
        self.call(format!("forget {session}"));
        now(Ok(true))
    }
    fn save_session(&self, _: &str, key: &str, data: Value) -> Reply<Result<(), String>> {
        self.disk.borrow_mut().push(format!("save {key}"));
        self.files.borrow_mut().insert(key.into(), data);
        if !self.slow_disk.get() {
            return now(Ok(()));
        }
        let reply = Later::new();
        self.saves.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
    fn load_sessions(&self, _: Vec<String>) -> Reply<Result<Vec<Value>, String>> {
        now(Ok(self.files.borrow().values().cloned().collect()))
    }
    fn delete_session(&self, _: &str, key: &str) -> Reply<Result<(), String>> {
        self.disk.borrow_mut().push(format!("delete {key}"));
        self.files.borrow_mut().remove(key);
        now(Ok(()))
    }
    fn flush_sessions(&self, saves: Vec<SessionSave>, deletes: Vec<(String, String)>, _: Duration) -> bool {
        for (folder, key, data) in saves {
            drop(self.save_session(&folder, &key, data));
        }
        for (folder, key) in deletes {
            drop(self.delete_session(&folder, &key));
        }
        true
    }
    fn shutdown(&self) {
        self.call("shutdown".into());
    }
}

/// A backend with a config folder of its own, which also serves as the open project folder.
pub fn fake() -> Rc<FakeApi> {
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let name = format!("baton-store-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed));
    let dir = std::env::temp_dir().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let mut api = FakeApi::default();
    api.dir = dir;
    Rc::new(api)
}

/// Puts a saved conversation on the fake disk.
fn put(api: &FakeApi, session_id: &str, extra: Value) -> String {
    let key = format!("claude:{session_id}");
    let mut saved = json!({
        "key": key, "agentId": "claude", "sessionId": session_id, "cwd": api.dir, "title": "저장된 대화",
        "items": [{ "kind": "user", "id": "u1", "text": "안녕" }, { "kind": "assistant", "id": "a1", "text": "네" }],
        "updatedAt": 1,
    });
    saved.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    api.files.borrow_mut().insert(key.clone(), saved);
    key
}

/// Starts a store whose folder is open and whose `active` conversation was open last.
pub fn open(api: &Rc<FakeApi>, active: Option<&str>, cx: &mut TestAppContext) -> Entity<Store> {
    let folder = api.dir.to_string_lossy().into_owned();
    let ui = UiState { folders: vec![folder.clone()], folder: Some(folder), active: active.map(Into::into), ..UiState::default() };
    api.ui_file().write(1, &ui);
    let store = cx.new(|cx| Store::start(api.clone(), None, cx));
    cx.run_until_parked();
    store
}

pub fn opened(session_id: &str) -> Result<Value, HubError> {
    Ok(json!({ "sessionId": session_id }))
}

/// Opens a new chat; returns its key.
pub fn new_chat(api: &FakeApi, store: &Entity<Store>, session_id: &str, cx: &mut TestAppContext) -> String {
    store.update(cx, |store, cx| store.new_chat(None, cx));
    api.opens.borrow().last().unwrap().give(opened(session_id));
    cx.run_until_parked();
    format!("claude:{session_id}")
}

pub fn send(store: &Entity<Store>, key: &str, text: &str, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| store.send(key, text.into(), vec![], cx));
}

/// What an agent sends while it works.
pub fn stream(store: &Entity<Store>, key: &str, update: Value, cx: &mut TestAppContext) {
    let (agent, session) = key.split_once(':').unwrap();
    let event = json!({ "agentId": agent, "profileId": "default", "sessionId": session, "update": update });
    store.update(cx, |store, cx| store.receive(vec![("acp-update".into(), event)], cx));
}

pub fn say(store: &Entity<Store>, key: &str, text: &str, cx: &mut TestAppContext) {
    let update = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } });
    stream(store, key, update, cx);
}

pub fn finish(api: &FakeApi, reply: Result<Value, HubError>, cx: &mut TestAppContext) {
    api.prompts.borrow().last().unwrap().give(reply);
    cx.run_until_parked();
}

pub fn end_turn() -> Result<Value, HubError> {
    Ok(json!({ "stopReason": "end_turn" }))
}

fn wait(duration: Duration, cx: &mut TestAppContext) {
    cx.executor().advance_clock(duration);
    cx.run_until_parked();
}

fn read<T>(store: &Entity<Store>, cx: &mut TestAppContext, f: impl FnOnce(&Store) -> T) -> T {
    store.read_with(cx, |store, _| f(store))
}

/// `(kind, text)` of every item.
fn items(store: &Entity<Store>, key: &str, cx: &mut TestAppContext) -> Vec<String> {
    let line = |item: &ChatItem| format!("{}: {}", item.kind_name(), item.text().unwrap_or_default());
    read(store, cx, |store| store.state.session(key).unwrap().items.iter().map(line).collect())
}

#[gpui::test]
fn a_restored_chat_reconnects_and_gets_its_options_back(cx: &mut TestAppContext) {
    let api = fake();
    let option = |id: &str, value: &str| json!({ "id": id, "type": "select", "currentValue": value });
    let key = put(&api, "1", json!({ "configOptions": [option("model", "opus"), option("gone", "x"), option("effort", "low")] }));
    put(&api, "2", json!({}));
    let store = open(&api, Some(&key), cx);
    assert!(read(&store, cx, |s| s.is_attaching(&key)));
    assert_eq!(*api.calls.borrow(), ["resume 1"]);

    api.opens.borrow()[0].give(Ok(json!({ "configOptions": [option("model", "sonnet"), option("effort", "low")] })));
    cx.run_until_parked();
    assert_eq!(*api.calls.borrow(), ["resume 1", "config model=\"opus\""]);
    assert!(read(&store, cx, |s| s.state.session(&key).unwrap().attached && !s.is_attaching(&key)));

    // Another chat is reconnected only when it is opened.
    store.update(cx, |store, cx| store.activate("claude:2".into(), cx));
    assert_eq!(api.calls.borrow().last().unwrap(), "resume 2");
}

#[gpui::test]
fn a_new_session_takes_over_when_resuming_fails(cx: &mut TestAppContext) {
    let api = fake();
    let old = put(&api, "1", json!({}));
    let store = open(&api, Some(&old), cx);
    send(&store, &old, "먼저 써 둔 말", cx);
    api.opens.borrow()[0].give(Err(hub_error("없는 세션")));
    cx.run_until_parked();
    api.opens.borrow()[1].give(opened("9"));
    cx.run_until_parked();

    let new = "claude:9";
    assert_eq!(read(&store, cx, |s| (s.state.active_key.clone(), s.current_key(&old).to_owned())), (Some(new.into()), new.into()));
    assert_eq!(
        items(&store, new, cx)[2..],
        [
            "notice: 이전 세션을 이어 붙이지 못해 새 세션으로 이어가요. 에이전트는 위 대화를 기억하지 못해요. (없는 세션)",
            "user: 먼저 써 둔 말",
        ]
    );
    // The old file goes only once the new one exists.
    assert!(api.disk.borrow().is_empty());
    wait(IDLE_SAVE, cx);
    assert_eq!(*api.disk.borrow(), ["save claude:9", "delete claude:1"]);
}

#[gpui::test]
fn a_failed_reconnection_waits_for_a_retry(cx: &mut TestAppContext) {
    let api = fake();
    let key = put(&api, "1", json!({}));
    let store = open(&api, Some(&key), cx);
    for ix in 0..2 {
        api.opens.borrow()[ix].give(Err(hub_error("꺼졌어요")));
        cx.run_until_parked();
    }
    let error = read(&store, cx, |s| s.state.session(&key).unwrap().attach_error.clone());
    assert_eq!(error.as_deref(), Some("꺼졌어요"));
    store.update(cx, |store, cx| store.activate(key.clone(), cx));
    assert_eq!(api.calls.borrow().len(), 2);
    store.update(cx, |store, cx| store.retry_attach(&key, cx));
    assert_eq!(api.calls.borrow().last().unwrap(), "resume 1");
}

#[gpui::test]
fn agent_team_chats_are_never_attached_or_sent_to(cx: &mut TestAppContext) {
    let api = fake();
    let lead = put(&api, "1", json!({ "lead": { "teamId": "auto" } }));
    let task = put(&api, "2", json!({ "parent": { "key": lead, "taskId": "t" } }));
    let store = open(&api, Some(&lead), cx);
    for key in [&lead, &task] {
        store.update(cx, |store, cx| store.activate(key.clone(), cx));
        send(&store, key, "안녕", cx);
        assert!(read(&store, cx, |s| Store::is_read_only(s.state.session(key).unwrap())));
    }
    wait(BUSY_SAVE, cx);
    assert!(api.calls.borrow().is_empty() && api.disk.borrow().is_empty());
}

#[gpui::test]
fn a_missing_folder_is_reported_instead_of_starting_an_agent(cx: &mut TestAppContext) {
    let api = fake();
    let key = put(&api, "1", json!({ "cwd": "/없는/폴더" }));
    let store = open(&api, None, cx);
    store.update(cx, |store, cx| store.activate(key.clone(), cx));
    let error = read(&store, cx, |s| s.state.session(&key).unwrap().attach_error.clone());
    assert_eq!(error.as_deref(), Some("작업 폴더를 찾을 수 없어요: /없는/폴더"));
    store.update(cx, |store, cx| store.open_workspace("/없는/폴더/".into(), cx));
    cx.run_until_parked();
    // The model went back to a folder that exists; the user insists.
    store.update(cx, |store, cx| store.select_workspace("/없는/폴더".into(), cx));
    store.update(cx, |store, cx| store.new_chat(None, cx));
    read(&store, cx, |s| {
        assert_eq!(s.state.workspaces.last().unwrap(), "/없는/폴더");
        assert_eq!(s.state.auth_prompt.as_ref().unwrap().message, "작업 폴더를 찾을 수 없어요: /없는/폴더");
    });
    assert!(api.calls.borrow().is_empty());
}

#[gpui::test]
fn sessions_are_opened_one_at_a_time(cx: &mut TestAppContext) {
    let api = fake();
    let key = put(&api, "1", json!({}));
    let store = open(&api, Some(&key), cx);
    let launch = Launch::from([("profile".into(), "work".into())]);
    store.update(cx, |store, cx| store.new_chat_with(Some("codex".into()), launch, cx));
    store.update(cx, |store, cx| store.new_chat(None, cx));
    assert_eq!(read(&store, cx, |s| s.connecting.clone()).as_deref(), Some("codex"));
    assert_eq!(*api.calls.borrow(), ["resume 1"]);
    api.opens.borrow()[0].give(Ok(json!({})));
    cx.run_until_parked();
    assert_eq!(api.calls.borrow()[1..], ["new codex {\"profile\": \"work\"}"]);
    api.opens.borrow()[1].give(opened("5"));
    cx.run_until_parked();
    read(&store, cx, |s| {
        assert_eq!((s.connecting.as_deref(), s.state.active_key.as_deref()), (None, Some("codex:5")));
    });

    // Remembered for the next time, also after a restart.
    let ui = api.ui_file().read();
    assert_eq!((ui.last_agent.as_deref(), ui.active.as_deref()), (Some("codex"), Some("codex:5")));
    store.update(cx, |store, cx| store.new_chat(None, cx));
    assert_eq!(api.calls.borrow().last().unwrap(), "new codex {\"profile\": \"work\"}");
}

#[gpui::test]
fn a_new_chat_that_fails_asks_to_log_in(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    store.update(cx, |store, cx| store.new_chat(None, cx));
    let methods = Some(vec![serde_json::from_value(json!({ "id": "m", "name": "로그인" })).unwrap()]);
    api.opens.borrow()[0].give(Err(HubError { message: "401".into(), auth_required: true, auth_methods: methods }));
    cx.run_until_parked();
    read(&store, cx, |s| {
        let prompt = s.state.auth_prompt.as_ref().unwrap();
        assert_eq!((prompt.message.as_str(), prompt.methods.len(), prompt.profile_id.as_str()), ("로그인이 필요해요.", 1, "default"));
        assert_eq!(s.connecting, None);
    });
    store.update(cx, |store, cx| store.dismiss_auth(cx));
    assert!(read(&store, cx, |s| s.state.auth_prompt.is_none()));
}

#[gpui::test]
fn messages_sent_while_busy_go_out_together_after_the_turn(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    send(&store, &key, "하나", cx);
    for text in ["둘", "셋", "넷"] {
        send(&store, &key, text, cx);
    }
    let queued = read(&store, cx, |s| s.state.session(&key).unwrap().queued.clone());
    store.update(cx, |store, cx| store.unqueue(&key, &queued[1].id, cx));
    assert_eq!(api.prompts.borrow().len(), 1);

    // Also after a cancelled turn: "stop and send this now".
    store.update(cx, |store, cx| store.cancel(&key, cx));
    finish(&api, Ok(json!({ "stopReason": "cancelled" })), cx);
    assert_eq!(api.calls.borrow()[1..], ["prompt 1 \"하나\" []", "cancel 1", "prompt 1 \"둘\\n\\n넷\" []"]);
    assert_eq!(items(&store, &key, cx), ["user: 하나", "notice: 중단됨", "user: 둘\n\n넷"]);
    read(&store, cx, |s| assert!(s.state.session(&key).unwrap().busy && s.state.session(&key).unwrap().queued.is_empty()));
    finish(&api, end_turn(), cx);
    assert!(!read(&store, cx, |s| s.state.session(&key).unwrap().busy));
}

#[gpui::test]
fn the_end_of_a_turn_leaves_its_numbers_and_notices(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    send(&store, &key, "하나", cx);
    wait(Duration::from_secs(3), cx);
    let usage = json!({ "inputTokens": 10, "outputTokens": 20 });
    finish(&api, Ok(json!({ "stopReason": "refusal", "usage": usage })), cx);
    let stats = read(&store, cx, |s| s.state.session(&key).unwrap().last_turn.clone().unwrap());
    assert_eq!((stats.duration_ms, stats.input_tokens, stats.output_tokens), (3000, Some(10), Some(20)));

    send(&store, &key, "둘", cx);
    finish(&api, Err(HubError { auth_required: true, ..hub_error("로그인이 풀렸어요") }), cx);
    assert_eq!(
        items(&store, &key, cx),
        ["user: 하나", "notice: 에이전트가 요청을 거절했어요", "user: 둘", "notice: 로그인이 풀렸어요"]
    );
    assert!(read(&store, cx, |s| s.state.auth_prompt.is_some()));
}

#[gpui::test]
fn a_running_chat_is_saved_every_few_seconds_and_an_idle_one_soon(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    wait(BUSY_SAVE, cx);
    assert!(api.disk.borrow().is_empty(), "a draft isn't saved");

    send(&store, &key, "하나", cx);
    wait(IDLE_SAVE, cx);
    let saves = || api.disk.borrow().len();
    assert_eq!(saves(), 1);
    for _ in 0..49 {
        say(&store, &key, "조각 ", cx);
        wait(Duration::from_millis(100), cx);
    }
    assert_eq!(saves(), 1);
    say(&store, &key, "조각 ", cx);
    wait(Duration::from_millis(100), cx);
    assert_eq!(saves(), 2);

    // Idle: a moment after the last change.
    finish(&api, end_turn(), cx);
    wait(IDLE_SAVE - Duration::from_millis(1), cx);
    assert_eq!(saves(), 2);
    wait(Duration::from_millis(1), cx);
    assert_eq!(saves(), 3);
    wait(BUSY_SAVE * 3, cx);
    assert_eq!(saves(), 3);
    assert_eq!(api.files.borrow()[&key]["items"][1]["text"], "조각 ".repeat(50));
}

#[gpui::test]
fn one_disk_operation_at_a_time_and_deleting_is_final(cx: &mut TestAppContext) {
    let api = fake();
    api.slow_disk.set(true);
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    send(&store, &key, "하나", cx);
    wait(IDLE_SAVE, cx);
    say(&store, &key, "답", cx);
    wait(BUSY_SAVE * 2, cx);
    assert_eq!(*api.disk.borrow(), ["save claude:1"], "the first save is still running");

    store.update(cx, |store, cx| store.delete_chat(key.clone(), cx));
    cx.run_until_parked();
    assert_eq!(api.disk.borrow().len(), 1);
    assert_eq!(api.calls.borrow()[2..], ["cancel 1", "forget 1"]);
    api.saves.borrow()[0].give(Ok(()));
    cx.run_until_parked();
    // The turn ends only now, and the folder is read again.
    say(&store, &key, "늦은 답", cx);
    finish(&api, end_turn(), cx);
    wait(BUSY_SAVE * 2, cx);
    assert_eq!(*api.disk.borrow(), ["save claude:1", "delete claude:1"]);
    assert!(read(&store, cx, |s| s.state.sessions.is_empty()));
}

#[gpui::test]
fn a_long_chat_is_copied_in_steps_without_missing_changes(cx: &mut TestAppContext) {
    let api = fake();
    let items: Vec<_> = (0..4000).map(|i| json!({ "kind": "assistant", "id": i.to_string(), "text": "글 ".repeat(200) })).collect();
    let key = put(&api, "1", json!({ "items": items }));
    let store = open(&api, Some(&key), cx);
    api.opens.borrow()[0].give(Ok(json!({})));
    cx.run_until_parked();
    say(&store, &key, "시작", cx);
    cx.executor().advance_clock(IDLE_SAVE);
    cx.run_until_parked();
    assert!(api.disk.borrow().is_empty(), "one step doesn't copy everything");
    say(&store, &key, " 끝", cx);
    for _ in 0..300 {
        wait(COPY_PAUSE, cx);
    }
    assert_eq!(api.disk.borrow().len(), 1);
    let files = api.files.borrow();
    let saved = files[&key]["items"].as_array().unwrap();
    assert_eq!(saved.len(), 4000);
    assert!(saved[3999]["text"].as_str().unwrap().ends_with("시작 끝"));
}

#[gpui::test]
fn quitting_saves_what_is_unsaved(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    send(&store, &key, "하나", cx);
    say(&store, &key, "답", cx);
    store.update(cx, |store, _| store.shutdown());
    assert_eq!(api.files.borrow()[&key]["items"][1]["text"], "답");
    assert_eq!(api.ui_file().read().active.as_deref(), Some(key.as_str()));
    assert_eq!(api.calls.borrow().last().unwrap(), "shutdown");
    wait(BUSY_SAVE, cx);
    assert_eq!(api.disk.borrow().len(), 1);
}

#[gpui::test]
fn questions_and_permissions_are_answered(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    let question = |id: &str| {
        json!({
            "key": id, "agentId": "claude", "sessionId": "1", "message": "", "meta": { "codex": { "delivery": "async" } },
            "requestedSchema": { "properties": { "q": { "title": "무슨 색?", "type": "string" } } },
        })
    };
    let permission = json!({ "key": "p", "agentId": "claude", "sessionId": "1", "options": [] });
    let batch = vec![
        ("acp-elicitation".into(), question("a")),
        ("acp-elicitation".into(), question("b")),
        ("acp-permission".into(), permission),
    ];
    store.update(cx, |store, cx| store.receive(batch, cx));

    store.update(cx, |store, cx| store.answer_permission("p", Some("allow".into()), cx));
    store.update(cx, |store, cx| store.answer_question("a", "accept", Some(json!({ "q": "파랑" })), cx));
    cx.run_until_parked();
    // The agent withdraws the second one at the same moment: the answer goes as a message.
    api.withdrawn.set(true);
    store.update(cx, |store, cx| store.answer_question("b", "accept", Some(json!({ "q": "빨강" })), cx));
    cx.run_until_parked();
    assert_eq!(
        api.calls.borrow()[1..],
        ["permission p Some(\"allow\")", "question a accept", "question b accept", "prompt 1 \"> 무슨 색?\\n\\n빨강\" []"]
    );
    assert_eq!(items(&store, &key, cx), ["notice: 답변했어요: 파랑", "user: > 무슨 색?\n\n빨강"]);
    assert!(read(&store, cx, |s| s.state.permissions.is_empty() && s.state.elicitations.is_empty()));
}

#[gpui::test]
fn options_change_and_failures_are_told(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    store.update(cx, |store, cx| {
        store.set_config(&key, "model".into(), json!("opus"), cx);
        store.set_mode(&key, "plan".into(), cx);
    });
    cx.run_until_parked();
    assert_eq!(read(&store, cx, |s| s.state.session(&key).unwrap().config_options[0].id.clone()), "model");
    assert_eq!(items(&store, &key, cx), ["notice: 바꿀 수 없어요"]);
}

#[gpui::test]
fn a_batch_of_events_is_announced_once(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    send(&store, &key, "하나", cx);
    let seen: Rc<RefCell<Vec<Changes>>> = Rc::default();
    let log = seen.clone();
    cx.update(|cx| cx.subscribe(&store, move |_, StoreEvent::Changed(c), _| log.borrow_mut().push(c.clone())).detach());
    let chunk = || {
        let update = json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "a" } });
        ("acp-update".to_owned(), json!({ "agentId": "claude", "profileId": "default", "sessionId": "1", "update": update }))
    };
    store.update(cx, |store, cx| store.receive((0..5).map(|_| chunk()).collect(), cx));
    store.update(cx, |store, cx| store.receive(vec![("agent-log".into(), json!({ "agentId": "claude", "line": "x" }))], cx));
    assert_eq!(seen.borrow().len(), 1);
    assert_eq!(seen.borrow()[0].sessions[&key].items, ItemChange::From(1));
}

#[gpui::test]
fn a_folder_opened_while_the_app_starts_doesnt_lose_the_saved_ones(cx: &mut TestAppContext) {
    let api = fake();
    let key = put(&api, "1", json!({}));
    let ui = UiState { folders: vec!["/예전".into()], active: Some(key.clone()), ..UiState::default() };
    api.ui_file().write(1, &ui);
    let store = cx.new(|cx| Store::start(api.clone(), None, cx));
    let folder = api.dir.to_string_lossy().into_owned();
    store.update(cx, |store, cx| store.open_workspace(folder.clone(), cx));
    cx.run_until_parked();
    read(&store, cx, |s| {
        assert_eq!(s.state.workspaces, [folder.clone(), "/예전".into()]);
        assert_eq!((s.state.sessions.len(), s.state.active_key.as_ref()), (1, Some(&key)));
        assert_eq!(s.state.missing, ["/예전"]);
    });
    assert_eq!(api.ui_file().read().folders.len(), 2);
}
