//! Per-workspace edit history kept at `<folder>/.baton/edit-history.json`.
//!
//! Records which files in the folder were modified, by whom and when (capped at
//! [`MAX_ENTRIES`]). Missing, malformed or newer-version files return an empty
//! list without error; newer-version files are never overwritten.

use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Current on-disk schema version.
pub const VERSION: u32 = 1;
/// Maximum number of entries kept per folder.
pub const MAX_ENTRIES: usize = 200;

const FILE_NAME: &str = "edit-history.json";

/// Serialises read/write access to `edit-history.json` across blocking threads.
static HISTORY_LOCK: Mutex<()> = Mutex::new(());

fn guard() -> MutexGuard<'static, ()> {
    HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EditKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditEntry {
    /// Folder-relative, `/`-separated path.
    pub path: String,
    /// `"나"` for the user, or the agent's / team member's display name.
    pub who: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_key: Option<String>,
    pub kind: EditKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed: Option<u32>,
    /// 1-based line number of the edit, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// Epoch milliseconds.
    pub time: u64,
}

/// Outcome of loading `<folder>/.baton/edit-history.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedHistory {
    pub entries: Vec<EditEntry>,
    /// True when the file on disk has a schema version newer than [`VERSION`].
    pub newer_version: bool,
}

#[derive(Serialize)]
struct FileOut<'a> {
    version: u32,
    entries: &'a [EditEntry],
}

/// Parses raw JSON bytes into a [`LoadedHistory`]. Missing/broken input yields an empty list;
/// a version newer than [`VERSION`] sets `newer_version = true`.
pub fn parse_bytes(bytes: &[u8]) -> LoadedHistory {
    let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(bytes) else {
        return LoadedHistory::default();
    };
    let Some(version) = obj.get("version").and_then(Value::as_u64) else {
        return LoadedHistory::default();
    };
    if version > u64::from(VERSION) {
        return LoadedHistory { entries: Vec::new(), newer_version: true };
    }
    if version != u64::from(VERSION) {
        return LoadedHistory::default();
    }
    let Some(items) = obj.get("entries").and_then(Value::as_array) else {
        return LoadedHistory::default();
    };
    let entries = items
        .iter()
        .filter_map(|v| serde_json::from_value::<EditEntry>(v.clone()).ok())
        .take(MAX_ENTRIES)
        .collect();
    LoadedHistory { entries, newer_version: false }
}

/// Reads `<root>/.baton/edit-history.json`. Never fails on missing or broken files.
pub fn load(root: &str) -> Result<LoadedHistory, String> {
    let _lock = guard();
    let path = Path::new(root).join(".baton").join(FILE_NAME);
    match std::fs::read(&path) {
        Ok(bytes) => Ok(parse_bytes(&bytes)),
        Err(_) => Ok(LoadedHistory::default()),
    }
}

/// Atomically writes `<root>/.baton/edit-history.json`, creating `.baton/` with its
/// self-ignoring `.gitignore` if needed. Refuses to overwrite a newer-version file.
pub fn save(root: &str, entries: &[EditEntry]) -> Result<(), String> {
    let _lock = guard();
    let file_path = Path::new(root).join(".baton").join(FILE_NAME);
    if let Ok(existing) = std::fs::read(&file_path) {
        if parse_bytes(&existing).newer_version {
            return Ok(());
        }
    }
    let dir = crate::history::baton_subdir(Path::new(root), "")?;
    let capped = &entries[..entries.len().min(MAX_ENTRIES)];
    let payload = FileOut { version: VERSION, entries: capped };
    let bytes = serde_json::to_vec(&payload).map_err(|e| e.to_string())?;
    crate::atomic::write_atomic_bytes(&dir.join(FILE_NAME), &bytes).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(name: &str) -> (PathBuf, String) {
        let dir = std::env::temp_dir().join(format!("baton-edit-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = dir.to_string_lossy().into_owned();
        (dir, s)
    }

    fn sample_entry(path: &str, time: u64) -> EditEntry {
        EditEntry {
            path: path.to_owned(),
            who: "나".to_owned(),
            session_key: None,
            kind: EditKind::Modified,
            added: Some(5),
            removed: Some(2),
            line: Some(12),
            time,
        }
    }

    #[test]
    fn round_trip_and_gitignore() {
        let (dir, root) = scratch("round-trip");
        assert_eq!(load(&root).unwrap(), LoadedHistory::default());

        let entries = vec![
            sample_entry("src/main.rs", 2_000),
            EditEntry {
                path: "README.md".into(),
                who: "Claude Code".into(),
                session_key: Some("claude:1".into()),
                kind: EditKind::Added,
                added: Some(10),
                removed: Some(0),
                line: None,
                time: 1_000,
            },
        ];
        save(&root, &entries).unwrap();
        assert_eq!(load(&root).unwrap(), LoadedHistory { entries, newer_version: false });
        assert_eq!(std::fs::read_to_string(dir.join(".baton/.gitignore")).unwrap().lines().last(), Some("*"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn broken_and_newer_files() {
        let (dir, root) = scratch("broken-newer");
        let baton = dir.join(".baton");
        std::fs::create_dir_all(&baton).unwrap();
        let file = baton.join(FILE_NAME);

        // Broken JSON -> empty, not newer, can be overwritten.
        std::fs::write(&file, b"{not valid json").unwrap();
        assert_eq!(load(&root).unwrap(), LoadedHistory { entries: vec![], newer_version: false });

        // Wrong shape -> empty, not newer.
        std::fs::write(&file, br#"{"version":1,"entries":"oops"}"#).unwrap();
        assert_eq!(load(&root).unwrap(), LoadedHistory { entries: vec![], newer_version: false });

        // Newer version -> empty, newer_version = true, and save does not overwrite.
        let future = br#"{"version":99,"entries":[{"path":"a.rs"}]}"#;
        std::fs::write(&file, future).unwrap();
        assert_eq!(load(&root).unwrap(), LoadedHistory { entries: vec![], newer_version: true });

        save(&root, &[sample_entry("b.rs", 100)]).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), future);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caps_at_max_entries() {
        let (dir, root) = scratch("cap");
        let entries: Vec<_> = (0..250).map(|i| sample_entry(&format!("f{i}.rs"), i as u64)).collect();
        save(&root, &entries).unwrap();
        let loaded = load(&root).unwrap();
        assert_eq!(loaded.entries.len(), MAX_ENTRIES);
        assert_eq!(loaded.entries[0].path, "f0.rs");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
