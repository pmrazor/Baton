//! Downloadable extensions.

use baton_core::extensions::{self, InstalledExtension, Registry};
use baton_core::files::FsError;
use baton_core::Core;
use tauri::{AppHandle, State};

#[tauri::command]
pub async fn ext_fetch_registry(url: String) -> Result<Registry, FsError> {
    extensions::ext_fetch_registry(url).await
}

#[tauri::command]
pub async fn ext_install(
    app: AppHandle,
    core: State<'_, Core>,
    url: String,
    id: String,
) -> Result<InstalledExtension, FsError> {
    extensions::ext_install(&core, app.package_info().version.to_string(), url, id).await
}

#[tauri::command]
pub async fn ext_uninstall(core: State<'_, Core>, id: String) -> Result<(), FsError> {
    extensions::ext_uninstall(&core, id).await
}

#[tauri::command]
pub async fn ext_set_enabled(core: State<'_, Core>, id: String, enabled: bool) -> Result<(), FsError> {
    extensions::ext_set_enabled(&core, id, enabled).await
}

#[tauri::command]
pub async fn ext_list_installed(core: State<'_, Core>) -> Result<Vec<InstalledExtension>, FsError> {
    extensions::ext_list_installed(&core).await
}

#[tauri::command]
pub async fn ext_read_file(core: State<'_, Core>, id: String, path: String) -> Result<String, FsError> {
    extensions::ext_read_file(&core, id, path).await
}
