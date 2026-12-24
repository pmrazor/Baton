//! Named accounts per agent. Each non-default profile gets its own home
//! folder (passed via the agent's `profileEnv`), so its login is separate.
//! The "default" profile is the user's existing login and has no folder.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const DEFAULT_PROFILE: &str = "default";
/// Key under which a session's profile travels in its launch values.
pub const PROFILE_KEY: &str = "profile";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    /// Home folder owned by another app (e.g. an account adopted from Baton Desktop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<PathBuf>,
}

pub struct Profiles {
    file: PathBuf,
    root: PathBuf,
    list: Mutex<Vec<Profile>>,
}

impl Profiles {
    pub fn load(config_dir: &Path, data_dir: &Path) -> Self {
        let file = config_dir.join("profiles.json");
        let list = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self { file, root: data_dir.join("profiles"), list: Mutex::new(list) }
    }

    fn default_home(&self, agent_id: &str, profile_id: &str) -> Option<PathBuf> {
        if profile_id == DEFAULT_PROFILE || !is_safe_id(profile_id) || !is_safe_id(agent_id) {
            return None;
        }
        Some(self.root.join(agent_id).join(profile_id))
    }

    /// Home folder for a profile; None for the default profile or a bad id.
    pub fn home(&self, agent_id: &str, profile_id: &str) -> Option<PathBuf> {
        let fallback = self.default_home(agent_id, profile_id)?;
        let list = self.list.lock().unwrap();
        let custom = list
            .iter()
            .find(|p| p.id == profile_id && p.agent_id == agent_id)
            .and_then(|p| p.home.clone());
        Some(custom.unwrap_or(fallback))
    }

    pub fn list(&self) -> Vec<Profile> {
        self.list.lock().unwrap().clone()
    }

    pub fn create(&self, agent_id: &str, name: &str) -> Result<Profile, String> {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_millis();
        let profile = Profile {
            id: format!("p{millis}"),
            agent_id: agent_id.into(),
            name: name.trim().into(),
            home: None,
        };
        let mut list = self.list.lock().unwrap();
        list.push(profile.clone());
        self.save(&list)?;
        Ok(profile)
    }

    /// Add profiles whose id is not present yet (e.g. adopted from another app).
    /// Returns the number of profiles added.
    pub fn adopt(&self, incoming: Vec<Profile>) -> Result<usize, String> {
        let mut list = self.list.lock().unwrap();
        let start = list.len();
        for p in incoming {
            if p.id == DEFAULT_PROFILE || !is_safe_id(&p.id) || !is_safe_id(&p.agent_id) {
                continue;
            }
            if list.iter().any(|existing| existing.id == p.id) {
                continue;
            }
            list.push(p);
        }
        let added = list.len() - start;
        if added > 0 {
            if let Err(e) = self.save(&list) {
                list.truncate(start);
                return Err(e);
            }
        }
        Ok(added)
    }

    pub fn rename(&self, id: &str, name: &str) -> Result<(), String> {
        let mut list = self.list.lock().unwrap();
        let p = list.iter_mut().find(|p| p.id == id).ok_or("없는 계정이에요")?;
        p.name = name.trim().into();
        self.save(&list)
    }

    /// Forget the profile. Own accounts also lose their home folder; adopted
    /// accounts (`home: Some(_)`) share another app's folder, so it stays on disk.
    pub fn delete(&self, id: &str) -> Result<Profile, String> {
        let removed = {
            let mut list = self.list.lock().unwrap();
            let idx = list.iter().position(|p| p.id == id).ok_or("없는 계정이에요")?;
            let removed = list.remove(idx);
            if let Err(e) = self.save(&list) {
                list.insert(idx, removed);
                return Err(e);
            }
            removed
        };
        if removed.home.is_none() {
            if let Some(home) = self.default_home(&removed.agent_id, &removed.id) {
                let _ = std::fs::remove_dir_all(home);
            }
        }
        Ok(removed)
    }

    fn save(&self, list: &[Profile]) -> Result<(), String> {
        if let Some(dir) = self.file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
        crate::atomic::write_atomic_bytes(&self.file, text.as_bytes()).map_err(|e| e.to_string())
    }
}

/// Ids become folder names; keep them to plain identifiers.
pub(crate) fn is_safe_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_profiles_with_safe_ids_get_a_home() {
        let p = Profiles::load(Path::new("/nonexistent-config"), Path::new("/data"));
        assert_eq!(p.home("claude", DEFAULT_PROFILE), None);
        assert_eq!(p.home("claude", "../escape"), None);
        assert_eq!(p.home("../claude", "p1"), None);
        assert_eq!(p.home("claude", ""), None);
        assert_eq!(p.home("claude", "p1"), Some(PathBuf::from("/data/profiles/claude/p1")));
    }

    #[test]
    fn profiles_persist_and_delete_their_home() {
        let root = std::env::temp_dir().join(format!("baton-profiles-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (config, data) = (root.join("config"), root.join("data"));

        let profiles = Profiles::load(&config, &data);
        let created = profiles.create("dsh", "  Work  ").unwrap();
        assert_eq!(created.name, "Work");
        profiles.rename(&created.id, "Personal").unwrap();
        assert!(profiles.rename("missing", "x").is_err());

        let reloaded = Profiles::load(&config, &data);
        assert_eq!(reloaded.list().len(), 1);
        assert_eq!(reloaded.list()[0].name, "Personal");

        let home = reloaded.home("dsh", &created.id).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        reloaded.delete(&created.id).unwrap();
        assert!(!home.exists(), "deleting a profile removes its login folder");
        assert!(Profiles::load(&config, &data).list().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn adopted_profile_uses_source_home_and_delete_preserves_it() {
        let root = std::env::temp_dir().join(format!("baton-profiles-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (config, data) = (root.join("native-config"), root.join("native-data"));
        let source_home = root.join("desktop-data/profiles/claude/p1");
        std::fs::create_dir_all(&source_home).unwrap();
        let marker = source_home.join("login-token");
        std::fs::write(&marker, b"keep").unwrap();

        let profiles = Profiles::load(&config, &data);
        let own = profiles.create("claude", "Own").unwrap();
        let own_home = profiles.home("claude", &own.id).unwrap();
        std::fs::create_dir_all(&own_home).unwrap();

        let added = profiles
            .adopt(vec![
                Profile { id: "p1".into(), agent_id: "claude".into(), name: "Work".into(), home: Some(source_home.clone()) },
                Profile { id: "p1".into(), agent_id: "claude".into(), name: "Dup".into(), home: Some(root.join("other")) },
                Profile { id: own.id.clone(), agent_id: "claude".into(), name: "Clash".into(), home: Some(root.join("clash")) },
                Profile { id: DEFAULT_PROFILE.into(), agent_id: "claude".into(), name: "Def".into(), home: Some(source_home.clone()) },
                Profile { id: "../bad".into(), agent_id: "claude".into(), name: "Bad".into(), home: Some(source_home.clone()) },
            ])
            .unwrap();
        assert_eq!(added, 1);
        assert_eq!(profiles.home("claude", "p1"), Some(source_home.clone()));
        assert_eq!(profiles.home("claude", DEFAULT_PROFILE), None);
        assert_eq!(profiles.home("claude", "../bad"), None);

        let reloaded = Profiles::load(&config, &data);
        assert_eq!(reloaded.home("claude", "p1"), Some(source_home.clone()));
        assert_eq!(reloaded.list().iter().find(|p| p.id == "p1").unwrap().name, "Work");

        reloaded.delete("p1").unwrap();
        assert!(marker.is_file(), "deleting an adopted account must keep its shared folder");
        assert!(reloaded.list().iter().all(|p| p.id != "p1"));

        reloaded.delete(&own.id).unwrap();
        assert!(!own_home.exists(), "deleting an own account still removes its folder");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn old_profiles_json_without_home_loads_and_create_omits_home() {
        let root = std::env::temp_dir().join(format!("baton-profiles-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (config, data) = (root.join("config"), root.join("data"));
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(
            config.join("profiles.json"),
            r#"[{"id":"pold","agentId":"claude","name":"Legacy"}]"#,
        )
        .unwrap();

        let profiles = Profiles::load(&config, &data);
        assert_eq!(profiles.list().len(), 1);
        assert_eq!(profiles.list()[0].home, None);
        assert_eq!(profiles.home("claude", "pold"), Some(data.join("profiles/claude/pold")));

        profiles.create("codex", "New").unwrap();
        let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(config.join("profiles.json")).unwrap()).unwrap();
        for item in saved.as_array().unwrap() {
            assert!(item.get("home").is_none(), "None home should be omitted");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
