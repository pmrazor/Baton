//! What the store needs from the backend, so tests can stand in for the agents.

use std::{future::Future, path::PathBuf, pin::Pin, time::Duration};

use baton_bridge::{Backend, SessionSave};
use baton_model::{AgentInfo, ConfigOption, HubError, Launch, SessionModes};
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
    fn flush_sessions(&self, saves: Vec<SessionSave>, deletes: Vec<(String, String)>, timeout: Duration) -> bool;
    fn shutdown(&self);
}

/// Boxes a backend future, turning the bridge's error into the model's.
fn hub<T: 'static>(reply: impl Future<Output = Result<T, baton_bridge::HubError>> + Send + 'static) -> Reply<Result<T, HubError>> {
    Box::pin(async move {
        reply.await.map_err(|e| HubError {
            message: e.message,
            auth_required: e.auth_required,
            auth_methods: serde_json::from_value(e.auth_methods).unwrap_or_default(),
        })
    })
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

    fn flush_sessions(&self, saves: Vec<SessionSave>, deletes: Vec<(String, String)>, timeout: Duration) -> bool {
        Backend::flush_sessions(self, saves, deletes, timeout)
    }

    fn shutdown(&self) {
        Backend::shutdown(self);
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
