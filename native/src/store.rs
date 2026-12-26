//! The app's single source of truth: `AppState` plus the backend that feeds it.
//!
//! Views hold an `Entity<Store>`, read `state`, call the methods below and redraw on
//! [`StoreEvent::Changed`]. Nobody else talks to the backend or mutates `state`.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use baton_bridge::{Backend, Event, Receiver};
use baton_model::{
    Action, AppState, Attachment, AuthPrompt, BackendEvent, Changes, DEFAULT_PROFILE, ElicitationRequest,
    HubError, ItemChange, Launch, Lead, NoticeTone, Session, SessionChange, TurnStats, handoff::is_limit_error,
    installed_agents, is_async_question, profile_of, session_key,
};
use gpui::{AppContext as _, AsyncApp, Context, EventEmitter, Task, WeakEntity};
use serde_json::Value;

use crate::{
    notify::{self, NoticeKind, TurnOutcome},
    question_form,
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

/// Something worth reporting via a desktop notification while the window isn't active.
pub struct StoreNotice {
    pub kind: NoticeKind,
    pub key: String,
    pub agent_id: String,
    pub body: String,
}

struct NewChat {
    folder: String,
    agent: String,
    launch: Launch,
    /// Opens as a lead of this team.
    team: Option<String>,
    /// The lead conversation it takes over.
    handed_from: Option<String>,
}

pub struct Store {
    pub state: AppState,
    /// Agent id a new chat is being opened with, while the agent starts.
    pub connecting: Option<String>,
    /// Whether the shipping app has something to import from. Looked up when the app starts.
    pub can_import: bool,
    /// An import that is under way.
    importing: Option<Importing>,
    /// `None` in tests and in the read-only viewer.
    api: Option<Rc<dyn Api>>,
    events: Option<Receiver>,
    /// Conversation being reconnected to its agent.
    attaching: Option<String>,
    /// Conversations currently visible on screen (across all split panes).
    visible_chats: Vec<String>,
    /// A new chat asked for meanwhile: agents open one session at a time.
    next_chat: Option<NewChat>,
    /// New key by old key, for conversations that got a new agent session.
    renamed: HashMap<String, String>,
    /// Written in an unused conversation that was replaced, e.g. to change its agent; the next one takes it over.
    unsent: Option<(String, Vec<Attachment>)>,
    queue_seq: u64,
    /// Conversations with a turn started here. A task's chat also has turns the backend starts.
    turns: HashSet<String>,
    /// Conversations whose running turn the user stopped themselves.
    user_cancelled: HashSet<String>,
    /// Tasks being merged, discarded or moved.
    working: HashSet<String>,
    saver: Saver,
    /// When the next save is due, and the timer waiting for it.
    save_timer: Option<(Instant, Task<()>)>,
    /// Persisted besides conversations. Written only once it was read.
    ui: UiState,
    ui_version: u64,
    /// Something only `ui` knows changed.
    ui_dirty: bool,
    ui_file: Option<UiFile>,
    loaded: bool,
}

impl EventEmitter<StoreEvent> for Store {}
impl EventEmitter<StoreNotice> for Store {}

fn meta_changed(key: &str) -> Changes {
    let change = SessionChange { meta: true, items: ItemChange::None };
    Changes { sessions: [(key.to_owned(), change)].into(), ..Changes::default() }
}

/// Folder whose `.baton` holds the conversation: a task's chat is kept with its lead.
fn home_of(state: &AppState, session: &Session) -> Option<String> {
    match &session.parent {
        Some(parent) => state.session(&parent.key).map(|s| s.cwd.clone()),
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
            can_import: false,
            importing: None,
            api: None,
            events: None,
            attaching: None,
            visible_chats: Vec::new(),
            next_chat: None,
            renamed: HashMap::new(),
            unsent: None,
            queue_seq: 0,
            turns: HashSet::new(),
            user_cancelled: HashSet::new(),
            working: HashSet::new(),
            saver: Saver::default(),
            save_timer: None,
            ui: UiState::default(),
            ui_version: 0,
            ui_dirty: false,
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
        let (agents, source, reading) = (api.list_agents(), api.has_import_source(), file.clone());
        cx.spawn(async move |this, cx| {
            let agents = agents.await;
            let can_import = source.await;
            let ui = cx.background_spawn(async move { reading.read() }).await;
            this.update(cx, |this, cx| {
                this.can_import = can_import;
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

        let mut state = AppState::new();
        state.apply(Action::Teams { teams: api.list_teams() });
        state.apply(Action::Profiles { profiles: api.list_profiles() });
        Self { api: Some(api), events, ui_file: Some(file), ..Self::offline(state) }
    }

    /// Brings in the conversations of these folders and checks which folders are gone.
    /// `first`: this is the start of the app, so the chat open last becomes active again.
    fn load(&mut self, folders: Vec<String>, first: bool, cx: &mut Context<Self>) {
        let Some(api) = &self.api else { return };
        let raw = api.load_sessions(folders);
        cx.spawn(async move |this, cx| {
            let Some((mut sessions, paths)) = Self::read_chats(&this, raw, cx).await else { return };
            this.update(cx, |this, cx| {
                sessions.retain(|s| !this.saver.is_deleted(&s.key));
                let active_key = this.ui.active.clone().filter(|_| first);
                let mut changes = this.state.apply(Action::Restore { sessions, active_key });
                changes.merge(this.state.apply(Action::Missing { paths }));
                this.loaded |= first;
                // Tabs kept for chats that turned out to be gone are dropped now.
                changes.session_list_changed |= first;
                this.commit(changes, cx);
                this.attach_active(cx);
            })
            .ok();
        })
        .detach();
    }

    /// The conversations in a reply, oldest first, and which of all folders in use are gone.
    async fn read_chats(
        this: &WeakEntity<Self>,
        raw: Reply<Result<Vec<Value>, String>>,
        cx: &mut AsyncApp,
    ) -> Option<(Vec<Session>, Vec<String>)> {
        let raw = raw.await.unwrap_or_else(|error| {
            eprintln!("대화 기록을 불러오지 못했어요: {error}");
            Vec::new()
        });
        let parse = async move {
            let mut sessions: Vec<_> = raw.into_iter().filter_map(Session::from_saved_value).collect();
            sessions.sort_by_key(|s| s.updated_at);
            sessions
        };
        let sessions = cx.background_spawn(parse).await;
        let mut folders = this
            .read_with(cx, |this, _| {
                let known = this.state.sessions.iter().map(|s| s.cwd.clone());
                this.state.workspaces.iter().cloned().chain(known).collect::<Vec<_>>()
            })
            .ok()?;
        folders.extend(sessions.iter().map(|s| s.cwd.clone()));
        folders.sort();
        folders.dedup();
        let gone = async move { folders.into_iter().filter(|f| !Path::new(f).is_dir()).collect() };
        Some((sessions, cx.background_spawn(gone).await))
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
        // Logs aren't saved.
        if self.api.is_some() && changes.beyond_logs() {
            let now = cx.background_executor().now();
            for (key, change) in &changes.sessions {
                let Some(session) = self.state.session(key).filter(|s| !s.draft && home_of(&self.state, s).is_some())
                else {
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

    pub(crate) fn receive(&mut self, batch: Vec<Event>, cx: &mut Context<Self>) {
        let changes = self.ingest(batch, cx);
        self.commit(changes, cx);
    }

    fn ingest(&mut self, batch: Vec<Event>, cx: &mut Context<Self>) -> Changes {
        let mut changes = Changes::default();
        let mut notices = Vec::new();
        let mut agents_moved = false;
        for (name, payload) in batch {
            let Some(event) = BackendEvent::parse(&name, payload) else { continue };
            if self.is_stale(&event) {
                continue;
            }
            agents_moved |= matches!(event, BackendEvent::AgentStatus { .. });
            self.collect_notice(&event, &mut notices);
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
        self.follow_turns(&mut changes, cx);
        for notice in notices {
            cx.emit(notice);
        }
        changes
    }

    fn collect_notice(&self, event: &BackendEvent, notices: &mut Vec<StoreNotice>) {
        match event {
            BackendEvent::Permission(request) => {
                notices.push(StoreNotice {
                    kind: NoticeKind::Permission,
                    key: session_key(&request.agent_id, &request.session_id),
                    agent_id: request.agent_id.clone(),
                    body: notify::permission_notice(request),
                });
            }
            BackendEvent::Elicitation(request) => {
                notices.push(StoreNotice {
                    kind: NoticeKind::Permission,
                    key: session_key(&request.agent_id, &request.session_id),
                    agent_id: request.agent_id.clone(),
                    body: notify::question_notice(&question_form::question_summary(request)),
                });
            }
            BackendEvent::TaskUpdate(task) => {
                let lead_key = task.lead_key();
                let prev = self.state.task(&lead_key, &task.id);
                for (kind, body) in [
                    (NoticeKind::Task, notify::task_transition_notice(prev, task)),
                    (NoticeKind::Task, notify::task_stalled_notice(prev, task)),
                    (NoticeKind::Limit, notify::reassign_notice(prev, task)),
                ] {
                    if let Some(body) = body {
                        notices.push(StoreNotice {
                            kind,
                            key: lead_key.clone(),
                            agent_id: task.lead_agent_id.clone(),
                            body,
                        });
                    }
                }
            }
            _ => {}
        }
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

    /// The chat of a task whose worktree is gone can only be read.
    pub fn is_read_only(session: &Session) -> bool {
        session.archived
    }

    /// Whether the conversation is being reconnected to its agent.
    pub fn is_attaching(&self, key: &str) -> bool {
        self.attaching.as_deref() == Some(key)
    }

    /// False in the viewer, where nothing can be sent.
    pub fn is_online(&self) -> bool {
        self.api.is_some()
    }

    /// Whether the saved folders and conversations were read.
    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// Where the backend keeps its settings; `None` without one.
    pub fn config_dir(&self) -> Option<PathBuf> {
        self.api.as_ref().map(|api| api.config_dir())
    }

    /// Whether the user has a new chat open, or is waiting for one.
    pub fn is_composing(&self) -> bool {
        let active = self.state.active_key.as_ref().and_then(|key| self.state.session(key));
        self.connecting.is_some() || active.is_some_and(|session| session.draft)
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
        let usable = installed_agents(&self.state.agents);
        let last = self.ui.last_agent.as_ref().and_then(|last| usable.iter().find(|a| &a.id == last));
        let agent = agent_id.or_else(|| last.or(usable.first()).map(|a| a.id.clone()));
        let team = self.ui.agent_mode.then(|| self.team_id().to_owned());
        self.open_chat(NewChat { folder, agent: agent.unwrap_or_default(), launch, team, handed_from: None }, cx);
    }

    /// `launch` changes some of the remembered options; an empty `agent` means there is none.
    fn open_chat(&mut self, chat: NewChat, cx: &mut Context<Self>) {
        if self.api.is_none() || self.connecting.is_some() || self.state.agents.is_empty() {
            return;
        }
        let NewChat { folder, agent, launch, team, handed_from } = chat;
        let missing = self.state.missing.contains(&folder);
        if missing || agent.is_empty() {
            let message = match missing {
                true => format!("작업 폴더를 찾을 수 없어요: {folder}"),
                false => "설치된 에이전트가 없어요. 먼저 에이전트를 설치해 주세요.".into(),
            };
            let prompt = AuthPrompt { agent_id: agent, profile_id: DEFAULT_PROFILE.into(), message, methods: vec![] };
            return self.apply(Action::AuthPrompt { prompt: Some(prompt) }, cx);
        }
        let mut options = self.ui.launch.get(&agent).cloned().unwrap_or_default();
        options.extend(launch);

        self.connecting = Some(agent.clone());
        let changes = self.state.apply(Action::DropDrafts);
        self.save_ui(cx);
        self.emit(changes, cx);
        self.next_chat = Some(NewChat { folder, agent, launch: options, team, handed_from });
        if self.attaching.is_none() {
            self.open_next_chat(cx);
        }
    }

    fn open_next_chat(&mut self, cx: &mut Context<Self>) {
        let Some(NewChat { folder, agent, launch, team, handed_from }) = self.next_chat.take() else { return };
        let Some(reply) = self.open_session(&agent, &folder, &launch, team.as_deref()) else { return };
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
                        let key = session_key(&agent, &opened.session_id);
                        let mut changes = this.state.apply(Action::SessionCreated {
                            lead: team.map(|team_id| Lead { team_id }),
                            agent_id: agent,
                            session_id: opened.session_id,
                            cwd: folder,
                            title: "새 대화".into(),
                            launch,
                            config_options: opened.config_options,
                            modes: opened.modes,
                        });
                        if let Some(from) = handed_from {
                            changes.merge(this.hand_over(&from, &key, cx));
                        }
                        changes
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

    fn open_session(
        &self,
        agent: &str,
        folder: &str,
        launch: &Launch,
        team: Option<&str>,
    ) -> Option<Reply<Result<Value, HubError>>> {
        let api = self.api.as_ref()?;
        Some(match team {
            Some(team) => api.new_lead_session(agent, folder, launch, team),
            None => api.new_session(agent, folder, launch),
        })
    }

    /// Updates the conversations currently visible on screen and reconnects any that need it.
    pub fn set_visible(&mut self, keys: Vec<String>, cx: &mut Context<Self>) {
        if self.visible_chats == keys {
            return;
        }
        self.visible_chats = keys;
        self.attach_active(cx);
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

    fn needs_attach(&self, key: &str) -> bool {
        let Some(s) = self.state.session(key) else { return false };
        !s.attached && !s.draft && s.attach_error.is_none() && !Self::is_read_only(s)
    }

    fn attach_active(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.state.active_key.clone()
            && self.needs_attach(&key)
        {
            return self.attach(&key, cx);
        }
        let next = self
            .visible_chats
            .iter()
            .map(|k| self.current_key(k).to_owned())
            .find(|k| self.needs_attach(k));
        if let Some(key) = next {
            self.attach(&key, cx);
        }
    }

    /// Reconnects a restored conversation, unless something else is being opened: whatever is active
    /// by then follows. A failure waits for [`Self::retry_attach`].
    fn attach(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(api) = self.api.as_ref().filter(|_| self.loaded && self.importing.is_none()) else { return };
        if self.attaching.is_some() || self.connecting.is_some() {
            return;
        }
        let Some(s) = self.state.session(key) else { return };
        if s.attached || s.draft || s.attach_error.is_some() || Self::is_read_only(s) {
            return;
        }
        let is_task = s.parent.is_some();
        // Worktrees come and go, so the list from the start of the app doesn't tell.
        if is_task && !Path::new(&s.cwd).is_dir() {
            return self.archive(key, None, cx);
        }
        if self.state.missing.contains(&s.cwd) {
            let error = format!("작업 폴더를 찾을 수 없어요: {}", s.cwd);
            let changes = self.state.apply(Action::AttachFailed { key: key.into(), error });
            return self.emit(changes, cx);
        }
        let (agent, session, cwd, launch) = (s.agent_id.clone(), s.session_id.clone(), s.cwd.clone(), s.launch.clone());
        let team = s.lead.as_ref().map(|lead| lead.team_id.clone());
        let resumed = match &team {
            Some(team) => api.resume_lead_session((&agent, &session), &cwd, &launch, team),
            None => api.resume_session(&agent, &session, &cwd, &launch),
        };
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
                Err(error) if is_task => {
                    this.update(cx, |this, cx| this.archive(&key, Some(&error.message), cx)).ok();
                    key
                }
                Err(error) => {
                    // Not kept across the wait: the backend stops when the store lets go of it.
                    let open = |this: &mut Self, _: &mut Context<Self>| {
                        this.open_session(&agent, &cwd, &launch, team.as_deref())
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
                    changes.merge(self.adopt_tasks(&key, &new_key));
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
        let is_child = |s: &Session| s.parent.as_ref().is_some_and(|parent| parent.key == key);
        let doomed = self.state.sessions.iter().filter(|s| s.key == key || is_child(s));
        let doomed: Vec<_> = doomed.map(|s| (s.key.clone(), home_of(&self.state, s))).collect();
        // The agent's record of an imported chat is the other app's too.
        let shared = self.state.session(&key).is_some_and(Session::is_imported);
        let mut changes = Changes::default();
        for (key, home) in doomed {
            if let Some(s) = self.state.session(&key) {
                if s.lead.is_some() || s.parent.is_some() {
                    api.inbox_take((&s.agent_id, &s.session_id));
                }
                // Tasks may go on after their lead's turn.
                if s.busy || s.tasks.iter().any(|task| task.status.is_active()) {
                    drop(api.cancel_prompt(&s.agent_id, &s.session_id));
                }
                // Otherwise the agent would offer it again as an earlier session.
                if !shared && !s.is_imported() {
                    drop(api.delete_agent_session(&s.agent_id, &s.session_id, &s.cwd, &s.launch));
                }
            }
            changes.merge(self.drop_permissions(&key));
            changes.merge(self.state.apply(Action::CloseSession { key: key.clone() }));
            let home = home.unwrap_or_default();
            if let Some(importing) = &mut self.importing {
                importing.deleted.push((home.clone(), key.clone()));
            }
            for file in self.saver.remove(home, &key) {
                self.delete_file(file, cx);
            }
        }
        self.commit(changes, cx);
    }

    // ---- talking ----

    /// Keeps what was being written for the next unused conversation.
    pub fn keep_unsent(&mut self, text: String, attachments: Vec<Attachment>) {
        self.unsent = Some((text, attachments));
    }

    pub fn take_unsent(&mut self) -> Option<(String, Vec<Attachment>)> {
        self.unsent.take()
    }

    /// Writes a pasted image into the conversation's folder; `None` without a backend.
    pub fn save_attachment(&self, key: &str, name: &str, bytes: Vec<u8>) -> Option<Reply<Result<String, String>>> {
        let folder = &self.state.session(key)?.cwd;
        Some(self.api.as_ref()?.save_attachment(folder, name, bytes))
    }

    /// Sends now, or queues while the agent is working.
    pub fn send(&mut self, key: &str, text: String, attachments: Vec<Attachment>, cx: &mut Context<Self>) {
        let Some(s) = self.state.session(key).filter(|s| self.api.is_some() && !Self::is_read_only(s)) else { return };
        if text.trim().is_empty() && attachments.is_empty() {
            return;
        }
        let (agent_id, session_id) = (s.agent_id.clone(), s.session_id.clone());
        let wait = s.busy || !s.attached || self.is_attaching(key);
        // The user answers in their own words.
        let mut changes = self.state.apply(Action::ElicitationDropLate { agent_id, session_id });
        changes.merge(if wait {
            self.queue(key, text, attachments)
        } else {
            self.start_turn(key, text, attachments, None, cx)
        });
        self.commit(changes, cx);
    }

    /// `brief_label` is set for a message the app wrote itself.
    fn start_turn(
        &mut self,
        key: &str,
        text: String,
        attachments: Vec<Attachment>,
        brief_label: Option<String>,
        cx: &mut Context<Self>,
    ) -> Changes {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key)) else { return Changes::default() };
        let files = attachments.iter().map(|a| a.path.clone()).collect();
        let reply = api.send_prompt(&s.agent_id, &s.session_id, &text, files);
        if let Some(parent) = &s.parent {
            api.task_note(&parent.task_id, &team::with_files(&text, &attachments));
        }
        let started = cx.background_executor().now();
        let key = key.to_owned();
        self.turns.insert(key.clone());
        self.user_cancelled.remove(&key);
        let message = Action::UserMessage { key: key.clone(), text, attachments, brief_label };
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
        self.turns.remove(key);
        let user_cancelled = self.user_cancelled.remove(key);
        let Some(s) = self.state.session(key) else { return self.commit(changes, cx) };
        let (agent, launch, is_lead) = (s.agent_id.clone(), s.launch.clone(), s.lead.is_some());
        let mut limited = false;
        let (outcome, notice) = match result {
            Ok(reply) => {
                let tokens = |field: &str| reply["usage"][field].as_u64();
                let stats = TurnStats {
                    duration_ms: took.as_millis() as u64,
                    input_tokens: tokens("inputTokens"),
                    output_tokens: tokens("outputTokens"),
                    cached_read_tokens: tokens("cachedReadTokens"),
                };
                changes.merge(self.state.apply(Action::TurnDone { key: key.into(), stats }));
                let stop_reason = reply["stopReason"].as_str().unwrap_or("end_turn");
                let notice = match stop_reason {
                    "end_turn" => None,
                    "cancelled" => Some(("중단됨".to_owned(), NoticeTone::Info)),
                    "refusal" => Some(("에이전트가 요청을 거절했어요".into(), NoticeTone::Error)),
                    other => Some((format!("종료: {other}"), NoticeTone::Info)),
                };
                (TurnOutcome::StopReason(stop_reason.to_owned()), notice)
            }
            Err(error) => {
                if error.auth_required {
                    let prompt = Some(prompt_for(agent.clone(), &launch, error.clone()));
                    changes.merge(self.state.apply(Action::AuthPrompt { prompt }));
                }
                limited = is_lead && is_limit_error(&error.message);
                let outcome = TurnOutcome::Error(error.message.clone());
                (outcome, Some((error.message, NoticeTone::Error)))
            }
        };
        if let Some((text, tone)) = notice {
            changes.merge(self.state.apply(Action::Notice { key: key.into(), text, tone }));
        }
        if limited {
            changes.merge(self.state.apply(Action::SessionLimited { key: key.into(), resets_at: None }));
        }
        let busy = self.is_task_turn(key);
        changes.merge(self.state.apply(Action::Busy { key: key.into(), busy }));
        changes.merge(self.send_queued(key, cx));
        self.commit(changes, cx);
        let notice = if limited {
            Some((NoticeKind::Limit, notify::LEAD_LIMIT_NOTICE.to_owned()))
        } else {
            notify::turn_notice(&outcome, user_cancelled).map(|body| (NoticeKind::Turn, body))
        };
        if let Some((kind, body)) = notice {
            cx.emit(StoreNotice { kind, key: key.to_owned(), agent_id: agent, body });
        }
    }

    /// Sends everything queued as one message, if the agent can take it now.
    fn send_queued(&mut self, key: &str, cx: &mut Context<Self>) -> Changes {
        let ready = |s: &&Session| s.attached && !s.busy && !self.is_attaching(key);
        if self.state.session(key).filter(ready).is_none() {
            return Changes::default();
        }
        let (queued, mut changes) = self.take_queued(key);
        if queued.is_empty() {
            return changes;
        }
        let texts: Vec<_> = queued.iter().map(|(text, _)| text.as_str()).filter(|text| !text.is_empty()).collect();
        let text = texts.join("\n\n");
        let attachments = queued.into_iter().flat_map(|(_, attachments)| attachments).collect();
        changes.merge(self.start_turn(key, text, attachments, None, cx));
        changes
    }

    /// Stops the running turn. Queued messages are sent once it ended.
    pub fn cancel(&mut self, key: &str, cx: &mut Context<Self>) {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key).filter(|s| s.busy)) else { return };
        self.user_cancelled.insert(key.to_owned());
        drop(api.cancel_prompt(&s.agent_id, &s.session_id));
        let mut changes = self.drop_permissions(key);
        // The backend stops a lead's tasks as well.
        for task in self.task_chats(key) {
            changes.merge(self.drop_permissions(&task));
        }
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
        if !std::mem::take(&mut self.ui_dirty) && self.ui_version > 0 && self.ui == ui {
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
            agent_mode: self.ui.agent_mode,
            team: self.ui.team.clone(),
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
                let data = cx.background_spawn(async move { copy.to_saved_value() }).await;
                let reply = this.update(cx, |this, _| {
                    let folder = home_of(&this.state, this.state.session(&key)?)?;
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
        cx.spawn(async move |this, cx| {
            if let Err(error) = reply.await {
                eprintln!("대화 파일을 지우지 못했어요: {error}");
            }
            this.update(cx, |this, _| this.saver.file_deleted(&key)).ok();
        })
        .detach();
    }

    /// Saves what is unsaved and stops the agents. Called once, when the app quits.
    pub fn shutdown(&mut self) {
        let Some(api) = self.api.take() else { return };
        let deadline = Instant::now() + QUIT_SAVE;
        let mut late = Changes::default();
        for (name, payload) in self.events.take().map(|events| events.drain()).unwrap_or_default() {
            if let Some(event) = BackendEvent::parse(&name, payload) {
                late.merge(self.state.apply_event(event));
            }
        }
        let unsaved = |s: &&Session| !s.draft && (late.sessions.contains_key(&s.key) || self.saver.is_unsaved(&s.key));
        let file = |s: &Session| Some((home_of(&self.state, s)?, s.key.clone(), s.to_saved_value()));
        let saves: Vec<_> = self.state.sessions.iter().filter(unsaved).filter_map(file).collect();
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

#[path = "store_import.rs"]
mod import;
#[path = "store_settings.rs"]
mod settings;
#[path = "store_team.rs"]
mod team;

use import::Importing;

#[cfg(test)]
#[path = "store_tests.rs"]
pub mod tests;
