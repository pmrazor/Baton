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

use baton_bridge::{GuideStatus, Imported, MigrateCandidate, MigrateScan, MigrateSummary, Preview, SessionSave};
use baton_model::{
    AgentInfo, ApplyOutcome, ChangedFile, ChatItem, InboxItem, MergeReport, Profile, TaskChanges, Team,
    UnmergedPatch,
};
use gpui::{Entity, TestAppContext};
use serde_json::json;

use super::*;
use crate::store_saver::{BUSY_SAVE, IDLE_SAVE};

/// A reply the test gives when it likes.
pub struct Later<T>(Arc<Mutex<(Option<T>, Option<Waker>)>>);

impl<T> Later<T> {
    pub fn new() -> Self {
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

type Asked<T> = Later<Result<T, String>>;
/// The folders, the open conversations and the reply.
type ImportCall = (Vec<String>, Vec<String>, Asked<Imported>);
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
    pub files: RefCell<BTreeMap<String, Value>>,
    disk: RefCell<Vec<String>>,
    /// When set, saves wait for the test.
    slow_disk: Cell<bool>,
    saves: RefCell<Vec<Later<Result<(), String>>>>,
    /// Answering a question or saving an attachment fails.
    pub withdrawn: Cell<bool>,
    /// Queued messages the backend holds, whoever they are for.
    pub inbox: RefCell<Vec<InboxItem>>,
    pub merges: RefCell<Vec<Later<Result<MergeReport, HubError>>>>,
    pub teams: RefCell<Vec<Team>>,
    /// What any team file contains.
    pub team_file: RefCell<Vec<Team>>,
    pub unmerged: RefCell<Vec<UnmergedPatch>>,
    /// What every folder's guide is like; asking fails while there is none.
    pub guide: RefCell<Option<GuideStatus>>,
    /// Saving what was chosen about a guide fails.
    pub guide_locked: Cell<bool>,
    /// The old places every folder's chats are found at, and whether moving them fails.
    pub old_places: RefCell<Vec<MigrateCandidate>>,
    pub move_fails: Cell<bool>,
    /// What the banners about a folder asked for.
    pub folder_calls: RefCell<Vec<String>>,
    pub profiles: RefCell<Vec<Profile>>,
    pub agents: RefCell<Vec<AgentInfo>>,
    /// Whether the other app is there, and the imports asked for: with the known folders, or the
    /// folders and the open conversations.
    pub source: Cell<bool>,
    pub previews: RefCell<Vec<(Vec<String>, Asked<Preview>)>>,
    pub imports: RefCell<Vec<ImportCall>>,
    /// How many chats that were never imported any folder has; counting fails while there is none.
    pub not_imported: Cell<Option<usize>>,
}

fn now<T: Send + 'static>(value: T) -> Reply<T> {
    Box::pin(std::future::ready(value))
}

impl FakeApi {
    /// Its config folder, which is also the open project folder.
    pub fn folder(&self) -> String {
        self.dir.to_string_lossy().into_owned()
    }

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
        let configured = self.agents.borrow().clone();
        if !configured.is_empty() {
            return now(Ok(configured));
        }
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
    fn save_session(&self, folder: &str, key: &str, data: Value) -> Reply<Result<(), String>> {
        assert_eq!(folder, self.dir.to_string_lossy(), "{key} belongs to the open folder");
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
    fn save_attachment(&self, folder: &str, name: &str, _: Vec<u8>) -> Reply<Result<String, String>> {
        assert_eq!(folder, self.dir.to_string_lossy());
        now(if self.withdrawn.get() { Err("디스크가 꽉 찼어요".into()) } else { Ok(format!("/saved/{name}")) })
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

    fn new_lead_session(&self, agent: &str, _: &str, launch: &Launch, team: &str) -> Reply<Result<Value, HubError>> {
        self.call(format!("new lead {agent} {launch:?} {team}"));
        self.open()
    }
    fn resume_lead_session(&self, session: (&str, &str), _: &str, _: &Launch, team: &str) -> Reply<Result<Value, HubError>> {
        self.call(format!("resume lead {} {team}", session.1));
        self.open()
    }
    fn switch_mode(&self, session: (&str, &str), _: &str, team: Option<String>) -> Reply<Result<Value, HubError>> {
        self.call(format!("switch {} {team:?}", session.1));
        self.open()
    }
    fn set_lead_team(&self, session: (&str, &str), team: &str) {
        self.call(format!("team {} {team}", session.1));
    }
    fn handoff_lead(&self, from: (&str, &str), to: (&str, &str)) {
        self.call(format!("handoff {} {}", from.1, to.1));
    }
    fn task_note(&self, task: &str, text: &str) {
        self.call(format!("note {task} {text:?}"));
    }
    fn inbox_push(&self, session: (&str, &str), id: &str, text: &str, attachments: Vec<String>) {
        self.call(format!("inbox {} {text:?}", session.1));
        self.inbox.borrow_mut().push(InboxItem { id: id.into(), text: text.into(), attachments });
    }
    fn inbox_remove(&self, _: (&str, &str), id: &str) -> bool {
        let mut inbox = self.inbox.borrow_mut();
        let before = inbox.len();
        inbox.retain(|item| item.id != id);
        inbox.len() < before
    }
    fn inbox_take(&self, _: (&str, &str)) -> Vec<InboxItem> {
        self.inbox.take()
    }
    fn merge_task(&self, task: &str, files: Option<Vec<String>>) -> Reply<Result<MergeReport, HubError>> {
        self.call(format!("merge {task} {files:?}"));
        let reply = Later::new();
        self.merges.borrow_mut().push(reply.clone());
        Box::pin(reply)
    }
    fn discard_task(&self, task: &str) -> Reply<Result<(), HubError>> {
        self.call(format!("discard {task}"));
        now(Ok(()))
    }
    fn task_changes(&self, task: &str) -> Reply<Result<TaskChanges, HubError>> {
        self.call(format!("changes {task}"));
        let file = |path: &str| ChangedFile { status: "M".into(), path: path.into() };
        now(Ok(TaskChanges { result: "abc".into(), files: vec![file("src/a.rs"), file("src/b.rs")] }))
    }
    fn reassign_task(&self, task: &str) -> Reply<Result<(), String>> {
        self.call(format!("reassign {task}"));
        now(Err("넘길 수 있는 다른 팀원이 없어요.".into()))
    }
    fn list_teams(&self) -> Vec<Team> {
        self.teams.borrow().clone()
    }
    fn save_team(&self, team: &Team) -> Result<(), HubError> {
        self.call(format!("save team {}", team.name));
        self.teams.borrow_mut().push(team.clone());
        Ok(())
    }
    fn read_team_file(&self, _: &str) -> Reply<Result<Vec<Team>, HubError>> {
        now(Ok(self.team_file.borrow().clone()))
    }
    fn list_unmerged(&self, _: &str) -> Reply<Result<Vec<UnmergedPatch>, String>> {
        now(Ok(self.unmerged.borrow().clone()))
    }
    fn apply_unmerged(&self, _: &str, file: &str) -> Reply<Result<ApplyOutcome, String>> {
        self.call(format!("apply {file}"));
        self.unmerged.borrow_mut().retain(|patch| patch.file != file);
        now(Ok(ApplyOutcome { applied: true, conflicts: vec![], message: "적용했어요".into() }))
    }
    fn delete_unmerged(&self, _: &str, file: &str) -> Reply<Result<(), String>> {
        self.call(format!("delete patch {file}"));
        self.unmerged.borrow_mut().retain(|patch| patch.file != file);
        now(Ok(()))
    }
    fn guide_status(&self, folder: &str) -> Reply<Result<GuideStatus, String>> {
        self.folder_calls.borrow_mut().push(format!("guide {folder}"));
        now(self.guide.borrow().clone().ok_or_else(|| "읽지 못했어요".into()))
    }
    fn set_guide_mode(&self, _: &str, mode: &str) -> Reply<Result<(), String>> {
        self.folder_calls.borrow_mut().push(format!("mode {mode}"));
        now(if self.guide_locked.get() { Err("저장하지 못했어요".into()) } else { Ok(()) })
    }
    fn migrate_scan(&self, folder: &str) -> Reply<Result<MigrateScan, String>> {
        self.folder_calls.borrow_mut().push(format!("scan {folder}"));
        now(Ok(MigrateScan { candidates: self.old_places.borrow().clone() }))
    }
    fn migrate_apply(&self, old_path: &str, _: &str) -> Reply<Result<MigrateSummary, String>> {
        self.folder_calls.borrow_mut().push(format!("move {old_path}"));
        if self.move_fails.get() {
            return now(Err("백업하지 못했어요".into()));
        }
        now(Ok(MigrateSummary { baton_chats: 2, claude_sessions: 3, ..MigrateSummary::default() }))
    }
    fn list_profiles(&self) -> Vec<Profile> {
        self.profiles.borrow().clone()
    }
    fn has_import_source(&self) -> Reply<bool> {
        now(self.source.get())
    }
    fn import_preview(&self, known: Vec<String>) -> Reply<Result<Preview, String>> {
        let reply = Later::new();
        self.previews.borrow_mut().push((known, reply.clone()));
        Box::pin(reply)
    }
    fn import_count_new(&self, folder: &str) -> Reply<Result<usize, String>> {
        self.folder_calls.borrow_mut().push(format!("count {folder}"));
        now(self.not_imported.get().ok_or_else(|| "읽지 못했어요".into()))
    }
    fn import_apply(&self, folders: Vec<String>, open: Vec<String>) -> Reply<Result<Imported, String>> {
        let reply = Later::new();
        self.imports.borrow_mut().push((folders, open, reply.clone()));
        Box::pin(reply)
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
pub fn put(api: &FakeApi, session_id: &str, extra: Value) -> String {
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
    let folder = api.folder();
    let ui = UiState { folders: vec![folder.clone()], folder: Some(folder), active: active.map(Into::into), ..UiState::default() };
    api.ui_file().write(1, &ui);
    let store = cx.new(|cx| Store::start(api.clone(), None, cx));
    cx.run_until_parked();
    store
}

/// Starts a store that has no folder yet.
pub fn start(api: &Rc<FakeApi>, cx: &mut TestAppContext) -> Entity<Store> {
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

/// Starts with a restored lead that is attached again; its key is `claude:1`.
fn open_lead(api: &Rc<FakeApi>, cx: &mut TestAppContext) -> (Entity<Store>, String) {
    let lead = put(api, "1", json!({ "lead": { "teamId": "mine" } }));
    let store = open(api, Some(&lead), cx);
    api.opens.borrow().last().unwrap().give(Ok(json!({})));
    cx.run_until_parked();
    api.calls.borrow_mut().clear();
    (store, lead)
}

/// The backend reports the task `t` of the lead `claude:1`, which runs in `codex:t1`.
fn task(status: &str) -> Value {
    json!({
        "id": "t", "leadAgentId": "claude", "leadSessionId": "1", "title": "작업", "memberName": "코덱스",
        "agentId": "codex", "sessionId": "t1", "status": status,
    })
}

fn receive(store: &Entity<Store>, name: &str, payload: Value, cx: &mut TestAppContext) {
    store.update(cx, |store, cx| store.receive(vec![(name.into(), payload)], cx));
}

/// The task starts; returns the key of its chat.
fn start_task(store: &Entity<Store>, cx: &mut TestAppContext) -> String {
    let chat = json!({ "agentId": "codex", "sessionId": "t1", "cwd": "/작업/트리" });
    receive(store, "task-session", json!({ "task": task("running"), "session": chat, "brief": "해 줘" }), cx);
    "codex:t1".into()
}

fn team(id: &str, name: &str) -> Team {
    Team { id: id.into(), name: name.into(), ..Team::default() }
}

fn notices(store: &Entity<Store>, key: &str, cx: &mut TestAppContext) -> Vec<String> {
    let all = items(store, key, cx).into_iter();
    all.filter_map(|item| Some(item.strip_prefix("notice: ")?.to_owned())).collect()
}

#[gpui::test]
fn a_new_chat_in_agent_mode_is_a_lead_and_resumes_as_one(cx: &mut TestAppContext) {
    let api = fake();
    api.teams.borrow_mut().push(team("mine", "내 팀"));
    let store = open(&api, None, cx);
    store.update(cx, |store, cx| store.change_mode(None, Some(true), Some("mine".into()), cx));
    let key = new_chat(&api, &store, "1", cx);
    assert_eq!(read(&store, cx, |s| s.state.session(&key).unwrap().lead.clone().unwrap().team_id), "mine");
    send(&store, &key, "안녕", cx);
    finish(&api, end_turn(), cx);
    wait(IDLE_SAVE, cx);

    // After a restart the team is gone, which only matters to new chats.
    let child = put(&api, "2", json!({ "parent": { "key": key, "taskId": "t" }, "cwd": api.dir }));
    api.teams.borrow_mut().clear();
    assert!(api.ui_file().read().agent_mode);
    let ui = UiState { active: Some(key.clone()), ..api.ui_file().read() };
    api.ui_file().write(1, &ui);
    let store = cx.new(|cx| Store::start(api.clone(), None, cx));
    cx.run_until_parked();
    assert_eq!(read(&store, cx, |s| (s.ui.agent_mode, s.team_id().to_owned())), (true, "auto".into()));
    api.opens.borrow()[1].give(Err(hub_error("없는 세션")));
    cx.run_until_parked();
    api.opens.borrow()[2].give(opened("9"));
    cx.run_until_parked();
    let calls = api.calls.borrow().clone();
    assert_eq!((calls[0].as_str(), &calls[2..]), ("new lead claude {} mine", &["resume lead 1 mine".into(), "new lead claude {} mine".into()][..]));
    // Its tasks follow the new key.
    read(&store, cx, |s| {
        assert!(s.state.session("claude:9").unwrap().lead.is_some());
        assert_eq!(s.state.session(&child).unwrap().parent.as_ref().unwrap().key, "claude:9");
    });
}

#[gpui::test]
fn a_task_chat_is_resumed_or_becomes_a_record(cx: &mut TestAppContext) {
    let api = fake();
    let lead = put(&api, "1", json!({ "lead": { "teamId": "auto" } }));
    let gone = put(&api, "2", json!({ "parent": { "key": lead, "taskId": "a" }, "cwd": "/없는/트리" }));
    let kept = put(&api, "3", json!({ "parent": { "key": lead, "taskId": "b" } }));
    let store = open(&api, None, cx);
    store.update(cx, |store, cx| store.activate(gone.clone(), cx));
    assert!(read(&store, cx, |s| Store::is_read_only(s.state.session(&gone).unwrap())));
    assert!(api.calls.borrow().is_empty());

    store.update(cx, |store, cx| store.activate(kept.clone(), cx));
    send(&store, &kept, "못 간 말", cx);
    api.opens.borrow()[0].give(Err(hub_error("없는 세션")));
    cx.run_until_parked();
    assert_eq!(*api.calls.borrow(), ["resume 3"], "no new session for a task");
    read(&store, cx, |s| {
        let s = s.state.session(&kept).unwrap();
        assert!(s.archived && s.attach_error.is_none() && s.queued.is_empty());
    });
    assert!(notices(&store, &kept, cx)[0].ends_with("(없는 세션)\n보내지 못한 메시지: 못 간 말"));
}

#[gpui::test]
fn changing_the_mode_of_a_draft_opens_it_again(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let launch = Launch::from([("profile".into(), "work".into())]);
    store.update(cx, |store, cx| store.new_chat_with(Some("codex".into()), launch, cx));
    api.opens.borrow()[0].give(opened("1"));
    cx.run_until_parked();
    let change = |lead, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| store.change_mode(store.state.active_key.clone().as_deref(), Some(lead), None, cx));
    };
    change(false, cx);
    change(true, cx);
    // Ignored while it opens.
    change(false, cx);
    api.opens.borrow()[1].give(opened("2"));
    cx.run_until_parked();
    assert_eq!(*api.calls.borrow(), ["new codex {\"profile\": \"work\"}", "new lead codex {\"profile\": \"work\"} auto"]);
    read(&store, cx, |s| {
        assert!(s.ui.agent_mode && s.state.sessions.len() == 1);
        assert!(s.state.session("codex:2").unwrap().lead.is_some());
    });
    assert!(api.ui_file().read().agent_mode);
}

#[gpui::test]
fn a_running_chat_switches_mode_and_team(cx: &mut TestAppContext) {
    let api = fake();
    api.teams.borrow_mut().extend([team("mine", "내 팀"), team("other", "다른 팀")]);
    let store = open(&api, None, cx);
    let key = new_chat(&api, &store, "1", cx);
    let change = |lead: Option<bool>, team: Option<&str>, cx: &mut TestAppContext| {
        store.update(cx, |store, cx| store.change_mode(Some(&key), lead, team.map(Into::into), cx));
    };
    send(&store, &key, "하나", cx);
    change(Some(true), Some("mine"), cx);
    assert!(!read(&store, cx, |s| s.ui.agent_mode), "not during a turn");
    finish(&api, end_turn(), cx);

    change(Some(true), Some("mine"), cx);
    assert!(read(&store, cx, |s| s.state.session(&key).unwrap().busy));
    send(&store, &key, "둘", cx);
    api.opens.borrow()[1].give(Ok(json!({})));
    cx.run_until_parked();
    finish(&api, end_turn(), cx);
    change(None, Some("other"), cx);
    assert_eq!(read(&store, cx, |s| s.state.session(&key).unwrap().lead.clone().unwrap().team_id), "other");

    change(Some(false), None, cx);
    api.opens.borrow()[2].give(Err(hub_error("안 돼요")));
    cx.run_until_parked();
    change(Some(false), None, cx);
    api.opens.borrow()[3].give(Ok(json!({})));
    cx.run_until_parked();
    assert!(read(&store, cx, |s| s.state.session(&key).unwrap().lead.is_none()));
    assert_eq!(
        api.calls.borrow()[2..],
        ["switch 1 Some(\"mine\")", "prompt 1 \"둘\" []", "team 1 other", "switch 1 None", "switch 1 None"]
    );
    assert_eq!(notices(&store, &key, cx), ["에이전트 모드로 전환했어요 · 팀: 내 팀", "안 돼요", "채팅 모드로 전환했어요"]);
}

#[gpui::test]
fn a_leads_queue_is_the_backends_inbox(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    send(&store, &lead, "하나", cx);
    for text in ["둘", "셋", "넷", "다섯"] {
        send(&store, &lead, text, cx);
    }
    let ids = |cx: &mut TestAppContext| -> Vec<String> {
        read(&store, cx, |s| s.state.session(&lead).unwrap().queued.iter().map(|q| q.id.clone()).collect())
    };
    let queued = ids(cx);
    // One is delivered in the middle of the turn, another is taken back.
    let delivered = api.inbox.borrow_mut().remove(0);
    let event = json!({ "agentId": "claude", "sessionId": "1", "items": [{ "id": delivered.id, "text": delivered.text }] });
    receive(&store, "inbox-delivered", event, cx);
    store.update(cx, |store, cx| store.unqueue(&lead, &queued[1], cx));
    assert_eq!(ids(cx), queued[2..]);
    // The next one was delivered too, but its event comes after the end of the turn.
    let late = api.inbox.borrow_mut().remove(0);
    finish(&api, end_turn(), cx);
    let event = json!({ "agentId": "claude", "sessionId": "1", "items": [{ "id": late.id, "text": late.text }] });
    receive(&store, "inbox-delivered", event, cx);
    assert_eq!(items(&store, &lead, cx)[2..], ["user: 하나", "user: 둘", "user: 다섯", "user: 넷"]);
    assert_eq!(api.calls.borrow().iter().filter(|c| c.starts_with("prompt")).count(), 2);
    assert!(ids(cx).is_empty() && api.inbox.borrow().is_empty());

    // Nothing of a deleted lead stays behind.
    send(&store, &lead, "여섯", cx);
    store.update(cx, |store, cx| store.delete_chat(lead.clone(), cx));
    assert!(api.inbox.borrow().is_empty());
}

#[gpui::test]
fn a_lead_written_to_before_it_is_attached_gets_the_message_once(cx: &mut TestAppContext) {
    let api = fake();
    let lead = put(&api, "1", json!({ "lead": { "teamId": "auto" } }));
    let store = open(&api, Some(&lead), cx);
    send(&store, &lead, "먼저", cx);
    api.opens.borrow()[0].give(Err(hub_error("없는 세션")));
    cx.run_until_parked();
    api.opens.borrow()[1].give(opened("9"));
    cx.run_until_parked();
    finish(&api, end_turn(), cx);
    assert_eq!(api.calls.borrow()[2..], ["prompt 9 \"먼저\" []"]);
}

#[gpui::test]
fn messages_in_a_task_chat_wait_for_the_task_and_reach_its_lead(cx: &mut TestAppContext) {
    let api = fake();
    let (store, _) = open_lead(&api, cx);
    let chat = start_task(&store, cx);
    let file = baton_model::attachment_of("/a.png");
    store.update(cx, |store, cx| store.send(&chat, "이것도".into(), vec![file], cx));
    assert!(api.calls.borrow().is_empty());
    receive(&store, "task-update", task("done"), cx);
    let sent = ["prompt t1 \"이것도\" [\"/a.png\"]", "note t \"이것도\\n(첨부: /a.png)\""];
    assert_eq!(*api.calls.borrow(), sent);

    // The user's own turn goes on, whatever happens to the task.
    receive(&store, "task-update", task("done"), cx);
    send(&store, &chat, "또", cx);
    assert_eq!(api.calls.borrow().len(), 2);
    // And the lead's next instruction goes on after it.
    receive(&store, "task-update", task("running"), cx);
    finish(&api, end_turn(), cx);
    assert_eq!(api.calls.borrow().len(), 2);
    receive(&store, "task-update", task("done"), cx);
    assert_eq!(api.calls.borrow()[2..], ["prompt t1 \"또\" []", "note t \"또\""]);
}

#[gpui::test]
fn a_task_chat_is_saved_with_its_lead(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    let chat = start_task(&store, cx);
    let orphan = json!({ "id": "x", "leadAgentId": "claude", "leadSessionId": "?", "agentId": "codex", "sessionId": "x1" });
    let event = json!({ "task": orphan, "session": { "agentId": "codex", "sessionId": "x1", "cwd": "/x" }, "brief": "" });
    receive(&store, "task-session", event, cx);
    // `save_session` checks the folder.
    wait(BUSY_SAVE, cx);
    let files = |api: &FakeApi| api.files.borrow().keys().cloned().collect::<Vec<_>>();
    assert_eq!(files(&api), [lead.clone(), chat.clone()]);
    assert_eq!(api.files.borrow()[&lead]["tasks"][0]["id"], "t");

    say(&store, &chat, "답", cx);
    store.update(cx, |store, _| store.shutdown());
    assert_eq!(files(&api), [lead, chat.clone()]);
    assert_eq!(api.files.borrow()[&chat]["items"][1]["text"], "답");
}

#[gpui::test]
fn merging_tells_the_result_and_runs_once(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    start_task(&store, cx);
    let seen: Rc<Cell<usize>> = Rc::default();
    let (log, key) = (seen.clone(), lead.clone());
    let count = move |c: &Changes| log.set(log.get() + usize::from(c.sessions.get(&key).is_some_and(|c| c.meta)));
    cx.update(|cx| cx.subscribe(&store, move |_, StoreEvent::Changed(c), _| count(c)).detach());
    let merge = |files, cx: &mut TestAppContext| store.update(cx, |store, cx| store.merge_task(&lead, "t", files, cx));
    merge(Some(vec!["a".into()]), cx);
    merge(None, cx);
    store.update(cx, |store, cx| store.discard_task(&lead, "t", cx));
    assert_eq!((read(&store, cx, |s| s.is_task_working("t")), seen.get()), (true, 1));
    let list = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    let report = MergeReport { merged_files: list(&["a"]), worktree_kept: true, remaining_files: list(&["b", "c"]), ..Default::default() };
    api.merges.borrow()[0].give(Ok(report));
    cx.run_until_parked();
    assert_eq!((read(&store, cx, |s| s.is_task_working("t")), seen.get()), (false, 2));

    merge(None, cx);
    api.merges.borrow()[1].give(Ok(MergeReport { conflicts: list(&["b", "c"]), ..Default::default() }));
    cx.run_until_parked();
    store.update(cx, |store, cx| store.reassign_task(&lead, "t", cx));
    cx.run_until_parked();
    assert_eq!(*api.calls.borrow(), ["merge t Some([\"a\"])", "merge t None", "reassign t"]);
    assert_eq!(
        notices(&store, &lead, cx),
        ["1개 파일을 워크스페이스에 병합했어요 · 2개는 남겨 뒀어요", "병합했지만 충돌이 있어요: b, c", "넘길 수 있는 다른 팀원이 없어요."]
    );
}

#[gpui::test]
fn stopping_a_lead_drops_what_its_tasks_ask(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    send(&store, &lead, "하나", cx);
    start_task(&store, cx);
    receive(&store, "acp-permission", json!({ "key": "p", "agentId": "codex", "sessionId": "t1", "options": [] }), cx);
    store.update(cx, |store, cx| store.cancel(&lead, cx));
    assert!(read(&store, cx, |s| s.state.permissions.is_empty()));

    // Deleting the lead also stops tasks that outlive its turn, and one that starts right then isn't shown.
    finish(&api, end_turn(), cx);
    store.update(cx, |store, cx| store.delete_chat(lead.clone(), cx));
    assert_eq!(api.calls.borrow()[2..], ["cancel 1", "forget 1", "cancel t1", "forget t1"]);
    start_task(&store, cx);
    assert!(read(&store, cx, |s| s.state.sessions.is_empty()));
}

#[gpui::test]
fn a_lead_at_its_limit_is_handed_over(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    let chat = start_task(&store, cx);
    wait(BUSY_SAVE, cx);
    let handoff = |cx: &mut TestAppContext| store.update(cx, |store, cx| store.handoff(&lead, "codex", cx));
    handoff(cx);
    api.opens.borrow()[1].give(Err(hub_error("꺼졌어요")));
    cx.run_until_parked();
    read(&store, cx, |s| {
        assert!(s.state.auth_prompt.is_some() && s.state.session(&lead).unwrap().handed_to.is_none());
        assert_eq!(s.state.session(&lead).unwrap().tasks.len(), 1);
    });

    handoff(cx);
    api.opens.borrow()[2].give(opened("5"));
    cx.run_until_parked();
    let open = "new lead codex {\"profile\": \"default\"} mine";
    let calls = api.calls.borrow().clone();
    assert_eq!(calls[..3], [open, open, "handoff 1 5"]);
    assert!(calls[3].starts_with("prompt 5 ") && calls.len() == 4);
    read(&store, cx, |s| {
        let (old, new) = (s.state.session(&lead).unwrap(), s.state.session("codex:5").unwrap());
        assert_eq!((old.handed_to.as_deref(), old.tasks.len()), (Some("codex:5"), 0));
        assert_eq!((new.tasks.len(), new.busy, new.lead.as_ref().unwrap().team_id.as_str()), (1, true, "mine"));
        assert!(matches!(&new.items[0], ChatItem::Brief { label, .. } if label == baton_model::handoff::HANDOFF_BRIEF_LABEL));
    });
    wait(BUSY_SAVE, cx);
    assert_eq!(api.files.borrow()[&chat]["parent"]["key"], "codex:5");
}

#[gpui::test]
fn only_a_leads_limit_error_marks_the_chat(cx: &mut TestAppContext) {
    let api = fake();
    let (store, lead) = open_lead(&api, cx);
    let limited = |cx: &mut TestAppContext| read(&store, cx, |s| s.state.session(&lead).unwrap().limited);
    for (error, expected) in [("꺼졌어요", None), ("You've hit your usage limit", Some(false)), ("", Some(true))] {
        if error.is_empty() {
            store.update(cx, |store, cx| store.dismiss_limit(&lead, cx));
        } else {
            send(&store, &lead, "하나", cx);
            finish(&api, Err(hub_error(error)), cx);
        }
        assert_eq!(limited(cx).map(|l| l.dismissed), expected);
    }
}

#[gpui::test]
async fn imported_teams_become_the_users_own(cx: &mut TestAppContext) {
    let api = fake();
    api.teams.borrow_mut().push(team("mine", "내 팀"));
    let member = |id: &str, profile: &str, fallback: &str| {
        serde_json::from_value(json!({ "id": id, "profileId": profile, "fallback": fallback })).unwrap()
    };
    let members = vec![member("a", "work", "b"), member("b", "default", "없음")];
    let first = Team { builtin: true, members, ..team("mine", "내 팀") };
    api.team_file.borrow_mut().extend([first, team("mine", "새 팀")]);
    let store = open(&api, None, cx);
    let done = store.update(cx, |store, cx| store.import_teams("/x.baton-team.json".into(), cx));
    assert_eq!(done.await.as_deref(), Ok("팀 2개를 가져왔어요"));
    read(&store, cx, |s| {
        let teams = &s.state.teams;
        assert_eq!(teams.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["내 팀", "내 팀 (가져옴)", "새 팀"]);
        assert!(teams[1].id != "mine" && teams[2].id != "mine" && teams[1].id != teams[2].id && !teams[1].builtin);
        let fixed: Vec<_> = teams[1].members.iter().map(|m| (m.profile_id.as_str(), m.fallback.as_deref())).collect();
        assert_eq!(fixed, [("default", Some("b")), ("default", None)]);
    });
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
    assert_eq!(seen.borrow().len(), 2);
    assert_eq!(seen.borrow()[0].sessions[&key].items, ItemChange::From(1));
    assert!(seen.borrow()[1].logs["claude"] == 1 && !seen.borrow()[1].beyond_logs());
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

/// A folder with `new` new and `updated` updated chats.
pub fn counted(path: &str, new: usize, updated: usize, diverged: usize) -> baton_bridge::FolderPreview {
    baton_bridge::FolderPreview { path: path.into(), new, updated, diverged }
}

/// Starts an import of the open folder; returns where its result goes.
fn import(store: &Entity<Store>, folders: &[&str], shown: &[&str], cx: &mut TestAppContext) -> Asked<Imported> {
    let (folders, shown) = (folders.iter().map(|f| f.to_string()).collect(), shown.iter().map(|k| k.to_string()).collect());
    let work = store.update(cx, |store, cx| store.import_chats(folders, shown, cx));
    let result = Later::new();
    let given = result.clone();
    cx.spawn(async move |_| given.give(work.await)).detach();
    cx.run_until_parked();
    result
}

/// The other app's version of a chat, as an import writes it.
fn put_imported(api: &FakeApi, session_id: &str, text: &str, updated_at: u64) -> String {
    let items = json!([{ "kind": "user", "id": "u", "text": text }]);
    put(api, session_id, json!({ "items": items, "updatedAt": updated_at, "importedAt": updated_at }))
}

fn give_import(api: &FakeApi, result: Imported, cx: &mut TestAppContext) {
    api.imports.borrow().last().unwrap().2.give(Ok(result));
    cx.run_until_parked();
}

#[gpui::test]
fn an_import_brings_chats_accounts_teams_and_folders(cx: &mut TestAppContext) {
    let api = fake();
    let store = open(&api, None, cx);
    let other = std::env::temp_dir().to_string_lossy().into_owned();
    import(&store, &[&other], &[], cx);
    assert_eq!(api.imports.borrow()[0].0, std::slice::from_ref(&other));

    put_imported(&api, "new", "가져온 말", 5);
    api.files.borrow_mut().get_mut("claude:new").unwrap()["cwd"] = json!(other);
    api.teams.borrow_mut().push(team("t1", "가져온 팀"));
    api.profiles.borrow_mut().push(Profile { id: "p1".into(), agent_id: "claude".into(), name: "회사".into(), home: None });
    let folders = vec![counted(&other, 1, 0, 0), counted("/없는/폴더", 0, 0, 2)];
    let done = Imported { folders, accounts: 1, teams: 1, changed_keys: vec!["claude:new".into()], ..Imported::default() };
    give_import(&api, done, cx);

    let folder = api.folder();
    read(&store, cx, |store| {
        assert_eq!(store.state.workspaces, [folder.clone(), other.clone()], "only folders that got chats");
        assert_eq!(store.state.workspace, Some(folder), "the selection stays");
        assert_eq!(store.state.teams[0].name, "가져온 팀");
        assert_eq!(store.state.profiles[0].name, "회사");
        assert!(store.state.session("claude:new").unwrap().is_imported());
    });
    assert_eq!(api.ui_file().read().folders.len(), 2, "remembered");
    wait(BUSY_SAVE, cx);
    assert!(api.disk.borrow().is_empty(), "what was just read isn't written again");
}

#[gpui::test]
fn without_a_folder_the_first_imported_one_is_selected(cx: &mut TestAppContext) {
    let api = fake();
    api.source.set(true);
    let store = start(&api, cx);
    assert!(read(&store, cx, |s| s.can_import && s.state.workspace.is_none()));
    let (folder, second) = (api.folder(), std::env::temp_dir().to_string_lossy().into_owned());
    import(&store, &[&folder, &second], &[], cx);
    put_imported(&api, "a", "말", 5);
    let worktree = json!({ "cwd": second.clone() + "/worktree", "parent": { "key": "claude:a", "taskId": "t" } });
    put(&api, "task", worktree);
    let folders = vec![counted(&folder, 1, 0, 0), counted(&second, 1, 0, 0)];
    give_import(&api, Imported { folders, changed_keys: vec!["claude:a".into()], ..Imported::default() }, cx);
    let state = read(&store, cx, |s| (s.state.workspaces.clone(), s.state.workspace.clone()));
    assert_eq!(state, (vec![folder.clone(), second], Some(folder)), "a task's folder isn't one of the user's");
}

#[gpui::test]
fn conversations_in_use_are_named_to_the_import_and_kept(cx: &mut TestAppContext) {
    let api = fake();
    let active = put_imported(&api, "active", "옛 말", 1);
    let closed = put_imported(&api, "closed", "옛 말", 1);
    let shown = put_imported(&api, "shown", "옛 말", 1);
    let store = open(&api, Some(&active), cx);
    api.opens.borrow()[0].give(Ok(json!({})));
    cx.run_until_parked();
    let draft = new_chat(&api, &store, "draft", cx);
    import(&store, &[&api.folder()], &[&shown], cx);
    // Opening the draft saved the chat that was attached before; that goes first.
    wait(Duration::from_millis(50), cx);
    let mut named = api.imports.borrow()[0].1.clone();
    named.sort();
    assert_eq!(named, [active.clone(), draft, shown]);

    // Nothing is reconnected while files are being replaced, but it is right after.
    store.update(cx, |store, cx| store.activate(closed.clone(), cx));
    send(&store, &closed, "기다리는 말", cx);
    wait(BUSY_SAVE, cx);
    assert!(!api.calls.borrow().contains(&"resume closed".to_owned()));
    assert!(!api.disk.borrow().contains(&"save claude:closed".to_owned()));

    for id in ["active", "closed"] {
        put_imported(&api, id, "새 말", 9);
    }
    let changed_keys = vec![active.clone(), closed.clone()];
    give_import(&api, Imported { folders: vec![counted(&api.folder(), 0, 2, 0)], changed_keys, ..Imported::default() }, cx);
    assert_eq!(items(&store, &active, cx), ["user: 옛 말"], "attached");
    assert_eq!(items(&store, &closed, cx), ["user: 새 말"]);
    assert_eq!(api.calls.borrow().last().unwrap(), "resume closed");
    assert_eq!(read(&store, cx, |s| s.state.session(&closed).unwrap().queued.len()), 1);
    api.opens.borrow().last().unwrap().give(Ok(json!({})));
    cx.run_until_parked();
    wait(BUSY_SAVE, cx);
    let files = api.files.borrow();
    assert_eq!(files[&closed]["items"][0]["text"], "새 말", "the old version never comes back");
    assert_eq!(files[&closed]["importedAt"], 9);
}

#[gpui::test]
fn an_import_waits_for_what_is_being_saved(cx: &mut TestAppContext) {
    let api = fake();
    let key = put_imported(&api, "1", "말", 1);
    let store = open(&api, None, cx);
    api.slow_disk.set(true);
    store.update(cx, |store, cx| {
        store.apply(Action::Notice { key: key.clone(), text: "알림".into(), tone: NoticeTone::Info }, cx);
    });
    import(&store, &[&api.folder()], &[], cx);
    wait(Duration::from_millis(1), cx);
    assert_eq!(*api.disk.borrow(), ["save claude:1"], "without the usual delay");
    assert!(api.imports.borrow().is_empty());
    api.saves.borrow()[0].give(Ok(()));
    wait(Duration::from_millis(50), cx);
    assert_eq!(api.imports.borrow()[0].1, Vec::<String>::new());
}

#[gpui::test]
fn a_chat_that_cannot_be_saved_is_left_out_of_an_import(cx: &mut TestAppContext) {
    let api = fake();
    let key = put_imported(&api, "1", "말", 1);
    let store = open(&api, None, cx);
    api.slow_disk.set(true);
    store.update(cx, |store, cx| {
        store.apply(Action::Notice { key: key.clone(), text: "알림".into(), tone: NoticeTone::Info }, cx);
    });
    import(&store, &[&api.folder()], &[], cx);
    wait(Duration::from_millis(1), cx);
    api.saves.borrow()[0].give(Err("디스크가 꽉 찼어요".into()));
    wait(Duration::from_millis(50), cx);
    assert_eq!(api.imports.borrow()[0].1, [key]);
}

#[gpui::test]
fn a_deleted_chat_comes_back_with_an_import(cx: &mut TestAppContext) {
    let api = fake();
    let key = put_imported(&api, "1", "말", 1);
    let store = open(&api, None, cx);
    let delete = |cx: &mut TestAppContext| {
        store.update(cx, |store, cx| store.delete_chat(key.clone(), cx));
        cx.run_until_parked();
    };
    delete(cx);
    assert_eq!(*api.disk.borrow(), ["delete claude:1"]);

    let done = || Imported { folders: vec![counted("/f", 1, 0, 0)], changed_keys: vec![key.clone()], ..Imported::default() };
    import(&store, &["/f"], &[], cx);
    put_imported(&api, "1", "다시 온 말", 2);
    give_import(&api, done(), cx);
    assert_eq!(items(&store, &key, cx), ["user: 다시 온 말"]);
    store.update(cx, |store, cx| {
        store.apply(Action::Notice { key: key.clone(), text: "알림".into(), tone: NoticeTone::Info }, cx);
    });
    wait(BUSY_SAVE, cx);
    assert_eq!(api.disk.borrow().last().unwrap(), "save claude:1", "it is saved like any other");

    // Deleting it in the middle of an import counts more than what the import writes.
    import(&store, &["/f"], &[], cx);
    delete(cx);
    put_imported(&api, "1", "또 온 말", 3);
    give_import(&api, done(), cx);
    assert!(read(&store, cx, |s| s.state.session(&key).is_none()));
    assert!(!api.files.borrow().contains_key(&key));
}

#[gpui::test]
fn deleting_an_imported_chat_keeps_the_agents_record(cx: &mut TestAppContext) {
    let api = fake();
    let lead = put(&api, "lead", json!({ "importedAt": 1, "lead": { "teamId": "auto" } }));
    put(&api, "task", json!({ "parent": { "key": lead, "taskId": "t1" } }));
    let own = put(&api, "own", json!({}));
    let store = open(&api, None, cx);
    for key in [lead, own] {
        store.update(cx, |store, cx| store.delete_chat(key, cx));
    }
    cx.run_until_parked();
    assert!(api.files.borrow().is_empty());
    assert_eq!(*api.calls.borrow(), ["forget own"]);
}

#[gpui::test]
fn opening_an_imported_chat_keeps_its_dates_in_the_file(cx: &mut TestAppContext) {
    let api = fake();
    let key = put_imported(&api, "1", "말", 7);
    let _store = open(&api, Some(&key), cx);
    api.opens.borrow()[0].give(Ok(json!({ "configOptions": [{ "id": "model", "type": "select", "currentValue": "x" }] })));
    cx.run_until_parked();
    wait(BUSY_SAVE, cx);
    assert_eq!(*api.disk.borrow(), ["save claude:1"]);
    let files = api.files.borrow();
    assert_eq!((&files[&key]["updatedAt"], &files[&key]["importedAt"]), (&json!(7), &json!(7)));
}

#[gpui::test]
fn a_failed_import_lets_chats_go_on(cx: &mut TestAppContext) {
    let api = fake();
    let key = put(&api, "1", json!({}));
    let store = open(&api, None, cx);
    let result = import(&store, &["/f"], &[], cx);
    let second = import(&store, &["/f"], &[], cx);
    assert!(second.0.lock().unwrap().0.as_ref().unwrap().is_err(), "one at a time");
    api.imports.borrow()[0].2.give(Err("실패했어요".into()));
    cx.run_until_parked();
    assert_eq!(result.0.lock().unwrap().0.take().unwrap(), Err("실패했어요".to_owned()));
    store.update(cx, |store, cx| store.activate(key, cx));
    assert_eq!(api.calls.borrow().last().unwrap(), "resume 1");
}
