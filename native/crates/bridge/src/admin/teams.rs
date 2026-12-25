//! Teams a lead delegates to (`baton_core::teams`).

use std::{collections::HashMap, future::Future};

use baton_core::{hub::Hub, ops, teams::Teams};
use serde_json::Value;

use super::Admin;
use crate::Team;

impl Admin {
    /// Built-in teams first, then the user's.
    pub fn list_teams(&self) -> impl Future<Output = Result<Vec<Team>, String>> + Send + use<> {
        self.block(|message| message, |core| Ok(core.state::<Teams>().all()))
    }

    pub fn save_team(&self, team: Team) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.block(|message| message, move |core| ops::save_team(core, team).map(drop).map_err(|e| e.message))
    }

    pub fn delete_team(&self, id: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.block(|message| message, move |core| ops::delete_team(core, &id).map_err(|e| e.message))
    }

    /// Writes these teams to a `.baton-team.json` file.
    pub fn export_teams(&self, ids: Vec<String>, path: String) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.run(|message| message, |core| async move { ops::teams_export(&core, ids, path).await.map_err(|e| e.message) })
    }

    /// The teams of a team file; nothing is saved.
    pub fn read_team_file(&self, path: String) -> impl Future<Output = Result<Vec<Team>, String>> + Send + use<> {
        self.run(|message| message, |_| async move { ops::teams_import_read(path).await.map_err(|e| e.message) })
    }

    /// The config options each agent reported last, by agent id.
    pub fn agent_options(&self) -> impl Future<Output = Result<HashMap<String, Value>, String>> + Send + use<> {
        self.block(|message| message, |core| Ok(core.state::<Hub>().agent_options()))
    }
}
