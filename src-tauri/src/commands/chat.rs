//! Conversations: sessions, prompts and the agent's questions.

use baton_core::hub::{Hub, HubError, Launch};
use baton_core::ops;
use baton_core::Core;
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn new_session(
    core: State<'_, Core>,
    agent_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<Value, HubError> {
    ops::new_session(&core, &agent_id, &cwd, launch).await
}

#[tauri::command]
pub async fn resume_session(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<Value, HubError> {
    ops::resume_session(&core, &agent_id, &session_id, &cwd, launch).await
}

#[tauri::command]
pub async fn send_prompt(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    text: String,
    attachments: Option<Vec<String>>,
) -> Result<Value, HubError> {
    ops::send_prompt(&core, &agent_id, &session_id, &text, attachments).await
}

#[tauri::command]
pub async fn cancel_prompt(core: State<'_, Core>, agent_id: String, session_id: String) -> Result<(), HubError> {
    ops::cancel_prompt(&core, &agent_id, &session_id).await
}

#[tauri::command]
pub async fn list_agent_sessions(core: State<'_, Core>, cwd: String) -> Result<Vec<Value>, HubError> {
    ops::list_agent_sessions(&core, &cwd).await
}

#[tauri::command]
pub async fn import_session(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    ops::import_session(&core, &agent_id, &session_id, &cwd, launch, team_id).await
}

#[tauri::command]
pub async fn switch_mode(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    cwd: String,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    ops::switch_mode(&core, &agent_id, &session_id, &cwd, team_id).await
}

#[tauri::command]
pub async fn delete_agent_session(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<bool, HubError> {
    ops::delete_agent_session(&core, &agent_id, &session_id, &cwd, launch).await
}

#[tauri::command]
pub fn respond_permission(core: State<'_, Core>, key: String, option_id: Option<String>) -> Result<(), HubError> {
    core.state::<Hub>().respond_permission(&key, option_id)
}

#[tauri::command]
pub fn respond_elicitation(
    core: State<'_, Core>,
    key: String,
    action: String,
    content: Option<Value>,
) -> Result<(), HubError> {
    core.state::<Hub>().respond_elicitation(&key, &action, content)
}

#[tauri::command]
pub async fn set_config_option(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    config_id: String,
    value: Value,
) -> Result<Value, HubError> {
    ops::set_config_option(&core, &agent_id, &session_id, config_id, value).await
}

#[tauri::command]
pub async fn set_mode(
    core: State<'_, Core>,
    agent_id: String,
    session_id: String,
    mode_id: String,
) -> Result<Value, HubError> {
    ops::set_mode(&core, &agent_id, &session_id, mode_id).await
}

/// Off the main thread: an unreachable network drive can take seconds to answer.
#[tauri::command]
pub async fn missing_paths(paths: Vec<String>) -> Result<Vec<String>, String> {
    tauri::async_runtime::spawn_blocking(move || ops::missing_paths(paths)).await.map_err(|e| e.to_string())
}
