//! The project guide's status and per-workspace mode.

use baton_core::guide::{self, GuideStatus};

#[tauri::command]
pub async fn guide_status(folder: String) -> Result<GuideStatus, String> {
    guide::guide_status(folder).await
}

#[tauri::command]
pub async fn set_guide_mode(folder: String, mode: String) -> Result<(), String> {
    guide::set_guide_mode(folder, mode).await
}
