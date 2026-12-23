//! Team rosters.

use baton_core::hub::HubError;
use baton_core::ops;
use baton_core::teams::{Team, Teams};
use baton_core::Core;
use tauri::State;

#[tauri::command]
pub fn list_teams(core: State<'_, Core>) -> Vec<Team> {
    core.state::<Teams>().all()
}

#[tauri::command]
pub fn save_team(core: State<'_, Core>, team: Team) -> Result<Team, HubError> {
    ops::save_team(&core, team)
}

#[tauri::command]
pub fn delete_team(core: State<'_, Core>, id: String) -> Result<(), HubError> {
    ops::delete_team(&core, &id)
}

#[tauri::command]
pub async fn teams_export(core: State<'_, Core>, team_ids: Vec<String>, path: String) -> Result<(), HubError> {
    ops::teams_export(&core, team_ids, path).await
}

#[tauri::command]
pub async fn teams_import_read(path: String) -> Result<Vec<Team>, HubError> {
    ops::teams_import_read(path).await
}
