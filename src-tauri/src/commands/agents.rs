//! Installed agents, their adapters and logins.

use std::collections::HashMap;

use baton_core::agents::{self, AdapterCheck};
use baton_core::hub::{AgentInfo, Hub, HubError};
use baton_core::ops::{self, AgentCliInfo};
use baton_core::Core;
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn list_agents(core: State<'_, Core>) -> Result<Vec<AgentInfo>, HubError> {
    Ok(core.state::<Hub>().list().await)
}

/// How this copy of Baton was installed, so the UI knows whether the updater
/// can replace it: "appimage" (Linux AppImage, self-updating), "package"
/// (deb/rpm/pacman install, updated by the system package manager) or
/// "bundle" (macOS/Windows installers).
#[tauri::command]
pub fn app_install_kind() -> &'static str {
    install_kind(cfg!(target_os = "linux"), std::env::var_os("APPIMAGE").is_some())
}

fn install_kind(linux: bool, appimage: bool) -> &'static str {
    match (linux, appimage) {
        (false, _) => "bundle",
        (true, true) => "appimage",
        (true, false) => "package",
    }
}

#[tauri::command]
pub async fn refresh_agents(core: State<'_, Core>) -> Result<Vec<AgentInfo>, HubError> {
    ops::refresh_agents(&core).await
}

#[tauri::command]
pub fn install_agent(core: State<'_, Core>, agent_id: String) -> Result<(), HubError> {
    ops::install_agent(&core, &agent_id)
}

#[tauri::command]
pub fn agents_config_path(core: State<'_, Core>) -> Result<String, String> {
    Ok(agents::config_path(core.config_dir()).display().to_string())
}

#[tauri::command]
pub async fn agent_cli_info(core: State<'_, Core>, agent_id: String) -> Result<AgentCliInfo, HubError> {
    ops::agent_cli_info(&core, &agent_id).await
}

#[tauri::command]
pub async fn set_agent_use_system_cli(core: State<'_, Core>, agent_id: String, enabled: bool) -> Result<(), String> {
    ops::set_agent_use_system_cli(&core, agent_id, enabled).await
}

#[tauri::command]
pub async fn adapter_info(core: State<'_, Core>, agent_id: String) -> Result<Option<(String, String)>, String> {
    ops::adapter_info(&core, agent_id).await
}

/// Newest adapter package version on npm (None when offline).
#[tauri::command]
pub async fn adapter_check(core: State<'_, Core>, agent_id: String) -> Result<AdapterCheck, String> {
    agents::adapter_check(core.config_dir(), &agent_id).await
}

#[tauri::command]
pub async fn adapter_update(core: State<'_, Core>, agent_id: String, version: String) -> Result<(), String> {
    ops::adapter_update(&core, agent_id, version).await
}

/// Each agent's last reported config options (models, modes, effort).
#[tauri::command]
pub fn agent_options(core: State<'_, Core>) -> HashMap<String, Value> {
    core.state::<Hub>().agent_options()
}

#[tauri::command]
pub async fn stop_agent(core: State<'_, Core>, agent_id: String) -> Result<(), HubError> {
    core.state::<Hub>().stop(&agent_id).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::install_kind;

    #[test]
    fn install_kind_by_platform() {
        assert_eq!(install_kind(false, false), "bundle");
        assert_eq!(install_kind(false, true), "bundle");
        assert_eq!(install_kind(true, true), "appimage");
        assert_eq!(install_kind(true, false), "package");
    }
}
