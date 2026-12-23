//! The app's single source of truth: `AppState` plus the backend that feeds it.
//!
//! Views hold an `Entity<Store>`, read `state`, call the methods below and redraw on
//! [`StoreEvent::Changed`]. Nobody else talks to the backend or mutates `state`.

use std::{
    collections::HashMap,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

use baton_bridge::{Backend, Event, Receiver};
use baton_model::{
    Action, AppState, Attachment, AuthPrompt, BackendEvent, Changes, DEFAULT_PROFILE, ElicitationRequest,
    HubError, ItemChange, Launch, NoticeTone, Session, SessionChange, TurnStats, installed_agents, is_async_question,
    profile_of, session_key,
};
use gpui::{AppContext as _, Context, EventEmitter, Task};
use serde_json::Value;

use crate::{
    store_answer,
    store_api::{Api, Opened, Reply, config_options},
    store_saver::{CopyStep, Saver},
    store_ui::{UiFile, UiState},
};

/// Least time between two batches of backend events.
const BATCH_INTERVAL: Duration = Duration::from_millis(8);
/// Pause between two steps of copying a long conversation, so frames get drawn.
const COPY_PAUSE: Duration = Duration::from_millis(4);
/// How long quitting may wait for unsaved conversations.
const QUIT_SAVE: Duration = Duration::from_secs(2);

pub enum StoreEvent {
    Changed(Changes),
}

struct NewChat {
    folder: String,
    agent: String,
    launch: Launch,
}

pub struct Store {
    pub state: AppState,
    /// Agent id a new chat is being opened with, while the agent starts.
    pub connecting: Option<String>,
    /// `None` in tests and in the read-only viewer.
    api: Option<Rc<dyn Api>>,
    events: Option<Receiver>,
    /// Conversation being reconnected to its agent.
    attaching: Option<String>,
    /// A new chat asked for meanwhile: agents open one session at a time.
    next_chat: Option<NewChat>,
    /// New key by old key, for conversations that got a new agent session.
    renamed: HashMap<String, String>,
    queue_seq: u64,
    saver: Saver,
    /// When the next save is due, and the timer waiting for it.
    save_timer: Option<(Instant, Task<()>)>,
    /// Persisted besides conversations. Written only once it was read.
    ui: UiState,
    ui_version: u64,
    ui_file: Option<UiFile>,
    loaded: bool,
}

impl EventEmitter<StoreEvent> for Store {}

fn meta_changed(key: &str) -> Changes {
    let change = SessionChange { meta: true, items: ItemChange::None };
    Changes { sessions: [(key.to_owned(), change)].into(), ..Changes::default() }
}

/// Folder whose `.baton` holds the conversation: a task's chat is kept with its lead.
fn home_of(state: &AppState, session: &Session) -> Option<String> {
    match session.extra.get("parent").and_then(|parent| parent["key"].as_str()) {
        Some(lead) => state.session(lead).map(|s| s.cwd.clone()),
        None => Some(session.cwd.clone()),
    }
}

fn prompt_for(agent_id: String, launch: &Launch, error: HubError) -> AuthPrompt {
    AuthPrompt {
        agent_id,
        profile_id: profile_of(launch).to_owned(),
        message: if error.auth_required { "로그인이 필요해요.".into() } else { error.message },
        methods: error.auth_methods.filter(|_| error.auth_required).unwrap_or_default(),
    }
}

impl Store {
    /// Loads agents, the saved folders and their conversations, then follows backend events.
    pub fn new(backend: Backend, events: Receiver, cx: &mut Context<Self>) -> Self {
        Self::start(Rc::new(backend), Some(events), cx)
    }

    /// A store without a backend: actions that need an agent do nothing.
    pub fn offline(state: AppState) -> Self {
        Self {
            state,
            connecting: None,
            api: None,
            events: None,
            attaching: None,
            next_chat: None,
            renamed: HashMap::new(),
            queue_seq: 0,
            saver: Saver::default(),
            save_timer: None,
            ui: UiState::default(),
            ui_version: 0,
            ui_file: None,
            loaded: false,
        }
    }

    fn start(api: Rc<dyn Api>, events: Option<Receiver>, cx: &mut Context<Self>) -> Self {
        if let Some(events) = events.clone() {
            cx.spawn(async move |this, cx| {
                while let Some(batch) = events.recv_batch().await {
                    if this.update(cx, |this, cx| this.receive(batch, cx)).is_err() {
                        return;
                    }
                    cx.background_executor().timer(BATCH_INTERVAL).await;
                }
            })
            .detach();
        }

        let file = UiFile::new(&api.config_dir());
        let (agents, reading) = (api.list_agents(), file.clone());
        cx.spawn(async move |this, cx| {
            let agents = agents.await;
            let ui = cx.background_spawn(async move { reading.read() }).await;
            this.update(cx, |this, cx| {
                let mut changes = this.set_agents(agents);
                let opened = this.state.workspace.clone();
                let folder = opened.or_else(|| ui.folder.clone().filter(|f| ui.folders.contains(f)));
                for path in ui.folders.iter().cloned() {
                    changes.merge(this.state.apply(Action::WorkspaceAdd { path }));
                }
                if let Some(path) = folder {
                    changes.merge(this.state.apply(Action::WorkspaceSelect { path }));
                }
                this.ui = ui;
                this.commit(changes, cx);
                this.load(this.state.workspaces.clone(), true, cx);
            })
            .ok();
        })
        .detach();

        Self { api: Some(api), events, ui_file: Some(file), ..Self::offline(AppState::new()) }
    }

    /// Brings in the conversations of these folders and checks which folders are gone.
    /// `first`: this is the start of the app, so the chat open last becomes active again.
    fn load(&mut self, folders: Vec<String>, first: bool, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let raw = api.load_sessions(folders);
        cx.spawn(async move |this, cx| {
            let raw = raw.await.unwrap_or_else(|error| {
                eprintln!("대화 기록을 불러오지 못했어요: {error}");
                Vec::new()
            });
            let parse = async move { raw.into_iter().filter_map(Session::from_saved_value).collect::<Vec<_>>() };
            let mut sessions = cx.background_spawn(parse).await;
            let Ok(mut folders) = this.read_with(cx, |this, _| {
                let known = this.state.sessions.iter().map(|s| s.cwd.clone());
                this.state.workspaces.iter().cloned().chain(known).collect::<Vec<_>>()
            }) else {
                return;
            };
            folders.extend(sessions.iter().map(|s| s.cwd.clone()));
            folders.sort();
            folders.dedup();
            let gone = async move { folders.into_iter().filter(|f| !Path::new(f).is_dir()).collect() };
            let paths = cx.background_spawn(gone).await;
            this.update(cx, |this, cx| {
                sessions.retain(|s| !this.saver.is_deleted(&s.key));
                sessions.sort_by_key(|s| s.updated_at);
                let active_key = this.ui.active.clone().filter(|_| first);
                let mut changes = this.state.apply(Action::Restore { sessions, active_key });
                changes.merge(this.state.apply(Action::Missing { paths }));
                this.loaded |= first;
                this.commit(changes, cx);
                this.attach_active(cx);
            })
            .ok();
        })
        .detach();
    }

    // ---- changes and events ----

    /// Announces changes that don't touch what is saved.
    fn emit(&mut self, changes: Changes, cx: &mut Context<Self>) {
        cx.emit(StoreEvent::Changed(changes));
        cx.notify();
    }

    /// Announces changes and schedules saving them.
    fn commit(&mut self, changes: Changes, cx: &mut Context<Self>) {
        if changes.is_empty() {
            return;
        }
        if self.api.is_some() {
            let now = cx.background_executor().now();
            for (key, change) in &changes.sessions {
                let Some(session) = self.state.session(key).filter(|s| !s.draft && !Self::is_read_only(s)) else {
                    continue;
                };
                let items_from = match change.items {
                    ItemChange::None => None,
                    ItemChange::One(ix) | ItemChange::From(ix) => Some(ix),
                };
                self.saver.changed(session, items_from, now);
            }
            self.schedule_save(cx);
            self.save_ui(cx);
        }
        self.emit(changes, cx);
    }

    /// Applies one action and announces it. Real chats change through the methods below; this is for
    /// benchmarks and tests.
    pub fn apply(&mut self, action: Action, cx: &mut Context<Self>) {
        let changes = self.state.apply(action);
        self.commit(changes, cx);
    }

    fn receive(&mut self, batch: Vec<Event>, cx: &mut Context<Self>) {
        let changes = self.ingest(batch, cx);
        self.commit(changes, cx);
    }

    fn ingest(&mut self, batch: Vec<Event>, cx: &mut Context<Self>) -> Changes {
        let mut changes = Changes::default();
        let mut agents_moved = false;
        for (name, payload) in batch {
            let Some(event) = BackendEvent::parse(&name, payload) else { continue };
            agents_moved |= matches!(event, BackendEvent::AgentStatus { .. });
            changes.merge(self.state.apply_event(event));
        }
        if agents_moved && let Some(api) = &self.api {
            let agents = api.list_agents();
            cx.spawn(async move |this, cx| {
                let agents = agents.await;
                this.update(cx, |this, cx| {
                    let changes = this.set_agents(agents);
                    this.commit(changes, cx);
                })
                .ok();
            })
            .detach();
        }
        changes
    }

    /// Applies what the agent sent before a reply that was just received.
    fn catch_up(&mut self, cx: &mut Context<Self>) -> Changes {
        let batch = self.events.as_ref().map(Receiver::drain).unwrap_or_default();
        self.ingest(batch, cx)
    }

    fn set_agents(&mut self, agents: Result<Vec<baton_model::AgentInfo>, HubError>) -> Changes {
        match agents {
            Ok(agents) if agents != self.state.agents => self.state.apply(Action::Agents { agents }),
            Ok(_) => Changes::default(),
            Err(error) => {
                eprintln!("에이전트 목록을 불러오지 못했어요: {}", error.message);
                Changes::default()
            }
        }
    }

    // ---- questions views ask ----

    /// Agent-team conversations and finished tasks can only be read here.
    pub fn is_read_only(session: &Session) -> bool {
        let team = |field: &str| session.extra.get(field).is_some_and(|value| !value.is_null());
        session.archived || team("parent") || team("lead")
    }

    /// Whether the conversation is being reconnected to its agent.
    pub fn is_attaching(&self, key: &str) -> bool {
        self.attaching.as_deref() == Some(key)
    }

    /// False in the viewer, where nothing can be sent.
    pub fn is_online(&self) -> bool {
        self.api.is_some()
    }

    /// The key a conversation has now: it changes when resuming fails and a new session takes over.
    pub fn current_key<'a>(&'a self, mut key: &'a str) -> &'a str {
        while let Some(new) = self.renamed.get(key) {
            key = new;
        }
        key
    }

    // ---- folders ----

    /// Adds the folder (if new), selects it and loads its conversations.
    pub fn open_workspace(&mut self, path: String, cx: &mut Context<Self>) {
        let trimmed = path.trim_end_matches(['/', '\\']);
        // "/" and "C:\" stay as they are.
        let path = if trimmed.is_empty() || trimmed.ends_with(':') { path } else { trimmed.to_owned() };
        self.apply(Action::WorkspaceAdd { path: path.clone() }, cx);
        self.load(vec![path], false, cx);
    }

    pub fn select_workspace(&mut self, path: String, cx: &mut Context<Self>) {
        if self.state.workspaces.contains(&path) {
            self.apply(Action::WorkspaceSelect { path }, cx);
        }
    }

    /// Takes the folder out of the list; its files stay.
    pub fn remove_workspace(&mut self, path: String, cx: &mut Context<Self>) {
        self.apply(Action::WorkspaceRemove { path }, cx);
    }

    // ---- opening conversations ----

    /// Opens a draft in the selected folder; `None` uses the agent used last.
    pub fn new_chat(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        self.new_chat_with(agent_id, Launch::new(), cx);
    }

    /// Like [`Self::new_chat`], changing some of the agent's remembered launch options (account, …).
    pub fn new_chat_with(&mut self, agent_id: Option<String>, launch: Launch, cx: &mut Context<Self>) {
        let Some(folder) = self.state.workspace.clone() else { return };
        if self.api.is_none() || self.connecting.is_some() || self.state.agents.is_empty() {
            return;
        }
        let usable = installed_agents(&self.state.agents);
        let last = self.ui.last_agent.as_ref().and_then(|last| usable.iter().find(|a| &a.id == last));
        let agent = agent_id.or_else(|| last.or(usable.first()).map(|a| a.id.clone()));
        let missing = self.state.missing.contains(&folder);
        let (Some(agent), false) = (agent.clone(), missing) else {
            let message = match missing {
                true => format!("작업 폴더를 찾을 수 없어요: {folder}"),
                false => "설치된 에이전트가 없어요. 먼저 에이전트를 설치해 주세요.".into(),
            };
            let agent_id = agent.unwrap_or_default();
            let prompt = AuthPrompt { agent_id, profile_id: DEFAULT_PROFILE.into(), message, methods: vec![] };
            return self.apply(Action::AuthPrompt { prompt: Some(prompt) }, cx);
        };
        let mut options = self.ui.launch.get(&agent).cloned().unwrap_or_default();
        options.extend(launch);

        self.connecting = Some(agent.clone());
        let changes = self.state.apply(Action::DropDrafts);
        self.save_ui(cx);
        self.emit(changes, cx);
        self.next_chat = Some(NewChat { folder, agent, launch: options });
        if self.attaching.is_none() {
            self.open_next_chat(cx);
        }
    }

    fn open_next_chat(&mut self, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let Some(NewChat { folder, agent, launch }) = self.next_chat.take() else { return };
        let reply = api.new_session(&agent, &folder, &launch);
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                this.connecting = None;
                let mut changes = this.catch_up(cx);
                let failed = result.is_err();
                changes.merge(match result.map(Opened::parse) {
                    Ok(opened) => {
                        this.ui.last_agent = Some(agent.clone());
                        this.ui.launch.insert(agent.clone(), launch.clone());
                        this.state.apply(Action::SessionCreated {
                            agent_id: agent,
                            session_id: opened.session_id,
                            cwd: folder,
                            title: "새 대화".into(),
                            launch,
                            config_options: opened.config_options,
                            modes: opened.modes,
                        })
                    }
                    Err(error) => {
                        this.state.apply(Action::AuthPrompt { prompt: Some(prompt_for(agent, &launch, error)) })
                    }
                });
                // The same failure as before must still redraw: `connecting` is over.
                changes.auth_prompt_changed |= failed;
                this.commit(changes, cx);
                this.attach_active(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Makes the conversation active and reconnects it to its agent if needed.
    pub fn activate(&mut self, key: String, cx: &mut Context<Self>) {
        let key = self.current_key(&key).to_owned();
        if self.state.session(&key).is_none() {
            return;
        }
        self.apply(Action::Activate { key: Some(key) }, cx);
        self.attach_active(cx);
    }

    fn attach_active(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_key.clone() {
            self.attach(&key, cx);
        }
    }

    /// Reconnects a restored conversation, unless something else is being opened: whatever is active
    /// by then follows. A failure waits for [`Self::retry_attach`].
    fn attach(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(api) = self.api.as_ref().filter(|_| self.loaded) else { return };
        if self.attaching.is_some() || self.connecting.is_some() {
            return;
        }
        let Some(s) = self.state.session(key) else { return };
        if s.attached || s.draft || s.attach_error.is_some() || Self::is_read_only(s) {
            return;
        }
        if self.state.missing.contains(&s.cwd) {
            let error = format!("작업 폴더를 찾을 수 없어요: {}", s.cwd);
            let changes = self.state.apply(Action::AttachFailed { key: key.into(), error });
            return self.emit(changes, cx);
        }
        let (agent, session, cwd, launch) = (s.agent_id.clone(), s.session_id.clone(), s.cwd.clone(), s.launch.clone());
        let resumed = api.resume_session(&agent, &session, &cwd, &launch);
        let key = key.to_owned();
        self.attaching = Some(key.clone());
        self.emit(meta_changed(&key), cx);

        cx.spawn(async move |this, cx| {
            let key = match resumed.await {
                Ok(reply) => {
                    let opened = Opened::parse(reply);
                    let picked = this.update(cx, |this, cx| this.attached(&key, opened, cx)).unwrap_or_default();
                    for (id, live, value) in picked {
                        let set = this.update(cx, |this, _| this.reapply(&key, &id, &live, value)).ok().flatten();
                        let Some(set) = set else { continue };
                        let result = set.await;
                        this.update(cx, |this, cx| this.config_changed(&key, result, cx)).ok();
                    }
                    key
                }
                Err(error) => {
                    // Not kept across the wait: the backend stops when the store lets go of it.
                    let open = |this: &mut Self, _: &mut Context<Self>| {
                        Some(this.api.as_ref()?.new_session(&agent, &cwd, &launch))
                    };
                    let Some(reply) = this.update(cx, open).ok().flatten() else { return };
                    let result = reply.await;
                    this.update(cx, |this, cx| this.taken_over(key, result, error, cx)).unwrap_or_default()
                }
            };
            this.update(cx, |this, cx| {
                this.attaching = None;
                this.emit(meta_changed(&key), cx);
                // Written while the agent was starting.
                let changes = this.send_queued(&key, cx);
                this.commit(changes, cx);
                this.open_next_chat(cx);
                this.attach_active(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Returns the options to set again, as `(id, live value, the user's value)`.
    fn attached(&mut self, key: &str, opened: Opened, cx: &mut Context<Self>) -> Vec<(String, Value, Value)> {
        let value = |option: &baton_model::ConfigOption| serde_json::to_value(&option.current_value).unwrap_or_default();
        let before = self.state.session(key).map(|s| s.config_options.clone()).unwrap_or_default();
        let differs = |old: &baton_model::ConfigOption| {
            let live = opened.config_options.iter().find(|o| o.id == old.id)?;
            (live.current_value != old.current_value).then(|| (old.id.clone(), value(live), value(old)))
        };
        let picked = before.iter().filter_map(differs).collect();
        let mut changes = self.catch_up(cx);
        let Opened { config_options, modes, .. } = opened;
        changes.merge(self.state.apply(Action::Attached { key: key.into(), config_options, modes }));
        self.commit(changes, cx);
        picked
    }

    /// Sets an option again, unless it disappeared or the user changed it since.
    fn reapply(&self, key: &str, id: &str, live: &Value, value: Value) -> Option<Reply<Result<Value, HubError>>> {
        let session = self.state.session(key)?;
        let option = session.config_options.iter().find(|o| o.id == id)?;
        let untouched = serde_json::to_value(&option.current_value).is_ok_and(|now| now == *live);
        let api = self.api.as_ref().filter(|_| untouched)?;
        Some(api.set_config_option(&session.agent_id, &session.session_id, id, value))
    }

    /// The old session couldn't be resumed (`error`), so a new one goes on with the conversation.
    /// Returns the key it has now.
    fn taken_over(
        &mut self,
        key: String,
        result: Result<Value, HubError>,
        error: HubError,
        cx: &mut Context<Self>,
    ) -> String {
        let mut changes = self.catch_up(cx);
        let session = self.state.session(&key).map(|s| (s.agent_id.clone(), home_of(&self.state, s)));
        let new_key = match (result.map(Opened::parse), session) {
            (Ok(opened), Some((agent, home))) => {
                let new_key = session_key(&agent, &opened.session_id);
                let Opened { session_id, config_options, modes } = opened;
                changes.merge(self.state.apply(Action::Rekey { key: key.clone(), session_id, config_options, modes }));
                let text = format!(
                    "이전 세션을 이어 붙이지 못해 새 세션으로 이어가요. 에이전트는 위 대화를 기억하지 못해요. ({})",
                    error.message
                );
                changes.merge(self.state.apply(Action::Notice { key: new_key.clone(), text, tone: NoticeTone::Info }));
                if new_key != key {
                    self.saver.renamed(home.unwrap_or_default(), &key, &new_key);
                    self.renamed.insert(key, new_key.clone());
                }
                new_key
            }
            (Err(error), _) => {
                changes.merge(self.state.apply(Action::AttachFailed { key: key.clone(), error: error.message }));
                key
            }
            // Deleted in the meantime.
            (Ok(_), None) => key,
        };
        self.commit(changes, cx);
        new_key
    }

    pub fn retry_attach(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(cwd) = self.state.session(key).map(|s| s.cwd.clone()) else { return };
        // The folder may be back.
        let exists = Path::new(&cwd).is_dir();
        let mut paths: Vec<_> = self.state.missing.iter().filter(|m| **m != cwd).cloned().collect();
        paths.extend((!exists).then_some(cwd));
        let mut changes = self.state.apply(Action::Missing { paths });
        changes.merge(self.state.apply(Action::AttachRetry { key: key.into() }));
        self.emit(changes, cx);
        self.attach(key, cx);
    }

    /// Deletes the conversation and its file for good (the UI has already asked).
    pub fn delete_chat(&mut self, key: String, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else { return };
        let key = self.current_key(&key).to_owned();
        // A lead's task chats go with it. Folders are looked up before the lead is gone.
        let is_child = |s: &Session| s.extra.get("parent").is_some_and(|parent| parent["key"] == *key);
        let doomed = self.state.sessions.iter().filter(|s| s.key == key || is_child(s));
        let doomed: Vec<_> = doomed.map(|s| (s.key.clone(), home_of(&self.state, s))).collect();
        let mut changes = Changes::default();
        for (key, home) in doomed {
            if let Some(s) = self.state.session(&key) {
                if s.busy {
                    drop(api.cancel_prompt(&s.agent_id, &s.session_id));
                }
                // Otherwise the agent would offer it again as an earlier session.
                drop(api.delete_agent_session(&s.agent_id, &s.session_id, &s.cwd, &s.launch));
            }
            changes.merge(self.drop_permissions(&key));
            changes.merge(self.state.apply(Action::CloseSession { key: key.clone() }));
            for file in self.saver.remove(home.unwrap_or_default(), &key) {
                self.delete_file(file, cx);
            }
        }
        self.commit(changes, cx);
    }

    // ---- talking ----

    /// Sends now, or queues while the agent is working.
    pub fn send(&mut self, key: &str, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        let Some(s) = self.state.session(key).filter(|s| self.api.is_some() && !Self::is_read_only(s)) else { return };
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        let (agent_id, session_id, wait) = (s.agent_id.clone(), s.session_id.clone(), s.busy || !s.attached);
        // The user answers in their own words.
        let mut changes = self.state.apply(Action::ElicitationDropLate { agent_id, session_id });
        changes.merge(if wait {
            self.queue_seq += 1;
            let id = format!("q-{}", self.queue_seq);
            self.state.apply(Action::QueueMessage { key: key.into(), id, text, attachments })
        } else {
            self.start_turn(key, text, attachments, cx)
        });
        self.commit(changes, cx);
    }

    fn start_turn(&mut self, key: &str, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) -> Changes {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key)) else { return Changes::default() };
        let files = attachments.iter().map(|a| a.path.clone()).collect();
        let reply = api.send_prompt(&s.agent_id, &s.session_id, &text, files);
        let started = cx.background_executor().now();
        let key = key.to_owned();
        let message = Action::UserMessage { key: key.clone(), text, attachments, brief_label: None };
        let mut changes = self.state.apply(message);
        changes.merge(self.state.apply(Action::Busy { key: key.clone(), busy: true }));
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                let took = cx.background_executor().now() - started;
                this.finish_turn(&key, result, took, cx);
            })
            .ok();
        })
        .detach();
        changes
    }

    fn finish_turn(&mut self, key: &str, result: Result<Value, HubError>, took: Duration, cx: &mut Context<Self>) {
        let mut changes = self.catch_up(cx);
        let Some(s) = self.state.session(key) else { return self.commit(changes, cx) };
        let (agent, launch) = (s.agent_id.clone(), s.launch.clone());
        let notice = match result {
            Ok(reply) => {
                let tokens = |field: &str| reply["usage"][field].as_u64();
                let stats = TurnStats {
                    duration_ms: took.as_millis() as u64,
                    input_tokens: tokens("inputTokens"),
                    output_tokens: tokens("outputTokens"),
                    cached_read_tokens: tokens("cachedReadTokens"),
                };
                changes.merge(self.state.apply(Action::TurnDone { key: key.into(), stats }));
                match reply["stopReason"].as_str().unwrap_or("end_turn") {
                    "end_turn" => None,
                    "cancelled" => Some(("중단됨".to_owned(), NoticeTone::Info)),
                    "refusal" => Some(("에이전트가 요청을 거절했어요".into(), NoticeTone::Error)),
                    other => Some((format!("종료: {other}"), NoticeTone::Info)),
                }
            }
            Err(error) => {
                if error.auth_required {
                    let prompt = Some(prompt_for(agent, &launch, error.clone()));
                    changes.merge(self.state.apply(Action::AuthPrompt { prompt }));
                }
                Some((error.message, NoticeTone::Error))
            }
        };
        if let Some((text, tone)) = notice {
            changes.merge(self.state.apply(Action::Notice { key: key.into(), text, tone }));
        }
        changes.merge(self.state.apply(Action::Busy { key: key.into(), busy: false }));
        changes.merge(self.send_queued(key, cx));
        self.commit(changes, cx);
    }

    /// Sends everything queued as one message, if the agent can take it now.
    fn send_queued(&mut self, key: &str, cx: &mut Context<Self>) -> Changes {
        let ready = self.state.session(key).filter(|s| s.attached && !s.busy);
        let queued = ready.map(|s| s.queued.clone()).unwrap_or_default();
        let mut changes = Changes::default();
        if queued.is_empty() {
            return changes;
        }
        let texts: Vec<_> = queued.iter().map(|q| q.text.as_str()).filter(|text| !text.is_empty()).collect();
        let text = texts.join("\n\n");
        let mut attachments = Vec::new();
        for message in queued {
            attachments.extend(message.attachments);
            changes.merge(self.state.apply(Action::UnqueueMessage { key: key.into(), id: message.id }));
        }
        changes.merge(self.start_turn(key, text, attachments, cx));
        changes
    }

    pub fn unqueue(&mut self, key: &str, id: &str, cx: &mut Context<Self>) {
        self.apply(Action::UnqueueMessage { key: key.into(), id: id.into() }, cx);
    }

    /// Stops the running turn. Queued messages are sent once it ended.
    pub fn cancel(&mut self, key: &str, cx: &mut Context<Self>) {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key).filter(|s| s.busy)) else { return };
        drop(api.cancel_prompt(&s.agent_id, &s.session_id));
        let changes = self.drop_permissions(key);
        self.commit(changes, cx);
    }

    /// Takes away the permission requests of one conversation.
    fn drop_permissions(&mut self, key: &str) -> Changes {
        let own = self.state.permissions.iter().filter(|p| session_key(&p.agent_id, &p.session_id) == key);
        let mut changes = Changes::default();
        for key in own.map(|p| p.key.clone()).collect::<Vec<_>>() {
            changes.merge(self.state.apply(Action::PermissionRemove { key }));
        }
        changes
    }

    /// `option_id: None` cancels the request.
    pub fn answer_permission(&mut self, key: &str, option_id: Option<String>, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        // An error means it was resolved already.
        drop(api.respond_permission(key, option_id));
        self.apply(Action::PermissionRemove { key: key.into() }, cx);
    }

    /// `action` is `accept`, `decline` or `cancel`; `content` only with `accept`.
    ///
    /// Leaves a notice with the answer. An answer the agent no longer waits for goes as a message.
    pub fn answer_question(&mut self, key: &str, action: &str, content: Option<Value>, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let Some(request) = self.state.elicitations.iter().find(|e| e.key == key).cloned() else { return };
        let answer = content.clone().filter(|_| action == "accept");
        let reply = (!request.late).then(|| api.respond_elicitation(key, action, content));
        self.apply(Action::ElicitationRemove { key: key.into() }, cx);
        let Some(answer) = answer else { return };
        let Some(reply) = reply else { return self.answer_late(&request, &answer, cx) };
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                if result.is_ok() {
                    let key = session_key(&request.agent_id, &request.session_id);
                    let text = store_answer::notice(&request, &answer);
                    this.apply(Action::Notice { key, text, tone: NoticeTone::Info }, cx);
                } else if is_async_question(&request) {
                    // Withdrawn just now.
                    this.answer_late(&request, &answer, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn answer_late(&mut self, request: &ElicitationRequest, answer: &Value, cx: &mut Context<Self>) {
        let key = session_key(&request.agent_id, &request.session_id);
        if store_answer::has_secret(request, answer) {
            let text = "비밀 값은 메시지로 보낼 수 없어서 전달하지 않았어요.".into();
            self.apply(Action::Notice { key: key.clone(), text, tone: NoticeTone::Info }, cx);
        }
        if let Some(text) = store_answer::as_message(request, answer) {
            self.send(&key, text, vec![], cx);
        }
    }

    // ---- options ----

    pub fn set_config(&mut self, key: &str, config_id: String, value: Value, cx: &mut Context<Self>) {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key).filter(|s| s.attached)) else { return };
        let reply = api.set_config_option(&s.agent_id, &s.session_id, &config_id, value);
        let key = key.to_owned();
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| this.config_changed(&key, result, cx)).ok();
        })
        .detach();
    }

    fn config_changed(&mut self, key: &str, result: Result<Value, HubError>, cx: &mut Context<Self>) {
        let key = key.to_owned();
        match result {
            Ok(mut reply) => {
                if let Some(config_options) = config_options(&mut reply) {
                    self.apply(Action::ConfigOptions { key, config_options }, cx);
                }
            }
            Err(error) => self.apply(Action::Notice { key, text: error.message, tone: NoticeTone::Error }, cx),
        }
    }

    pub fn set_mode(&mut self, key: &str, mode_id: String, cx: &mut Context<Self>) {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key).filter(|s| s.attached)) else { return };
        let reply = api.set_mode(&s.agent_id, &s.session_id, &mode_id);
        let key = key.to_owned();
        cx.spawn(async move |this, cx| {
            let action = match reply.await {
                Ok(_) => Action::Mode { key, mode_id },
                Err(error) => Action::Notice { key, text: error.message, tone: NoticeTone::Error },
            };
            this.update(cx, |this, cx| this.apply(action, cx)).ok();
        })
        .detach();
    }

    pub fn dismiss_auth(&mut self, cx: &mut Context<Self>) {
        self.apply(Action::AuthPrompt { prompt: None }, cx);
    }

    // ---- saving ----

    fn save_ui(&mut self, cx: &mut Context<Self>) {
        let Some(file) = self.ui_file.clone().filter(|_| self.loaded) else { return };
        let mut ui = self.current_ui();
        std::mem::swap(&mut self.ui, &mut ui);
        if self.ui_version > 0 && self.ui == ui {
            return;
        }
        self.ui_version += 1;
        let (version, ui) = (self.ui_version, self.ui.clone());
        cx.background_spawn(async move { file.write(version, &ui) }).detach();
    }

    fn current_ui(&self) -> UiState {
        UiState {
            folders: self.state.workspaces.clone(),
            folder: self.state.workspace.clone(),
            active: self.state.active_key.clone(),
            last_agent: self.ui.last_agent.clone(),
            launch: self.ui.launch.clone(),
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        let Some(due) = self.saver.next_due() else {
            self.save_timer = None;
            return;
        };
        if self.save_timer.as_ref().is_some_and(|(at, _)| *at == due) {
            return;
        }
        let wait = due.saturating_duration_since(cx.background_executor().now());
        let timer = cx.background_executor().timer(wait);
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            this.update(cx, |this, cx| {
                // This very task: let it end instead of cancelling it.
                if let Some((_, task)) = this.save_timer.take() {
                    task.detach();
                }
                for key in this.saver.start_due(cx.background_executor().now()) {
                    this.save(key, cx);
                }
                this.schedule_save(cx);
            })
            .ok();
        });
        self.save_timer = Some((due, task));
    }

    /// Copies the conversation in small steps, then serialises and writes it off the main thread.
    fn save(&mut self, key: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let copy = loop {
                let step = this.update(cx, |this, _| {
                    let session = this.state.sessions.iter_mut().find(|s| s.key == key)?;
                    this.saver.copy_step(session)
                });
                match step.ok().flatten() {
                    Some(CopyStep::More) => cx.background_executor().timer(COPY_PAUSE).await,
                    Some(CopyStep::Done(copy)) => break Some(copy),
                    None => break None,
                }
            };
            let mut result = Ok(());
            if let Some(copy) = copy {
                let folder = copy.cwd.clone();
                let data = cx.background_spawn(async move { copy.to_saved_value() }).await;
                let reply = this.update(cx, |this, _| {
                    let api = this.api.clone().filter(|_| this.saver.writing(&key))?;
                    Some(api.save_session(&folder, &key, data))
                });
                if let Some(reply) = reply.ok().flatten() {
                    result = reply.await;
                }
            }
            if let Err(error) = &result {
                eprintln!("대화를 저장하지 못했어요: {error}");
            }
            this.update(cx, |this, cx| {
                if let Some(file) = this.saver.finished(&key, result.is_ok()) {
                    this.delete_file(file, cx);
                }
                this.schedule_save(cx);
            })
            .ok();
        })
        .detach();
    }

    fn delete_file(&self, (folder, key): (String, String), cx: &mut Context<Self>) {
        // Without a folder nobody knows where the file is (a task whose lead is gone).
        let Some(api) = self.api.as_ref().filter(|_| !folder.is_empty()) else { return };
        let reply = api.delete_session(&folder, &key);
        cx.spawn(async move |_, _| {
            if let Err(error) = reply.await {
                eprintln!("대화 파일을 지우지 못했어요: {error}");
            }
        })
        .detach();
    }

    /// Saves what is unsaved and stops the agents. Called once, when the app quits.
    pub fn shutdown(&mut self) {
        let Some(api) = self.api.take() else { return };
        let deadline = Instant::now() + QUIT_SAVE;
        for (name, payload) in self.events.take().map(|events| events.drain()).unwrap_or_default() {
            if let Some(event) = BackendEvent::parse(&name, payload) {
                self.state.apply_event(event);
            }
        }
        // Busy ones are written in any case: the events above may have changed them.
        let unsaved = |s: &&Session| {
            !s.draft && !Self::is_read_only(s) && (s.busy || self.saver.is_unsaved(&s.key))
        };
        let saves: Vec<_> = self.state.sessions.iter().filter(unsaved).map(|s| (s.cwd.clone(), s.key.clone(), s.to_saved_value())).collect();
        let deletes = self.saver.waiting_deletions();
        if !api.flush_sessions(saves, deletes, deadline.saturating_duration_since(Instant::now())) {
            eprintln!("종료하면서 저장하지 못한 대화가 있어요");
        }
        if let Some(file) = self.ui_file.take().filter(|_| self.loaded) {
            file.write(self.ui_version + 1, &self.current_ui());
        }
        api.shutdown();
    }
}

#[cfg(test)]
#[path = "store_tests.rs"]
pub mod tests;
