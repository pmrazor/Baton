//! Agent mode: teams, the tasks a lead hands out, and how task events change the state.
//! Mirrors `applyTask`, `taskSession`, `handoff` … in `src/store.ts`.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::state::{AppState, Changes, ItemChange, stamp_turn_duration};
use crate::types::{
    ChatItem, ConfigOption, DELIVERED_TAG, Launch, NoticeLink, NoticeTone, Session, SessionLimit,
    SessionModes, attachment_of, now_ms, session_key,
};

/// The built-in team used when nothing else was picked.
pub const AUTO_TEAM: &str = "auto";

const RESTART_MERGE_ERROR: &str = "앱을 다시 시작해서 이 작업은 병합할 수 없어요";
const RESTART_REST_ERROR: &str = "앱을 다시 시작해서 남은 파일은 병합할 수 없어요";

fn auto_team() -> String {
    AUTO_TEAM.to_owned()
}

/// Set on a lead (agent mode) conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lead {
    #[serde(default = "auto_team")]
    pub team_id: String,
}

/// Set on a task's conversation: the lead it belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskParent {
    pub key: String,
    #[serde(default)]
    pub task_id: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    #[default]
    Queued,
    Starting,
    WaitingLock,
    Running,
    Done,
    Failed,
    /// Also any status this version doesn't know.
    #[serde(other)]
    Cancelled,
}

impl TaskStatus {
    /// Not finished yet.
    pub fn is_active(self) -> bool {
        !matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// Where the changes of a task with its own worktree stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeState {
    Pending,
    Merged,
    Conflict,
    Discarded,
    /// Nothing was changed.
    #[serde(other)]
    None,
}

/// Cumulative token usage across every turn a task ran.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskUsage {
    /// Input not served from the prompt cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_read_tokens: u64,
    pub cached_write_tokens: u64,
}

/// A task a lead delegated (mirrors the backend's `TaskInfo`, plus `turn_id`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskInfo {
    pub id: String,
    pub lead_agent_id: String,
    pub lead_session_id: String,
    pub title: String,
    pub member_id: String,
    pub member_name: String,
    pub agent_id: String,
    pub session_id: Option<String>,
    pub status: TaskStatus,
    pub writes: bool,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
    pub error: Option<String>,
    /// Runs in its own git worktree; merged into the workspace on request.
    pub isolated: bool,
    /// Changed files, e.g. "M src/a.rs" (isolated tasks); after a partial merge only what is left.
    pub changes: Vec<String>,
    pub merge_state: Option<MergeState>,
    pub conflicts: Vec<String>,
    /// Files already merged by partial merges.
    pub merged: Vec<String>,
    /// Member switches after a limit error, e.g. "a → b (usage limit)".
    pub reassigned: Vec<String>,
    /// The task ended or was moved because of a usage limit.
    pub limit_hit: bool,
    pub usage: Option<TaskUsage>,
    /// Since when (ms) a running task has been silent; set once it looks stalled.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalled_since: Option<u64>,
    /// Set while a running task looks unproductive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress_warning: Option<String>,
    /// The lead's message (turn) this task was created in.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<String>,
    /// Earlier task whose session this one continues.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continued_from: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl TaskInfo {
    pub fn lead_key(&self) -> String {
        session_key(&self.lead_agent_id, &self.lead_session_id)
    }

    /// The task's own conversation, once it started.
    pub fn chat_key(&self) -> Option<String> {
        Some(session_key(&self.agent_id, self.session_id.as_deref()?))
    }

    /// Whether the task still has a worktree with unmerged files: pending, or a partial merge that
    /// conflicted and left the rest (a conflicted whole merge has no worktree any more).
    pub fn can_review(&self) -> bool {
        self.isolated
            && !self.changes.is_empty()
            && match self.merge_state {
                Some(MergeState::Pending) => true,
                Some(MergeState::Conflict) => !self.merged.is_empty(),
                _ => false,
            }
    }

    /// Tasks can't outlive the app: what was unfinished was interrupted, what was unmerged is out of reach.
    pub(crate) fn restored(mut self) -> Self {
        let error = if self.status.is_active() {
            self.status = TaskStatus::Cancelled;
            return self;
        } else if self.merge_state == Some(MergeState::Pending) {
            self.merge_state = None;
            RESTART_MERGE_ERROR
        } else if self.can_review() {
            self.changes.clear();
            RESTART_REST_ERROR
        } else {
            return self;
        };
        self.status = TaskStatus::Failed;
        self.limit_hit = false;
        self.error = Some(error.to_owned());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamMember {
    pub id: String,
    pub name: String,
    pub agent_id: String,
    pub profile_id: String,
    pub launch: Launch,
    pub config: Map<String, Value>,
    pub role: String,
    /// Member that takes a task when this one hits its limit; `None` picks one automatically.
    pub fallback: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Team {
    pub id: String,
    pub name: String,
    pub members: Vec<TeamMember>,
    pub max_parallel: u32,
    /// "worktree" or "shared".
    pub isolation: String,
    /// The user's one-line 팀 사용 수칙 for the lead; empty when unset.
    pub rules: String,
    pub builtin: bool,
}

/// One file of a task's unmerged result.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ChangedFile {
    pub status: String,
    pub path: String,
}

/// Reply of `task_changes`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TaskChanges {
    /// Snapshot commit; its diff against its parent shows the task's changes.
    pub result: String,
    pub files: Vec<ChangedFile>,
}

/// A message the user typed while the agent was busy, as the backend keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct InboxItem {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<String>,
}

/// `null` is what the backend sends for options the agent doesn't have.
fn or_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> Result<T, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// The conversation a task was started in (`task-session`).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskChat {
    pub agent_id: String,
    pub session_id: String,
    pub cwd: String,
    #[serde(default, deserialize_with = "or_default")]
    pub launch: Launch,
    #[serde(default, deserialize_with = "or_default")]
    pub config_options: Vec<ConfigOption>,
    #[serde(default)]
    pub modes: Option<SessionModes>,
}

/// `task-session` event.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct TaskSession {
    pub task: TaskInfo,
    pub session: TaskChat,
    pub brief: String,
    #[serde(default, deserialize_with = "or_default")]
    pub attachments: Vec<String>,
    /// The task goes on in the conversation of an earlier one.
    #[serde(default)]
    pub continued: bool,
}

fn is_message(item: &ChatItem) -> bool {
    matches!(item, ChatItem::User { .. } | ChatItem::Brief { .. })
}

fn item_id(item: &ChatItem) -> Option<&String> {
    match item {
        ChatItem::User { id, .. } | ChatItem::Brief { id, .. } => Some(id),
        _ => None,
    }
}

impl Session {
    /// Ties tasks that don't belong to a turn yet (handed over) to the message `id`.
    pub(crate) fn adopt_tasks(&mut self, id: &str) {
        for task in self.tasks.iter_mut().filter(|task| task.turn_id.is_none()) {
            task.turn_id = Some(id.to_owned());
        }
    }
}

impl AppState {
    /// The lead conversation's record of a task.
    pub fn task(&self, lead_key: &str, task_id: &str) -> Option<&TaskInfo> {
        self.session(lead_key)?.tasks.iter().find(|task| task.id == task_id)
    }

    fn push_item(&mut self, key: &str, changes: &mut Changes, make: impl FnOnce(String) -> ChatItem) {
        let id = self.next_id();
        if let Some(s) = self.session_mut(key) {
            s.items.push(make(id));
            changes.session_item(key, ItemChange::From(s.items.len() - 1));
        }
    }

    fn push_brief(&mut self, key: &str, text: String, label: &str, files: Vec<String>, changes: &mut Changes) {
        let now = now_ms();
        self.push_item(key, changes, |id| ChatItem::Brief {
            id,
            text,
            label: label.to_owned(),
            started_at: Some(now),
            duration_ms: None,
            attachments: files.iter().map(|path| attachment_of(path)).collect(),
            extra: Map::new(),
        });
        if let Some(s) = self.session_mut(key) {
            s.updated_at = now;
            changes.session_meta(key);
        }
    }

    /// Records a task's status on its lead, and mirrors it on the task's own chat.
    pub(crate) fn apply_task(&mut self, mut task: TaskInfo, changes: &mut Changes) {
        let (lead_key, chat_key, now) = (task.lead_key(), task.chat_key(), now_ms());
        // A task moved to another member leaves its earlier chats behind; they get no more status
        // updates, so they are settled here.
        let left = |s: &&Session| {
            let parent = s.parent.as_ref();
            s.busy && Some(&s.key) != chat_key.as_ref() && parent.is_some_and(|p| p.key == lead_key && p.task_id == task.id)
        };
        for key in self.sessions.iter().filter(left).map(|s| s.key.clone()).collect::<Vec<_>>() {
            self.settle(&key, now, changes);
            let text = format!("사용 한도에 걸려 이 작업을 {}에게 넘겼어요.", task.member_name);
            self.push_item(&key, changes, |id| ChatItem::Notice {
                id,
                text,
                tone: NoticeTone::Info,
                link: None,
                extra: Map::new(),
            });
        }
        if let Some(s) = chat_key.as_deref().and_then(|key| self.session_mut(key)) {
            // A chat continued by a later task follows that one, not this.
            if s.parent.as_ref().is_none_or(|parent| parent.task_id == task.id) {
                let (key, busy) = (s.key.clone(), task.status == TaskStatus::Running);
                s.busy = busy;
                s.updated_at = now;
                changes.session_meta(&key);
                if !task.status.is_active() {
                    let stamped = stamp_turn_duration(&mut s.items, now);
                    changes.session_item(&key, stamped);
                }
            }
        }
        if let Some(lead) = self.session_mut(&lead_key) {
            let known = lead.tasks.iter().position(|t| t.id == task.id);
            // A task belongs to the turn that was running when it first appeared.
            let turn = known.and_then(|ix| lead.tasks[ix].turn_id.clone());
            task.turn_id = turn.or_else(|| lead.items.iter().rev().find_map(item_id).cloned());
            match known {
                Some(ix) => lead.tasks[ix] = task,
                None => lead.tasks.push(task),
            }
            changes.session_meta(&lead_key);
        }
    }

    fn settle(&mut self, key: &str, now: u64, changes: &mut Changes) {
        if let Some(s) = self.session_mut(key) {
            s.busy = false;
            changes.session_meta(key);
            let stamped = stamp_turn_duration(&mut s.items, now);
            changes.session_item(key, stamped);
        }
    }

    pub(crate) fn apply_task_session(&mut self, event: TaskSession, changes: &mut Changes) {
        let TaskSession { task, session: chat, brief, attachments, continued } = event;
        let key = session_key(&chat.agent_id, &chat.session_id);
        if let Some(s) = self.session_mut(&key) {
            if continued {
                s.title = task.title.clone();
                if let Some(parent) = &mut s.parent {
                    parent.task_id = task.id.clone();
                }
                self.push_brief(&key, brief, "이어서 맡긴 작업", attachments, changes);
            }
            return self.apply_task(task, changes);
        }
        let now = now_ms();
        let brief = ChatItem::Brief {
            id: self.next_id(),
            text: brief,
            label: "총괄이 맡긴 작업".to_owned(),
            started_at: Some(now),
            duration_ms: None,
            attachments: attachments.iter().map(|path| attachment_of(path)).collect(),
            extra: Map::new(),
        };
        self.adopt(Session {
            key: key.clone(),
            agent_id: chat.agent_id,
            session_id: chat.session_id,
            cwd: chat.cwd,
            title: task.title.clone(),
            items: vec![brief],
            config_options: chat.config_options,
            modes: chat.modes,
            created_at: now,
            updated_at: now,
            attached: true,
            launch: chat.launch,
            parent: Some(TaskParent { key: task.lead_key(), task_id: task.id.clone() }),
            ..Session::default()
        });
        changes.session_list_changed = true;
        changes.session_meta(&key);
        changes.session_item(&key, ItemChange::From(0));
        self.apply_task(task, changes);
    }

    pub(crate) fn apply_task_brief(&mut self, task: &TaskInfo, text: String, files: Vec<String>, changes: &mut Changes) {
        if let Some(key) = task.chat_key() {
            self.push_brief(&key, text, "총괄의 추가 지시", files, changes);
        }
    }

    /// Messages the lead got in the middle of its turn, with a tool result.
    pub(crate) fn apply_delivered(&mut self, key: &str, delivered: Vec<InboxItem>, changes: &mut Changes) {
        let now = now_ms();
        let ids: Vec<_> = delivered.iter().map(|_| self.next_id()).collect();
        let Some(s) = self.session_mut(key).filter(|_| !delivered.is_empty()) else { return };
        s.queued.retain(|q| delivered.iter().all(|item| item.id != q.id));
        s.draft = false;
        s.updated_at = now;
        s.adopt_tasks(&ids[0]);
        let stamped = stamp_turn_duration(&mut s.items, now);
        let first = s.items.len();
        s.items.extend(delivered.into_iter().zip(ids).map(|(item, id)| ChatItem::User {
            id,
            text: item.text,
            started_at: Some(now),
            duration_ms: None,
            attachments: item.attachments.iter().map(|path| attachment_of(path)).collect(),
            tag: Some(DELIVERED_TAG.to_owned()),
            extra: Map::new(),
        }));
        changes.session_meta(key);
        changes.session_item(key, stamped);
        changes.session_item(key, ItemChange::From(first));
    }

    /// A new lead takes over a conversation's tasks.
    pub(crate) fn apply_handoff(&mut self, from_key: &str, to_key: &str, to_agent: &str, changes: &mut Changes) {
        let Some(to) = self.session(to_key) else { return };
        let (agent_id, session_id) = (to.agent_id.clone(), to.session_id.clone());
        let Some(from) = self.session_mut(from_key) else { return };
        let title = from.title.clone();
        let mut tasks = std::mem::take(&mut from.tasks);
        from.handed_to = Some(to_key.to_owned());
        from.limited.get_or_insert(SessionLimit { resets_at: None, dismissed: true }).dismissed = true;
        self.push_item(from_key, changes, |id| ChatItem::Notice {
            id,
            text: format!("새 총괄({to_agent})로 넘겼어요"),
            tone: NoticeTone::Info,
            link: Some(NoticeLink { key: to_key.to_owned(), label: "새 대화 열기".to_owned() }),
            extra: Map::new(),
        });
        for child in &mut self.sessions {
            if let Some(parent) = child.parent.as_mut().filter(|parent| parent.key == from_key) {
                parent.key = to_key.to_owned();
                changes.session_meta(&child.key);
            }
        }
        if let Some(to) = self.session_mut(to_key) {
            let first_turn = to.items.iter().find(|item| is_message(item)).and_then(item_id).cloned();
            // The backend may have reported some of them for the new lead already.
            let mut known = std::mem::take(&mut to.tasks);
            for task in &mut tasks {
                let latest = known.iter().position(|t| t.id == task.id).map(|ix| known.remove(ix));
                let turn_id = latest.as_ref().and_then(|t| t.turn_id.clone()).or_else(|| first_turn.clone());
                *task = TaskInfo {
                    lead_agent_id: agent_id.clone(),
                    lead_session_id: session_id.clone(),
                    turn_id,
                    ..latest.unwrap_or_else(|| task.clone())
                };
            }
            tasks.append(&mut known);
            to.tasks = tasks;
            if to.draft || to.title == "새 대화" {
                to.title = title;
            }
            to.draft = false;
            to.handed_from = Some(from_key.to_owned());
        }
        changes.session_list_changed = true;
        changes.session_meta(from_key);
        changes.session_meta(to_key);
    }

    pub(crate) fn apply_mode_switch(
        &mut self,
        key: &str,
        lead: Option<Lead>,
        config_options: Vec<ConfigOption>,
        note: String,
        changes: &mut Changes,
    ) {
        let Some(s) = self.session_mut(key) else { return };
        s.lead = lead;
        if !config_options.is_empty() {
            s.config_options = config_options;
        }
        changes.session_meta(key);
        self.push_item(key, changes, |id| ChatItem::Notice {
            id,
            text: note,
            tone: NoticeTone::Info,
            link: None,
            extra: Map::new(),
        });
    }
}

/// Work saved from a worktree that was cleaned up unmerged (`.baton/unmerged`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UnmergedPatch {
    pub file: String,
    /// Milliseconds since the epoch.
    pub modified: u64,
    /// Paths the patch changes.
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ApplyOutcome {
    pub applied: bool,
    /// Files left with conflict markers.
    pub conflicts: Vec<String>,
    pub message: String,
}

/// Reply of `merge_task`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct MergeReport {
    pub merged_files: Vec<String>,
    pub conflicts: Vec<String>,
    pub worktree_kept: bool,
    pub remaining_files: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::BackendEvent;
    use crate::handoff::HANDOFF_BRIEF_LABEL;
    use crate::state::Action;
    use serde_json::json;

    fn created(agent_id: &str, session_id: &str, title: &str) -> Action {
        Action::SessionCreated {
            agent_id: agent_id.to_owned(),
            session_id: session_id.to_owned(),
            cwd: "/work".to_owned(),
            title: title.to_owned(),
            launch: Launch::new(),
            config_options: Vec::new(),
            modes: None,
            lead: Some(Lead { team_id: AUTO_TEAM.to_owned() }),
        }
    }

    fn user_msg(key: &str, text: &str, brief_label: Option<&str>) -> Action {
        Action::UserMessage {
            key: key.to_owned(),
            text: text.to_owned(),
            attachments: Vec::new(),
            brief_label: brief_label.map(str::to_owned),
        }
    }

    fn emit(state: &mut AppState, name: &str, payload: Value) {
        let ev = BackendEvent::parse(name, payload).unwrap_or_else(|| panic!("failed to parse {name}"));
        state.apply_event(ev);
    }

    fn task_json(id: &str, agent: &str, session: &str, status: &str, member: &str) -> Value {
        json!({
            "id": id,
            "leadAgentId": "claude",
            "leadSessionId": "lead",
            "title": format!("Task {id}"),
            "memberId": format!("{agent}-mid"),
            "memberName": member,
            "agentId": agent,
            "sessionId": session,
            "status": status,
            "writes": true,
            "startedAt": 100,
            "endedAt": null,
            "error": null,
            "isolated": true,
            "changes": [],
            "mergeState": null,
            "conflicts": [],
            "merged": [],
            "reassigned": [],
            "limitHit": false
        })
    }

    #[test]
    fn task_session_and_status_lifecycle() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        state.apply(user_msg("claude:lead", "Fix bug", None));
        let first_turn = state.session("claude:lead").unwrap().items[0].id().unwrap().to_owned();

        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "codex", "sub1", "starting", "Codex"),
                "session": {
                    "agentId": "codex",
                    "sessionId": "sub1",
                    "cwd": "/wt/t1",
                    "launch": {},
                    "configOptions": null,
                    "modes": null
                },
                "brief": "Check auth",
                "attachments": ["/work/a.png"]
            }),
        );
        let child = state.session("codex:sub1").unwrap();
        assert!(child.attached && !child.draft);
        assert_eq!(child.title, "Task t1");
        assert_eq!(child.parent, Some(TaskParent { key: "claude:lead".to_owned(), task_id: "t1".to_owned() }));
        match &child.items[0] {
            ChatItem::Brief { label, text, attachments, .. } => {
                assert_eq!(label, "총괄이 맡긴 작업");
                assert_eq!(text, "Check auth");
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].name, "a.png");
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(state.task("claude:lead", "t1").unwrap().turn_id.as_deref(), Some(first_turn.as_str()));

        // A later lead message must not change the turn_id of an existing task.
        state.apply(user_msg("claude:lead", "Second message", None));
        emit(&mut state, "task-update", task_json("t1", "codex", "sub1", "running", "Codex"));
        assert!(state.session("codex:sub1").unwrap().busy);
        assert_eq!(state.task("claude:lead", "t1").unwrap().turn_id.as_deref(), Some(first_turn.as_str()));

        emit(&mut state, "task-update", task_json("t1", "codex", "sub1", "done", "Codex"));
        let child = state.session("codex:sub1").unwrap();
        assert!(!child.busy);
        match &child.items[0] {
            ChatItem::Brief { duration_ms, .. } => assert!(duration_ms.is_some()),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn continued_task_session_reparents_and_ignores_stale_old_task() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "codex", "sub1", "done", "Codex"),
                "session": { "agentId": "codex", "sessionId": "sub1", "cwd": "/wt/t1" },
                "brief": "First"
            }),
        );
        let sessions_before = state.sessions.len();
        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t2", "codex", "sub1", "running", "Codex"),
                "session": { "agentId": "codex", "sessionId": "sub1", "cwd": "/wt/t1" },
                "brief": "Follow up",
                "continued": true
            }),
        );
        assert_eq!(state.sessions.len(), sessions_before);
        let child = state.session("codex:sub1").unwrap();
        assert_eq!(child.title, "Task t2");
        assert_eq!(child.parent, Some(TaskParent { key: "claude:lead".to_owned(), task_id: "t2".to_owned() }));
        assert!(child.busy);
        assert!(matches!(&child.items[1], ChatItem::Brief { label, text, .. } if label == "이어서 맡긴 작업" && text == "Follow up"));

        // Late updates for t1 must not disturb the chat now owned by t2.
        emit(&mut state, "task-update", task_json("t1", "codex", "sub1", "failed", "Codex"));
        assert!(state.session("codex:sub1").unwrap().busy);
    }

    #[test]
    fn reassigned_task_settles_old_chat_with_notice() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "claude", "sub1", "running", "Claude"),
                "session": { "agentId": "claude", "sessionId": "sub1", "cwd": "/wt/t1" },
                "brief": "Start"
            }),
        );
        assert!(state.session("claude:sub1").unwrap().busy);

        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "codex", "sub2", "running", "Codex"),
                "session": { "agentId": "codex", "sessionId": "sub2", "cwd": "/wt/t1" },
                "brief": "Take over"
            }),
        );
        let old_child = state.session("claude:sub1").unwrap();
        assert!(!old_child.busy);
        assert!(matches!(
            old_child.items.last(),
            Some(ChatItem::Notice { text, tone: NoticeTone::Info, .. }) if text == "사용 한도에 걸려 이 작업을 Codex에게 넘겼어요."
        ));
        assert!(state.session("codex:sub2").unwrap().busy);
    }

    #[test]
    fn task_brief_appends_followup_instruction() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "codex", "sub1", "running", "Codex"),
                "session": { "agentId": "codex", "sessionId": "sub1", "cwd": "/wt/t1" },
                "brief": "Initial"
            }),
        );
        emit(
            &mut state,
            "task-brief",
            json!({
                "task": task_json("t1", "codex", "sub1", "running", "Codex"),
                "text": "Also update docs",
                "attachments": ["/work/README.md"]
            }),
        );
        match state.session("codex:sub1").unwrap().items.last() {
            Some(ChatItem::Brief { label, text, attachments, .. }) => {
                assert_eq!(label, "총괄의 추가 지시");
                assert_eq!(text, "Also update docs");
                assert_eq!(attachments.len(), 1);
                assert_eq!(attachments[0].name, "README.md");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn inbox_delivered_dequeues_and_appends_tagged_user_item() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        state.apply(user_msg("claude:lead", "First", None));
        state.session_mut("claude:lead").unwrap().tasks.push(TaskInfo { id: "t-orphan".to_owned(), ..TaskInfo::default() });
        state.apply(Action::QueueMessage { key: "claude:lead".to_owned(), id: "q1".to_owned(), text: "Urgent".to_owned(), attachments: Vec::new() });
        state.apply(Action::QueueMessage { key: "claude:lead".to_owned(), id: "q2".to_owned(), text: "Later".to_owned(), attachments: Vec::new() });

        emit(
            &mut state,
            "inbox-delivered",
            json!({
                "agentId": "claude",
                "sessionId": "lead",
                "items": [{ "id": "q1", "text": "Urgent", "attachments": ["/work/note.txt"] }]
            }),
        );
        let lead = state.session("claude:lead").unwrap();
        assert_eq!(lead.queued.iter().map(|q| q.id.as_str()).collect::<Vec<_>>(), vec!["q2"]);
        assert!(!lead.draft);
        assert!(matches!(&lead.items[0], ChatItem::User { duration_ms: Some(_), .. }));
        let delivered_id = match &lead.items[1] {
            ChatItem::User { id, text, tag, attachments, .. } => {
                assert_eq!(text, "Urgent");
                assert_eq!(tag.as_deref(), Some(DELIVERED_TAG));
                assert_eq!(attachments.len(), 1);
                id.clone()
            }
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(state.task("claude:lead", "t-orphan").unwrap().turn_id.as_deref(), Some(delivered_id.as_str()));
    }

    #[test]
    fn handoff_moves_tasks_reparents_links_and_keeps_turn_ids() {
        let mut state = AppState::new();
        state.apply(created("claude", "lead", "새 대화"));
        state.apply(user_msg("claude:lead", "로그인 버그 수정해 줘", None));
        emit(
            &mut state,
            "task-session",
            json!({
                "task": task_json("t1", "dsh", "sub1", "running", "DeepSeek"),
                "session": { "agentId": "dsh", "sessionId": "sub1", "cwd": "/wt/t1" },
                "brief": "Investigate"
            }),
        );
        state.apply(Action::SessionLimited { key: "claude:lead".to_owned(), resets_at: Some(999_999) });
        state.apply(created("codex", "new", "새 대화"));
        state.apply(Action::Handoff {
            from_key: "claude:lead".to_owned(),
            to_key: "codex:new".to_owned(),
            to_agent_name: "Codex".to_owned(),
        });

        let old_s = state.session("claude:lead").unwrap();
        assert!(old_s.tasks.is_empty());
        assert_eq!(old_s.handed_to.as_deref(), Some("codex:new"));
        assert!(old_s.limited.unwrap().dismissed);
        assert!(matches!(
            old_s.items.last(),
            Some(ChatItem::Notice { text, tone: NoticeTone::Info, link: Some(link), .. })
                if text == "새 총괄(Codex)로 넘겼어요" && link.key == "codex:new" && link.label == "새 대화 열기"
        ));

        let new_s = state.session("codex:new").unwrap();
        assert_eq!(new_s.handed_from.as_deref(), Some("claude:lead"));
        assert_eq!(new_s.title, "로그인 버그 수정해 줘");
        assert!(!new_s.draft);
        assert_eq!(new_s.tasks.len(), 1);
        assert_eq!(new_s.tasks[0].lead_agent_id, "codex");
        assert_eq!(new_s.tasks[0].lead_session_id, "new");
        assert_eq!(new_s.tasks[0].turn_id, None);
        assert_eq!(state.session("dsh:sub1").unwrap().parent, Some(TaskParent { key: "codex:new".to_owned(), task_id: "t1".to_owned() }));

        state.apply(user_msg("codex:new", "[Baton handoff] ...", Some(HANDOFF_BRIEF_LABEL)));
        let new_s = state.session("codex:new").unwrap();
        let brief_id = new_s.items[0].id().unwrap().to_owned();
        assert_eq!(new_s.title, "로그인 버그 수정해 줘");
        assert_eq!(new_s.tasks[0].turn_id.as_deref(), Some(brief_id.as_str()));

        // Deduplicates and preserves turn_id when the new lead already received updates.
        let mut dedup = AppState::new();
        dedup.apply(created("claude", "old", "새 대화"));
        dedup.apply(user_msg("claude:old", "work", None));
        emit(&mut dedup, "task-update", json!({ "id": "t1", "leadAgentId": "claude", "leadSessionId": "old", "status": "running" }));
        dedup.apply(created("codex", "new", "새 대화"));
        dedup.apply(user_msg("codex:new", "already started", None));
        let existing_turn = dedup.session("codex:new").unwrap().items[0].id().unwrap().to_owned();
        emit(&mut dedup, "task-update", json!({ "id": "t1", "leadAgentId": "codex", "leadSessionId": "new", "status": "done" }));
        emit(&mut dedup, "task-update", json!({ "id": "t2", "leadAgentId": "codex", "leadSessionId": "new", "status": "queued" }));
        dedup.apply(Action::Handoff {
            from_key: "claude:old".to_owned(),
            to_key: "codex:new".to_owned(),
            to_agent_name: "Codex".to_owned(),
        });
        let moved = &dedup.session("codex:new").unwrap().tasks;
        assert_eq!(moved.len(), 2);
        assert_eq!(moved[0].status, TaskStatus::Done);
        assert_eq!(moved[0].turn_id.as_deref(), Some(existing_turn.as_str()));
        assert_eq!(moved[1].id, "t2");
    }

    #[test]
    fn restored_tasks_and_saved_round_trip() {
        let saved = json!({
            "key": "claude:lead",
            "agentId": "claude",
            "sessionId": "lead",
            "cwd": "/work",
            "lead": { "teamId": "team-x" },
            "parent": { "key": "dsh:root", "taskId": "p1" },
            "handedTo": "codex:next",
            "handedFrom": "dsh:prev",
            "tasks": [
                { "id": "run", "status": "running", "turnId": "u1" },
                { "id": "pend", "status": "done", "isolated": true, "mergeState": "pending", "changes": ["M a.rs"], "limitHit": true },
                { "id": "part", "status": "done", "isolated": true, "mergeState": "conflict", "merged": ["a.rs"], "changes": ["M b.rs"], "limitHit": true },
                { "id": "done", "status": "done", "isolated": true, "mergeState": "merged", "continuedFrom": "run", "reassigned": ["a → b (usage limit)"], "usage": { "inputTokens": 10, "outputTokens": 5, "cachedReadTokens": 2, "cachedWriteTokens": 1 } }
            ]
        });
        let restored = Session::from_saved_value(saved).unwrap();
        assert_eq!(restored.tasks[0].status, TaskStatus::Cancelled);
        assert_eq!(restored.tasks[1].status, TaskStatus::Failed);
        assert_eq!(restored.tasks[1].merge_state, None);
        assert!(!restored.tasks[1].limit_hit);
        assert_eq!(restored.tasks[1].error.as_deref(), Some(RESTART_MERGE_ERROR));
        assert_eq!(restored.tasks[2].status, TaskStatus::Failed);
        assert!(restored.tasks[2].changes.is_empty());
        assert!(!restored.tasks[2].limit_hit);
        assert_eq!(restored.tasks[2].error.as_deref(), Some(RESTART_REST_ERROR));
        assert_eq!(restored.tasks[3].status, TaskStatus::Done);

        let rt = Session::from_saved_value(restored.to_saved_value()).unwrap();
        assert_eq!(rt.lead, Some(Lead { team_id: "team-x".to_owned() }));
        assert_eq!(rt.parent, Some(TaskParent { key: "dsh:root".to_owned(), task_id: "p1".to_owned() }));
        assert_eq!(rt.handed_to.as_deref(), Some("codex:next"));
        assert_eq!(rt.handed_from.as_deref(), Some("dsh:prev"));
        assert_eq!(rt.tasks[0].turn_id.as_deref(), Some("u1"));
        assert_eq!(rt.tasks[3].continued_from.as_deref(), Some("run"));
        assert_eq!(rt.tasks[3].reassigned, vec!["a → b (usage limit)"]);
        assert_eq!(rt.tasks[3].merge_state, Some(MergeState::Merged));
        assert_eq!(rt.tasks[3].usage, Some(TaskUsage { input_tokens: 10, output_tokens: 5, cached_read_tokens: 2, cached_write_tokens: 1 }));
    }
}
