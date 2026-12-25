//! Agent mode commands: lead conversations, their tasks, the inbox, teams, unmerged work and the
//! project guide.

use std::future::Future;

use baton_core::guide::{self, GuideStatus};
use baton_core::hub::{HubError, Launch};
use baton_core::ops;
use baton_core::orchestra::{InboxItem, Orchestra};
use baton_core::teams::{Team, Teams};
use baton_core::worktree::{ApplyOutcome, UnmergedPatch};
use serde_json::Value;

use crate::Backend;

type Session<'a> = (&'a str, &'a str);

fn own((agent, session): Session) -> (String, String) {
    (agent.to_owned(), session.to_owned())
}

impl Backend {
    pub fn new_lead_session(
        &self,
        agent: &str,
        cwd: &str,
        launch: Option<Launch>,
        team: &str,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let (agent, cwd, team) = (agent.to_owned(), cwd.to_owned(), team.to_owned());
        self.spawn_hub(move |core| async move { ops::new_lead_session(&core, &agent, &cwd, launch, &team).await })
    }

    pub fn resume_lead_session(
        &self,
        session: Session,
        cwd: &str,
        launch: Option<Launch>,
        team: &str,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let ((agent, session), cwd, team) = (own(session), cwd.to_owned(), team.to_owned());
        self.spawn_hub(move |core| async move {
            ops::resume_lead_session(&core, &agent, &session, &cwd, launch, &team).await
        })
    }

    /// Reattaches a running conversation as a lead of `team`, or as a plain chat.
    pub fn switch_mode(
        &self,
        session: Session,
        cwd: &str,
        team: Option<String>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let ((agent, session), cwd) = (own(session), cwd.to_owned());
        self.spawn_hub(move |core| async move { ops::switch_mode(&core, &agent, &session, &cwd, team).await })
    }

    pub fn set_lead_team(&self, (agent, session): Session, team: &str) {
        self.core.state::<Orchestra>().set_team(agent, session, team);
    }

    /// Gives every task of one lead to another.
    pub fn handoff_lead(&self, from: Session, to: Session) {
        self.core.state::<Orchestra>().handoff_lead(from.0, from.1, to.0, to.1);
    }

    /// The user wrote in a task's own chat; the lead sees it with the task's result.
    pub fn task_note(&self, task: &str, text: &str) {
        self.core.state::<Orchestra>().add_note(task, text);
    }

    pub fn inbox_push(&self, (agent, session): Session, id: String, text: String, files: Vec<String>) {
        ops::inbox_push(&self.core, agent, session, id, text, Some(files));
    }

    pub fn inbox_remove(&self, (agent, session): Session, id: &str) -> bool {
        self.core.state::<Orchestra>().inbox_remove(agent, session, id)
    }

    pub fn inbox_take(&self, (agent, session): Session) -> Vec<InboxItem> {
        self.core.state::<Orchestra>().inbox_take(agent, session)
    }

    /// `files: None` merges everything left.
    pub fn merge_task(
        &self,
        task: &str,
        files: Option<Vec<String>>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let task = task.to_owned();
        self.spawn_hub(move |core| async move { ops::merge_task(&core, &task, files).await })
    }

    pub fn task_changes(&self, task: &str) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let task = task.to_owned();
        self.spawn_hub(move |core| async move { ops::task_changes(&core, &task).await })
    }

    pub fn discard_task(&self, task: &str) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let task = task.to_owned();
        self.spawn_hub(move |core| async move { ops::discard_task(&core, &task).await })
    }

    /// Moves a stalled running task to another member of the lead's team.
    pub fn reassign_task(&self, task: &str) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let task = task.to_owned();
        self.spawn_str(move |core| async move { core.state::<Orchestra>().reassign_task(&task, None).await })
    }

    pub fn list_teams(&self) -> Vec<Team> {
        self.core.state::<Teams>().all()
    }

    pub fn save_team(&self, team: Team) -> Result<Team, HubError> {
        ops::save_team(&self.core, team)
    }

    pub fn teams_import_read(&self, path: String) -> impl Future<Output = Result<Vec<Team>, HubError>> + Send + 'static {
        self.spawn_hub(move |_| ops::teams_import_read(path))
    }

    /// Whether the folder has a project guide, and what the user chose about making one.
    pub fn guide_status(&self, folder: &str) -> impl Future<Output = Result<GuideStatus, String>> + Send + 'static {
        let folder = folder.to_owned();
        self.spawn_str(move |_| guide::guide_status(folder))
    }

    /// `mode` is "ask", "auto" or "off".
    pub fn set_guide_mode(&self, folder: &str, mode: &str) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let (folder, mode) = (folder.to_owned(), mode.to_owned());
        self.spawn_str(move |_| guide::set_guide_mode(folder, mode))
    }

    pub fn list_unmerged(&self, folder: &str) -> impl Future<Output = Result<Vec<UnmergedPatch>, String>> + Send + 'static {
        let folder = folder.to_owned();
        self.spawn_str(move |_| ops::list_unmerged(folder))
    }

    pub fn apply_unmerged(
        &self,
        folder: &str,
        file: &str,
    ) -> impl Future<Output = Result<ApplyOutcome, String>> + Send + 'static {
        let (folder, file) = (folder.to_owned(), file.to_owned());
        self.spawn_str(move |_| ops::apply_unmerged(folder, file))
    }

    pub fn delete_unmerged(&self, folder: &str, file: &str) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let (folder, file) = (folder.to_owned(), file.to_owned());
        self.spawn_str(move |_| ops::delete_unmerged(folder, file))
    }
}
