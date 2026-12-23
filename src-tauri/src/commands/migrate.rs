//! "대화 이전하기".

use baton_core::files::FsError;
use baton_core::migrate::{self, Orphan, ScanResult, Summary};
use baton_core::Core;
use tauri::State;

#[tauri::command]
pub async fn migrate_scan(core: State<'_, Core>, workspace: String) -> Result<ScanResult, FsError> {
    migrate::migrate_scan(&core, workspace).await
}

#[tauri::command]
pub async fn migrate_orphans(core: State<'_, Core>) -> Result<Vec<Orphan>, FsError> {
    migrate::migrate_orphans(&core).await
}

#[tauri::command]
pub async fn migrate_apply(
    core: State<'_, Core>,
    old_path: String,
    new_path: String,
    workspace: Option<String>,
) -> Result<Summary, FsError> {
    migrate::migrate_apply(&core, old_path, new_path, workspace).await
}
