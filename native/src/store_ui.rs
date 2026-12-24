//! What the app remembers besides conversations: `ui.json` in the config folder.

use baton_core::atomic::write_atomic_bytes;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use baton_model::{AUTO_TEAM, Launch};
use serde_json::{Value, json};

#[derive(Clone, Debug, PartialEq)]
pub struct UiState {
    pub folders: Vec<String>,
    pub folder: Option<String>,
    pub active: Option<String>,
    /// The agent new chats use unless the user picks one.
    pub last_agent: Option<String>,
    /// Launch options per agent, for its next new chat.
    pub launch: BTreeMap<String, Launch>,
    /// New chats open in agent mode, with this team.
    pub agent_mode: bool,
    pub team: String,
}

impl Default for UiState {
    fn default() -> Self {
        Self {
            folders: Vec::new(),
            folder: None,
            active: None,
            last_agent: None,
            launch: BTreeMap::new(),
            agent_mode: false,
            team: AUTO_TEAM.to_owned(),
        }
    }
}

impl UiState {
    /// Missing or odd fields become empty.
    pub fn parse(value: &Value) -> Self {
        let string = |key: &str| value[key].as_str().map(str::to_owned);
        let strings = |map: &Value| -> Launch {
            let entries = map.as_object().into_iter().flatten();
            entries.filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()
        };
        Self {
            folders: value["folders"].as_array().into_iter().flatten().filter_map(|f| Some(f.as_str()?.to_owned())).collect(),
            folder: string("folder"),
            active: string("active"),
            last_agent: string("lastAgent"),
            launch: value["launch"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), strings(v))).collect(),
            agent_mode: value["agentMode"].as_bool().unwrap_or(false),
            team: string("team").unwrap_or_else(|| AUTO_TEAM.to_owned()),
        }
    }

    fn to_value(&self) -> Value {
        json!({
            "folders": self.folders,
            "folder": self.folder,
            "active": self.active,
            "lastAgent": self.last_agent,
            "launch": self.launch,
            "agentMode": self.agent_mode,
            "team": self.team,
        })
    }
}

/// The file. Clones share the lock that keeps an older version from replacing a newer one.
#[derive(Clone)]
pub struct UiFile {
    path: PathBuf,
    written: Arc<Mutex<u64>>,
}

impl UiFile {
    pub fn new(config_dir: &Path) -> Self {
        Self { path: config_dir.join("ui.json"), written: Arc::default() }
    }

    pub fn read(&self) -> UiState {
        let value = std::fs::read(&self.path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        UiState::parse(&value.unwrap_or_default())
    }

    /// Blocks on the disk. `version` grows with every write; an outdated one is skipped.
    pub fn write(&self, version: u64, ui: &UiState) {
        let mut written = self.written.lock().unwrap_or_else(|e| e.into_inner());
        if version <= *written {
            return;
        }
        let folder = self.path.parent().map_or(Ok(()), std::fs::create_dir_all);
        match folder.and_then(|()| write_atomic_bytes(&self.path, ui.to_value().to_string().as_bytes())) {
            Ok(()) => *written = version,
            Err(error) => eprintln!("화면 상태를 저장하지 못했어요: {error}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_odd_files() {
        let ui = UiState {
            folders: vec!["/가".into(), "/나".into()],
            folder: Some("/나".into()),
            active: Some("claude:1".into()),
            last_agent: Some("claude".into()),
            launch: BTreeMap::from([("claude".into(), Launch::from([("profile".into(), "work".into())]))]),
            agent_mode: true,
            team: "mine".into(),
        };
        assert_eq!(UiState::parse(&ui.to_value()), ui);
        assert_eq!(UiState::parse(&json!({ "folders": [1, "/a"], "folder": 3, "launch": [] })).folders, ["/a"]);
        assert_eq!(UiState::parse(&Value::Null), UiState::default());
    }

    #[test]
    fn an_older_version_never_replaces_a_newer_one() {
        let dir = std::env::temp_dir().join(format!("baton-ui-{}", std::process::id()));
        let file = UiFile::new(&dir);
        let ui = |folder: &str| UiState { folder: Some(folder.into()), ..Default::default() };
        file.write(2, &ui("new"));
        file.write(1, &ui("old"));
        assert_eq!(file.read(), ui("new"));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
