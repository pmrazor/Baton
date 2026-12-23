//! Agent mode: lead sessions, their tasks, the inbox and unmerged work.

use baton_core::hub::{HubError, Launch};
use baton_core::ops;
use baton_core::orchestra::{InboxItem, Orchestra};
use baton_core::worktree::{ApplyOutcome, UnmergedPatch};
use baton_core::Core;
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn new_lead_session(
    core: State<'_, Core>,
    agent_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: String,
) -> Result<Value, HubError> {
    ops::new_lead_session(&core, &agent_id, &cwd, launch, &team_id).await
}

#[tauri::command]
pub async fn resume_lead_session(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: String,
) -> Result<Value, HubError> {
    ops::resume_lead_session(&core, &agent_id, &session_id, &cwd, launch, &team_id).await
}

/// Move a stalled running task to another team member (the lead's team).
#[tauri::command]
pub async fn reassign_task(core: State<'_, Core>, task_id: String, member_id: Option<String>) -> Result<(), String> {
    core.state::<Orchestra>().reassign_task(&task_id, member_id).await
}

/// Change the team of a running lead conversation.
#[tauri::command]
pub fn set_lead_team(core: State<'_, Core>, agent_id: String, session_id: String, team_id: String) {
    core.state::<Orchestra>().set_team(&agent_id, &session_id, &team_id);
}

/// Reassign every task of one lead session to its replacement lead.
#[tauri::command]
pub fn handoff_lead(
    core: State<'_, Core>,
    from_agent_id: String,
    from_session_id: String,
    to_agent_id: String,
    to_session_id: String,
) {
    core.state::<Orchestra>().handoff_lead(&from_agent_id, &from_session_id, &to_agent_id, &to_session_id);
}

/// The user wrote in a task's own chat; the lead sees it with the task's result.
#[tauri::command]
pub fn task_note(core: State<'_, Core>, task_id: String, text: String) {
    core.state::<Orchestra>().add_note(&task_id, &text);
}

#[tauri::command]
pub fn inbox_push(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    id: String,
    text: String,
    attachments: Option<Vec<String>>,
) {
    ops::inbox_push(&core, &agent_id, &session_id, id, text, attachments);
}

#[tauri::command]
pub fn inbox_remove(core: State<'_, Core>, agent_id: String, session_id: String, id: String) -> bool {
    core.state::<Orchestra>().inbox_remove(&agent_id, &session_id, &id)
}

#[tauri::command]
pub fn inbox_take(core: State<'_, Core>, agent_id: String, session_id: String) -> Vec<InboxItem> {
    core.state::<Orchestra>().inbox_take(&agent_id, &session_id)
}

#[tauri::command]
pub async fn merge_task(
    core: State<'_, Core>,
    task_id: String,
    files: Option<Vec<String>>,
) -> Result<Value, HubError> {
    ops::merge_task(&core, &task_id, files).await
}

#[tauri::command]
pub async fn task_changes(core: State<'_, Core>, task_id: String) -> Result<Value, HubError> {
    ops::task_changes(&core, &task_id).await
}

#[tauri::command]
pub async fn discard_task(core: State<'_, Core>, task_id: String) -> Result<Value, HubError> {
    ops::discard_task(&core, &task_id).await
}

#[tauri::command]
pub async fn list_unmerged(workspace: String) -> Result<Vec<UnmergedPatch>, String> {
    ops::list_unmerged(workspace).await
}

#[tauri::command]
pub async fn apply_unmerged(workspace: String, file: String) -> Result<ApplyOutcome, String> {
    ops::apply_unmerged(workspace, file).await
}

#[tauri::command]
pub async fn delete_unmerged(workspace: String, file: String) -> Result<(), String> {
    ops::delete_unmerged(workspace, file).await
}
