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
