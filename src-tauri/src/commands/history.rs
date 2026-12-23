//! Chat transcripts.

use baton_core::{history, Core};
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn save_session(core: State<'_, Core>, workspace: String, key: String, data: Value) -> Result<(), String> {
    history::save_session(&core, workspace, key, data).await
}

#[tauri::command]
pub async fn load_sessions(core: State<'_, Core>, workspaces: Vec<String>) -> Result<Vec<Value>, String> {
    history::load_sessions(&core, workspaces).await
}

#[tauri::command]
pub async fn delete_session(core: State<'_, Core>, workspace: String, key: String) -> Result<(), String> {
    history::delete_session(&core, workspace, key).await
}
