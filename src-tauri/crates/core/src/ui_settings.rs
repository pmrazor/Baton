//! `<config>/ui-settings.json`: the choices the web front end keeps only in its
//! localStorage, exported so that another front end can read them.
//!
//! `{ "version": 1, "savedAt": <ms>, "values": { "<key>": "<raw string>" } }`

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::atomic::write_atomic_bytes;
use crate::Core;

const FILE_NAME: &str = "ui-settings.json";
const VERSION: u32 = 1;
const KEY_PREFIX: &str = "baton.";
/// Largest file written.
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UiSettings {
    version: u32,
    saved_at: u64,
    values: BTreeMap<String, String>,
}

/// Replaces the exported settings with `values` (the raw strings; keys outside
/// `baton.` are dropped). The file is left alone if it already holds them.
pub async fn save(core: &Core, values: BTreeMap<String, String>) -> Result<(), String> {
    let dir = core.config_dir().to_path_buf();
    core.spawn_blocking(move || save_in(&dir, values))
        .await
        .map_err(|e| format!("화면 설정을 저장하지 못했어요: {e}"))?
}

fn save_in(dir: &Path, mut values: BTreeMap<String, String>) -> Result<(), String> {
    values.retain(|key, _| key.starts_with(KEY_PREFIX));
    let path = dir.join(FILE_NAME);
    let saved = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice::<UiSettings>(&bytes).ok());
    if saved.is_some_and(|saved| saved.version == VERSION && saved.values == values) {
        return Ok(());
    }
    let saved_at = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
    let file = UiSettings { version: VERSION, saved_at, values };
    let bytes = serde_json::to_vec_pretty(&file).map_err(|e| format!("화면 설정을 저장하지 못했어요: {e}"))?;
    if bytes.len() > MAX_BYTES {
        return Err("화면 설정이 너무 커서 저장할 수 없어요. (최대 1MB)".to_string());
    }
    std::fs::create_dir_all(dir)
        .and_then(|()| write_atomic_bytes(&path, &bytes))
        .map_err(|e| format!("화면 설정을 저장하지 못했어요: {e}"))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use serde_json::{json, Value};

    use super::*;
    use crate::context::tests::Recorder;
    use crate::{Dirs, Options};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baton-ui-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn values(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn read(dir: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(dir.join(FILE_NAME)).unwrap()).unwrap()
    }

    #[test]
    fn saves_raw_strings_into_the_config_dir() {
        let root = temp_dir("core");
        let dirs = Dirs { config: root.join("config"), data: root.join("data") };
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let core = Core::new(dirs, "1.2.3", Arc::<Recorder>::default(), rt.handle().clone(), Options::default());
        let input = values(&[("baton.uiMode", "\"pro\""), ("baton.blame", "1"), ("other.key", "x")]);
        rt.block_on(save(&core, input)).unwrap();

        let file = read(core.config_dir());
        assert_eq!(file["version"], 1);
        assert!(file["savedAt"].as_u64().unwrap() > 0);
        assert_eq!(file["values"], json!({ "baton.blame": "1", "baton.uiMode": "\"pro\"" }));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn writes_only_when_the_values_differ() {
        let dir = temp_dir("same");
        std::fs::create_dir_all(&dir).unwrap();
        let old = r#"{"version":1,"savedAt":5,"values":{"baton.blame":"1"}}"#;
        std::fs::write(dir.join(FILE_NAME), old).unwrap();

        save_in(&dir, values(&[("baton.blame", "1"), ("other.key", "x")])).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join(FILE_NAME)).unwrap(), old);

        save_in(&dir, values(&[("baton.blame", "0")])).unwrap();
        assert_eq!(read(&dir)["values"], json!({ "baton.blame": "0" }));
        assert!(read(&dir)["savedAt"].as_u64().unwrap() > 5);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaces_a_damaged_file() {
        let dir = temp_dir("damaged");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(FILE_NAME), "{\"version\":").unwrap();
        save_in(&dir, values(&[("baton.team", "\"auto\"")])).unwrap();
        assert_eq!(read(&dir)["values"], json!({ "baton.team": "\"auto\"" }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn refuses_more_than_a_megabyte_and_keeps_the_old_file() {
        let dir = temp_dir("large");
        save_in(&dir, values(&[("baton.blame", "1")])).unwrap();
        let large = "x".repeat(MAX_BYTES);
        let error = save_in(&dir, values(&[("baton.launch", &large)])).unwrap_err();
        assert!(error.contains("너무 커서"), "{error}");
        assert_eq!(read(&dir)["values"], json!({ "baton.blame": "1" }));
        // Dropped keys don't count.
        save_in(&dir, values(&[("baton.blame", "0"), ("other.key", &large)])).unwrap();
        assert_eq!(read(&dir)["values"], json!({ "baton.blame": "0" }));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
