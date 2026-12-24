//! Conversation state container, actions, incremental change tracking, and reducer logic.
//! Mirrors `src/store.ts` for single-chat behavior, mutating in place so streaming appends do not
//! clone or rebuild transcripts.

use crate::event::{AgentUpdate, BackendEvent};
use crate::team::{InboxItem, Lead, TaskInfo, TaskSession, Team};
use crate::types::{
    AccountUsage, AgentCommand, AgentInfo, AgentStatus, AgentStatusEntry, Attachment, AuthPrompt,
    AuthStatus, ChatItem, ConfigOption, ElicitationCloseReason, ElicitationRequest, IMPORTED_AT,
    Launch, NoticeTone, PermissionRequest, PlanEntry, Profile, QueuedMessage, QuotaEntry, Session,
    SessionLimit, SessionModes, SessionUsage, ToolCallContent, ToolLocation, TurnStats,
    account_key, now_ms, profile_of, session_key, value_as_u64,
};
use crate::usage::{account_limit, quotas_from_update};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

const MAX_LOG_LINES: usize = 500;
const EARLY_PER_SESSION: usize = 50;
const EARLY_SESSIONS: usize = 20;

static RUN_SEQ: AtomicU64 = AtomicU64::new(0);

/// Which transcript items changed inside a session during an action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ItemChange {
    #[default]
    None,
    /// Single item at index `usize` mutated in place.
    One(usize),
    /// Items from index `usize` onward changed (e.g. appended or multiple items updated).
    From(usize),
}

impl ItemChange {
    /// Combine two item change markers into the minimal covering change.
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::None, x) | (x, Self::None) => x,
            (Self::One(a), Self::One(b)) if a == b => Self::One(a),
            (Self::One(a), Self::One(b)) => Self::From(a.min(b)),
            (Self::From(a), Self::One(b))
            | (Self::One(b), Self::From(a))
            | (Self::From(a), Self::From(b)) => Self::From(a.min(b)),
        }
    }
}

/// Summary of what changed within one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionChange {
    pub meta: bool,
    pub items: ItemChange,
}

impl SessionChange {
    /// True when neither metadata nor items changed.
    pub fn is_empty(&self) -> bool {
        !self.meta && self.items == ItemChange::None
    }

    /// Merge another change record for the same session into `self`.
    pub fn merge(&mut self, other: Self) {
        self.meta |= other.meta;
        self.items = self.items.merge(other.items);
    }
}

/// Fine-grained invalidation report returned by [`AppState::apply`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Changes {
    pub sessions: BTreeMap<String, SessionChange>,
    pub session_list_changed: bool,
    pub active_changed: bool,
    pub workspaces_changed: bool,
    pub agents_changed: bool,
    pub account_usage_changed: bool,
    pub permissions_changed: bool,
    pub elicitations_changed: bool,
    pub auth_prompt_changed: bool,
    pub teams_changed: bool,
    /// How many lines the log of each agent gained. Old lines may have been dropped for them.
    pub logs: BTreeMap<String, usize>,
}

impl Changes {
    /// True when no tracked part of state changed.
    pub fn is_empty(&self) -> bool {
        self.logs.is_empty() && !self.beyond_logs()
    }

    /// Whether anything besides the agents' logs changed.
    pub fn beyond_logs(&self) -> bool {
        self.sessions.values().any(|change| !change.is_empty())
            || self.session_list_changed
            || self.active_changed
            || self.workspaces_changed
            || self.agents_changed
            || self.account_usage_changed
            || self.permissions_changed
            || self.elicitations_changed
            || self.auth_prompt_changed
            || self.teams_changed
    }

    /// Merge another [`Changes`] report into `self`.
    pub fn merge(&mut self, other: Self) {
        for (key, change) in other.sessions {
            if !change.is_empty() {
                self.sessions.entry(key).or_default().merge(change);
            }
        }
        self.session_list_changed |= other.session_list_changed;
        self.active_changed |= other.active_changed;
        self.workspaces_changed |= other.workspaces_changed;
        self.agents_changed |= other.agents_changed;
        self.account_usage_changed |= other.account_usage_changed;
        self.permissions_changed |= other.permissions_changed;
        self.elicitations_changed |= other.elicitations_changed;
        self.auth_prompt_changed |= other.auth_prompt_changed;
        self.teams_changed |= other.teams_changed;
        for (agent_id, added) in other.logs {
            *self.logs.entry(agent_id).or_default() += added;
        }
    }

    pub(crate) fn session_meta(&mut self, key: &str) {
        self.sessions.entry(key.to_owned()).or_default().meta = true;
    }

    pub(crate) fn session_item(&mut self, key: &str, item: ItemChange) {
        if item != ItemChange::None {
            let entry = self.sessions.entry(key.to_owned()).or_default();
            entry.items = entry.items.merge(item);
        }
    }
}

/// Actions accepted by [`AppState::apply`] (mirrors single-chat variants in `src/store.ts`).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Agents {
        agents: Vec<AgentInfo>,
    },
    AgentStatus {
        agent_id: String,
        status: AgentStatus,
        message: Option<String>,
    },
    Log {
        agent_id: String,
        line: String,
    },
    WorkspaceAdd {
        path: String,
    },
    WorkspaceSelect {
        path: String,
    },
    WorkspaceRemove {
        path: String,
    },
    TurnDone {
        key: String,
        stats: TurnStats,
    },
    SessionCreated {
        agent_id: String,
        session_id: String,
        cwd: String,
        title: String,
        launch: Launch,
        config_options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
        /// Set when it opens in agent mode.
        lead: Option<Lead>,
    },
    Activate {
        key: Option<String>,
    },
    Restore {
        sessions: Vec<Session>,
        active_key: Option<String>,
    },
    ReloadSessions {
        sessions: Vec<Session>,
    },
    /// The files of these conversations were written by an import: they replace what is in memory,
    /// except for ones in use (attached, busy or a draft).
    Imported {
        sessions: Vec<Session>,
    },
    Attached {
        key: String,
        config_options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
    },
    Rekey {
        key: String,
        session_id: String,
        config_options: Vec<ConfigOption>,
        modes: Option<SessionModes>,
    },
    DropDrafts,
    CloseSession {
        key: String,
    },
    UserMessage {
        key: String,
        text: String,
        attachments: Vec<Attachment>,
        brief_label: Option<String>,
    },
    QueueMessage {
        key: String,
        id: String,
        text: String,
        attachments: Vec<Attachment>,
    },
    UnqueueMessage {
        key: String,
        id: String,
    },
    Busy {
        key: String,
        busy: bool,
    },
    Notice {
        key: String,
        text: String,
        tone: NoticeTone,
    },
    SessionLimited {
        key: String,
        resets_at: Option<u64>,
    },
    DismissLimited {
        key: String,
    },
    Update(AgentUpdate),
    /// Updates streamed since the last frame, oldest first.
    Updates {
        updates: Vec<AgentUpdate>,
    },
    Auth {
        agent_id: String,
        profile_id: String,
        status: Option<AuthStatus>,
    },
    AccountUsage {
        agent_id: String,
        profile_id: String,
        quotas: Vec<QuotaEntry>,
    },
    Profiles {
        profiles: Vec<Profile>,
    },
    Missing {
        paths: Vec<String>,
    },
    AttachFailed {
        key: String,
        error: String,
    },
    AttachRetry {
        key: String,
    },
    Archived {
        key: String,
    },
    ConfigOptions {
        key: String,
        config_options: Vec<ConfigOption>,
    },
    Mode {
        key: String,
        mode_id: String,
    },
    PermissionAdd {
        request: PermissionRequest,
    },
    PermissionRemove {
        key: String,
    },
    ElicitationAdd {
        request: ElicitationRequest,
    },
    ElicitationRemove {
        key: String,
    },
    ElicitationClosed {
        key: String,
        reason: ElicitationCloseReason,
    },
    /// The user sent a message themselves: their late questions are moot.
    ElicitationDropLate {
        agent_id: String,
        session_id: String,
    },
    AuthPrompt {
        prompt: Option<AuthPrompt>,
    },
    Teams {
        teams: Vec<Team>,
    },
    /// A running lead goes on with another team.
    LeadTeam {
        key: String,
        team_id: String,
    },
    /// The conversation was reattached with (`lead`) or without Baton's tools.
    ModeSwitched {
        key: String,
        lead: Option<Lead>,
        config_options: Vec<ConfigOption>,
        note: String,
    },
    Handoff {
        from_key: String,
        to_key: String,
        to_agent_name: String,
    },
    InboxDelivered {
        key: String,
        items: Vec<InboxItem>,
    },
    TaskUpdate {
        task: TaskInfo,
    },
    TaskSession(Box<TaskSession>),
    TaskBrief {
        task: TaskInfo,
        text: String,
        attachments: Vec<String>,
    },
}

/// Top-level conversation state mutated in place by [`AppState::apply`].
#[derive(Debug, Clone)]
pub struct AppState {
    pub agents: Vec<AgentInfo>,
    pub status: BTreeMap<String, AgentStatusEntry>,
    pub logs: BTreeMap<String, Vec<String>>,
    /// Folders the user has opened, in sidebar order.
    pub workspaces: Vec<String>,
    /// Workspace new chats start in.
    pub workspace: Option<String>,
    pub sessions: Vec<Session>,
    pub active_key: Option<String>,
    pub permissions: Vec<PermissionRequest>,
    /// Questions waiting for the user, including late ones the agent withdrew.
    pub elicitations: Vec<ElicitationRequest>,
    pub auth_prompt: Option<AuthPrompt>,
    /// Account-level limits, keyed by `account_key(agent, profile)`.
    pub account_usage: BTreeMap<String, AccountUsage>,
    /// Logged-in identity per account, keyed by `account_key(agent, profile)`.
    pub identities: BTreeMap<String, AuthStatus>,
    pub profiles: Vec<Profile>,
    /// Teams a lead can work with, built-in ones included.
    pub teams: Vec<Team>,
    /// Workspace / chat folders that no longer exist on disk.
    pub missing: Vec<String>,
    /// Updates held for sessions not yet registered (ordered oldest-first for FIFO eviction).
    early: Vec<(String, Vec<Value>)>,
    run_prefix: String,
    id_counter: u64,
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

fn make_run_prefix() -> String {
    const ALPHABET: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut n = now_ms() ^ seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    let mut chars = [b'0'; 6];
    for c in chars.iter_mut().rev() {
        *c = ALPHABET[(n % 36) as usize];
        n /= 36;
    }
    String::from_utf8(chars.to_vec()).unwrap_or_else(|_| "run000".to_owned())
}

impl AppState {
    /// Create an empty state with a fresh per-instance id prefix.
    pub fn new() -> Self {
        Self {
            agents: Vec::new(),
            status: BTreeMap::new(),
            logs: BTreeMap::new(),
            workspaces: Vec::new(),
            workspace: None,
            sessions: Vec::new(),
            active_key: None,
            permissions: Vec::new(),
            elicitations: Vec::new(),
            auth_prompt: None,
            account_usage: BTreeMap::new(),
            identities: BTreeMap::new(),
            profiles: Vec::new(),
            teams: Vec::new(),
            missing: Vec::new(),
            early: Vec::new(),
            run_prefix: make_run_prefix(),
            id_counter: 0,
        }
    }

    /// Look up a session by key.
    pub fn session(&self, key: &str) -> Option<&Session> {
        self.sessions.iter().find(|s| s.key == key)
    }

    /// Return buffered early updates for a session key that has not been registered yet.
    pub fn early_updates(&self, key: &str) -> Option<&[Value]> {
        self.early
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, list)| list.as_slice())
    }

    /// Number of unregistered session keys currently holding buffered early updates.
    pub fn early_session_count(&self) -> usize {
        self.early.len()
    }

    pub(crate) fn next_id(&mut self) -> String {
        self.id_counter += 1;
        format!("{}-{}", self.run_prefix, self.id_counter)
    }

    /// Apply a parsed [`BackendEvent`] (matches the `subscribe` handlers in `src/App.tsx`).
    pub fn apply_event(&mut self, event: BackendEvent) -> Changes {
        match event {
            BackendEvent::AcpUpdate(update) => self.apply(Action::Update(update)),
            BackendEvent::Permission(request) => self.apply(Action::PermissionAdd { request }),
            BackendEvent::Elicitation(request) => self.apply(Action::ElicitationAdd { request }),
            BackendEvent::ElicitationClosed { key, reason } => {
                let mut changes = self.apply(Action::ElicitationClosed {
                    key: key.clone(),
                    reason,
                });
                // A permission prompt the agent withdrew is reported the same way.
                changes.merge(self.apply(Action::PermissionRemove { key }));
                changes
            }
            BackendEvent::AgentStatus {
                agent_id,
                status,
                message,
            } => self.apply(Action::AgentStatus {
                agent_id,
                status,
                message,
            }),
            BackendEvent::AgentLog { agent_id, line } => {
                self.apply(Action::Log { agent_id, line })
            }
            BackendEvent::AgentAuth {
                agent_id,
                profile_id,
                auth_status,
            } => self.apply(Action::Auth {
                agent_id,
                profile_id,
                status: auth_status,
            }),
            BackendEvent::AccountUsage {
                agent_id,
                profile_id,
                quotas,
            } => self.apply(Action::AccountUsage {
                agent_id,
                profile_id,
                quotas,
            }),
            BackendEvent::TaskUpdate(task) => self.apply(Action::TaskUpdate { task: *task }),
            BackendEvent::TaskSession(event) => self.apply(Action::TaskSession(event)),
            BackendEvent::TaskBrief { task, text, attachments } => {
                self.apply(Action::TaskBrief { task: *task, text, attachments })
            }
            BackendEvent::InboxDelivered { key, items } => self.apply(Action::InboxDelivered { key, items }),
        }
    }

    /// Apply an [`Action`] in place and return the minimal [`Changes`] summary.
    pub fn apply(&mut self, action: Action) -> Changes {
        let mut changes = Changes::default();
        match action {
            Action::Agents { agents } => {
                self.agents = agents;
                changes.agents_changed = true;
            }
            Action::AgentStatus {
                agent_id,
                status,
                message,
            } => {
                self.status
                    .insert(agent_id, AgentStatusEntry { status, message });
                changes.agents_changed = true;
            }
            Action::Log { agent_id, line } => {
                *changes.logs.entry(agent_id.clone()).or_default() += 1;
                let lines = self.logs.entry(agent_id).or_default();
                lines.push(line);
                if lines.len() > MAX_LOG_LINES {
                    let drop_count = lines.len() - MAX_LOG_LINES;
                    lines.drain(..drop_count);
                }
            }
            Action::WorkspaceAdd { path } => {
                if !self.workspaces.contains(&path) {
                    self.workspaces.push(path.clone());
                }
                self.workspace = Some(path);
                changes.workspaces_changed = true;
            }
            Action::WorkspaceSelect { path } => {
                if self.workspace.as_deref() != Some(path.as_str()) {
                    self.workspace = Some(path);
                    changes.workspaces_changed = true;
                }
            }
            Action::WorkspaceRemove { path } => {
                let prev_ws_len = self.workspaces.len();
                self.workspaces.retain(|w| w != &path);
                let prev_sess_len = self.sessions.len();
                self.sessions.retain(|s| s.cwd != path || !s.draft);
                let new_workspace = if self.workspace.as_deref() == Some(path.as_str()) {
                    self.workspaces.first().cloned()
                } else {
                    self.workspace.clone()
                };
                let new_active = self.active_key.as_ref().and_then(|ak| {
                    let active = self.sessions.iter().find(|s| &s.key == ak)?;
                    (active.cwd != path).then(|| ak.clone())
                });
                if new_workspace != self.workspace || self.workspaces.len() != prev_ws_len {
                    self.workspace = new_workspace;
                    changes.workspaces_changed = true;
                }
                if self.sessions.len() != prev_sess_len {
                    changes.session_list_changed = true;
                }
                if new_active != self.active_key {
                    self.active_key = new_active;
                    changes.active_changed = true;
                }
            }
            Action::TurnDone { key, stats } => {
                let now = now_ms();
                if let Some(s) = self.session_mut(&key) {
                    s.limited = None;
                    s.last_turn = Some(stats);
                    s.updated_at = now;
                    changes.session_meta(&key);
                }
            }
            Action::SessionCreated {
                agent_id,
                session_id,
                cwd,
                title,
                launch,
                config_options,
                modes,
                lead,
            } => {
                let key = session_key(&agent_id, &session_id);
                let now = now_ms();
                let session = Session {
                    key: key.clone(),
                    agent_id,
                    session_id,
                    cwd: cwd.clone(),
                    title,
                    config_options,
                    modes,
                    created_at: now,
                    updated_at: now,
                    draft: true,
                    attached: true,
                    launch,
                    lead,
                    ..Session::default()
                };
                self.adopt(session);
                self.active_key = Some(key.clone());
                if self.workspace.as_deref() != Some(cwd.as_str()) {
                    self.workspace = Some(cwd);
                    changes.workspaces_changed = true;
                }
                if self.auth_prompt.take().is_some() {
                    changes.auth_prompt_changed = true;
                }
                changes.session_list_changed = true;
                changes.active_changed = true;
                changes.session_meta(&key);
            }
            Action::Activate { key } => {
                let home = key.as_deref().and_then(|k| {
                    let target = self.sessions.iter().find(|s| s.key == k)?;
                    match &target.parent {
                        Some(parent) => self.session(&parent.key).map(|lead| lead.cwd.clone()),
                        None => Some(target.cwd.clone()),
                    }
                });
                let prev_len = self.sessions.len();
                self.sessions
                    .retain(|s| !s.draft || key.as_deref() == Some(s.key.as_str()));
                if self.sessions.len() != prev_len {
                    changes.session_list_changed = true;
                }
                if self.active_key != key {
                    self.active_key = key;
                    changes.active_changed = true;
                }
                if let Some(cwd) = home
                    && self.workspace.as_deref() != Some(cwd.as_str())
                {
                    self.workspace = Some(cwd);
                    changes.workspaces_changed = true;
                }
            }
            Action::Restore {
                sessions,
                active_key,
            } => {
                let known: HashSet<String> = self.sessions.iter().map(|s| s.key.clone()).collect();
                let mut added: Vec<Session> = sessions
                    .into_iter()
                    .filter(|s| !known.contains(&s.key))
                    .collect();
                if !added.is_empty() {
                    added.append(&mut self.sessions);
                    self.sessions = added;
                    changes.session_list_changed = true;
                }
                if self.workspaces.is_empty() {
                    let mut rebuilt = Vec::new();
                    let mut seen = HashSet::new();
                    for s in &self.sessions {
                        if seen.insert(s.cwd.clone()) {
                            rebuilt.push(s.cwd.clone());
                        }
                    }
                    if !rebuilt.is_empty() {
                        self.workspaces = rebuilt;
                        changes.workspaces_changed = true;
                    }
                }
                let active = active_key.as_deref().and_then(|ak| {
                    self.sessions
                        .iter()
                        .find(|s| s.key == ak && self.workspaces.contains(&s.cwd))
                });
                let active_cwd = active.map(|s| s.cwd.clone());
                let active_found_key = active.map(|s| s.key.clone());
                if self.active_key.is_none() {
                    if let Some(found_key) = active_found_key {
                        self.active_key = Some(found_key);
                        changes.active_changed = true;
                    }
                    let next_ws = active_cwd
                        .or_else(|| self.workspace.clone())
                        .or_else(|| self.workspaces.first().cloned());
                    if next_ws != self.workspace {
                        self.workspace = next_ws;
                        changes.workspaces_changed = true;
                    }
                }
            }
            Action::ReloadSessions { sessions } => {
                let known: HashSet<String> = self.sessions.iter().map(|s| s.key.clone()).collect();
                let mut fresh_cwds: HashMap<String, String> = HashMap::new();
                let mut added = Vec::new();
                for s in sessions {
                    fresh_cwds.insert(s.key.clone(), s.cwd.clone());
                    if !known.contains(&s.key) {
                        added.push(s);
                    }
                }
                for s in &mut self.sessions {
                    if let Some(new_cwd) = fresh_cwds.get(&s.key)
                        && !s.busy
                        && new_cwd != &s.cwd
                    {
                        s.cwd = new_cwd.clone();
                        changes.session_meta(&s.key);
                    }
                }
                if !added.is_empty() {
                    added.append(&mut self.sessions);
                    self.sessions = added;
                    changes.session_list_changed = true;
                }
            }
            Action::Imported { sessions } => {
                let known: HashMap<String, usize> =
                    self.sessions.iter().enumerate().map(|(at, s)| (s.key.clone(), at)).collect();
                let mut added = Vec::new();
                for mut session in sessions {
                    let Some(&at) = known.get(&session.key) else {
                        added.push(session);
                        continue;
                    };
                    let old = &mut self.sessions[at];
                    if old.in_use() {
                        continue;
                    }
                    // Written here and not sent yet.
                    session.queued = std::mem::take(&mut old.queued);
                    changes.session_meta(&session.key);
                    changes.session_item(&session.key, ItemChange::From(0));
                    changes.session_list_changed = true;
                    *old = session;
                }
                if !added.is_empty() {
                    added.append(&mut self.sessions);
                    self.sessions = added;
                    changes.session_list_changed = true;
                }
            }
            Action::Attached {
                key,
                config_options,
                modes,
            } => {
                if let Some(s) = self.session_mut(&key) {
                    s.attached = true;
                    if !config_options.is_empty() {
                        s.config_options = config_options;
                    }
                    if modes.is_some() {
                        s.modes = modes;
                    }
                    changes.session_meta(&key);
                }
            }
            Action::Rekey {
                key,
                session_id,
                config_options,
                modes,
            } => {
                if let Some(s) = self.session_mut(&key) {
                    let new_key = session_key(&s.agent_id, &session_id);
                    if new_key != key {
                        // The agent's record of the new session isn't shared with another app.
                        s.extra.remove(IMPORTED_AT);
                    }
                    s.key = new_key.clone();
                    s.session_id = session_id;
                    s.attached = true;
                    s.config_options = config_options;
                    s.modes = modes;
                    changes.session_list_changed = true;
                    changes.session_meta(&new_key);
                    if self.active_key.as_deref() == Some(key.as_str()) {
                        self.active_key = Some(new_key);
                        changes.active_changed = true;
                    }
                }
            }
            Action::DropDrafts => {
                let prev_len = self.sessions.len();
                self.sessions.retain(|s| !s.draft);
                if self.sessions.len() != prev_len {
                    changes.session_list_changed = true;
                }
                if let Some(ak) = &self.active_key
                    && !self.sessions.iter().any(|s| &s.key == ak)
                {
                    self.active_key = None;
                    changes.active_changed = true;
                }
            }
            Action::CloseSession { key } => {
                let prev_len = self.sessions.len();
                self.sessions.retain(|s| s.key != key);
                if self.sessions.len() != prev_len {
                    changes.session_list_changed = true;
                }
                if self.active_key.as_deref() == Some(key.as_str()) {
                    self.active_key = None;
                    changes.active_changed = true;
                }
                let prev_el = self.elicitations.len();
                self.elicitations
                    .retain(|e| session_key(&e.agent_id, &e.session_id) != key);
                if self.elicitations.len() != prev_el {
                    changes.elicitations_changed = true;
                }
            }
            Action::UserMessage {
                key,
                text,
                attachments,
                brief_label,
            } => {
                let now = now_ms();
                if let Some(idx) = self.session_index(&key) {
                    let id = self.next_id();
                    let s = &mut self.sessions[idx];
                    if s.items.is_empty() && brief_label.is_none() {
                        let candidate = if !text.is_empty() {
                            text.as_str()
                        } else if let Some(first) = attachments.first() {
                            first.name.as_str()
                        } else {
                            s.title.as_str()
                        };
                        s.title = truncate_utf16(candidate, 40);
                    }
                    s.draft = false;
                    s.updated_at = now;
                    s.adopt_tasks(&id);
                    let item = match brief_label {
                        Some(label) => ChatItem::Brief {
                            id,
                            text,
                            label,
                            started_at: Some(now),
                            duration_ms: None,
                            attachments,
                            extra: Map::new(),
                        },
                        None => ChatItem::User {
                            id,
                            text,
                            started_at: Some(now),
                            duration_ms: None,
                            attachments,
                            tag: None,
                            extra: Map::new(),
                        },
                    };
                    let added_idx = s.items.len();
                    s.items.push(item);
                    changes.session_meta(&key);
                    changes.session_item(&key, ItemChange::From(added_idx));
                }
            }
            Action::QueueMessage {
                key,
                id,
                text,
                attachments,
            } => {
                if let Some(s) = self.session_mut(&key) {
                    s.queued.push(QueuedMessage {
                        id,
                        text,
                        attachments,
                    });
                    changes.session_meta(&key);
                }
            }
            Action::UnqueueMessage { key, id } => {
                if let Some(s) = self.session_mut(&key) {
                    let prev_len = s.queued.len();
                    s.queued.retain(|q| q.id != id);
                    if s.queued.len() != prev_len {
                        changes.session_meta(&key);
                    }
                }
            }
            Action::Busy { key, busy } => {
                let now = now_ms();
                if let Some(s) = self.session_mut(&key) {
                    s.busy = busy;
                    changes.session_meta(&key);
                    if !busy {
                        let stamped = stamp_turn_duration(&mut s.items, now);
                        changes.session_item(&key, stamped);
                    }
                }
            }
            Action::Notice { key, text, tone } => {
                if let Some(idx) = self.session_index(&key) {
                    let id = self.next_id();
                    let s = &mut self.sessions[idx];
                    let added_idx = s.items.len();
                    s.items.push(ChatItem::Notice {
                        id,
                        text,
                        tone,
                        link: None,
                        extra: Map::new(),
                    });
                    changes.session_item(&key, ItemChange::From(added_idx));
                }
            }
            Action::SessionLimited { key, resets_at } => {
                let now = now_ms();
                if let Some(idx) = self.session_index(&key) {
                    let account = {
                        let s = &self.sessions[idx];
                        account_key(&s.agent_id, profile_of(&s.launch))
                    };
                    let fallback =
                        account_limit(self.account_usage.get(&account), now).and_then(|l| l.resets_at);
                    self.sessions[idx].limited = Some(SessionLimit {
                        resets_at: resets_at.or(fallback),
                        dismissed: false,
                    });
                    changes.session_meta(&key);
                }
            }
            Action::DismissLimited { key } => {
                if let Some(s) = self.session_mut(&key) {
                    match &mut s.limited {
                        Some(lim) => lim.dismissed = true,
                        None => {
                            s.limited = Some(SessionLimit {
                                resets_at: None,
                                dismissed: true,
                            });
                        }
                    }
                    changes.session_meta(&key);
                }
            }
            Action::Update(u) => {
                self.apply_agent_update(u, &mut changes);
            }
            Action::Updates { updates } => {
                for u in updates {
                    self.apply_agent_update(u, &mut changes);
                }
            }
            Action::Auth {
                agent_id,
                profile_id,
                status,
            } => {
                let account = account_key(&agent_id, &profile_id);
                match status {
                    Some(st) => {
                        self.identities.insert(account, st);
                    }
                    None => {
                        self.identities.remove(&account);
                    }
                }
                changes.agents_changed = true;
            }
            Action::AccountUsage {
                agent_id,
                profile_id,
                quotas,
            } => {
                let account = account_key(&agent_id, &profile_id);
                let entries = quotas.into_iter().map(|q| (q.id.clone(), q)).collect();
                self.account_usage.insert(
                    account,
                    AccountUsage {
                        entries,
                        updated_at: now_ms(),
                    },
                );
                changes.account_usage_changed = true;
            }
            Action::Profiles { profiles } => {
                self.profiles = profiles;
                changes.agents_changed = true;
            }
            Action::Missing { paths } => {
                if let Some(ws) = &self.workspace
                    && paths.contains(ws)
                    && let Some(usable) = self.workspaces.iter().find(|w| !paths.contains(w))
                    && self.workspace.as_deref() != Some(usable.as_str())
                {
                    self.workspace = Some(usable.clone());
                    changes.workspaces_changed = true;
                }
                if self.missing != paths {
                    self.missing = paths;
                    changes.workspaces_changed = true;
                }
            }
            Action::AttachFailed { key, error } => {
                if let Some(s) = self.session_mut(&key) {
                    s.attach_error = Some(error);
                    changes.session_meta(&key);
                }
            }
            Action::AttachRetry { key } => {
                if let Some(s) = self.session_mut(&key) {
                    s.attach_error = None;
                    changes.session_meta(&key);
                }
            }
            Action::Archived { key } => {
                if let Some(s) = self.session_mut(&key) {
                    s.archived = true;
                    changes.session_meta(&key);
                }
            }
            Action::ConfigOptions {
                key,
                config_options,
            } => {
                if let Some(s) = self.session_mut(&key) {
                    s.config_options = config_options;
                    changes.session_meta(&key);
                }
            }
            Action::Mode { key, mode_id } => {
                if let Some(s) = self.session_mut(&key)
                    && let Some(modes) = &mut s.modes
                {
                    modes.current_mode_id = mode_id;
                    changes.session_meta(&key);
                }
            }
            Action::PermissionAdd { request } => {
                self.permissions.push(request);
                changes.permissions_changed = true;
            }
            Action::PermissionRemove { key } => {
                let prev_len = self.permissions.len();
                self.permissions.retain(|p| p.key != key);
                if self.permissions.len() != prev_len {
                    changes.permissions_changed = true;
                }
            }
            Action::ElicitationAdd { request } => {
                self.elicitations.push(request);
                changes.elicitations_changed = true;
            }
            Action::ElicitationRemove { key } => {
                let prev_len = self.elicitations.len();
                self.elicitations.retain(|e| e.key != key);
                if self.elicitations.len() != prev_len {
                    changes.elicitations_changed = true;
                }
            }
            Action::ElicitationClosed { key, reason } => {
                let mut changed = false;
                let mut i = 0;
                while i < self.elicitations.len() {
                    if self.elicitations[i].key != key {
                        i += 1;
                        continue;
                    }
                    changed = true;
                    let keep = reason == ElicitationCloseReason::Withdrawn
                        && is_async_question(&self.elicitations[i])
                        && has_late_questions(&self.elicitations[i]);
                    if keep {
                        self.elicitations[i].late = true;
                        i += 1;
                    } else {
                        self.elicitations.remove(i);
                    }
                }
                if changed {
                    changes.elicitations_changed = true;
                }
            }
            Action::ElicitationDropLate {
                agent_id,
                session_id,
            } => {
                let prev_len = self.elicitations.len();
                self.elicitations.retain(|e| {
                    !(e.late && e.agent_id == agent_id && e.session_id == session_id)
                });
                if self.elicitations.len() != prev_len {
                    changes.elicitations_changed = true;
                }
            }
            Action::AuthPrompt { prompt } => {
                if self.auth_prompt != prompt {
                    self.auth_prompt = prompt;
                    changes.auth_prompt_changed = true;
                }
            }
            Action::Teams { teams } => {
                if self.teams != teams {
                    self.teams = teams;
                    changes.teams_changed = true;
                }
            }
            Action::LeadTeam { key, team_id } => {
                if let Some(lead) = self.session_mut(&key).and_then(|s| s.lead.as_mut()) {
                    lead.team_id = team_id;
                    changes.session_meta(&key);
                }
            }
            Action::ModeSwitched { key, lead, config_options, note } => {
                self.apply_mode_switch(&key, lead, config_options, note, &mut changes);
            }
            Action::Handoff { from_key, to_key, to_agent_name } => {
                self.apply_handoff(&from_key, &to_key, &to_agent_name, &mut changes);
            }
            Action::InboxDelivered { key, items } => self.apply_delivered(&key, items, &mut changes),
            Action::TaskUpdate { task } => self.apply_task(task, &mut changes),
            Action::TaskSession(event) => self.apply_task_session(*event, &mut changes),
            Action::TaskBrief { task, text, attachments } => {
                self.apply_task_brief(&task, text, attachments, &mut changes);
            }
        }
        changes
    }

    fn session_index(&self, key: &str) -> Option<usize> {
        self.sessions.iter().position(|s| s.key == key)
    }

    pub(crate) fn session_mut(&mut self, key: &str) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.key == key)
    }

    fn hold_early(&mut self, key: String, update: Value) {
        if let Some((_, list)) = self.early.iter_mut().find(|(k, _)| k == &key) {
            list.push(update);
            if list.len() > EARLY_PER_SESSION {
                let drop_count = list.len() - EARLY_PER_SESSION;
                list.drain(..drop_count);
            }
            return;
        }
        self.early.push((key, vec![update]));
        if self.early.len() > EARLY_SESSIONS {
            let drop_count = self.early.len() - EARLY_SESSIONS;
            self.early.drain(..drop_count);
        }
    }

    pub(crate) fn adopt(&mut self, mut session: Session) {
        if let Some(pos) = self.early.iter().position(|(k, _)| k == &session.key) {
            let (_, pending) = self.early.remove(pos);
            let mut dummy = Changes::default();
            for u in pending {
                self.apply_update_to_session(&mut session, &u, &mut dummy);
            }
        }
        self.sessions.push(session);
    }

    fn apply_agent_update(&mut self, u: AgentUpdate, changes: &mut Changes) {
        let key = session_key(&u.agent_id, &u.session_id);
        let quotas = quotas_from_update(&u.update);
        if let Some(idx) = self.session_index(&key) {
            let mut session = std::mem::take(&mut self.sessions[idx]);
            self.apply_update_to_session(&mut session, &u.update, changes);
            self.sessions[idx] = session;
        } else {
            self.hold_early(key, u.update);
        }
        if !quotas.is_empty() {
            let account = account_key(&u.agent_id, &u.profile_id);
            let entry = self
                .account_usage
                .entry(account)
                .or_insert_with(|| AccountUsage {
                    entries: BTreeMap::new(),
                    updated_at: 0,
                });
            for q in quotas {
                entry.entries.insert(q.id.clone(), q);
            }
            entry.updated_at = now_ms();
            changes.account_usage_changed = true;
        }
    }

    fn apply_update_to_session(&mut self, s: &mut Session, u: &Value, changes: &mut Changes) {
        let Some(obj) = u.as_object() else {
            return;
        };
        let Some(kind) = obj.get("sessionUpdate").and_then(Value::as_str) else {
            return;
        };
        match kind {
            "user_message_chunk" => {
                // Live turns already show the user's message; ignore live chunks.
            }
            "agent_message_chunk" | "agent_thought_chunk" => {
                let is_assistant = kind == "agent_message_chunk";
                let chunk = content_chunk_text(obj.get("content"));
                let item_change = append_text(s, is_assistant, &chunk, || self.next_id());
                changes.session_item(&s.key, item_change);
            }
            "tool_call" | "tool_call_update" => {
                if let Some(item_change) = upsert_tool(s, obj, || self.next_id()) {
                    changes.session_item(&s.key, item_change);
                }
            }
            "plan" => {
                let entries = obj
                    .get("entries")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|e| match e.as_object() {
                                Some(m) => {
                                    let mut extra = m.clone();
                                    let content = extra
                                        .remove("content")
                                        .and_then(|v| v.as_str().map(ToOwned::to_owned))
                                        .unwrap_or_default();
                                    let priority = extra
                                        .remove("priority")
                                        .and_then(|v| v.as_str().map(ToOwned::to_owned));
                                    let status = extra
                                        .remove("status")
                                        .and_then(|v| v.as_str().map(ToOwned::to_owned))
                                        .unwrap_or_default();
                                    PlanEntry {
                                        content,
                                        priority,
                                        status,
                                        extra,
                                    }
                                }
                                None => PlanEntry::default(),
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let last_user = s
                    .items
                    .iter()
                    .rposition(|i| matches!(i, ChatItem::User { .. } | ChatItem::Brief { .. }));
                let start = last_user.map_or(0, |i| i + 1);
                if let Some(offset) = s.items[start..]
                    .iter()
                    .position(|i| matches!(i, ChatItem::Plan { .. }))
                {
                    let idx = start + offset;
                    if let ChatItem::Plan {
                        entries: existing, ..
                    } = &mut s.items[idx]
                    {
                        *existing = entries;
                        changes.session_item(&s.key, ItemChange::One(idx));
                    }
                } else {
                    let id = self.next_id();
                    let added_idx = s.items.len();
                    s.items.push(ChatItem::Plan {
                        id,
                        entries,
                        extra: Map::new(),
                    });
                    changes.session_item(&s.key, ItemChange::From(added_idx));
                }
            }
            "compaction_update" | "compaction_summary_chunk" => {
                let item_change = apply_compaction(s, kind, obj, || self.next_id());
                changes.session_item(&s.key, item_change);
            }
            "available_commands_update" => {
                let commands = obj
                    .get("availableCommands")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|c| {
                                let m = c.as_object()?;
                                let name = m.get("name").map(js_string).unwrap_or_default();
                                let description = m
                                    .get("description")
                                    .filter(|v| !v.is_null())
                                    .map(js_string)
                                    .unwrap_or_default();
                                let hint = m
                                    .get("input")
                                    .and_then(|i| i.get("hint"))
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned);
                                Some(AgentCommand {
                                    name,
                                    description,
                                    hint,
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                s.commands = Some(commands);
                changes.session_meta(&s.key);
            }
            "config_option_update" => {
                if let Some(arr) = obj.get("configOptions").and_then(Value::as_array) {
                    let options = arr
                        .iter()
                        .filter_map(|v| serde_json::from_value::<ConfigOption>(v.clone()).ok())
                        .collect();
                    s.config_options = options;
                    changes.session_meta(&s.key);
                }
            }
            "current_mode_update" => {
                if let Some(modes) = &mut s.modes
                    && let Some(mode_id) = obj.get("currentModeId").and_then(Value::as_str)
                {
                    modes.current_mode_id = mode_id.to_owned();
                    changes.session_meta(&s.key);
                }
            }
            "usage_update" => {
                let used = obj.get("used").and_then(value_as_u64).unwrap_or(0);
                let size = obj.get("size").and_then(value_as_u64).unwrap_or(0);
                let cost = match obj.get("cost") {
                    Some(Value::Null) | None => s.usage.as_ref().and_then(|u| u.cost.clone()),
                    Some(v) => serde_json::from_value(v.clone()).ok(),
                };
                s.usage = Some(SessionUsage { used, size, cost });
                changes.session_meta(&s.key);
            }
            "session_info_update" => {
                if let Some(title) = obj.get("title").and_then(Value::as_str)
                    && !title.is_empty()
                {
                    s.title = title.to_owned();
                    changes.session_meta(&s.key);
                }
            }
            "notice" => {
                let text = obj
                    .get("message")
                    .filter(|v| !v.is_null())
                    .or_else(|| obj.get("text").filter(|v| !v.is_null()))
                    .map(js_string)
                    .unwrap_or_else(|| u.to_string());
                let id = self.next_id();
                let added_idx = s.items.len();
                s.items.push(ChatItem::Notice {
                    id,
                    text,
                    tone: NoticeTone::Info,
                    link: None,
                    extra: Map::new(),
                });
                changes.session_item(&s.key, ItemChange::From(added_idx));
            }
            _ => {}
        }
    }
}

fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn content_chunk_text(content: Option<&Value>) -> String {
    let Some(c) = content.and_then(Value::as_object) else {
        return "\n[content]\n".to_owned();
    };
    let kind = c.get("type").and_then(Value::as_str);
    if kind == Some("text") {
        c.get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    } else {
        format!("\n[{}]\n", kind.unwrap_or("content"))
    }
}

fn append_text(
    s: &mut Session,
    is_assistant: bool,
    chunk: &str,
    next_id: impl FnOnce() -> String,
) -> ItemChange {
    let last_idx = s.items.len().checked_sub(1);
    if let (Some(idx), Some(last)) = (last_idx, s.items.last_mut()) {
        let matched_buf = match (is_assistant, last) {
            (true, ChatItem::Assistant { text, .. }) => Some(text),
            (false, ChatItem::Thought { text, .. }) => Some(text),
            _ => None,
        };
        if let Some(buf) = matched_buf {
            if chunk.is_empty() {
                return ItemChange::None;
            }
            buf.push_str(chunk);
            return ItemChange::One(idx);
        }
    }
    let id = next_id();
    let idx = s.items.len();
    let item = if is_assistant {
        ChatItem::Assistant {
            id,
            text: chunk.to_owned(),
            extra: Map::new(),
        }
    } else {
        ChatItem::Thought {
            id,
            text: chunk.to_owned(),
            extra: Map::new(),
        }
    };
    s.items.push(item);
    ItemChange::From(idx)
}

fn upsert_tool(
    s: &mut Session,
    obj: &Map<String, Value>,
    next_id: impl FnOnce() -> String,
) -> Option<ItemChange> {
    let tool_call_id = obj.get("toolCallId").and_then(Value::as_str)?;
    let existing_idx = s
        .items
        .iter()
        .position(|i| matches!(i, ChatItem::Tool { tool_call_id: id, .. } if id == tool_call_id));

    if let Some(idx) = existing_idx {
        if let ChatItem::Tool {
            title,
            tool_kind,
            status,
            content,
            locations,
            raw_input,
            extra,
            ..
        } = &mut s.items[idx]
        {
            apply_tool_patch(obj, title, tool_kind, status, content, locations, raw_input, extra);
        }
        return Some(ItemChange::One(idx));
    }

    let id = next_id();
    let mut title = "도구 실행".to_owned();
    let mut tool_kind = "other".to_owned();
    let mut status = "pending".to_owned();
    let mut content = Vec::new();
    let mut locations = Vec::new();
    let mut raw_input = None;
    let mut extra = Map::new();
    apply_tool_patch(
        obj,
        &mut title,
        &mut tool_kind,
        &mut status,
        &mut content,
        &mut locations,
        &mut raw_input,
        &mut extra,
    );
    let idx = s.items.len();
    s.items.push(ChatItem::Tool {
        id,
        tool_call_id: tool_call_id.to_owned(),
        title,
        tool_kind,
        status,
        content,
        locations,
        raw_input,
        extra,
    });
    Some(ItemChange::From(idx))
}

#[allow(clippy::too_many_arguments)]
fn apply_tool_patch(
    obj: &Map<String, Value>,
    title: &mut String,
    tool_kind: &mut String,
    status: &mut String,
    content: &mut Vec<ToolCallContent>,
    locations: &mut Vec<ToolLocation>,
    raw_input: &mut Option<Value>,
    extra: &mut Map<String, Value>,
) {
    for (k, v) in obj {
        if v.is_null() {
            continue;
        }
        match k.as_str() {
            "sessionUpdate" | "toolCallId" | "id" => {}
            "title" => {
                if let Some(s) = v.as_str() {
                    *title = s.to_owned();
                }
            }
            "kind" | "toolKind" => {
                if let Some(s) = v.as_str() {
                    *tool_kind = s.to_owned();
                }
            }
            "status" => {
                if let Some(s) = v.as_str() {
                    *status = s.to_owned();
                }
            }
            "content" => {
                if let Some(arr) = v.as_array() {
                    *content = arr
                        .iter()
                        .cloned()
                        .map(ToolCallContent::from_saved_value)
                        .collect();
                }
            }
            "locations" => {
                if let Some(arr) = v.as_array() {
                    *locations = arr
                        .iter()
                        .filter_map(|l| serde_json::from_value::<ToolLocation>(l.clone()).ok())
                        .collect();
                }
            }
            "rawInput" => {
                *raw_input = Some(v.clone());
            }
            other => {
                extra.insert(other.to_owned(), v.clone());
            }
        }
    }
}

fn blocks_text(blocks: Option<&Value>) -> String {
    let Some(arr) = blocks.and_then(Value::as_array) else {
        return String::new();
    };
    let mut out = String::new();
    for b in arr {
        if b.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = b.get("text").and_then(Value::as_str)
        {
            out.push_str(t);
        }
    }
    out
}

fn apply_compaction(
    s: &mut Session,
    update_kind: &str,
    obj: &Map<String, Value>,
    next_id: impl FnOnce() -> String,
) -> ItemChange {
    let compaction_id = obj
        .get("compactionId")
        .filter(|v| !v.is_null())
        .map(js_string)
        .unwrap_or_default();
    let existing_idx = s.items.iter().position(|i| {
        matches!(i, ChatItem::Compaction { compaction_id: cid, .. } if cid == &compaction_id)
    });

    if let Some(idx) = existing_idx {
        if let ChatItem::Compaction {
            status,
            summary,
            error,
            ..
        } = &mut s.items[idx]
        {
            patch_compaction(update_kind, obj, status, summary, error);
        }
        return ItemChange::One(idx);
    }

    let id = next_id();
    let mut status = "in_progress".to_owned();
    let mut summary = String::new();
    let mut error = None;
    patch_compaction(update_kind, obj, &mut status, &mut summary, &mut error);
    let idx = s.items.len();
    s.items.push(ChatItem::Compaction {
        id,
        compaction_id,
        status,
        summary,
        error,
        extra: Map::new(),
    });
    ItemChange::From(idx)
}

fn patch_compaction(
    update_kind: &str,
    obj: &Map<String, Value>,
    status: &mut String,
    summary: &mut String,
    error: &mut Option<String>,
) {
    if update_kind == "compaction_summary_chunk" {
        if let Some(c) = obj.get("content").and_then(Value::as_object)
            && c.get("type").and_then(Value::as_str) == Some("text")
            && let Some(t) = c.get("text").and_then(Value::as_str)
        {
            summary.push_str(t);
        }
    } else {
        if let Some(st) = obj.get("status").and_then(Value::as_str)
            && !st.is_empty()
        {
            *status = st.to_owned();
        }
        if obj.contains_key("summary") {
            *summary = blocks_text(obj.get("summary"));
        }
        if let Some(err) = obj.get("error") {
            *error = err.as_str().map(ToOwned::to_owned);
        }
    }
}

pub(crate) fn stamp_turn_duration(items: &mut [ChatItem], now: u64) -> ItemChange {
    let Some(idx) = items
        .iter()
        .rposition(|i| matches!(i, ChatItem::User { .. } | ChatItem::Brief { .. }))
    else {
        return ItemChange::None;
    };
    let changed = match &mut items[idx] {
        ChatItem::User {
            started_at: Some(started),
            duration_ms,
            ..
        }
        | ChatItem::Brief {
            started_at: Some(started),
            duration_ms,
            ..
        } if *started > 0 && duration_ms.is_none() => {
            *duration_ms = Some(now.saturating_sub(*started));
            true
        }
        _ => false,
    };
    if changed {
        ItemChange::One(idx)
    } else {
        ItemChange::None
    }
}

/// Truncate to at most `max_units` UTF-16 code units, matching JavaScript `String.prototype.slice`.
fn truncate_utf16(s: &str, max_units: usize) -> String {
    let mut units = 0usize;
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        let len = ch.len_utf16();
        if units + len > max_units {
            return s[..idx].to_owned();
        }
        units += len;
        end = idx + ch.len_utf8();
    }
    s[..end].to_owned()
}

/// Local path of a `file://` URI (Windows: `file:///C:/...` -> `C:/...`).
pub fn path_from_file_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = hex_digit(*bytes.get(i + 1)?)?;
            let lo = hex_digit(*bytes.get(i + 2)?)?;
            decoded.push((hi << 4) | lo);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).ok()?;
    let b = path.as_bytes();
    if b.len() >= 4 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' && b[3] == b'/' {
        Some(path[1..].to_owned())
    } else {
        Some(path)
    }
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Whether an elicitation is delivered asynchronously (Codex `meta.codex.delivery == "async"`).
pub fn is_async_question(request: &ElicitationRequest) -> bool {
    request
        .meta
        .as_ref()
        .and_then(|m| m.get("codex"))
        .and_then(|c| c.get("delivery"))
        .and_then(Value::as_str)
        == Some("async")
}

/// Whether an elicitation still has at least one non-secret question answerable via chat message.
/// Mirrors `lateQuestions(request).length > 0` in `src/components/questionForm.ts`.
pub fn has_late_questions(request: &ElicitationRequest) -> bool {
    let props = &request.requested_schema.properties;
    let mut companions: HashMap<String, String> = HashMap::new();
    for (name, raw) in props {
        let codex_meta = raw
            .get("_meta")
            .and_then(|m| m.get("codex"))
            .and_then(Value::as_object);
        if let Some(meta) = codex_meta
            && meta.get("role").and_then(Value::as_str) == Some("user_note")
            && let Some(qid) = meta.get("questionId").and_then(Value::as_str)
            && props.contains_key(qid)
        {
            companions.insert(qid.to_owned(), name.clone());
            continue;
        }
        if let Some(base) = claude_custom_base(name)
            && props.contains_key(base)
        {
            companions.insert(base.to_owned(), name.clone());
        }
    }
    let merged: HashSet<&str> = companions.values().map(String::as_str).collect();

    props.iter().any(|(field, raw)| {
        if merged.contains(field.as_str()) {
            return false;
        }
        let prop_secret = is_codex_secret(raw);
        let companion_secret = companions
            .get(field)
            .and_then(|c| props.get(c))
            .is_some_and(is_codex_secret);
        !(prop_secret || companion_secret)
    })
}

fn claude_custom_base(name: &str) -> Option<&str> {
    let rest = name.strip_prefix("question_")?.strip_suffix("_custom")?;
    if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
        Some(&name[..name.len() - "_custom".len()])
    } else {
        None
    }
}

fn is_codex_secret(prop: &Value) -> bool {
    prop.get("_meta")
        .and_then(|m| m.get("codex"))
        .and_then(|c| c.get("isSecret"))
        .and_then(Value::as_bool)
        == Some(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ElicitationSchema, attachment_of};
    use serde_json::json;

    fn created(session_id: &str) -> Action {
        Action::SessionCreated {
            lead: None,
            agent_id: "claude".to_owned(),
            session_id: session_id.to_owned(),
            cwd: "/work".to_owned(),
            title: "새 대화".to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
        }
    }

    fn update(session_id: &str, u: Value) -> Action {
        update_profile(session_id, "default", u)
    }

    fn update_profile(session_id: &str, profile_id: &str, u: Value) -> Action {
        Action::Update(AgentUpdate {
            agent_id: "claude".to_owned(),
            profile_id: profile_id.to_owned(),
            session_id: session_id.to_owned(),
            update: u,
        })
    }

    fn chunk(session_id: &str, text: &str) -> AgentUpdate {
        AgentUpdate {
            agent_id: "claude".to_owned(),
            profile_id: "default".to_owned(),
            session_id: session_id.to_owned(),
            update: json!({
                "sessionUpdate": "agent_message_chunk",
                "content": { "type": "text", "text": text }
            }),
        }
    }

    fn kinds(items: &[ChatItem]) -> Vec<&str> {
        items.iter().map(ChatItem::kind_name).collect()
    }

    #[test]
    fn early_updates_are_held_and_applied_on_create() {
        let mut state = AppState::new();
        let commands = json!({
            "sessionUpdate": "available_commands_update",
            "availableCommands": [{ "name": "compact", "description": "Compact" }]
        });
        state.apply(update("s1", commands));
        assert!(state.sessions.is_empty());
        assert_eq!(state.early_updates("claude:s1").map(<[Value]>::len), Some(1));

        state.apply(created("s1"));
        let s = state.session("claude:s1").unwrap();
        assert_eq!(
            s.commands,
            Some(vec![AgentCommand {
                name: "compact".to_owned(),
                description: "Compact".to_owned(),
                hint: None
            }])
        );
        assert!(state.early_updates("claude:s1").is_none());
    }

    /// The backend sends a new session's final options last, after any the agent reported while they were being set.
    #[test]
    fn the_last_early_options_win() {
        let model = |value: &str| {
            json!({ "sessionUpdate": "config_option_update", "configOptions": [
                { "id": "model", "name": "Model", "type": "select", "currentValue": value, "options": [] }
            ] })
        };
        let mut state = AppState::new();
        state.apply(update("s1", model("default")));
        state.apply(update("s1", model("haiku")));
        state.apply(created("s1"));
        let options = &state.session("claude:s1").unwrap().config_options;
        assert_eq!(options.len(), 1);
        assert_eq!(options[0].current_value, crate::ConfigValue::String("haiku".to_owned()));
    }

    #[test]
    fn early_updates_are_capped_per_session_and_across_sessions() {
        let mut state = AppState::new();
        for i in 0..60 {
            state.apply(update(
                "busy",
                json!({ "sessionUpdate": "notice", "text": i.to_string() }),
            ));
        }
        assert_eq!(state.early_updates("claude:busy").map(<[Value]>::len), Some(50));

        for i in 0..30 {
            state.apply(update(
                &format!("ghost{i}"),
                json!({ "sessionUpdate": "notice", "text": "x" }),
            ));
        }
        assert_eq!(state.early_session_count(), 20);
        assert!(state.early_updates("claude:ghost29").is_some());
        assert!(state.early_updates("claude:busy").is_none());
    }

    #[test]
    fn joins_text_chunks_and_keeps_tool_fields_that_updates_omit() {
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: "hello there, please read the file".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "think" } }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read a.rs", "kind": "read", "status": "pending" }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed", "title": null }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Hel" } }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "lo" } }),
        ));

        let s = state.session("claude:s1").unwrap();
        assert_eq!(s.title, "hello there, please read the file");
        assert!(!s.draft);
        assert_eq!(kinds(&s.items), vec!["user", "thought", "tool", "assistant"]);
        match &s.items[2] {
            ChatItem::Tool {
                title,
                tool_kind,
                status,
                ..
            } => {
                assert_eq!(title, "Read a.rs");
                assert_eq!(tool_kind, "read");
                assert_eq!(status, "completed");
            }
            other => panic!("expected tool, got {other:?}"),
        }
        assert_eq!(s.items[3].text(), Some("Hello"));

        state.apply(Action::Busy {
            key: "claude:s1".to_owned(),
            busy: true,
        });
        let c = state.apply(Action::Busy {
            key: "claude:s1".to_owned(),
            busy: false,
        });
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::One(0));
        match &state.session("claude:s1").unwrap().items[0] {
            ChatItem::User { duration_ms, .. } => assert!(duration_ms.is_some()),
            other => panic!("expected user, got {other:?}"),
        }
    }

    #[test]
    fn keeps_one_plan_per_turn() {
        let plan = |content: &str| {
            update(
                "s1",
                json!({ "sessionUpdate": "plan", "entries": [{ "content": content, "status": "pending" }] }),
            )
        };
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: "a".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(plan("one"));
        let c = state.apply(plan("two"));
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::One(1));
        assert_eq!(kinds(&state.session("claude:s1").unwrap().items), vec!["user", "plan"]);

        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: "b".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(plan("three"));
        assert_eq!(
            kinds(&state.session("claude:s1").unwrap().items),
            vec!["user", "plan", "user", "plan"]
        );
    }

    #[test]
    fn builds_single_compaction_marker_from_updates() {
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_update", "compactionId": "c1", "status": "in_progress" }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": "c1", "content": { "type": "text", "text": "Sum" } }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_summary_chunk", "compactionId": "c1", "content": { "type": "text", "text": "mary" } }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_update", "compactionId": "c1", "status": "completed" }),
        ));
        let items = &state.session("claude:s1").unwrap().items;
        assert_eq!(items.len(), 1);
        match &items[0] {
            ChatItem::Compaction {
                status, summary, ..
            } => {
                assert_eq!(status, "completed");
                assert_eq!(summary, "Summary");
            }
            other => panic!("expected compaction, got {other:?}"),
        }
    }

    #[test]
    fn records_account_limits_from_claude_rate_limit_report() {
        let mut state = AppState::new();
        state.apply(created("s1"));
        let c = state.apply(update_profile(
            "s1",
            "p1",
            json!({
                "sessionUpdate": "usage_update",
                "used": 1000,
                "size": 200000,
                "_meta": {
                    "_claude/rateLimit": {
                        "unifiedWindows": {
                            "five_hour": { "status": "allowed", "utilization": 0.25, "resetsAt": 1 }
                        }
                    }
                }
            }),
        ));
        assert!(c.account_usage_changed);
        assert_eq!(
            state.session("claude:s1").unwrap().usage,
            Some(SessionUsage {
                used: 1000,
                size: 200000,
                cost: None
            })
        );
        let q = &state.account_usage["claude/p1"].entries["claude:five_hour"];
        assert_eq!(q.status, crate::types::QuotaStatus::Ok);
        assert_eq!(q.utilization, Some(25.0));
        assert_eq!(q.resets_at, Some(1000));
    }

    #[test]
    fn attachment_of_detects_images_and_videos() {
        assert_eq!(
            attachment_of("/a/Shot 1.PNG"),
            Attachment {
                path: "/a/Shot 1.PNG".to_owned(),
                name: "Shot 1.PNG".to_owned(),
                image: true,
                video: None,
            }
        );
        assert_eq!(
            attachment_of("C:\\clips\\demo.mov"),
            Attachment {
                path: "C:\\clips\\demo.mov".to_owned(),
                name: "demo.mov".to_owned(),
                image: false,
                video: Some(true),
            }
        );
        assert_eq!(
            attachment_of("/a/notes.md"),
            Attachment {
                path: "/a/notes.md".to_owned(),
                name: "notes.md".to_owned(),
                image: false,
                video: None,
            }
        );
    }

    #[test]
    fn sending_attachments_names_empty_chat() {
        let shot = attachment_of("/w/.baton/attachments/1-pasted.png");
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: String::new(),
            attachments: vec![shot.clone()],
            brief_label: None,
        });
        let s = state.session("claude:s1").unwrap();
        assert_eq!(s.title, "1-pasted.png");
        match &s.items[0] {
            ChatItem::User {
                text, attachments, ..
            } => {
                assert_eq!(text, "");
                assert_eq!(attachments, &[shot]);
            }
            other => panic!("expected user, got {other:?}"),
        }
    }

    #[test]
    fn account_usage_report_replaces_entries() {
        let entry = |id: &str| QuotaEntry {
            id: id.to_owned(),
            label: id.to_owned(),
            status: crate::types::QuotaStatus::Ok,
            utilization: None,
            resets_at: None,
            detail: None,
        };
        let mut state = AppState::new();
        state.apply(Action::AccountUsage {
            agent_id: "antigravity".to_owned(),
            profile_id: "default".to_owned(),
            quotas: vec![entry("a"), entry("b")],
        });
        state.apply(Action::AccountUsage {
            agent_id: "antigravity".to_owned(),
            profile_id: "default".to_owned(),
            quotas: vec![entry("c")],
        });
        let keys: Vec<&String> = state.account_usage["antigravity/default"]
            .entries
            .keys()
            .collect();
        assert_eq!(keys, vec!["c"]);
    }

    #[test]
    fn workspaces_remove_and_missing() {
        let mut state = AppState::new();
        state.apply(Action::WorkspaceAdd {
            path: "/a".to_owned(),
        });
        state.apply(Action::WorkspaceAdd {
            path: "/b".to_owned(),
        });
        state.apply(Action::SessionCreated {
            lead: None,
            agent_id: "claude".to_owned(),
            session_id: "used".to_owned(),
            cwd: "/a".to_owned(),
            title: "새 대화".to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
        });
        state.apply(Action::UserMessage {
            key: "claude:used".to_owned(),
            text: "hi".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(Action::SessionCreated {
            lead: None,
            agent_id: "claude".to_owned(),
            session_id: "draft".to_owned(),
            cwd: "/a".to_owned(),
            title: "새 대화".to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
        });
        state.apply(Action::WorkspaceRemove {
            path: "/a".to_owned(),
        });
        assert_eq!(state.workspaces, vec!["/b"]);
        assert_eq!(state.workspace.as_deref(), Some("/b"));
        assert_eq!(
            state
                .sessions
                .iter()
                .map(|s| s.session_id.as_str())
                .collect::<Vec<_>>(),
            vec!["used"]
        );
        assert_eq!(state.active_key, None);

        let mut s2 = AppState::new();
        s2.apply(Action::WorkspaceAdd {
            path: "/gone".to_owned(),
        });
        s2.apply(Action::WorkspaceAdd {
            path: "/here".to_owned(),
        });
        s2.apply(Action::WorkspaceSelect {
            path: "/gone".to_owned(),
        });
        s2.apply(Action::Missing {
            paths: vec!["/gone".to_owned()],
        });
        assert_eq!(s2.workspace.as_deref(), Some("/here"));
        assert_eq!(s2.missing, vec!["/gone"]);
    }

    #[test]
    fn queued_messages_append_and_remove_by_id() {
        let file = attachment_of("/work/spec.md");
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(Action::QueueMessage {
            key: "claude:s1".to_owned(),
            id: "q1".to_owned(),
            text: "first".to_owned(),
            attachments: Vec::new(),
        });
        state.apply(Action::QueueMessage {
            key: "claude:s1".to_owned(),
            id: "q2".to_owned(),
            text: "second".to_owned(),
            attachments: vec![file.clone()],
        });
        assert_eq!(state.session("claude:s1").unwrap().queued.len(), 2);

        state.apply(Action::UnqueueMessage {
            key: "claude:s1".to_owned(),
            id: "q1".to_owned(),
        });
        assert_eq!(
            state.session("claude:s1").unwrap().queued,
            vec![QueuedMessage {
                id: "q2".to_owned(),
                text: "second".to_owned(),
                attachments: vec![file.clone()]
            }]
        );
        let c = state.apply(Action::UnqueueMessage {
            key: "claude:s1".to_owned(),
            id: "missing".to_owned(),
        });
        assert!(c.is_empty());
    }

    #[test]
    fn elicitations_add_remove_withdrawn_late_and_close_session() {
        let ask = |key: &str, delivery: Option<&str>, secret: bool, session_id: &str| {
            let mut meta = Map::new();
            if let Some(d) = delivery {
                meta.insert("codex".to_owned(), json!({ "delivery": d }));
            }
            let mut properties = Map::new();
            let prop = if secret {
                json!({ "type": "string", "_meta": { "codex": { "isSecret": true } } })
            } else {
                json!({ "type": "string" })
            };
            properties.insert("q".to_owned(), prop);
            Action::ElicitationAdd {
                request: ElicitationRequest {
                    key: key.to_owned(),
                    agent_id: "claude".to_owned(),
                    session_id: session_id.to_owned(),
                    tool_call_id: None,
                    message: String::new(),
                    requested_schema: ElicitationSchema {
                        properties,
                        ..Default::default()
                    },
                    meta: (!meta.is_empty()).then_some(meta),
                    late: false,
                },
            }
        };
        let keys = |s: &AppState| -> Vec<String> {
            s.elicitations
                .iter()
                .map(|e| {
                    if e.late {
                        format!("{} late", e.key)
                    } else {
                        e.key.clone()
                    }
                })
                .collect()
        };

        let mut s = AppState::new();
        s.apply(ask("a", None, false, "s"));
        s.apply(ask("b", None, false, "s"));
        s.apply(Action::ElicitationRemove {
            key: "a".to_owned(),
        });
        assert_eq!(keys(&s), vec!["b"]);

        let mut s = AppState::new();
        s.apply(ask("sync", None, false, "s"));
        s.apply(ask("async", Some("async"), false, "s"));
        s.apply(ask("secret", Some("async"), true, "s"));
        s.apply(ask("stopped", Some("async"), false, "s"));
        s.apply(Action::ElicitationClosed {
            key: "sync".to_owned(),
            reason: ElicitationCloseReason::Withdrawn,
        });
        s.apply(Action::ElicitationClosed {
            key: "async".to_owned(),
            reason: ElicitationCloseReason::Withdrawn,
        });
        s.apply(Action::ElicitationClosed {
            key: "secret".to_owned(),
            reason: ElicitationCloseReason::Withdrawn,
        });
        s.apply(Action::ElicitationClosed {
            key: "stopped".to_owned(),
            reason: ElicitationCloseReason::Cancelled,
        });
        assert_eq!(keys(&s), vec!["async late"]);

        let mut s = AppState::new();
        s.apply(created("s"));
        s.apply(ask("a", Some("async"), false, "s"));
        s.apply(ask("other", Some("async"), false, "t"));
        s.apply(ask("live", None, false, "s"));
        s.apply(Action::ElicitationClosed {
            key: "a".to_owned(),
            reason: ElicitationCloseReason::Withdrawn,
        });
        s.apply(Action::ElicitationClosed {
            key: "other".to_owned(),
            reason: ElicitationCloseReason::Withdrawn,
        });
        s.apply(Action::UserMessage {
            key: "claude:s".to_owned(),
            text: "queued".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        assert_eq!(keys(&s), vec!["a late", "other late", "live"]);
        s.apply(Action::ElicitationDropLate {
            agent_id: "claude".to_owned(),
            session_id: "s".to_owned(),
        });
        assert_eq!(keys(&s), vec!["other late", "live"]);

        let mut s = AppState::new();
        s.apply(created("s"));
        s.apply(ask("a", None, false, "s"));
        s.apply(Action::CloseSession {
            key: "claude:s".to_owned(),
        });
        assert!(s.elicitations.is_empty());

        // BackendEvent::ElicitationClosed also removes matching permissions.
        let mut s = AppState::new();
        s.apply(ask("p1", None, false, "s"));
        s.apply(Action::PermissionAdd {
            request: PermissionRequest {
                key: "p1".to_owned(),
                agent_id: "claude".to_owned(),
                session_id: "s".to_owned(),
                tool_call: None,
                options: Vec::new(),
            },
        });
        let c = s.apply_event(BackendEvent::ElicitationClosed {
            key: "p1".to_owned(),
            reason: ElicitationCloseReason::Cancelled,
        });
        assert!(c.elicitations_changed);
        assert!(c.permissions_changed);
        assert!(s.elicitations.is_empty());
        assert!(s.permissions.is_empty());
    }

    #[test]
    fn batched_updates_order_precise_changes_and_noop() {
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(created("s2"));
        state.apply(Action::Updates {
            updates: vec![
                chunk("s1", "a"),
                chunk("s2", "x"),
                chunk("s1", "b"),
                chunk("later", "early"),
            ],
        });
        assert_eq!(state.session("claude:s1").unwrap().items[0].text(), Some("ab"));
        assert_eq!(state.session("claude:s2").unwrap().items[0].text(), Some("x"));
        assert_eq!(
            state.early_updates("claude:later").map(<[Value]>::len),
            Some(1)
        );

        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(created("s2"));
        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: "hi".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "read" }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "title": "edit" }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_update", "compactionId": "c", "status": "in_progress" }),
        ));
        state.apply(Action::Updates {
            updates: vec![chunk("s1", "a")],
        });
        assert_eq!(state.session("claude:s1").unwrap().items.len(), 5);

        let c = state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "b" } }),
        ));
        assert_eq!(c.sessions.len(), 1);
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::One(4));

        let c = state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed" }),
        ));
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::One(1));

        let c = state.apply(update(
            "s1",
            json!({ "sessionUpdate": "compaction_update", "compactionId": "c", "status": "completed" }),
        ));
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::One(3));

        let c = state.apply(update(
            "s1",
            json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 }),
        ));
        assert_eq!(c.sessions["claude:s1"].items, ItemChange::None);
        assert!(c.sessions["claude:s1"].meta);

        let noop1 = state.apply(update(
            "s1",
            json!({ "sessionUpdate": "user_message_chunk", "content": { "type": "text", "text": "x" } }),
        ));
        assert!(noop1.is_empty());
        let noop2 = state.apply(Action::Updates {
            updates: Vec::new(),
        });
        assert!(noop2.is_empty());
    }

    #[test]
    fn single_chat_lifecycle_actions() {
        let mut state = AppState::new();
        let saved = Session::from_saved_value(json!({
            "key": "claude:old",
            "agentId": "claude",
            "sessionId": "old",
            "cwd": "/repo",
            "title": "Old",
            "createdAt": 100
        }))
        .unwrap();
        state.apply(Action::Restore {
            sessions: vec![saved],
            active_key: Some("claude:old".to_owned()),
        });
        assert_eq!(state.workspaces, vec!["/repo"]);
        assert_eq!(state.active_key.as_deref(), Some("claude:old"));

        state.apply(Action::AttachFailed {
            key: "claude:old".to_owned(),
            error: "boom".to_owned(),
        });
        assert_eq!(
            state.session("claude:old").unwrap().attach_error.as_deref(),
            Some("boom")
        );
        state.apply(Action::AttachRetry {
            key: "claude:old".to_owned(),
        });
        assert_eq!(state.session("claude:old").unwrap().attach_error, None);

        let modes = SessionModes {
            current_mode_id: "default".to_owned(),
            available_modes: Vec::new(),
        };
        state.apply(Action::Attached {
            key: "claude:old".to_owned(),
            config_options: Vec::new(),
            modes: Some(modes.clone()),
        });
        assert!(state.session("claude:old").unwrap().attached);

        state.apply(Action::Mode {
            key: "claude:old".to_owned(),
            mode_id: "plan".to_owned(),
        });
        assert_eq!(
            state
                .session("claude:old")
                .unwrap()
                .modes
                .as_ref()
                .unwrap()
                .current_mode_id,
            "plan"
        );

        state.apply(Action::Rekey {
            key: "claude:old".to_owned(),
            session_id: "new".to_owned(),
            config_options: Vec::new(),
            modes: Some(modes),
        });
        assert!(state.session("claude:old").is_none());
        assert_eq!(state.active_key.as_deref(), Some("claude:new"));

        let moved = Session::from_saved_value(json!({
            "key": "claude:new",
            "agentId": "claude",
            "sessionId": "new",
            "cwd": "/repo-moved",
            "createdAt": 100
        }))
        .unwrap();
        state.apply(Action::ReloadSessions {
            sessions: vec![moved],
        });
        assert_eq!(state.session("claude:new").unwrap().cwd, "/repo-moved");

        state.apply(Action::SessionLimited {
            key: "claude:new".to_owned(),
            resets_at: Some(9_999),
        });
        assert_eq!(
            state.session("claude:new").unwrap().limited,
            Some(SessionLimit {
                resets_at: Some(9_999),
                dismissed: false
            })
        );
        state.apply(Action::DismissLimited {
            key: "claude:new".to_owned(),
        });
        assert!(state.session("claude:new").unwrap().limited.unwrap().dismissed);

        state.apply(Action::TurnDone {
            key: "claude:new".to_owned(),
            stats: TurnStats {
                duration_ms: 420,
                input_tokens: Some(10),
                output_tokens: Some(20),
                cached_read_tokens: None,
            },
        });
        assert_eq!(state.session("claude:new").unwrap().limited, None);
        assert_eq!(
            state
                .session("claude:new")
                .unwrap()
                .last_turn
                .as_ref()
                .unwrap()
                .duration_ms,
            420
        );

        // Log lines are capped at 500, and every one is reported.
        let mut changes = Changes::default();
        for i in 0..520 {
            changes.merge(state.apply(Action::Log {
                agent_id: "claude".to_owned(),
                line: format!("line-{i}"),
            }));
        }
        assert_eq!(changes.logs, BTreeMap::from([("claude".to_owned(), 520)]));
        assert!(!changes.is_empty() && !changes.beyond_logs());
        assert_eq!(state.logs["claude"].len(), 500);
        assert_eq!(state.logs["claude"][0], "line-20");

        // Korean titles truncate safely on UTF-16 code units without panicking.
        state.apply(created("ko"));
        state.apply(Action::UserMessage {
            key: "claude:ko".to_owned(),
            text: "가".repeat(50),
            attachments: Vec::new(),
            brief_label: None,
        });
        assert_eq!(state.session("claude:ko").unwrap().title.chars().count(), 40);

        // Activating a child chat selects its parent's workspace and drops unused drafts.
        state.apply(created("unused"));
        let child = Session::from_saved_value(json!({
            "key": "dsh:sub",
            "agentId": "dsh",
            "sessionId": "sub",
            "cwd": "/worktrees/sub",
            "parent": { "key": "claude:new", "taskId": "t1" },
            "createdAt": 200
        }))
        .unwrap();
        state.apply(Action::Restore {
            sessions: vec![child],
            active_key: None,
        });
        state.apply(Action::Activate {
            key: Some("dsh:sub".to_owned()),
        });
        assert_eq!(state.active_key.as_deref(), Some("dsh:sub"));
        assert_eq!(state.workspace.as_deref(), Some("/repo-moved"));
        assert!(state.session("claude:unused").is_none());
    }

    #[test]
    fn streaming_10000_chunks_mutates_only_last_item_in_place() {
        let mut state = AppState::new();
        state.apply(created("s1"));
        state.apply(Action::UserMessage {
            key: "claude:s1".to_owned(),
            text: "Explain Rust ownership".to_owned(),
            attachments: Vec::new(),
            brief_label: None,
        });
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_thought_chunk", "content": { "type": "text", "text": "thinking..." } }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Read lib.rs", "kind": "read", "status": "completed" }),
        ));
        state.apply(update(
            "s1",
            json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "Start:" } }),
        ));

        let s = state.session("claude:s1").unwrap();
        let last_idx = s.items.len() - 1;
        let vec_ptr = s.items.as_ptr();
        let user_ptr = s.items[0].text().unwrap().as_ptr();
        let thought_ptr = s.items[1].text().unwrap().as_ptr();
        let tool_title_ptr = match &s.items[2] {
            ChatItem::Tool { title, .. } => title.as_ptr(),
            _ => unreachable!(),
        };
        let user_clone = s.items[0].clone();
        let thought_clone = s.items[1].clone();
        let tool_clone = s.items[2].clone();

        let mut expected = String::from("Start:");
        for i in 0..10_000 {
            let piece = if i % 2 == 0 { "ab" } else { "가" };
            expected.push_str(piece);
            let changes = state.apply(Action::Update(chunk("s1", piece)));
            assert_eq!(changes.sessions.len(), 1);
            assert!(!changes.session_list_changed);
            assert!(!changes.active_changed);
            let sc = changes.sessions["claude:s1"];
            assert!(!sc.meta);
            assert_eq!(sc.items, ItemChange::One(last_idx));
        }

        let s = state.session("claude:s1").unwrap();
        assert_eq!(s.items.as_ptr(), vec_ptr);
        assert_eq!(s.items[0].text().unwrap().as_ptr(), user_ptr);
        assert_eq!(s.items[1].text().unwrap().as_ptr(), thought_ptr);
        match &s.items[2] {
            ChatItem::Tool { title, .. } => assert_eq!(title.as_ptr(), tool_title_ptr),
            _ => unreachable!(),
        }
        assert_eq!(s.items[0], user_clone);
        assert_eq!(s.items[1], thought_clone);
        assert_eq!(s.items[2], tool_clone);
        assert_eq!(s.items[last_idx].text(), Some(expected.as_str()));
    }

    fn saved(session_id: &str, text: &str, updated_at: u64) -> Session {
        Session::from_saved_value(json!({
            "key": format!("claude:{session_id}"), "agentId": "claude", "sessionId": session_id, "cwd": "/work",
            "updatedAt": updated_at, "importedAt": updated_at,
            "items": [{ "kind": "user", "id": "u", "text": text }],
        }))
        .unwrap()
    }

    #[test]
    fn imported_files_replace_conversations_that_are_not_in_use() {
        let names = ["idle", "attached", "busy", "draft"];
        let mut state = AppState::new();
        state.apply(Action::Restore {
            sessions: names.iter().map(|name| saved(name, "old", 1)).collect(),
            active_key: None,
        });
        state.session_mut("claude:attached").unwrap().attached = true;
        state.session_mut("claude:busy").unwrap().busy = true;
        state.session_mut("claude:draft").unwrap().draft = true;
        state.apply(Action::QueueMessage {
            key: "claude:idle".into(),
            id: "q".into(),
            text: "unsent".into(),
            attachments: vec![],
        });

        let files = names.iter().chain(&["new"]).map(|name| saved(name, "new", 2)).collect();
        let changes = state.apply(Action::Imported { sessions: files });
        let text = |name: &str| state.session(&format!("claude:{name}")).unwrap().items[0].text().unwrap().to_owned();
        assert_eq!(
            ["idle", "attached", "busy", "draft", "new"].map(text),
            ["new", "old", "old", "old", "new"]
        );
        assert_eq!(state.session("claude:idle").unwrap().queued.len(), 1);
        assert_eq!(state.sessions.len(), 5);
        assert!(changes.session_list_changed);
        let replaced = SessionChange { meta: true, items: ItemChange::From(0) };
        assert_eq!(changes.sessions, BTreeMap::from([("claude:idle".to_owned(), replaced)]));
    }

    #[test]
    fn opening_an_imported_chat_leaves_its_dates_alone() {
        let mut state = AppState::new();
        let key = "claude:a".to_owned();
        state.apply(Action::Restore { sessions: vec![saved("a", "hello", 5)], active_key: None });
        state.apply(Action::Activate { key: Some(key.clone()) });
        state.apply(Action::Attached { key: key.clone(), config_options: vec![], modes: None });
        // What agents report right after a session was resumed.
        for u in [
            json!({ "sessionUpdate": "available_commands_update", "availableCommands": [{ "name": "init" }] }),
            json!({ "sessionUpdate": "current_mode_update", "currentModeId": "plan" }),
            json!({ "sessionUpdate": "config_option_update", "configOptions": [] }),
            json!({ "sessionUpdate": "usage_update", "used": 1, "size": 2 }),
            json!({ "sessionUpdate": "session_info_update", "title": "제목" }),
        ] {
            state.apply(update("a", u));
        }
        let written = state.session(&key).unwrap().to_saved_value();
        assert_eq!((&written["updatedAt"], &written["importedAt"]), (&json!(5), &json!(5)));
    }

    #[test]
    fn a_new_agent_session_is_not_an_imported_one() {
        let mut state = AppState::new();
        state.apply(Action::Restore { sessions: vec![saved("a", "hello", 5)], active_key: None });
        assert!(state.session("claude:a").unwrap().is_imported());
        state.apply(Action::Rekey {
            key: "claude:a".into(),
            session_id: "b".into(),
            config_options: vec![],
            modes: None,
        });
        assert!(!state.session("claude:b").unwrap().is_imported());
    }

    #[test]
    fn decodes_file_uris() {
        assert_eq!(
            path_from_file_uri("file:///Users/me/My%20Shot.png"),
            Some("/Users/me/My Shot.png".to_owned())
        );
        assert_eq!(
            path_from_file_uri("file:///C:/work/notes.md"),
            Some("C:/work/notes.md".to_owned())
        );
        assert_eq!(path_from_file_uri("https://example.com/a.png"), None);
        assert_eq!(path_from_file_uri("file:///%ZZ"), None);
    }
}
