//! Attached files: saving pasted ones, previews and opening them.

use std::path::Path;

use baton_core::attachments;
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

/// Let the webview show these images and videos (thumbnails) through the
/// asset protocol. Its scope starts empty; only attached media files join it.
#[tauri::command]
pub fn allow_previews(app: tauri::AppHandle, paths: Vec<String>) -> Vec<String> {
    let scope = app.asset_protocol_scope();
    paths
        .into_iter()
        .filter(|p| {
            let path = Path::new(p);
            attachments::is_previewable(path) && scope.allow_file(path).is_ok()
        })
        .collect()
}

/// Open an attachment in the system's default app.
#[tauri::command]
pub fn open_attachment(app: tauri::AppHandle, path: String) -> Result<(), String> {
    attachments::check_openable(&path)?;
    app.opener().open_path(path, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn save_attachment(workspace: String, name: String, data: String) -> Result<String, String> {
    attachments::save_attachment(workspace, name, data)
}
