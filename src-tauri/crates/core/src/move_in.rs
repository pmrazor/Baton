//! The first start of the app that replaces another Baton app: brings that app's settings over, and
//! remembers that it was done.
//!
//! [`copy_config`] must run before [`crate::start`], which reads the agents only once. Chats, accounts
//! and teams follow later through [`crate::import`]. Nothing in the source is ever written.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::atomic::write_atomic_bytes;
use crate::context::Dirs;
use crate::import::Source;

/// In the config folder of the app that moved in.
const MARKER: &str = "move-in.json";
/// Written by the last version of the other app: what its window kept in localStorage.
const UI_SETTINGS: &str = "ui-settings.json";
const CONFIG_FILES: [&str; 3] = ["agents.json", "agent-options.json", "mcp.json"];
const EXTENSIONS: &str = "extensions";
/// Where the extensions are gathered before they get their real name.
const EXTENSIONS_TMP: &str = ".extensions-move-in";

/// What was open in the other app when it was used last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Opened {
    pub folder: Option<String>,
    /// The key of the conversation.
    pub active: Option<String>,
}

/// Which steps are done. A finished one never runs again, so nothing the user removed since comes back.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Marker {
    /// When the settings were copied (ms).
    config_at: Option<u64>,
    /// When the chats, accounts and teams were imported (ms).
    chats_at: Option<u64>,
    /// Kept for the second step, which may take place in a later run.
    pub opened: Opened,
}

impl Marker {
    /// A marker that is there but can't be read counts as done: moving twice does more harm.
    pub fn read(config_dir: &Path) -> Self {
        let done = || Self { config_at: Some(0), chats_at: Some(0), opened: Opened::default() };
        match fs::read(config_dir.join(MARKER)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| done()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Self::default(),
            Err(_) => done(),
        }
    }

    pub fn config_done(&self) -> bool {
        self.config_at.is_some()
    }

    pub fn chats_done(&self) -> bool {
        self.chats_at.is_some()
    }

    pub fn finish_config(config_dir: &Path, opened: Opened) -> io::Result<()> {
        Self { config_at: Some(now_ms()), opened, ..Self::read(config_dir) }.write(config_dir)
    }

    pub fn finish_chats(config_dir: &Path) -> io::Result<()> {
        Self { chats_at: Some(now_ms()), ..Self::read(config_dir) }.write(config_dir)
    }

    fn write(&self, config_dir: &Path) -> io::Result<()> {
        fs::create_dir_all(config_dir)?;
        write_atomic_bytes(&config_dir.join(MARKER), &serde_json::to_vec(self)?)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// Copies the agents, their options, the MCP servers and the extensions, each only if `target` has none.
/// Source files that can't be read or aren't JSON are left out. Returns what couldn't be written.
pub fn copy_config(source: &Source, target: &Dirs) -> Vec<String> {
    let mut failed = Vec::new();
    for name in CONFIG_FILES {
        if let Err(e) = copy_json(&source.config.join(name), &target.config.join(name)) {
            failed.push(format!("{name}: {e}"));
        }
    }
    if let Err(e) = copy_extensions(&source.data.join(EXTENSIONS), &target.data.join(EXTENSIONS)) {
        failed.push(format!("{EXTENSIONS}: {e}"));
    }
    failed
}

/// The other app's localStorage, raw string by key. Empty without a usable file.
pub fn ui_settings(source: &Source) -> BTreeMap<String, String> {
    #[derive(Deserialize)]
    struct File {
        values: BTreeMap<String, Value>,
    }
    let Some(bytes) = read_source(&source.config.join(UI_SETTINGS)) else { return BTreeMap::new() };
    let Ok(file) = serde_json::from_slice::<File>(&bytes) else { return BTreeMap::new() };
    let text = |(key, value)| match value {
        Value::String(text) => Some((key, text)),
        _ => None,
    };
    file.values.into_iter().filter_map(text).collect()
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn read_source(path: &Path) -> Option<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(e) => {
            if e.kind() != io::ErrorKind::NotFound {
                eprintln!("{} 파일을 읽지 못해 건너뛰었어요: {e}", path.display());
            }
            None
        }
    }
}

fn copy_json(from: &Path, to: &Path) -> io::Result<()> {
    if exists(to) {
        return Ok(());
    }
    let Some(bytes) = read_source(from) else { return Ok(()) };
    if serde_json::from_slice::<IgnoredAny>(&bytes).is_err() {
        eprintln!("{} 파일이 올바른 JSON이 아니라 건너뛰었어요.", from.display());
        return Ok(());
    }
    if let Some(dir) = to.parent() {
        fs::create_dir_all(dir)?;
    }
    write_atomic_bytes(to, &bytes)
}

fn copy_extensions(from: &Path, to: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(from).is_ok_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    if exists(to) {
        // An empty folder is as good as none, but only some systems rename over it.
        if fs::read_dir(to).map_or(true, |mut entries| entries.next().is_some()) {
            return Ok(());
        }
        fs::remove_dir(to)?;
    }
    let tmp = to.with_file_name(EXTENSIONS_TMP);
    if exists(&tmp) {
        // Left by a crash.
        fs::remove_dir_all(&tmp)?;
    }
    let copied = copy_tree(from, &tmp).and_then(|()| fs::rename(&tmp, to));
    if copied.is_err() {
        let _ = fs::remove_dir_all(&tmp);
    }
    copied
}

/// Regular files and folders only. Fails when something can't be written.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    let entries = match fs::read_dir(from) {
        Ok(entries) => entries,
        Err(e) => {
            eprintln!("{} 폴더를 읽지 못해 건너뛰었어요: {e}", from.display());
            return Ok(());
        }
    };
    for entry in entries.flatten() {
        // Doesn't follow links.
        let Ok(kind) = entry.file_type() else { continue };
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if kind.is_dir() {
            copy_tree(&path, &target)?;
        } else if kind.is_file() {
            let Some(bytes) = read_source(&path) else { continue };
            let mut file = fs::File::create(&target)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The other app's folders and the (missing) ones of this app, in a folder of their own.
    fn setup(name: &str) -> (TempDir, Source, Dirs) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!("baton-move-in-{name}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let old = root.join("old");
        let source =
            Source { config: old.join("config"), data: old.join("data"), sessions_dir: "sessions", agent_home: Some(old.join("home")) };
        fs::create_dir_all(&source.config).unwrap();
        let target = Dirs { config: root.join("new/config"), data: root.join("new/data") };
        (TempDir(root), source, target)
    }

    fn put(path: PathBuf, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn text(path: PathBuf) -> String {
        fs::read_to_string(path).unwrap()
    }

    /// Every file and folder below `root`, with the files' contents.
    fn tree(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut out = BTreeMap::new();
        for entry in fs::read_dir(root).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                out.extend(tree(&path));
                out.insert(path, None);
            } else {
                out.insert(path.clone(), fs::read(&path).ok());
            }
        }
        out
    }

    #[test]
    fn a_fresh_app_gets_everything_and_the_source_stays() {
        let (root, source, target) = setup("fresh");
        for name in CONFIG_FILES {
            put(source.config.join(name), &format!(r#"["{name}"]"#));
        }
        put(source.config.join("profiles.json"), "[]");
        put(source.data.join("extensions/state.json"), "{}");
        put(source.data.join("extensions/theme-nord/extension.json"), r#"{"id":"theme-nord"}"#);
        let before = tree(&root.0.join("old"));

        assert!(copy_config(&source, &target).is_empty());
        for name in CONFIG_FILES {
            assert_eq!(text(target.config.join(name)), format!(r#"["{name}"]"#));
        }
        assert_eq!(text(target.data.join("extensions/theme-nord/extension.json")), r#"{"id":"theme-nord"}"#);
        assert!(!target.config.join("profiles.json").exists(), "accounts are adopted, not copied");
        assert!(!target.data.join(EXTENSIONS_TMP).exists());
        assert_eq!(tree(&root.0.join("old")), before);
    }

    #[test]
    fn what_the_app_has_already_is_kept() {
        let (_root, source, target) = setup("keep");
        put(source.config.join("agents.json"), "[1]");
        put(source.config.join("mcp.json"), "[1]");
        put(source.data.join("extensions/a/extension.json"), "{}");
        put(target.config.join("agents.json"), "[2]");
        put(target.data.join("extensions/state.json"), "{}");

        assert!(copy_config(&source, &target).is_empty());
        assert_eq!(text(target.config.join("agents.json")), "[2]");
        assert_eq!(text(target.config.join("mcp.json")), "[1]", "each file on its own");
        assert!(!target.data.join("extensions/a").exists());
    }

    #[test]
    fn broken_and_missing_files_are_skipped() {
        let (_root, source, target) = setup("broken");
        put(source.config.join("agents.json"), r#"[{"id":"#);
        put(source.config.join("agent-options.json"), "{}");
        assert!(copy_config(&source, &target).is_empty());
        assert!(!target.config.join("agents.json").exists());
        assert!(!target.config.join("mcp.json").exists());
        assert_eq!(text(target.config.join("agent-options.json")), "{}");
        assert!(!target.data.exists());
    }

    #[test]
    fn a_half_copied_extensions_folder_is_started_over() {
        let (_root, source, target) = setup("half");
        put(source.data.join("extensions/a/extension.json"), "{}");
        put(target.data.join(EXTENSIONS_TMP).join("b/extension.json"), "half");
        fs::create_dir_all(target.data.join("extensions")).unwrap();
        assert!(copy_config(&source, &target).is_empty());
        assert!(target.data.join("extensions/a/extension.json").is_file());
        assert!(!target.data.join("extensions/b").exists());
        assert!(!target.data.join(EXTENSIONS_TMP).exists());
    }

    #[cfg(unix)]
    #[test]
    fn links_among_the_extensions_are_not_followed() {
        let (root, source, target) = setup("links");
        put(source.data.join("extensions/a/extension.json"), "{}");
        put(root.0.join("outside/secret"), "x");
        std::os::unix::fs::symlink(root.0.join("outside"), source.data.join("extensions/folder")).unwrap();
        std::os::unix::fs::symlink(root.0.join("outside/secret"), source.data.join("extensions/a/file")).unwrap();
        assert!(copy_config(&source, &target).is_empty());
        let names: Vec<_> = tree(&target.data.join("extensions")).into_keys().collect();
        assert_eq!(names, [target.data.join("extensions/a"), target.data.join("extensions/a/extension.json")]);
    }

    #[test]
    fn what_cannot_be_written_is_reported() {
        let (_root, source, target) = setup("blocked");
        put(source.config.join("agents.json"), "[]");
        put(source.data.join("extensions/a/extension.json"), "{}");
        // A file where the config folder should be.
        put(target.config.clone(), "");
        let failed = copy_config(&source, &target);
        assert!(failed.len() == 1 && failed[0].starts_with("agents.json: "), "{failed:?}");
        assert!(target.data.join("extensions/a").is_dir(), "the rest goes on");
    }

    #[test]
    fn ui_settings_are_read_leniently() {
        let (_root, source, _) = setup("ui");
        assert!(ui_settings(&source).is_empty(), "no file");
        for broken in ["", "{", "[]", r#"{"version":1}"#, r#"{"values":[]}"#] {
            put(source.config.join(UI_SETTINGS), broken);
            assert!(ui_settings(&source).is_empty(), "{broken}");
        }
        put(source.config.join(UI_SETTINGS), r#"{"version":1,"savedAt":5,"values":{"baton.team":"\"auto\"","odd":3}}"#);
        assert_eq!(ui_settings(&source), BTreeMap::from([("baton.team".to_owned(), "\"auto\"".to_owned())]));
    }

    #[test]
    fn the_steps_are_remembered_one_by_one() {
        let (_root, _, target) = setup("marker");
        let marker = Marker::read(&target.config);
        assert!(!marker.config_done() && !marker.chats_done());
        let opened = Opened { folder: Some("/a".into()), active: Some("claude:1".into()) };
        Marker::finish_config(&target.config, opened.clone()).unwrap();
        let marker = Marker::read(&target.config);
        assert!(marker.config_done() && !marker.chats_done());
        assert_eq!(marker.opened, opened);
        Marker::finish_chats(&target.config).unwrap();
        let marker = Marker::read(&target.config);
        assert!(marker.config_done() && marker.chats_done());

        put(target.config.join(MARKER), "{");
        let marker = Marker::read(&target.config);
        assert!(marker.config_done() && marker.chats_done(), "nothing comes back because of a broken marker");
    }
}
