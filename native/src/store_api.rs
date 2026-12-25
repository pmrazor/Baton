//! What the store needs from the backend, so tests can stand in for the agents.

use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

use baton_bridge::{Backend, GuideStatus, Imported, MigrateScan, MigrateSummary, Preview, SessionSave};
use baton_model::{
    AgentInfo, ApplyOutcome, ConfigOption, HubError, InboxItem, Launch, MergeReport, Profile, SessionModes, TaskChanges,
    Team, UnmergedPatch,
};
use serde_json::Value;

/// The work starts with the call; dropping the reply doesn't stop it.
pub type Reply<T> = Pin<Box<dyn Future<Output = T> + Send>>;

pub trait Api {
    fn config_dir(&self) -> PathBuf;
    fn list_agents(&self) -> Reply<Result<Vec<AgentInfo>, HubError>>;
    fn new_session(&self, agent: &str, cwd: &str, launch: &Launch) -> Reply<Result<Value, HubError>>;
    fn resume_session(&self, agent: &str, session: &str, cwd: &str, launch: &Launch) -> Reply<Result<Value, HubError>>;
    fn send_prompt(&self, agent: &str, session: &str, text: &str, files: Vec<String>) -> Reply<Result<Value, HubError>>;
    fn cancel_prompt(&self, agent: &str, session: &str) -> Reply<Result<(), HubError>>;
    fn set_config_option(&self, agent: &str, session: &str, id: &str, value: Value) -> Reply<Result<Value, HubError>>;
    fn set_mode(&self, agent: &str, session: &str, mode: &str) -> Reply<Result<Value, HubError>>;
    fn respond_permission(&self, key: &str, option: Option<String>) -> Reply<Result<(), HubError>>;
    fn respond_elicitation(&self, key: &str, action: &str, content: Option<Value>) -> Reply<Result<(), HubError>>;
    fn delete_agent_session(&self, agent: &str, session: &str, cwd: &str, launch: &Launch) -> Reply<Result<bool, HubError>>;
    fn save_session(&self, folder: &str, key: &str, data: Value) -> Reply<Result<(), String>>;
    fn load_sessions(&self, folders: Vec<String>) -> Reply<Result<Vec<Value>, String>>;
    fn delete_session(&self, folder: &str, key: &str) -> Reply<Result<(), String>>;
    /// Writes a pasted image to a file in the folder; returns its path.
    fn save_attachment(&self, folder: &str, name: &str, bytes: Vec<u8>) -> Reply<Result<String, String>>;
    fn flush_sessions(&self, saves: Vec<SessionSave>, deletes: Vec<(String, String)>, timeout: Duration) -> bool;
    fn shutdown(&self);

    // Agent mode. A session is `(agent, session id)`.
    fn new_lead_session(&self, agent: &str, cwd: &str, launch: &Launch, team: &str) -> Reply<Result<Value, HubError>>;
    fn resume_lead_session(&self, session: (&str, &str), cwd: &str, launch: &Launch, team: &str) -> Reply<Result<Value, HubError>>;
    /// `team: None` goes back to a plain chat.
    fn switch_mode(&self, session: (&str, &str), cwd: &str, team: Option<String>) -> Reply<Result<Value, HubError>>;
    fn set_lead_team(&self, session: (&str, &str), team: &str);
    fn handoff_lead(&self, from: (&str, &str), to: (&str, &str));
    fn task_note(&self, task: &str, text: &str);
    fn inbox_push(&self, session: (&str, &str), id: &str, text: &str, files: Vec<String>);
    /// False if the message was delivered already.
    fn inbox_remove(&self, session: (&str, &str), id: &str) -> bool;
    fn inbox_take(&self, session: (&str, &str)) -> Vec<InboxItem>;
    fn merge_task(&self, task: &str, files: Option<Vec<String>>) -> Reply<Result<MergeReport, HubError>>;
    fn discard_task(&self, task: &str) -> Reply<Result<(), HubError>>;
    fn task_changes(&self, task: &str) -> Reply<Result<TaskChanges, HubError>>;
    fn reassign_task(&self, task: &str) -> Reply<Result<(), String>>;
    fn list_teams(&self) -> Vec<Team>;
    fn save_team(&self, team: &Team) -> Result<(), HubError>;
    fn read_team_file(&self, path: &str) -> Reply<Result<Vec<Team>, HubError>>;
    fn list_unmerged(&self, folder: &str) -> Reply<Result<Vec<UnmergedPatch>, String>>;
    fn apply_unmerged(&self, folder: &str, file: &str) -> Reply<Result<ApplyOutcome, String>>;
    fn delete_unmerged(&self, folder: &str, file: &str) -> Reply<Result<(), String>>;

    // The banners about a folder.
    fn guide_status(&self, folder: &str) -> Reply<Result<GuideStatus, String>>;
    fn set_guide_mode(&self, folder: &str, mode: &str) -> Reply<Result<(), String>>;
    fn migrate_scan(&self, folder: &str) -> Reply<Result<MigrateScan, String>>;
    fn migrate_apply(&self, old_path: &str, folder: &str) -> Reply<Result<MigrateSummary, String>>;

    // The shipping app's chats, accounts and teams.
    fn list_profiles(&self) -> Vec<Profile>;
    fn has_import_source(&self) -> Reply<bool>;
    /// Also looks in the `known` folders.
    fn import_preview(&self, known: Vec<String>) -> Reply<Result<Preview, String>>;
    /// How many chats of this folder were never imported.
    fn import_count_new(&self, folder: &str) -> Reply<Result<usize, String>>;
    /// Leaves the files of the `open` conversations alone.
    fn import_apply(&self, folders: Vec<String>, open: Vec<String>) -> Reply<Result<Imported, String>>;
}

/// The same data in another crate's type. The shapes match, so this only fails on a mistake in them.
fn convert<T: serde::de::DeserializeOwned>(value: impl serde::Serialize) -> Result<T, HubError> {
    serde_json::to_value(value).and_then(serde_json::from_value).map_err(|error| HubError {
        message: format!("백엔드의 응답을 읽지 못했어요: {error}"),
        auth_required: false,
        auth_methods: None,
    })
}

fn converted<T, U>(reply: Reply<Result<T, HubError>>) -> Reply<Result<U, HubError>>
where
    T: serde::Serialize + Send + 'static,
    U: serde::de::DeserializeOwned + 'static,
{
    Box::pin(async move { convert(reply.await?) })
}

fn hub_error(e: baton_bridge::HubError) -> HubError {
    HubError {
        message: e.message,
        auth_required: e.auth_required,
        auth_methods: serde_json::from_value(e.auth_methods).unwrap_or_default(),
    }
}

/// Boxes a backend future, turning the bridge's error into the model's.
fn hub<T: 'static>(reply: impl Future<Output = Result<T, baton_bridge::HubError>> + Send + 'static) -> Reply<Result<T, HubError>> {
    Box::pin(async move { reply.await.map_err(hub_error) })
}

fn launch_map(launch: &Launch) -> Option<baton_bridge::Launch> {
    Some(launch.clone().into_iter().collect())
}

impl Api for Backend {
    fn config_dir(&self) -> PathBuf {
        self.core().config_dir().to_path_buf()
    }

    fn list_agents(&self) -> Reply<Result<Vec<AgentInfo>, HubError>> {
        let reply = hub(Backend::list_agents(self));
        Box::pin(async move {
            let agents = reply.await?;
            let parse = |agent| serde_json::to_value(agent).and_then(serde_json::from_value).ok();
            Ok(agents.into_iter().filter_map(parse).collect())
        })
    }

    fn new_session(&self, agent: &str, cwd: &str, launch: &Launch) -> Reply<Result<Value, HubError>> {
        hub(Backend::new_session(self, agent, cwd, launch_map(launch)))
    }

    fn resume_session(&self, agent: &str, session: &str, cwd: &str, launch: &Launch) -> Reply<Result<Value, HubError>> {
        hub(Backend::resume_session(self, agent, session, cwd, launch_map(launch)))
    }

    fn send_prompt(&self, agent: &str, session: &str, text: &str, files: Vec<String>) -> Reply<Result<Value, HubError>> {
        hub(Backend::send_prompt(self, agent, session, text, files))
    }

    fn cancel_prompt(&self, agent: &str, session: &str) -> Reply<Result<(), HubError>> {
        hub(Backend::cancel_prompt(self, agent, session))
    }

    fn set_config_option(&self, agent: &str, session: &str, id: &str, value: Value) -> Reply<Result<Value, HubError>> {
        hub(Backend::set_config_option(self, agent, session, id, value))
    }

    fn set_mode(&self, agent: &str, session: &str, mode: &str) -> Reply<Result<Value, HubError>> {
        hub(Backend::set_mode(self, agent, session, mode))
    }

    fn respond_permission(&self, key: &str, option: Option<String>) -> Reply<Result<(), HubError>> {
        hub(Backend::respond_permission(self, key, option))
    }

    fn respond_elicitation(&self, key: &str, action: &str, content: Option<Value>) -> Reply<Result<(), HubError>> {
        hub(Backend::respond_elicitation(self, key, action, content))
    }

    fn delete_agent_session(&self, agent: &str, session: &str, cwd: &str, launch: &Launch) -> Reply<Result<bool, HubError>> {
        hub(Backend::delete_agent_session(self, agent, session, cwd, launch_map(launch)))
    }

    fn save_session(&self, folder: &str, key: &str, data: Value) -> Reply<Result<(), String>> {
        Box::pin(Backend::save_session(self, folder, key, data))
    }

    fn load_sessions(&self, folders: Vec<String>) -> Reply<Result<Vec<Value>, String>> {
        Box::pin(Backend::load_sessions(self, folders))
    }

    fn delete_session(&self, folder: &str, key: &str) -> Reply<Result<(), String>> {
        Box::pin(Backend::delete_session(self, folder, key))
    }

    fn save_attachment(&self, folder: &str, name: &str, bytes: Vec<u8>) -> Reply<Result<String, String>> {
        Box::pin(self.work().save_attachment(folder, name, bytes))
    }

    fn flush_sessions(&self, saves: Vec<SessionSave>, deletes: Vec<(String, String)>, timeout: Duration) -> bool {
        Backend::flush_sessions(self, saves, deletes, timeout)
    }

    fn shutdown(&self) {
        Backend::shutdown(self);
    }

    fn new_lead_session(&self, agent: &str, cwd: &str, launch: &Launch, team: &str) -> Reply<Result<Value, HubError>> {
        hub(Backend::new_lead_session(self, agent, cwd, launch_map(launch), team))
    }

    fn resume_lead_session(&self, session: (&str, &str), cwd: &str, launch: &Launch, team: &str) -> Reply<Result<Value, HubError>> {
        hub(Backend::resume_lead_session(self, session, cwd, launch_map(launch), team))
    }

    fn switch_mode(&self, session: (&str, &str), cwd: &str, team: Option<String>) -> Reply<Result<Value, HubError>> {
        hub(Backend::switch_mode(self, session, cwd, team))
    }

    fn set_lead_team(&self, session: (&str, &str), team: &str) {
        Backend::set_lead_team(self, session, team);
    }

    fn handoff_lead(&self, from: (&str, &str), to: (&str, &str)) {
        Backend::handoff_lead(self, from, to);
    }

    fn task_note(&self, task: &str, text: &str) {
        Backend::task_note(self, task, text);
    }

    fn inbox_push(&self, session: (&str, &str), id: &str, text: &str, files: Vec<String>) {
        Backend::inbox_push(self, session, id.to_owned(), text.to_owned(), files);
    }

    fn inbox_remove(&self, session: (&str, &str), id: &str) -> bool {
        Backend::inbox_remove(self, session, id)
    }

    fn inbox_take(&self, session: (&str, &str)) -> Vec<InboxItem> {
        let taken = Backend::inbox_take(self, session).into_iter();
        taken.map(|m| InboxItem { id: m.id, text: m.text, attachments: m.attachments }).collect()
    }

    fn merge_task(&self, task: &str, files: Option<Vec<String>>) -> Reply<Result<MergeReport, HubError>> {
        converted(hub(Backend::merge_task(self, task, files)))
    }

    fn discard_task(&self, task: &str) -> Reply<Result<(), HubError>> {
        let reply = Backend::discard_task(self, task);
        hub(async move { reply.await.map(drop) })
    }

    fn task_changes(&self, task: &str) -> Reply<Result<TaskChanges, HubError>> {
        converted(hub(Backend::task_changes(self, task)))
    }

    fn reassign_task(&self, task: &str) -> Reply<Result<(), String>> {
        Box::pin(Backend::reassign_task(self, task))
    }

    fn list_teams(&self) -> Vec<Team> {
        Backend::list_teams(self).into_iter().filter_map(|team| convert(team).ok()).collect()
    }

    fn save_team(&self, team: &Team) -> Result<(), HubError> {
        Backend::save_team(self, convert(team)?).map(drop).map_err(hub_error)
    }

    fn read_team_file(&self, path: &str) -> Reply<Result<Vec<Team>, HubError>> {
        converted(hub(Backend::teams_import_read(self, path.to_owned())))
    }

    fn list_unmerged(&self, folder: &str) -> Reply<Result<Vec<UnmergedPatch>, String>> {
        let reply = Backend::list_unmerged(self, folder);
        Box::pin(async move { convert(reply.await?).map_err(|e| e.message) })
    }

    fn apply_unmerged(&self, folder: &str, file: &str) -> Reply<Result<ApplyOutcome, String>> {
        let reply = Backend::apply_unmerged(self, folder, file);
        Box::pin(async move { convert(reply.await?).map_err(|e| e.message) })
    }

    fn delete_unmerged(&self, folder: &str, file: &str) -> Reply<Result<(), String>> {
        Box::pin(Backend::delete_unmerged(self, folder, file))
    }

    fn guide_status(&self, folder: &str) -> Reply<Result<GuideStatus, String>> {
        Box::pin(Backend::guide_status(self, folder))
    }

    fn set_guide_mode(&self, folder: &str, mode: &str) -> Reply<Result<(), String>> {
        Box::pin(Backend::set_guide_mode(self, folder, mode))
    }

    fn migrate_scan(&self, folder: &str) -> Reply<Result<MigrateScan, String>> {
        Box::pin(self.admin().migrate_scan(folder.to_owned()))
    }

    fn migrate_apply(&self, old_path: &str, folder: &str) -> Reply<Result<MigrateSummary, String>> {
        let folder = folder.to_owned();
        Box::pin(self.admin().migrate_apply(old_path.to_owned(), folder.clone(), Some(folder)))
    }

    fn list_profiles(&self) -> Vec<Profile> {
        Backend::list_profiles(self).into_iter().filter_map(|profile| convert(profile).ok()).collect()
    }

    fn has_import_source(&self) -> Reply<bool> {
        let reply = self.has_desktop_source();
        Box::pin(async move { reply.await.unwrap_or_default() })
    }

    fn import_preview(&self, known: Vec<String>) -> Reply<Result<Preview, String>> {
        Box::pin(Backend::import_preview(self, known))
    }

    fn import_count_new(&self, folder: &str) -> Reply<Result<usize, String>> {
        Box::pin(Backend::import_count_new(self, folder.to_owned()))
    }

    fn import_apply(&self, folders: Vec<String>, open: Vec<String>) -> Reply<Result<Imported, String>> {
        Box::pin(Backend::import_apply(self, folders, open))
    }
}

/// What opening a session returns.
pub struct Opened {
    /// Empty when an earlier session was resumed.
    pub session_id: String,
    pub config_options: Vec<ConfigOption>,
    pub modes: Option<SessionModes>,
}

impl Opened {
    pub fn parse(mut reply: Value) -> Self {
        Self {
            session_id: reply["sessionId"].as_str().unwrap_or_default().to_owned(),
            config_options: config_options(&mut reply).unwrap_or_default(),
            modes: serde_json::from_value(reply["modes"].take()).ok(),
        }
    }
}

/// The options in a reply; ones of an unknown shape are skipped.
pub fn config_options(reply: &mut Value) -> Option<Vec<ConfigOption>> {
    let Value::Array(all) = reply.get_mut("configOptions")?.take() else { return None };
    Some(all.into_iter().filter_map(|option| serde_json::from_value(option).ok()).collect())
}
