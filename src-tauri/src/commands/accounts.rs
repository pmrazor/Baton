//! Named accounts per agent and terminal logins.

use std::sync::Arc;

use baton_core::hub::HubError;
use baton_core::ops;
use baton_core::profiles::{Profile, Profiles};
use baton_core::Core;
use tauri::State;

#[tauri::command]
pub fn open_login_terminal(
    core: State<'_, Core>,
    agent_id: String,
    extra_args: Vec<String>,
    profile_id: Option<String>,
) -> Result<(), HubError> {
    ops::open_login_terminal(&core, &agent_id, extra_args, profile_id)
}

#[tauri::command]
pub fn login_profile(core: State<'_, Core>, agent_id: String, profile_id: String) -> Result<(), HubError> {
    ops::login_profile(&core, &agent_id, &profile_id)
}

#[tauri::command]
pub fn list_profiles(core: State<'_, Core>) -> Vec<Profile> {
    core.state::<Arc<Profiles>>().list()
}

#[tauri::command]
pub fn create_profile(core: State<'_, Core>, agent_id: String, name: String) -> Result<Profile, HubError> {
    ops::create_profile(&core, &agent_id, &name)
}

#[tauri::command]
pub fn rename_profile(core: State<'_, Core>, id: String, name: String) -> Result<(), HubError> {
    ops::rename_profile(&core, &id, &name)
}

#[tauri::command]
pub async fn delete_profile(core: State<'_, Core>, agent_id: String, id: String) -> Result<(), HubError> {
    ops::delete_profile(&core, &agent_id, &id).await
}
