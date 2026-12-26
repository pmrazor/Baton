//! Per-extension JSON key-value storage (`<data>/extension-storage/<ext>/global.json` and
//! `<16-hex-sha256(folder)>.json`). Writes run off async threads with atomic replacement,
//! serialized per file, capped at 5 MB per file.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const MAX_STORAGE_BYTES: usize = 5 * 1024 * 1024;
const LIMIT_ERROR: &str = "저장 공간 한도(5 MB)를 넘었어요.";
const NO_FOLDER_ERROR: &str = "열린 폴더가 없어서 작업 공간 저장소를 쓸 수 없어요.";

#[derive(Default)]
pub struct StorageManager {
    locks: Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>,
}

impl StorageManager {
    pub async fn handle(
        &self,
        data_dir: PathBuf,
        ext: String,
        folder: Option<String>,
        method: String,
        params: Value,
    ) -> Result<Value, String> {
        let path = resolve_storage_path(&data_dir, &ext, folder.as_deref(), &params)?;
        let lock = self.file_lock(&path);
        let guard = lock.lock_owned().await;
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            execute_storage_op(&path, &method, &params)
        })
        .await
        .map_err(|e| format!("저장소 작업을 처리하지 못했어요: {e}"))?
    }

    fn file_lock(&self, path: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut guard = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        guard.entry(path.to_path_buf()).or_default().clone()
    }
}

pub(crate) fn folder_hash_hex(folder: &str) -> String {
    let digest = Sha256::digest(folder.as_bytes());
    let mut out = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn resolve_storage_path(
    data_dir: &Path,
    ext: &str,
    folder: Option<&str>,
    params: &Value,
) -> Result<PathBuf, String> {
    if ext.is_empty() || ext.contains(['/', '\\', '\0']) || ext == "." || ext == ".." {
        return Err("올바르지 않은 확장 id예요.".into());
    }
    let scope = params.get("scope").and_then(Value::as_str).unwrap_or("global");
    let file_name = match scope {
        "global" => "global.json".to_owned(),
        "workspace" => {
            let Some(folder) = folder.filter(|s| !s.is_empty()) else {
                return Err(NO_FOLDER_ERROR.into());
            };
            format!("{}.json", folder_hash_hex(folder))
        }
        _ => return Err(format!("올바르지 않은 저장소 범위예요: {scope}")),
    };
    Ok(data_dir.join("extension-storage").join(ext).join(file_name))
}

fn execute_storage_op(path: &Path, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "storage.get" => {
            let key = require_key(params)?;
            let map = load_map(path)?;
            Ok(map.get(key).cloned().unwrap_or(Value::Null))
        }
        "storage.set" => {
            let key = require_key(params)?;
            let value = params.get("value").cloned().unwrap_or(Value::Null);
            let mut map = load_map(path)?;
            map.insert(key.to_owned(), value);
            save_map(path, &map)?;
            Ok(Value::Null)
        }
        "storage.delete" => {
            let key = require_key(params)?;
            let mut map = load_map(path)?;
            if map.remove(key).is_some() {
                save_map(path, &map)?;
            }
            Ok(Value::Null)
        }
        "storage.keys" => {
            let map = load_map(path)?;
            let keys: Vec<Value> = map.keys().cloned().map(Value::String).collect();
            Ok(Value::Array(keys))
        }
        _ => Err(format!("허용되지 않은 요청이에요: {method}")),
    }
}

fn require_key(params: &Value) -> Result<&str, String> {
    params
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| "저장소 키가 필요해요.".to_owned())
}

fn load_map(path: &Path) -> Result<Map<String, Value>, String> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(e) => return Err(format!("저장소를 읽지 못했어요: {e}")),
    };
    if bytes.len() > MAX_STORAGE_BYTES {
        preserve_broken(path);
        return Ok(Map::new());
    }
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(map)) => Ok(map),
        _ => {
            preserve_broken(path);
            Ok(Map::new())
        }
    }
}

fn preserve_broken(path: &Path) {
    let mut broken = path.as_os_str().to_owned();
    broken.push(".broken");
    let _ = std::fs::rename(path, PathBuf::from(broken));
}

fn save_map(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    let bytes = serde_json::to_vec(map).map_err(|e| format!("저장소 데이터를 직렬화하지 못했어요: {e}"))?;
    if bytes.len() > MAX_STORAGE_BYTES {
        return Err(LIMIT_ERROR.into());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("저장소 폴더를 만들지 못했어요: {e}"))?;
    }
    baton_core::atomic::write_atomic_bytes(path, &bytes)
        .map_err(|e| format!("저장소를 기록하지 못했어요: {e}"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("baton-ext-storage-{name}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn global_and_workspace_storage_round_trip() {
        let tmp = TempDir::new("rt");
        let mgr = StorageManager::default();
        let data = tmp.0.clone();

        // Missing key returns null, keys is [].
        assert_eq!(
            mgr.handle(data.clone(), "demo".into(), None, "storage.get".into(), json!({ "scope": "global", "key": "a" }))
                .await
                .unwrap(),
            Value::Null
        );
        assert_eq!(
            mgr.handle(data.clone(), "demo".into(), None, "storage.keys".into(), json!({ "scope": "global" }))
                .await
                .unwrap(),
            json!([])
        );

        // Set, get, keys, delete on global.
        mgr.handle(
            data.clone(),
            "demo".into(),
            None,
            "storage.set".into(),
            json!({ "scope": "global", "key": "a", "value": { "n": 1 } }),
        )
        .await
        .unwrap();
        assert_eq!(
            mgr.handle(data.clone(), "demo".into(), None, "storage.get".into(), json!({ "scope": "global", "key": "a" }))
                .await
                .unwrap(),
            json!({ "n": 1 })
        );
        assert!(data.join("extension-storage/demo/global.json").is_file());

        // Workspace scope fails without an open folder.
        let err = mgr
            .handle(data.clone(), "demo".into(), None, "storage.get".into(), json!({ "scope": "workspace", "key": "k" }))
            .await
            .unwrap_err();
        assert!(err.contains("폴더"), "unexpected err: {err}");

        // Workspace scope writes <16-hex-sha256(folder)>.json and isolates folders.
        let folder_a = "/tmp/ws-a";
        let folder_b = "/tmp/ws-b";
        mgr.handle(
            data.clone(),
            "demo".into(),
            Some(folder_a.into()),
            "storage.set".into(),
            json!({ "scope": "workspace", "key": "k", "value": "va" }),
        )
        .await
        .unwrap();
        let hex_a = folder_hash_hex(folder_a);
        assert_eq!(hex_a.len(), 16);
        assert!(data.join(format!("extension-storage/demo/{hex_a}.json")).is_file());

        assert_eq!(
            mgr.handle(
                data.clone(),
                "demo".into(),
                Some(folder_b.into()),
                "storage.get".into(),
                json!({ "scope": "workspace", "key": "k" }),
            )
            .await
            .unwrap(),
            Value::Null
        );
        assert_eq!(
            mgr.handle(
                data.clone(),
                "demo".into(),
                Some(folder_a.into()),
                "storage.get".into(),
                json!({ "scope": "workspace", "key": "k" }),
            )
            .await
            .unwrap(),
            json!("va")
        );

        mgr.handle(
            data.clone(),
            "demo".into(),
            None,
            "storage.delete".into(),
            json!({ "scope": "global", "key": "a" }),
        )
        .await
        .unwrap();
        assert_eq!(
            mgr.handle(data.clone(), "demo".into(), None, "storage.keys".into(), json!({ "scope": "global" }))
                .await
                .unwrap(),
            json!([])
        );
    }

    #[tokio::test]
    async fn broken_file_kept_as_broken_and_treated_as_empty() {
        let tmp = TempDir::new("broken");
        let dir = tmp.0.join("extension-storage/demo");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("global.json");
        std::fs::write(&file, b"{not json").unwrap();

        let mgr = StorageManager::default();
        assert_eq!(
            mgr.handle(tmp.0.clone(), "demo".into(), None, "storage.keys".into(), json!({ "scope": "global" }))
                .await
                .unwrap(),
            json!([])
        );
        assert!(dir.join("global.json.broken").is_file());
        assert_eq!(std::fs::read(dir.join("global.json.broken")).unwrap(), b"{not json");

        // Subsequent writes succeed cleanly.
        mgr.handle(
            tmp.0.clone(),
            "demo".into(),
            None,
            "storage.set".into(),
            json!({ "scope": "global", "key": "ok", "value": true }),
        )
        .await
        .unwrap();
        assert_eq!(
            mgr.handle(tmp.0.clone(), "demo".into(), None, "storage.get".into(), json!({ "scope": "global", "key": "ok" }))
                .await
                .unwrap(),
            json!(true)
        );
    }

    #[tokio::test]
    async fn rejects_writes_over_5mb_and_serializes_concurrent_writes() {
        let tmp = TempDir::new("cap");
        let mgr = Arc::new(StorageManager::default());

        // Exceeds 5 MB -> Korean error and file untouched.
        let huge = "x".repeat(MAX_STORAGE_BYTES + 100);
        let err = mgr
            .handle(
                tmp.0.clone(),
                "demo".into(),
                None,
                "storage.set".into(),
                json!({ "scope": "global", "key": "big", "value": huge }),
            )
            .await
            .unwrap_err();
        assert!(err.contains("5 MB"), "err: {err}");
        assert!(!tmp.0.join("extension-storage/demo/global.json").exists());

        // Concurrent writes to the same file do not lose keys.
        let mut tasks = Vec::new();
        for i in 0..20 {
            let mgr = mgr.clone();
            let data = tmp.0.clone();
            tasks.push(tokio::spawn(async move {
                mgr.handle(
                    data,
                    "demo".into(),
                    None,
                    "storage.set".into(),
                    json!({ "scope": "global", "key": format!("k{i}"), "value": i }),
                )
                .await
                .unwrap();
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }
        let keys = mgr
            .handle(tmp.0.clone(), "demo".into(), None, "storage.keys".into(), json!({ "scope": "global" }))
            .await
            .unwrap();
        assert_eq!(keys.as_array().unwrap().len(), 20);
    }
}
