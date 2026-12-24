//! Chat transcripts, one JSON file per conversation, kept inside the
//! workspace at `<workspace>/.baton/sessions/` so a project's history lives
//! (and is deleted) with the project. `.baton/` git-ignores itself.
//!
//! Older versions stored everything in `<app data>/sessions`; those files are
//! moved into their workspace the first time it is loaded. Conversations
//! whose folder no longer exists stay there and still load.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use serde_json::Value;

use crate::context::Core;

const BATON_DIR: &str = ".baton";

/// Serialises every session file operation. The commands run on blocking
/// threads, so a save and a delete (or two saves) could otherwise interleave.
static SESSIONS_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn sessions_guard() -> MutexGuard<'static, ()> {
    SESSIONS_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs `f` off the async runtime; a join failure becomes `"{failed}: {error}"`.
async fn run_blocking<T: Send + 'static>(
    core: &Core,
    failed: &'static str,
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    core.spawn_blocking(f).await.map_err(|e| format!("{failed}: {e}"))?
}

fn legacy_dir(core: &Core) -> Option<PathBuf> {
    core.options().migrate_legacy.then(|| core.data_dir().join("sessions"))
}

pub(crate) fn sessions_dir(workspace: &str, dir_name: &str) -> PathBuf {
    Path::new(workspace).join(BATON_DIR).join(dir_name)
}

/// `<folder>/.baton/<sub>`, created along with a `.gitignore` keeping `.baton`
/// out of git. Never creates the folder itself: a deleted project stays deleted.
pub fn baton_subdir(folder: &Path, sub: &str) -> Result<PathBuf, String> {
    if !folder.is_dir() {
        return Err(format!("작업 폴더가 없어요: {}", folder.display()));
    }
    let dir = folder.join(BATON_DIR).join(sub);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ignore = folder.join(BATON_DIR).join(".gitignore");
    if !ignore.exists() {
        let _ = std::fs::write(&ignore, "# Baton app data; not part of the project.\n*\n");
    }
    Ok(dir)
}

pub(crate) fn ensure_sessions_dir(workspace: &str, dir_name: &str) -> Result<PathBuf, String> {
    baton_subdir(Path::new(workspace), dir_name)
}

/// Session keys are `agentId:sessionId`; keep file names portable.
pub(crate) fn file_name(key: &str) -> String {
    let safe: String = key
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .collect();
    format!("{safe}.json")
}

pub(crate) fn write_atomic(path: &Path, data: &Value) -> Result<(), String> {
    // Write then rename so a crash mid-write never leaves a truncated file.
    let bytes = serde_json::to_vec(data).map_err(|e| e.to_string())?;
    crate::atomic::write_atomic_bytes(path, &bytes).map_err(|e| e.to_string())
}

fn read_dir_json(dir: &Path) -> Vec<(PathBuf, Value)> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json"))
        .filter_map(|p| match std::fs::read(&p).map(|b| serde_json::from_slice::<Value>(&b)) {
            Ok(Ok(v)) => Some((p, v)),
            // A corrupt file shouldn't hide every other conversation.
            _ => {
                eprintln!("skipping unreadable session file {}", p.display());
                None
            }
        })
        .collect()
}

/// Move app-data conversations into their workspace's `.baton`. A task chat
/// goes with its lead (its own cwd is a temporary worktree).
fn migrate_from(dir: &Path, dir_name: &str) {
    let files = read_dir_json(dir);
    let cwd_by_key: HashMap<String, String> = files
        .iter()
        .filter_map(|(_, v)| Some((v.get("key")?.as_str()?.to_string(), v.get("cwd")?.as_str()?.to_string())))
        .collect();
    for (path, value) in files {
        let workspace = value
            .pointer("/parent/key")
            .and_then(Value::as_str)
            .and_then(|lead| cwd_by_key.get(lead).cloned())
            .or_else(|| value.get("cwd").and_then(Value::as_str).map(str::to_owned));
        let (Some(workspace), Some(key)) = (workspace, value.get("key").and_then(Value::as_str)) else { continue };
        let Ok(target_dir) = ensure_sessions_dir(&workspace, dir_name) else { continue };
        if write_atomic(&target_dir.join(file_name(key)), &value).is_ok() {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub async fn save_session(core: &Core, workspace: String, key: String, data: Value) -> Result<(), String> {
    let dir_name = core.options().sessions_dir;
    run_blocking(core, "대화를 저장하지 못했어요", move || save_in(&workspace, dir_name, &key, &data)).await
}

fn save_in(workspace: &str, dir_name: &str, key: &str, data: &Value) -> Result<(), String> {
    let _guard = sessions_guard();
    let dir = ensure_sessions_dir(workspace, dir_name)?;
    write_atomic(&dir.join(file_name(key)), data)
}

/// Every conversation of these workspaces, plus old ones whose folder is gone.
pub async fn load_sessions(core: &Core, workspaces: Vec<String>) -> Result<Vec<Value>, String> {
    let legacy = legacy_dir(core);
    let dir_name = core.options().sessions_dir;
    run_blocking(core, "대화를 불러오지 못했어요", move || Ok(load_in(legacy.as_deref(), dir_name, &workspaces))).await
}

fn load_in(legacy: Option<&Path>, dir_name: &str, workspaces: &[String]) -> Vec<Value> {
    let _guard = sessions_guard();
    if let Some(dir) = legacy {
        migrate_from(dir, dir_name);
    }
    let mut out: Vec<Value> = Vec::new();
    for ws in workspaces {
        out.extend(read_dir_json(&sessions_dir(ws, dir_name)).into_iter().map(|(_, v)| v));
    }
    if let Some(dir) = legacy {
        out.extend(read_dir_json(dir).into_iter().map(|(_, v)| v));
    }
    out
}

pub async fn delete_session(core: &Core, workspace: String, key: String) -> Result<(), String> {
    let legacy = legacy_dir(core);
    let dir_name = core.options().sessions_dir;
    run_blocking(core, "대화를 삭제하지 못했어요", move || {
        delete_in(&workspace, dir_name, &key, legacy.as_deref())
    })
    .await
}

fn delete_in(workspace: &str, dir_name: &str, key: &str, legacy: Option<&Path>) -> Result<(), String> {
    let _guard = sessions_guard();
    let name = file_name(key);
    let mut paths = vec![sessions_dir(workspace, dir_name).join(&name)];
    if let Some(dir) = legacy {
        paths.push(dir.join(&name));
    }
    for path in paths {
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(e.to_string());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_chats_move_into_their_workspace() {
        let root = std::env::temp_dir().join(format!("baton-history-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy = root.join("legacy");
        let ws = root.join("project");
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = ws.display().to_string();
        let gone = root.join("deleted-project").display().to_string();

        let lead = json!({ "key": "claude:lead", "cwd": ws_s });
        let task = json!({ "key": "dsh:task", "cwd": "/tmp/worktrees/x", "parent": { "key": "claude:lead", "taskId": "t1" } });
        let orphan = json!({ "key": "claude:old", "cwd": gone });
        for v in [&lead, &task, &orphan] {
            write_atomic(&legacy.join(file_name(v["key"].as_str().unwrap())), v).unwrap();
        }

        migrate_from(&legacy, "sessions");

        let moved: Vec<String> = read_dir_json(&sessions_dir(&ws_s, "sessions"))
            .into_iter()
            .map(|(_, v)| v["key"].as_str().unwrap().to_string())
            .collect();
        assert!(moved.contains(&"claude:lead".to_string()));
        assert!(moved.contains(&"dsh:task".to_string()), "a task chat follows its lead");
        assert_eq!(read_dir_json(&legacy).len(), 1, "a chat whose folder is gone stays in app data");
        assert!(!Path::new(&gone).exists(), "a deleted project must not be recreated");
        assert_eq!(std::fs::read_to_string(ws.join(".baton/.gitignore")).unwrap().lines().last(), Some("*"));
        let _ = std::fs::remove_dir_all(&root);
    }

    fn scratch(name: &str) -> (PathBuf, String) {
        let root = std::env::temp_dir().join(format!("baton-history-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let ws = root.join("project");
        std::fs::create_dir_all(&ws).unwrap();
        (root, ws.display().to_string())
    }

    #[test]
    fn save_then_delete_leaves_no_file() {
        let (root, ws) = scratch("save-delete");
        save_in(&ws, "sessions", "claude:s1", &json!({ "key": "claude:s1", "n": 1 })).unwrap();
        let file = sessions_dir(&ws, "sessions").join("claude_s1.json");
        assert!(file.is_file());

        delete_in(&ws, "sessions", "claude:s1", None).unwrap();
        assert!(!file.exists());
        assert_eq!(std::fs::read_dir(sessions_dir(&ws, "sessions")).unwrap().count(), 0);
        delete_in(&ws, "sessions", "claude:s1", None).unwrap();
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn concurrent_saves_of_one_key_leave_one_valid_file() {
        let (root, ws) = scratch("concurrent");
        std::thread::scope(|s| {
            for writer in 0..8 {
                let ws = ws.clone();
                s.spawn(move || {
                    for round in 0..20 {
                        let data = json!({ "key": "claude:race", "writer": writer, "round": round, "pad": "x".repeat(4_000) });
                        save_in(&ws, "sessions", "claude:race", &data).unwrap();
                    }
                });
            }
        });

        let names: Vec<String> = std::fs::read_dir(sessions_dir(&ws, "sessions"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["claude_race.json".to_string()], "no temp files may remain");
        let saved: Value =
            serde_json::from_slice(&std::fs::read(sessions_dir(&ws, "sessions").join("claude_race.json")).unwrap())
                .unwrap();
        assert_eq!(saved["key"], "claude:race");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn migrate_legacy_false_leaves_legacy_sessions_untouched() {
        use std::sync::Arc;
        use crate::context::{tests::Recorder, Dirs, Options};

        let (root, ws) = scratch("no-legacy");
        let data = root.join("data");
        let legacy = data.join("sessions");
        std::fs::create_dir_all(&legacy).unwrap();
        let legacy_file = legacy.join(file_name("claude:old"));
        write_atomic(&legacy_file, &json!({ "key": "claude:old", "cwd": ws })).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let options = Options { migrate_legacy: false, sessions_dir: "sessions" };
        let core = Core::new(
            Dirs { config: root.join("config"), data },
            "0.1.0",
            Arc::<Recorder>::default(),
            rt.handle().clone(),
            options,
        );

        let loaded = rt.block_on(load_sessions(&core, vec![ws.clone()])).unwrap();
        assert!(loaded.is_empty());
        assert!(legacy_file.is_file());
        assert!(!sessions_dir(&ws, "sessions").exists());

        rt.block_on(delete_session(&core, ws, "claude:old".into())).unwrap();
        assert!(legacy_file.is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn custom_sessions_dir_isolates_save_load_delete() {
        use std::sync::Arc;
        use crate::context::{tests::Recorder, Dirs, Options};

        let (root, ws) = scratch("custom-dir");
        let desktop_dir = ensure_sessions_dir(&ws, "sessions").unwrap();
        let desktop_file = desktop_dir.join(file_name("claude:same"));
        write_atomic(&desktop_file, &json!({ "key": "claude:same", "origin": "desktop" })).unwrap();

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let options = Options { migrate_legacy: false, sessions_dir: "native-sessions" };
        let core = Core::new(
            Dirs { config: root.join("config"), data: root.join("data") },
            "0.1.0",
            Arc::<Recorder>::default(),
            rt.handle().clone(),
            options,
        );

        rt.block_on(save_session(&core, ws.clone(), "claude:same".into(), json!({ "key": "claude:same", "origin": "native" })))
            .unwrap();
        let native_file = sessions_dir(&ws, "native-sessions").join(file_name("claude:same"));
        assert!(native_file.is_file());

        let loaded = rt.block_on(load_sessions(&core, vec![ws.clone()])).unwrap();
        assert_eq!(loaded, vec![json!({ "key": "claude:same", "origin": "native" })]);

        let desktop_after_save: Value = serde_json::from_slice(&std::fs::read(&desktop_file).unwrap()).unwrap();
        assert_eq!(desktop_after_save["origin"], "desktop");

        rt.block_on(delete_session(&core, ws, "claude:same".into())).unwrap();
        assert!(!native_file.exists());
        let desktop_after_delete: Value = serde_json::from_slice(&std::fs::read(&desktop_file).unwrap()).unwrap();
        assert_eq!(desktop_after_delete["origin"], "desktop");
        let _ = std::fs::remove_dir_all(&root);
    }
}
