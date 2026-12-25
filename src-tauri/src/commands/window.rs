use std::collections::BTreeMap;

use baton_core::ops::RecentFolder;
use baton_core::Core;
use tauri::State;

/// Fills the macOS "최근 폴더 열기" submenu; other platforms draw their own menu.
/// Sync, so it runs on the main thread, where menus live, and calls apply in order.
#[tauri::command]
pub fn set_recent_folders(app: tauri::AppHandle, folders: Vec<RecentFolder>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return crate::app_menu::set_recent_folders(&app, &folders).map_err(|e| e.to_string());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, folders);
        Ok(())
    }
}

/// Moves the macOS traffic lights to fit the pro or simple title bar.
#[tauri::command]
pub fn set_pro_title_bar(window: tauri::WebviewWindow, pro: bool) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    return crate::traffic_lights::set_pro(&window, pro).map_err(|e| e.to_string());
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (window, pro);
        Ok(())
    }
}

/// Exports the webview's localStorage choices to `ui-settings.json`.
#[tauri::command]
pub async fn save_ui_settings(core: State<'_, Core>, values: BTreeMap<String, String>) -> Result<(), String> {
    baton_core::ui_settings::save(&core, values).await
}
