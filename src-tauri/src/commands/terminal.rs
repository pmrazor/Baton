//! The terminal tab.

use baton_core::terminal::{self, TerminalInfo};
use baton_core::Core;
use tauri::State;

#[tauri::command]
pub async fn terminal_open(
    core: State<'_, Core>,
    id: String,
    cwd: String,
    cols: u16,
    rows: u16,
) -> Result<bool, String> {
    terminal::terminal_open(&core, id, cwd, cols, rows).await
}

#[tauri::command]
pub fn terminal_write(core: State<'_, Core>, id: String, data: String) -> Result<(), String> {
    terminal::terminal_write(&core, id, data)
}

#[tauri::command]
pub fn terminal_resize(core: State<'_, Core>, id: String, cols: u16, rows: u16) -> Result<(), String> {
    terminal::terminal_resize(&core, id, cols, rows)
}

#[tauri::command]
pub fn terminal_list(core: State<'_, Core>) -> Vec<TerminalInfo> {
    terminal::terminal_list(&core)
}

#[tauri::command]
pub async fn terminal_close(core: State<'_, Core>, id: String) -> Result<(), String> {
    terminal::terminal_close(&core, id).await
}
