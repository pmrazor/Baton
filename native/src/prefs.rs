//! Settings of the front end alone (theme, notifications, …): `prefs.json` in the config folder, one
//! value per key. A global, so that any view can read them; `cx.observe_global::<Prefs>` tells of changes.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use baton_core::atomic::write_atomic_bytes;
use gpui::{App, Global};
use serde_json::{Map, Value};

#[derive(Default)]
pub struct Prefs {
    /// `None`: nothing is written (demo and tests).
    path: Option<PathBuf>,
    values: Map<String, Value>,
    version: u64,
    /// The version on the disk; keeps an older write from replacing a newer one.
    written: Arc<Mutex<u64>>,
}

impl Global for Prefs {}

impl Prefs {
    /// Reads the file. Call once, before the first window opens.
    pub fn load(path: PathBuf, cx: &mut App) {
        let values = std::fs::read(&path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default();
        cx.set_global(Self { path: Some(path), values, ..Self::default() });
    }

    /// `Null` when it was never set.
    pub fn get(key: &str, cx: &App) -> Value {
        cx.try_global::<Self>().and_then(|prefs| prefs.values.get(key)).cloned().unwrap_or_default()
    }

    /// Sets, saves and announces the value; `Null` removes it.
    pub fn set(key: &str, value: Value, cx: &mut App) {
        if Self::get(key, cx) == value {
            return;
        }
        let prefs = cx.default_global::<Self>();
        match value {
            Value::Null => prefs.values.remove(key),
            value => prefs.values.insert(key.to_owned(), value),
        };
        prefs.version += 1;
        let Some(path) = prefs.path.clone() else { return };
        let (version, written) = (prefs.version, prefs.written.clone());
        let bytes = Value::Object(prefs.values.clone()).to_string();
        cx.background_executor()
            .spawn(async move {
                let mut written = written.lock().unwrap_or_else(|e| e.into_inner());
                if version <= *written {
                    return;
                }
                let folder = path.parent().map_or(Ok(()), std::fs::create_dir_all);
                match folder.and_then(|()| write_atomic_bytes(&path, bytes.as_bytes())) {
                    Ok(()) => *written = version,
                    Err(error) => eprintln!("설정을 저장하지 못했어요: {error}"),
                }
            })
            .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use serde_json::json;

    #[gpui::test]
    fn values_survive_a_restart(cx: &mut TestAppContext) {
        let folder = std::env::temp_dir().join(format!("baton-prefs-{}", std::process::id()));
        let path = folder.join("prefs.json");
        cx.update(|cx| {
            Prefs::load(path.clone(), cx);
            assert_eq!(Prefs::get("theme", cx), Value::Null);
            Prefs::set("theme", json!({ "dark": "nord" }), cx);
            Prefs::set("gone", json!(1), cx);
            Prefs::set("gone", Value::Null, cx);
        });
        cx.run_until_parked();
        cx.update(|cx| {
            Prefs::load(path, cx);
            assert_eq!(Prefs::get("theme", cx), json!({ "dark": "nord" }));
            assert_eq!(Prefs::get("gone", cx), Value::Null);
        });
        std::fs::remove_dir_all(folder).unwrap();
    }
}
