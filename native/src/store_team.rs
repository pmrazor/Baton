//! Agent mode in the store: lead conversations, their tasks and teams.

use std::path::PathBuf;

use baton_model::{
    AUTO_TEAM, Action, ApplyOutcome, Attachment, BackendEvent, Changes, DEFAULT_PROFILE, HubError, Launch, Lead,
    MergeReport, NoticeTone, Session, TaskChanges, TaskStatus, Team, UnmergedPatch, attachment_of,
    handoff::{HANDOFF_BRIEF_LABEL, handoff_memo},
};
use gpui::{Context, Task};

use super::{NewChat, Store, meta_changed};
use crate::store_api::{Api, Opened, Reply};

/// Starts the ids of queued messages the backend holds as well.
const INBOX_ID: &str = "inbox-";

type Told = Option<(String, NoticeTone)>;

fn failure(message: String) -> Told {
    Some((message, NoticeTone::Error))
}

/// A message as text alone.
pub(super) fn with_files(text: &str, attachments: &[Attachment]) -> String {
    let paths: Vec<_> = attachments.iter().map(|a| a.path.as_str()).collect();
    if paths.is_empty() { text.to_owned() } else { format!("{text}\n(첨부: {})", paths.join(", ")) }
}

fn merge_notice(report: MergeReport) -> Told {
    let left = match report.remaining_files.len() {
        n if n > 0 && report.worktree_kept => format!(" · {n}개는 남겨 뒀어요"),
        _ => String::new(),
    };
    Some(if report.conflicts.is_empty() {
        (format!("{}개 파일을 워크스페이스에 병합했어요{left}", report.merged_files.len()), NoticeTone::Info)
    } else {
        (format!("병합했지만 충돌이 있어요: {}{left}", report.conflicts.join(", ")), NoticeTone::Error)
    })
}

/// A team from a file as one of the user's own, next to the `existing` ones.
fn imported(mut team: Team, existing: &[Team]) -> Team {
    let taken = |name: &str| existing.iter().any(|t| t.name.trim() == name.trim());
    if taken(&team.name) {
        let copies = (2..).map(|n| format!("{} (가져옴 {n})", team.name));
        let mut names = std::iter::once(format!("{} (가져옴)", team.name)).chain(copies);
        team.name = names.find(|name| !taken(name)).unwrap_or_default();
    }
    let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_millis();
    let mut ids = (now..).map(|n| format!("team-{n}"));
    team.id = ids.find(|id| existing.iter().all(|t| &t.id != id)).unwrap_or_default();
    team.builtin = false;
    let members: Vec<_> = team.members.iter().map(|m| m.id.clone()).collect();
    for member in &mut team.members {
        // There is no account management here yet, so no other account is known.
        member.profile_id = DEFAULT_PROFILE.into();
        member.fallback.take_if(|id| !members.contains(id));
    }
    team
}

impl Store {
    /// The team new lead conversations use.
    pub fn team_id(&self) -> &str {
        let known = self.state.teams.iter().any(|team| team.id == self.ui.team);
        if known { &self.ui.team } else { AUTO_TEAM }
    }

    /// Whether the mode can't be changed now, or with `team_only` the team.
    fn mode_is_locked(&self, session: Option<&Session>, team_only: bool) -> bool {
        let opening = self.connecting.is_some() && session.is_none_or(|s| s.draft);
        // A lead's team can change in the middle of its turn.
        let blocked = |s: &Session| (s.busy && !(team_only && s.lead.is_some())) || !s.attached || s.parent.is_some() || self.is_attaching(&s.key);
        opening || session.is_some_and(blocked)
    }

    /// The mode the active conversation can be switched to now, or without one the next conversation:
    /// true is agent mode.
    pub fn other_mode(&self) -> Option<bool> {
        let session = self.state.active_key.as_ref().and_then(|key| self.state.session(key));
        let is_lead = session.map_or(self.ui.agent_mode, |s| s.lead.is_some());
        (!self.mode_is_locked(session, false)).then_some(!is_lead)
    }

    /// Changes mode or team. A running conversation is reattached, a running lead switches team in
    /// place, an unused draft is opened again. Remembered for new chats too.
    pub fn change_mode(&mut self, key: Option<&str>, lead: Option<bool>, team: Option<String>, cx: &mut Context<Self>) {
        let session = key.and_then(|key| self.state.session(self.current_key(key)));
        if self.api.is_none() || self.mode_is_locked(session, lead.is_none()) {
            return;
        }
        let reopened = |s: &Session| NewChat {
            folder: s.cwd.clone(),
            agent: s.agent_id.clone(),
            launch: s.launch.clone(),
            team: s.lead.as_ref().map(|lead| lead.team_id.clone()),
            handed_from: None,
        };
        let session = session.map(|s| (s.key.clone(), s.session_id.clone(), s.draft, reopened(s)));
        if let Some(on) = lead {
            self.ui.agent_mode = on;
        }
        let team_picked = team.is_some();
        if let Some(team) = team {
            self.ui.team = team;
        }
        self.ui_dirty = true;
        self.save_ui(cx);
        self.emit(Changes { teams_changed: true, ..Changes::default() }, cx);

        let Some((key, session_id, draft, chat)) = session else { return };
        let team = self.team_id().to_owned();
        if draft {
            let team = self.ui.agent_mode.then_some(team);
            if team != chat.team {
                self.open_chat(NewChat { team, ..chat }, cx);
            }
        } else if let Some(on) = lead.filter(|on| *on != chat.team.is_some()) {
            self.switch_mode(key, on.then_some(team), cx);
        } else if team_picked && chat.team.is_some_and(|now| now != team) {
            if let Some(api) = &self.api {
                api.set_lead_team((&chat.agent, &session_id), &team);
            }
            self.apply(Action::LeadTeam { key, team_id: team }, cx);
        }
    }

    fn switch_mode(&mut self, key: String, team: Option<String>, cx: &mut Context<Self>) {
        let (Some(api), Some(s)) = (&self.api, self.state.session(&key)) else { return };
        let reply = api.switch_mode((&s.agent_id, &s.session_id), &s.cwd, team.clone());
        self.apply(Action::Busy { key: key.clone(), busy: true }, cx);
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                let mut changes = this.catch_up(cx);
                changes.merge(this.state.apply(match result {
                    Ok(reply) => {
                        let name = this.state.teams.iter().find(|t| Some(&t.id) == team.as_ref()).map(|t| t.name.as_str());
                        let note = match &team {
                            Some(_) => format!("에이전트 모드로 전환했어요 · 팀: {}", name.unwrap_or("자동")),
                            None => "채팅 모드로 전환했어요".into(),
                        };
                        let lead = team.map(|team_id| Lead { team_id });
                        let config_options = Opened::parse(reply).config_options;
                        Action::ModeSwitched { key: key.clone(), lead, config_options, note }
                    }
                    Err(error) => Action::Notice { key: key.clone(), text: error.message, tone: NoticeTone::Error },
                }));
                changes.merge(this.state.apply(Action::Busy { key: key.clone(), busy: false }));
                changes.merge(this.send_queued(&key, cx));
                this.commit(changes, cx);
            })
            .ok();
        })
        .detach();
    }

    // ---- tasks ----

    /// Merges a task's changes into the folder: all that is left, or only `files`.
    pub fn merge_task(&mut self, lead_key: &str, task_id: &str, files: Option<Vec<String>>, cx: &mut Context<Self>) {
        let told = |result: Result<_, HubError>| result.map_or_else(|e| failure(e.message), merge_notice);
        self.work_on_task(lead_key, task_id, |api| api.merge_task(task_id, files), told, cx);
    }

    pub fn discard_task(&mut self, lead_key: &str, task_id: &str, cx: &mut Context<Self>) {
        let told = |result: Result<(), HubError>| result.err().and_then(|e| failure(e.message));
        self.work_on_task(lead_key, task_id, |api| api.discard_task(task_id), told, cx);
    }

    /// Moves a stalled task to another member.
    pub fn reassign_task(&mut self, lead_key: &str, task_id: &str, cx: &mut Context<Self>) {
        let told = |result: Result<(), String>| result.err().and_then(failure);
        self.work_on_task(lead_key, task_id, |api| api.reassign_task(task_id), told, cx);
    }

    /// Runs one action on a task and leaves what it `told` on the lead's chat.
    fn work_on_task<T: 'static>(
        &mut self,
        lead_key: &str,
        task_id: &str,
        start: impl FnOnce(&dyn Api) -> Reply<T>,
        told: impl FnOnce(T) -> Told + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.api.clone() else { return };
        if !self.working.insert(task_id.to_owned()) {
            return;
        }
        let reply = start(&*api);
        let (lead_key, task_id) = (self.current_key(lead_key).to_owned(), task_id.to_owned());
        self.emit(meta_changed(&lead_key), cx);
        cx.spawn(async move |this, cx| {
            let result = reply.await;
            this.update(cx, |this, cx| {
                let mut changes = this.catch_up(cx);
                this.working.remove(&task_id);
                // Another lead may have taken over.
                let holder = this.state.sessions.iter().find(|s| s.tasks.iter().any(|task| task.id == task_id));
                let key = holder.map_or(lead_key, |s| s.key.clone());
                changes.merge(meta_changed(&key));
                if let Some((text, tone)) = told(result) {
                    changes.merge(this.state.apply(Action::Notice { key, text, tone }));
                }
                this.commit(changes, cx);
            })
            .ok();
        })
        .detach();
    }

    /// A merge, discard or move of this task is under way.
    pub fn is_task_working(&self, task_id: &str) -> bool {
        self.working.contains(task_id)
    }

    /// A task's unmerged files; `None` without a backend.
    pub fn task_changes(&self, task_id: &str) -> Option<Reply<Result<TaskChanges, HubError>>> {
        Some(self.api.as_ref()?.task_changes(task_id))
    }

    /// Keys of the chats of a lead's tasks.
    pub(super) fn task_chats(&self, lead_key: &str) -> Vec<String> {
        let own = |s: &&Session| s.parent.as_ref().is_some_and(|parent| parent.key == lead_key);
        self.state.sessions.iter().filter(own).map(|s| s.key.clone()).collect()
    }

    /// Whether the backend is running a turn of the task this chat belongs to.
    pub(super) fn is_task_turn(&self, key: &str) -> bool {
        let parent = self.state.session(key).and_then(|s| s.parent.as_ref());
        let task = parent.and_then(|parent| self.state.task(&parent.key, &parent.task_id));
        task.is_some_and(|task| task.status == TaskStatus::Running && task.chat_key().as_deref() == Some(key))
    }

    /// A task that started just when its lead was deleted.
    pub(super) fn is_stale(&self, event: &BackendEvent) -> bool {
        matches!(event, BackendEvent::TaskSession(event) if self.saver.is_deleted(&event.task.lead_key()))
    }

    /// After a batch of events: a task's update may have ended the turn of its chat.
    pub(super) fn follow_turns(&mut self, changes: &mut Changes, cx: &mut Context<Self>) {
        let idle = |key: &&String| {
            let session = self.state.session(key).filter(|s| !s.busy);
            session.is_some_and(|s| !s.queued.is_empty() || self.turns.contains(&s.key))
        };
        for key in changes.sessions.keys().filter(idle).cloned().collect::<Vec<_>>() {
            // The task's state says nothing about a turn the user started in its chat.
            changes.merge(if self.turns.contains(&key) {
                self.state.apply(Action::Busy { key, busy: true })
            } else {
                self.send_queued(&key, cx)
            });
        }
    }

    /// A task's chat that can't go on. Not remembered: the next start of the app tries again.
    pub(super) fn archive(&mut self, key: &str, error: Option<&str>, cx: &mut Context<Self>) {
        let mut changes = self.state.apply(Action::Archived { key: key.into() });
        let mut lines = Vec::new();
        lines.extend(error.map(|error| format!("이 작업의 세션을 이어 붙이지 못해 기록만 볼 수 있어요. ({error})")));
        // Written while the chat waited for its agent.
        let (unsent, unqueued) = self.take_queued(key);
        changes.merge(unqueued);
        lines.extend(unsent.into_iter().map(|(text, files)| format!("보내지 못한 메시지: {}", with_files(&text, &files))));
        if !lines.is_empty() {
            let (text, tone) = (lines.join("\n"), NoticeTone::Info);
            changes.merge(self.state.apply(Action::Notice { key: key.into(), text, tone }));
        }
        self.emit(changes, cx);
    }

    /// The lead goes on under a new key.
    pub(super) fn adopt_tasks(&mut self, old: &str, new: &str) -> Changes {
        let mut changes = Changes::default();
        for session in &mut self.state.sessions {
            if let Some(parent) = session.parent.as_mut().filter(|parent| parent.key == old) {
                parent.key = new.to_owned();
                changes.merge(meta_changed(&session.key));
            }
        }
        changes
    }

    // ---- queued messages ----

    /// A working lead's messages also go to the backend, which hands them over with the next tool result.
    pub(super) fn queue(&mut self, key: &str, text: String, attachments: Vec<Attachment>) -> Changes {
        let (Some(api), Some(s)) = (&self.api, self.state.session(key)) else { return Changes::default() };
        self.queue_seq += 1;
        // The session of one that isn't attached may still be replaced.
        let id = if s.lead.is_some() && s.attached && s.busy {
            let id = format!("{INBOX_ID}{}", self.queue_seq);
            let files = attachments.iter().map(|a| a.path.clone()).collect();
            api.inbox_push((&s.agent_id, &s.session_id), &id, &text, files);
            id
        } else {
            format!("q-{}", self.queue_seq)
        };
        self.state.apply(Action::QueueMessage { key: key.into(), id, text, attachments })
    }

    /// Empties the queue. What the backend delivered already is left out; its event is on the way.
    pub(super) fn take_queued(&mut self, key: &str) -> (Vec<(String, Vec<Attachment>)>, Changes) {
        let (mut messages, mut changes) = (Vec::new(), Changes::default());
        let (Some(api), Some(s)) = (&self.api, self.state.session(key)) else { return (messages, changes) };
        let queued = s.queued.clone();
        // It may have been a lead when they were queued.
        let held = s.lead.is_some() || queued.iter().any(|q| q.id.starts_with(INBOX_ID));
        let mut inbox = if held { api.inbox_take((&s.agent_id, &s.session_id)) } else { Vec::new() };
        for message in queued {
            let at = inbox.iter().position(|item| item.id == message.id);
            if at.map(|at| inbox.remove(at)).is_some() || !message.id.starts_with(INBOX_ID) {
                messages.push((message.text, message.attachments));
            }
            changes.merge(self.state.apply(Action::UnqueueMessage { key: key.into(), id: message.id }));
        }
        let rest = inbox.into_iter().map(|item| (item.text, item.attachments.iter().map(|path| attachment_of(path)).collect()));
        messages.extend(rest);
        (messages, changes)
    }

    pub fn unqueue(&mut self, key: &str, id: &str, cx: &mut Context<Self>) {
        if let (Some(api), Some(s), true) = (&self.api, self.state.session(key), id.starts_with(INBOX_ID)) {
            // Too late if it was delivered: then its event puts it into the conversation.
            api.inbox_remove((&s.agent_id, &s.session_id), id);
        }
        self.apply(Action::UnqueueMessage { key: key.into(), id: id.into() }, cx);
    }

    // ---- limits ----

    /// Hands a lead conversation that hit its limit to another agent.
    pub fn handoff(&mut self, key: &str, to_agent: &str, cx: &mut Context<Self>) {
        let Some(s) = self.state.session(self.current_key(key)).filter(|s| !s.draft) else { return };
        let Some(lead) = &s.lead else { return };
        let chat = NewChat {
            folder: s.cwd.clone(),
            agent: to_agent.to_owned(),
            launch: Launch::from([("profile".into(), DEFAULT_PROFILE.into())]),
            team: Some(lead.team_id.clone()),
            handed_from: Some(s.key.clone()),
        };
        self.open_chat(chat, cx);
    }

    /// The new lead `to` is open: it gets the tasks of `from` and a memo.
    pub(super) fn hand_over(&mut self, from: &str, to: &str, cx: &mut Context<Self>) -> Changes {
        let from = self.current_key(from).to_owned();
        let (Some(api), Some(old), Some(new)) = (&self.api, self.state.session(&from), self.state.session(to)) else {
            return Changes::default();
        };
        api.handoff_lead((&old.agent_id, &old.session_id), (&new.agent_id, &new.session_id));
        let to_agent = new.agent_id.clone();
        // Reports for the old lead must not arrive after its tasks are gone.
        let mut changes = self.catch_up(cx);
        let name = |id: &str| self.state.agents.iter().find(|a| a.id == id).map_or(id, |a| &a.name).to_owned();
        let to_agent_name = name(&to_agent);
        let Some(memo) = self.state.session(&from).map(|old| handoff_memo(old, &name(&old.agent_id))) else {
            return changes;
        };
        changes.merge(self.state.apply(Action::Handoff { from_key: from, to_key: to.into(), to_agent_name }));
        changes.merge(self.start_turn(to, memo, vec![], Some(HANDOFF_BRIEF_LABEL.into()), cx));
        changes
    }

    pub fn dismiss_limit(&mut self, key: &str, cx: &mut Context<Self>) {
        self.apply(Action::DismissLimited { key: key.into() }, cx);
    }

    // ---- teams ----

    /// The teams as the backend has them, after the settings changed them.
    pub fn set_teams(&mut self, teams: Vec<Team>, cx: &mut Context<Self>) {
        self.apply(Action::Teams { teams }, cx);
    }

    /// Adds the teams of a `.baton-team.json` file; tells what was added, or what went wrong.
    pub fn import_teams(&mut self, path: PathBuf, cx: &mut Context<Self>) -> Task<Result<String, String>> {
        let Some(api) = &self.api else { return Task::ready(Err("여기서는 팀을 가져올 수 없어요.".into())) };
        let reply = api.read_team_file(&path.to_string_lossy());
        cx.spawn(async move |this, cx| {
            let teams = reply.await.map_err(|error| error.message)?;
            let added = this.update(cx, |this, cx| this.add_teams(teams, cx));
            added.unwrap_or_else(|_| Err("앱이 종료되고 있어요.".into()))
        })
    }

    fn add_teams(&mut self, teams: Vec<Team>, cx: &mut Context<Self>) -> Result<String, String> {
        let Some(api) = self.api.clone() else { return Err("앱이 종료되고 있어요.".into()) };
        let (count, mut existing) = (teams.len(), api.list_teams());
        let mut saved = Ok(());
        for team in teams {
            let team = imported(team, &existing);
            saved = api.save_team(&team);
            if saved.is_err() {
                break;
            }
            existing.push(team);
        }
        // Some may have been saved before one failed.
        self.apply(Action::Teams { teams: api.list_teams() }, cx);
        saved.map(|()| format!("팀 {count}개를 가져왔어요")).map_err(|error| error.message)
    }

    // Work left in worktrees that were cleaned up. `None` without a backend.

    pub fn list_unmerged(&self, folder: &str) -> Option<Reply<Result<Vec<UnmergedPatch>, String>>> {
        Some(self.api.as_ref()?.list_unmerged(folder))
    }

    pub fn apply_unmerged(&self, folder: &str, file: &str) -> Option<Reply<Result<ApplyOutcome, String>>> {
        Some(self.api.as_ref()?.apply_unmerged(folder, file))
    }

    pub fn delete_unmerged(&self, folder: &str, file: &str) -> Option<Reply<Result<(), String>>> {
        Some(self.api.as_ref()?.delete_unmerged(folder, file))
    }
}
