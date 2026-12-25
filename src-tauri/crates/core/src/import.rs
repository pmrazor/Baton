//! Read-only import from another Baton app (e.g. `app.baton.desktop` into `app.baton.native`).
//!
//! Copies chats into `<workspace>/.baton/<target_dir>/`, adopts accounts by referencing their
//! existing home folders (tokens are never copied), and merges user teams whose ids are missing.
//! Nothing in `source` (`config`, `data`, agent folders, or `.baton/<source.sessions_dir>`) is
//! ever written, moved, or deleted.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::{Deserializer, IgnoredAny, MapAccess, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::context::Core;
use crate::history;
use crate::migrate::{self, Roots};
use crate::profiles::{Profile, Profiles};
use crate::teams::{Team, Teams};

/// The other app's folders. Read only.
#[derive(Debug, Clone)]
pub struct Source {
    pub config: PathBuf,
    pub data: PathBuf,
    pub sessions_dir: &'static str,
    /// Home directory for `~/.claude*` and `~/.codex`; `None` uses the OS user home.
    pub agent_home: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FolderPreview {
    pub path: String,
    pub new: usize,
    pub updated: usize,
    pub diverged: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub folders: Vec<FolderPreview>,
    pub accounts: usize,
    pub teams: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Imported {
    pub folders: Vec<FolderPreview>,
    pub accounts: usize,
    pub teams: usize,
    pub changed_keys: Vec<String>,
    pub failed: Vec<String>,
    /// Those of `folders` where a chat couldn't be copied, unlike a broken file, which never can be.
    pub incomplete: Vec<String>,
}

#[derive(Default)]
struct ChatHeader {
    key: Option<String>,
    updated_at: Option<u64>,
    created_at: Option<u64>,
    imported_at: Option<u64>,
    is_task: bool,
}

impl ChatHeader {
    fn effective_updated_at(&self) -> u64 {
        self.updated_at.or(self.created_at).unwrap_or(0)
    }
}

/// Only accepts a JSON object and skips every other field (such as large `items` arrays).
impl<'de> Deserialize<'de> for ChatHeader {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HeaderVisitor;

        impl<'de> Visitor<'de> for HeaderVisitor {
            type Value = ChatHeader;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON object representing a chat transcript")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out = ChatHeader::default();
                while let Some(field) = map.next_key::<String>()? {
                    match field.as_str() {
                        "key" => {
                            let v: Value = map.next_value()?;
                            out.key = match v {
                                Value::String(s) if !s.trim().is_empty() => Some(s),
                                _ => None,
                            };
                        }
                        "updatedAt" => out.updated_at = value_as_ts(&map.next_value::<Value>()?),
                        "createdAt" => out.created_at = value_as_ts(&map.next_value::<Value>()?),
                        "importedAt" => out.imported_at = value_as_ts(&map.next_value::<Value>()?),
                        "parent" => out.is_task = map.next_value::<Option<IgnoredAny>>()?.is_some(),
                        _ => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(out)
            }
        }

        deserializer.deserialize_map(HeaderVisitor)
    }
}

fn value_as_ts(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(i) = v.as_i64() {
        return (i >= 0).then_some(i as u64);
    }
    v.as_f64()
        .filter(|f| f.is_finite() && *f >= 0.0 && *f <= u64::MAX as f64)
        .map(|f| f.round() as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    New,
    Updated,
    Diverged,
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetMeta {
    Missing,
    Present { updated_at: u64, imported_at: Option<u64> },
    Unreadable,
}

struct Classified {
    key: String,
    source_ts: u64,
    /// The chat of a task that a lead handed out.
    is_task: bool,
    decision: Decision,
}

fn classify(source_ts: u64, target: TargetMeta, is_open: bool) -> Decision {
    let base = match target {
        TargetMeta::Missing => Decision::New,
        TargetMeta::Unreadable => Decision::Diverged,
        TargetMeta::Present { updated_at: target_ts, imported_at: Some(imported_at) } => {
            if source_ts <= imported_at {
                Decision::Unchanged
            } else if target_ts <= imported_at {
                Decision::Updated
            } else {
                Decision::Diverged
            }
        }
        TargetMeta::Present { updated_at: target_ts, imported_at: None } => {
            if source_ts > target_ts {
                Decision::Diverged
            } else {
                Decision::Unchanged
            }
        }
    };
    if is_open && matches!(base, Decision::New | Decision::Updated) {
        Decision::Diverged
    } else {
        base
    }
}

fn read_source_header(path: &Path) -> Result<(String, ChatHeader), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("파일을 읽지 못했어요 ({e})"))?;
    let header: ChatHeader = serde_json::from_reader(BufReader::new(file))
        .map_err(|_| "올바른 대화 JSON 파일이 아니에요.".to_string())?;
    let key = header.key.clone().ok_or_else(|| "대화 키가 비어 있어요.".to_string())?;
    Ok((key, header))
}

fn read_target_meta(path: &Path) -> TargetMeta {
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return TargetMeta::Missing,
        Err(_) => return TargetMeta::Unreadable,
    };
    match serde_json::from_reader::<_, ChatHeader>(BufReader::new(file)) {
        Ok(header) => TargetMeta::Present {
            updated_at: header.effective_updated_at(),
            imported_at: header.imported_at,
        },
        Err(_) => TargetMeta::Unreadable,
    }
}

fn classify_source(
    src_path: &Path,
    target_dir_path: &Path,
    is_open: impl FnOnce(&str) -> bool,
) -> Result<Classified, String> {
    let (key, header) = read_source_header(src_path)?;
    let source_ts = header.effective_updated_at();
    let target_path = target_dir_path.join(history::file_name(&key));
    let target = read_target_meta(&target_path);
    let decision = classify(source_ts, target, is_open(&key));
    Ok(Classified { key, source_ts, is_task: header.is_task, decision })
}

fn clean_native_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut s = crate::worktree::native_path(trimmed).to_string_lossy().into_owned();
    while s.len() > 1 && (s.ends_with('/') || s.ends_with('\\')) {
        let b = s.as_bytes();
        // Keep Windows drive root (`C:\` or `C:/`).
        if b.len() == 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            break;
        }
        s.pop();
    }
    (!s.is_empty()).then_some(s)
}

#[derive(Deserialize)]
struct ClaudeSettings {
    #[serde(default)]
    projects: HashMap<String, IgnoredAny>,
}

fn claude_settings_projects(path: &Path) -> Vec<String> {
    let Ok(file) = std::fs::File::open(path) else { return Vec::new() };
    let mut keys: Vec<String> = serde_json::from_reader::<_, ClaudeSettings>(BufReader::new(file))
        .map(|s| s.projects.into_keys().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

fn list_source_json(dir: &Path) -> Result<Vec<PathBuf>, std::io::Error> {
    let entries = match std::fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("json"))
        .collect();
    files.sort();
    Ok(files)
}

fn adoptable_profiles(source: &Source, target: &Profiles) -> Vec<Profile> {
    let src = Profiles::load(&source.config, &source.data);
    let mut seen: HashSet<String> = target.list().into_iter().map(|p| p.id).collect();
    let mut out = Vec::new();
    for p in src.list() {
        if seen.contains(&p.id) {
            continue;
        }
        let Some(home) = src.home(&p.agent_id, &p.id) else { continue };
        if !home.is_dir() {
            continue;
        }
        seen.insert(p.id.clone());
        out.push(Profile { id: p.id, agent_id: p.agent_id, name: p.name, home: Some(home) });
    }
    out
}

fn importable_teams(source: &Source, target: &Teams) -> Vec<Team> {
    let src = Teams::load(&source.config);
    let mut seen: HashSet<String> = target.all().into_iter().map(|t| t.id).collect();
    let mut out = Vec::new();
    for team in src.all() {
        if team.builtin || seen.contains(&team.id) {
            continue;
        }
        seen.insert(team.id.clone());
        out.push(team);
    }
    out
}

fn discover_folders(source: &Source, roots: &Roots, known: &[String]) -> (Vec<(String, String)>, HashSet<String>) {
    let mut known_norm = HashSet::new();
    let mut candidates = Vec::new();
    for raw in known {
        if let Some(cleaned) = clean_native_path(raw) {
            known_norm.insert(migrate::normalize_path(&cleaned));
            candidates.push(cleaned);
        }
    }
    for root in &roots.claude {
        for key in claude_settings_projects(&root.settings) {
            if let Some(cleaned) = clean_native_path(&key) {
                candidates.push(cleaned);
            }
        }
        for folder in migrate::claude_folders(root) {
            if let Some(cwd) = folder.cwd.as_deref().and_then(clean_native_path) {
                candidates.push(cwd);
            }
        }
    }
    for file in migrate::codex_files(roots) {
        if let Some(cwd) = migrate::probe_cwd(&file).as_deref().and_then(clean_native_path) {
            candidates.push(cwd);
        }
    }

    let src_wt = source.data.join("worktrees").to_string_lossy().into_owned();
    let roots_wt = roots.worktrees.to_string_lossy().into_owned();
    let mut seen = BTreeMap::new();
    for path in candidates {
        if migrate::under(&path, &src_wt) || migrate::under(&path, &roots_wt) {
            continue;
        }
        let norm = migrate::normalize_path(&path);
        if seen.contains_key(&norm) {
            continue;
        }
        if !Path::new(&path).is_dir() {
            continue;
        }
        seen.insert(norm, path);
    }
    (seen.into_iter().collect(), known_norm)
}

/// The readable chats the other app has in this folder; `None` without any file. Reads only.
fn classify_folder(path: &str, source_dir: &str, target_dir: &str) -> Option<Vec<Classified>> {
    let files = list_source_json(&history::sessions_dir(path, source_dir)).ok().filter(|files| !files.is_empty())?;
    let target = history::sessions_dir(path, target_dir);
    Some(files.iter().filter_map(|file| classify_source(file, &target, |_| false).ok()).collect())
}

/// How many chats of this one folder were never imported, not counting those of tasks.
fn count_new(folder: &str, source_dir: &str, target_dir: &str) -> usize {
    let Some(path) = clean_native_path(folder).filter(|_| source_dir != target_dir) else { return 0 };
    let chats = classify_folder(&path, source_dir, target_dir).unwrap_or_default();
    chats.iter().filter(|chat| chat.decision == Decision::New && !chat.is_task).count()
}

pub fn preview(
    source: &Source,
    roots: &Roots,
    known: &[String],
    profiles: &Profiles,
    teams: &Teams,
    target_dir: &str,
) -> Preview {
    let accounts = adoptable_profiles(source, profiles).len();
    let teams_count = importable_teams(source, teams).len();
    if source.sessions_dir == target_dir {
        return Preview { folders: Vec::new(), accounts, teams: teams_count };
    }

    let (discovered, known_norm) = discover_folders(source, roots, known);
    let mut folders = Vec::new();
    for (norm, path) in discovered {
        let Some(chats) = classify_folder(&path, source.sessions_dir, target_dir) else { continue };
        let mut fp = FolderPreview { path, ..Default::default() };
        for chat in chats {
            match chat.decision {
                Decision::New => fp.new += 1,
                Decision::Updated => fp.updated += 1,
                Decision::Diverged => fp.diverged += 1,
                Decision::Unchanged => {}
            }
        }
        if fp.new > 0 || fp.updated > 0 || fp.diverged > 0 || !known_norm.contains(&norm) {
            folders.push(fp);
        }
    }
    folders.sort_by(|a, b| a.path.cmp(&b.path));
    Preview { folders, accounts, teams: teams_count }
}

fn copy_chat(ws: &str, target_dir: &str, src_path: &Path, key: &str, source_ts: u64) -> Result<(), String> {
    let bytes = std::fs::read(src_path).map_err(|e| format!("파일을 읽지 못했어요 ({e})"))?;
    let mut value: Value = serde_json::from_slice(&bytes)
        .map_err(|_| "올바른 대화 JSON 파일이 아니에요.".to_string())?;
    let obj = value.as_object_mut().ok_or_else(|| "올바른 대화 JSON 파일이 아니에요.".to_string())?;
    let ts = obj
        .get("updatedAt")
        .and_then(value_as_ts)
        .or_else(|| obj.get("createdAt").and_then(value_as_ts))
        .unwrap_or(source_ts);
    obj.insert("importedAt".into(), Value::from(ts));
    let dir = history::ensure_sessions_dir(ws, target_dir)
        .map_err(|e| format!("대상 대화 폴더를 만들지 못했어요 ({e})"))?;
    history::write_atomic(&dir.join(history::file_name(key)), &value)
        .map_err(|e| format!("파일을 저장하지 못했어요 ({e})"))
}

pub fn apply(
    source: &Source,
    folders: &[String],
    open: &[String],
    profiles: &Profiles,
    teams: &Teams,
    target_dir: &str,
) -> Imported {
    let mut out = Imported::default();
    let open_set: HashSet<&str> = open.iter().map(String::as_str).collect();
    let mut changed_seen: HashSet<String> = HashSet::new();

    if source.sessions_dir == target_dir {
        out.failed.push("원본과 대상 대화 폴더가 같아 대화를 가져오지 않았어요.".into());
    } else {
        let mut seen_folders = HashSet::new();
        for raw in folders {
            let Some(ws) = clean_native_path(raw) else { continue };
            if !seen_folders.insert(migrate::normalize_path(&ws)) {
                continue;
            }
            if !Path::new(&ws).is_dir() {
                out.failed.push(format!("{ws}: 작업 폴더를 찾을 수 없어요."));
                continue;
            }
            let src_dir = history::sessions_dir(&ws, source.sessions_dir);
            let files = match list_source_json(&src_dir) {
                Ok(files) => files,
                Err(e) => {
                    out.failed.push(format!("{ws}: 원본 대화 폴더를 읽지 못했어요 ({e})"));
                    continue;
                }
            };
            let target_dir_path = history::sessions_dir(&ws, target_dir);
            let mut fp = FolderPreview { path: ws.clone(), ..Default::default() };
            let mut copied_all = true;
            for src_path in files {
                // Hold the history lock per file so saves/deletes in other chats aren't blocked.
                let _guard = history::sessions_guard();
                let classified = match classify_source(&src_path, &target_dir_path, |k| open_set.contains(k)) {
                    Ok(c) => c,
                    Err(reason) => {
                        out.failed.push(format!("{}: {reason}", src_path.display()));
                        continue;
                    }
                };
                match classified.decision {
                    Decision::Unchanged => {}
                    Decision::Diverged => fp.diverged += 1,
                    Decision::New | Decision::Updated => {
                        if let Err(reason) = copy_chat(&ws, target_dir, &src_path, &classified.key, classified.source_ts) {
                            out.failed.push(format!("{}: {reason}", src_path.display()));
                            copied_all = false;
                            continue;
                        }
                        if classified.decision == Decision::New {
                            fp.new += 1;
                        } else {
                            fp.updated += 1;
                        }
                        if changed_seen.insert(classified.key.clone()) {
                            out.changed_keys.push(classified.key);
                        }
                    }
                }
            }
            if !copied_all {
                out.incomplete.push(ws);
            }
            out.folders.push(fp);
        }
    }

    let to_adopt = adoptable_profiles(source, profiles);
    if !to_adopt.is_empty() {
        match profiles.adopt(to_adopt) {
            Ok(n) => out.accounts = n,
            Err(e) => out.failed.push(format!("계정을 가져오지 못했어요: {e}")),
        }
    }

    for team in importable_teams(source, teams) {
        let name = team.name.clone();
        match teams.save_team(team) {
            Ok(_) => out.teams += 1,
            Err(e) => out.failed.push(format!("'{name}' 팀을 가져오지 못했어요: {e}")),
        }
    }

    out
}

pub async fn import_preview(core: &Core, source: Source, known: Vec<String>) -> Result<Preview, String> {
    let profiles = core.state::<Arc<Profiles>>();
    let teams = core.state::<Teams>();
    let target_dir = core.options().sessions_dir;
    core.spawn_blocking(move || {
        let src_profiles = Profiles::load(&source.config, &source.data);
        let roots = Roots::detect(&source.data, &src_profiles, source.sessions_dir, source.agent_home.as_deref());
        preview(&source, &roots, &known, &profiles, &teams, target_dir)
    })
    .await
    .map_err(|e| format!("미리보기를 불러오지 못했어요: {e}"))
}

/// The number of chats of this folder that [`import_apply`] would bring for the first time, without tasks' chats.
pub async fn import_count_new(core: &Core, source: Source, folder: String) -> Result<usize, String> {
    let target_dir = core.options().sessions_dir;
    core.spawn_blocking(move || count_new(&folder, source.sessions_dir, target_dir))
        .await
        .map_err(|e| format!("대화를 세지 못했어요: {e}"))
}

pub async fn import_apply(
    core: &Core,
    source: Source,
    folders: Vec<String>,
    open: Vec<String>,
) -> Result<Imported, String> {
    let profiles = core.state::<Arc<Profiles>>();
    let teams = core.state::<Teams>();
    let target_dir = core.options().sessions_dir;
    core.spawn_blocking(move || apply(&source, &folders, &open, &profiles, &teams, target_dir))
        .await
        .map_err(|e| format!("가져오기에 실패했어요: {e}"))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use serde_json::json;

    use super::*;
    use crate::context::{tests::Recorder, Dirs, Options};
    use crate::teams::auto_team;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let p = std::env::temp_dir().join(format!("baton-import-{name}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_bytes(path: &Path, bytes: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    fn write_json(path: &Path, value: &Value) {
        write_bytes(path, &serde_json::to_vec(value).unwrap());
    }

    fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        fn walk(base: &Path, cur: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
            let Ok(rd) = std::fs::read_dir(cur) else { return };
            for entry in rd.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    walk(base, &p, out);
                } else if p.is_file() {
                    out.insert(p.strip_prefix(base).unwrap().to_path_buf(), std::fs::read(&p).unwrap());
                }
            }
        }
        let mut out = BTreeMap::new();
        walk(root, root, &mut out);
        out
    }

    struct Env {
        tmp: TempDir,
        source: Source,
        target_profiles: Profiles,
        target_teams: Teams,
    }

    impl Env {
        fn new(name: &str) -> Self {
            let tmp = TempDir::new(name);
            let src_config = tmp.tmp_path("desktop/config");
            let src_data = tmp.tmp_path("desktop/data");
            let src_home = tmp.tmp_path("desktop/home");
            std::fs::create_dir_all(&src_config).unwrap();
            std::fs::create_dir_all(&src_data).unwrap();
            std::fs::create_dir_all(&src_home).unwrap();
            let source = Source {
                config: src_config,
                data: src_data,
                sessions_dir: "sessions",
                agent_home: Some(src_home),
            };
            let target_profiles = Profiles::load(&tmp.tmp_path("native/config"), &tmp.tmp_path("native/data"));
            let target_teams = Teams::load(&tmp.tmp_path("native/config"));
            Self { tmp, source, target_profiles, target_teams }
        }

        fn roots(&self) -> Roots {
            let src_profiles = Profiles::load(&self.source.config, &self.source.data);
            Roots::detect(
                &self.source.data,
                &src_profiles,
                self.source.sessions_dir,
                self.source.agent_home.as_deref(),
            )
        }
    }

    impl TempDir {
        fn tmp_path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    fn clean(p: &Path) -> String {
        clean_native_path(&p.to_string_lossy()).unwrap()
    }

    #[test]
    fn classifies_new_updated_diverged_unchanged_open_and_second_import() {
        let env = Env::new("classify");
        let ws = env.tmp.tmp_path("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = clean(&ws);
        let src = history::sessions_dir(&ws_s, "sessions");
        let dst = history::sessions_dir(&ws_s, "native-sessions");

        // 1. new
        write_json(&src.join("new.json"), &json!({ "key": "claude:new", "updatedAt": 100, "items": [1, 2] }));
        // 2. updated (source newer than importedAt, target <= importedAt)
        write_json(&src.join("upd.json"), &json!({ "key": "claude:upd", "updatedAt": 200 }));
        write_json(&dst.join("claude_upd.json"), &json!({ "key": "claude:upd", "updatedAt": 150, "importedAt": 150 }));
        // 3. diverged with importedAt (both source and target newer than importedAt)
        write_json(&src.join("div1.json"), &json!({ "key": "claude:div1", "updatedAt": 250 }));
        write_json(&dst.join("claude_div1.json"), &json!({ "key": "claude:div1", "updatedAt": 200, "importedAt": 100 }));
        // 4. diverged without importedAt (source newer than target)
        write_json(&src.join("div2.json"), &json!({ "key": "claude:div2", "updatedAt": 300 }));
        write_json(&dst.join("claude_div2.json"), &json!({ "key": "claude:div2", "updatedAt": 200 }));
        // 5. unchanged with importedAt (source <= importedAt)
        write_json(&src.join("same1.json"), &json!({ "key": "claude:same1", "updatedAt": 100 }));
        write_json(&dst.join("claude_same1.json"), &json!({ "key": "claude:same1", "updatedAt": 120, "importedAt": 100 }));
        // 6. unchanged without importedAt (source <= target)
        write_json(&src.join("same2.json"), &json!({ "key": "claude:same2", "updatedAt": 90 }));
        write_json(&dst.join("claude_same2.json"), &json!({ "key": "claude:same2", "updatedAt": 90 }));
        // 7. open chat that would be updated -> diverged on apply
        write_json(&src.join("open_upd.json"), &json!({ "key": "claude:open-upd", "updatedAt": 400 }));
        write_json(
            &dst.join("claude_open-upd.json"),
            &json!({ "key": "claude:open-upd", "updatedAt": 100, "importedAt": 100 }),
        );
        // 8. open chat that is new -> diverged on apply
        write_json(&src.join("open_new.json"), &json!({ "key": "claude:open-new", "updatedAt": 50 }));
        // 9. createdAt fallback (no updatedAt) and missing timestamps -> 0
        write_json(&src.join("created.json"), &json!({ "key": "claude:created", "createdAt": 77 }));
        write_json(&src.join("zero.json"), &json!({ "key": "claude:zero" }));

        let p = preview(&env.source, &env.roots(), &[ws_s.clone()], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!(p.folders, vec![FolderPreview { path: ws_s.clone(), new: 4, updated: 2, diverged: 2 }]);

        let source_before = snapshot_tree(&env.tmp.tmp_path("desktop"));
        let sessions_before = snapshot_tree(&src);

        let open = vec!["claude:open-upd".to_string(), "claude:open-new".to_string(), "claude:same1".to_string()];
        let imported = apply(
            &env.source,
            &[ws_s.clone()],
            &open,
            &env.target_profiles,
            &env.target_teams,
            "native-sessions",
        );
        assert!(imported.failed.is_empty(), "{:?}", imported.failed);
        assert_eq!(imported.folders, vec![FolderPreview { path: ws_s.clone(), new: 3, updated: 1, diverged: 4 }]);
        let mut keys = imported.changed_keys.clone();
        keys.sort();
        assert_eq!(keys, vec!["claude:created", "claude:new", "claude:upd", "claude:zero"]);

        // Check written files.
        let upd_val: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_upd.json")).unwrap()).unwrap();
        assert_eq!(upd_val["updatedAt"], 200);
        assert_eq!(upd_val["importedAt"], 200);
        let created_val: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_created.json")).unwrap()).unwrap();
        assert_eq!(created_val["importedAt"], 77);
        let zero_val: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_zero.json")).unwrap()).unwrap();
        assert_eq!(zero_val["importedAt"], 0);
        // Diverged and open files stayed untouched.
        let div1: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_div1.json")).unwrap()).unwrap();
        assert_eq!(div1["updatedAt"], 200);
        assert!(!dst.join("claude_open-new.json").exists());
        let open_upd: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_open-upd.json")).unwrap()).unwrap();
        assert_eq!(open_upd["updatedAt"], 100);

        // Source tree is completely untouched.
        assert_eq!(snapshot_tree(&env.tmp.tmp_path("desktop")), source_before);
        assert_eq!(snapshot_tree(&src), sessions_before);

        // Re-running with the same open set copies nothing.
        let repeat_open =
            apply(&env.source, &[ws_s.clone()], &open, &env.target_profiles, &env.target_teams, "native-sessions");
        assert!(repeat_open.changed_keys.is_empty());
        assert_eq!(repeat_open.folders, vec![FolderPreview { path: ws_s.clone(), new: 0, updated: 0, diverged: 4 }]);

        // Once the open chats are closed, they import; the next run does nothing.
        let second = apply(&env.source, &[ws_s.clone()], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        let mut second_keys = second.changed_keys.clone();
        second_keys.sort();
        assert_eq!(second_keys, vec!["claude:open-new", "claude:open-upd"]);
        assert_eq!(second.folders[0].new, 1, "open_new is now importable since it is closed");
        assert_eq!(second.folders[0].updated, 1, "open_upd is now importable since it is closed");
        let third = apply(&env.source, &[ws_s.clone()], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert!(third.changed_keys.is_empty());
        assert_eq!(third.folders, vec![FolderPreview { path: ws_s.clone(), new: 0, updated: 0, diverged: 2 }]);
        // Known folder with only unchanged chats (if diverged cleared) is dropped from preview; not-known stays.
        let ws2 = env.tmp.tmp_path("ws2");
        std::fs::create_dir_all(&ws2).unwrap();
        let ws2_s = clean(&ws2);
        write_json(&history::sessions_dir(&ws2_s, "sessions").join("a.json"), &json!({ "key": "c:a", "updatedAt": 1 }));
        write_json(&history::sessions_dir(&ws2_s, "native-sessions").join("c_a.json"), &json!({ "key": "c:a", "updatedAt": 1, "importedAt": 1 }));
        let p_known = preview(&env.source, &env.roots(), &[ws2_s.clone()], &env.target_profiles, &env.target_teams, "native-sessions");
        assert!(p_known.folders.iter().all(|f| f.path != ws2_s));
        // Discover ws2 via fake .claude.json and omit from known -> kept with 0/0/0.
        write_json(&env.source.agent_home.as_ref().unwrap().join(".claude.json"), &json!({ "projects": { ws2_s.clone(): {} } }));
        let p_unknown = preview(&env.source, &env.roots(), &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!(p_unknown.folders, vec![FolderPreview { path: ws2_s, new: 0, updated: 0, diverged: 0 }]);
    }

    #[test]
    fn preserves_unknown_fields_and_task_chats_and_skips_broken_files() {
        let env = Env::new("fields");
        let ws = env.tmp.tmp_path("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = clean(&ws);
        let src = history::sessions_dir(&ws_s, "sessions");
        let dst = history::sessions_dir(&ws_s, "native-sessions");

        let rich = json!({
            "key": "claude:lead",
            "updatedAt": 1234,
            "futureFlag": true,
            "nested": { "arr": [1, 2.5, "한글"], "big": 9007199254740993_u64 },
            "items": [{ "kind": "unknownFutureKind", "payload": "keep-me" }]
        });
        let task = json!({
            "key": "dsh:task1",
            "cwd": "/tmp/worktree/t1",
            "updatedAt": 5678,
            "parent": { "key": "claude:lead", "taskId": "t1" }
        });
        write_json(&src.join("lead.json"), &rich);
        write_json(&src.join("task.json"), &task);
        write_bytes(&src.join("broken_syntax.json"), b"{not json");
        write_bytes(&src.join("broken_array.json"), br#"[{"key":"claude:arr"}]"#);
        write_json(&src.join("broken_no_key.json"), &json!({ "updatedAt": 1 }));
        write_json(&src.join("broken_empty_key.json"), &json!({ "key": "   ", "updatedAt": 1 }));
        write_json(&src.join("broken_num_key.json"), &json!({ "key": 42, "updatedAt": 1 }));

        let p = preview(&env.source, &env.roots(), &[ws_s.clone()], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!(p.folders, vec![FolderPreview { path: ws_s.clone(), new: 2, updated: 0, diverged: 0 }]);

        let imported = apply(&env.source, &[ws_s], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!(imported.folders[0].new, 2);
        assert_eq!(imported.failed.len(), 5, "{:?}", imported.failed);

        let mut expected_rich = rich;
        expected_rich["importedAt"] = json!(1234);
        let got_rich: Value = serde_json::from_slice(&std::fs::read(dst.join("claude_lead.json")).unwrap()).unwrap();
        assert_eq!(got_rich, expected_rich);

        let mut expected_task = task;
        expected_task["importedAt"] = json!(5678);
        let got_task: Value = serde_json::from_slice(&std::fs::read(dst.join("dsh_task1.json")).unwrap()).unwrap();
        assert_eq!(got_task, expected_task);
    }

    #[test]
    fn new_chats_of_one_folder_are_counted_without_touching_it() {
        let env = Env::new("count");
        let ws = env.tmp.tmp_path("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = clean(&ws);
        let count = |folder: &str| count_new(folder, "sessions", "native-sessions");
        assert_eq!((count(&ws_s), count(&clean(&env.tmp.tmp_path("gone"))), count("")), (0, 0, 0));
        assert!(!ws.join(".baton").exists() && !env.tmp.tmp_path("gone").exists());

        let src = history::sessions_dir(&ws_s, "sessions");
        write_json(&src.join("a.json"), &json!({ "key": "dsh:a", "updatedAt": 1, "parent": null }));
        write_json(&src.join("b.json"), &json!({ "key": "dsh:b", "updatedAt": 2 }));
        let parent = json!({ "key": "dsh:a", "taskId": "t1" });
        write_json(&src.join("task.json"), &json!({ "key": "dsh:task", "updatedAt": 2, "parent": parent }));
        write_bytes(&src.join("broken.json"), b"{");
        let before = snapshot_tree(&ws);
        assert_eq!((count(&ws_s), count(&format!("{ws_s}/"))), (2, 2));
        assert_eq!(count_new(&ws_s, "sessions", "sessions"), 0);
        assert_eq!(snapshot_tree(&ws), before);
        assert!(!history::sessions_dir(&ws_s, "native-sessions").exists());

        // Imported, even if it went on in the other app since.
        let dst = history::sessions_dir(&ws_s, "native-sessions");
        write_json(&dst.join("dsh_b.json"), &json!({ "key": "dsh:b", "updatedAt": 1, "importedAt": 1 }));
        assert_eq!(count(&ws_s), 1);
        let done = apply(&env.source, &[ws_s.clone()], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!((done.failed.len(), done.incomplete.len()), (1, 0), "the broken file never works");
        assert_eq!(count(&ws_s), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_could_not_be_written_is_incomplete() {
        let env = Env::new("incomplete");
        let ws = env.tmp.tmp_path("ws");
        let ws_s = clean(&ws);
        write_json(&history::sessions_dir(&ws_s, "sessions").join("a.json"), &json!({ "key": "dsh:a", "updatedAt": 1 }));
        // Nothing is there, and nothing can be made there.
        std::os::unix::fs::symlink(env.tmp.tmp_path("none/none"), history::sessions_dir(&ws_s, "native-sessions")).unwrap();
        let done = apply(&env.source, &[ws_s.clone()], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!((done.incomplete, done.failed.len()), (vec![ws_s], 1));
    }

    #[test]
    fn discovers_folders_excludes_worktrees_missing_and_empty_and_keeps_source_untouched() {
        let env = Env::new("discover");
        let home = env.source.agent_home.clone().unwrap();
        let ws_settings = env.tmp.tmp_path("b_settings");
        let ws_claude_dir = env.tmp.tmp_path("a_claude_dir");
        let ws_codex = env.tmp.tmp_path("c_codex");
        let ws_profile = env.tmp.tmp_path("d_profile");
        let ws_empty = env.tmp.tmp_path("empty_ws");
        let ws_missing = env.tmp.tmp_path("missing_ws");
        let ws_worktree = env.source.data.join("worktrees/run1/task1");

        for dir in [&ws_settings, &ws_claude_dir, &ws_codex, &ws_profile, &ws_empty, &ws_worktree] {
            std::fs::create_dir_all(dir).unwrap();
        }
        for (idx, dir) in [&ws_settings, &ws_claude_dir, &ws_codex, &ws_profile, &ws_worktree].iter().enumerate() {
            write_json(
                &history::sessions_dir(&clean(dir), "sessions").join("s.json"),
                &json!({ "key": format!("claude:s{idx}"), "updatedAt": 10 }),
            );
        }
        // Empty .baton/sessions directory has no *.json -> excluded.
        std::fs::create_dir_all(history::sessions_dir(&clean(&ws_empty), "sessions")).unwrap();

        // Fake .claude.json (with trailing slash duplicate, missing folder, worktree, empty folder).
        write_json(
            &home.join(".claude.json"),
            &json!({
                "projects": {
                    format!("{}/", clean(&ws_settings)): { "allowedTools": [] },
                    clean(&ws_settings): {},
                    clean(&ws_empty): {},
                    clean(&ws_missing): {},
                    clean(&ws_worktree): {}
                }
            }),
        );
        // Fake Claude project folder.
        write_bytes(
            &home.join(".claude/projects/-a/s.jsonl"),
            format!("{}\n", json!({ "cwd": clean(&ws_claude_dir) })).as_bytes(),
        );
        // Fake Codex session file.
        write_bytes(
            &home.join(".codex/sessions/2026/01/r.jsonl"),
            format!("{}\n", json!({ "payload": { "cwd": clean(&ws_codex) } })).as_bytes(),
        );
        // Extra profile in source app discovered via Roots::detect.
        let p_home = env.source.data.join("profiles/claude/p_extra");
        std::fs::create_dir_all(&p_home).unwrap();
        write_json(
            &env.source.config.join("profiles.json"),
            &json!([{ "id": "p_extra", "agentId": "claude", "name": "Extra" }]),
        );
        write_json(
            &p_home.join(".claude.json"),
            &json!({ "projects": { clean(&ws_profile): {} } }),
        );

        let before = snapshot_tree(&env.tmp.tmp_path("desktop"));
        let p = preview(&env.source, &env.roots(), &[], &env.target_profiles, &env.target_teams, "native-sessions");
        let mut expected_paths = vec![clean(&ws_settings), clean(&ws_claude_dir), clean(&ws_codex), clean(&ws_profile)];
        expected_paths.sort();
        let got_paths: Vec<String> = p.folders.iter().map(|f| f.path.clone()).collect();
        assert_eq!(got_paths, expected_paths);
        assert_eq!(p.accounts, 1);
        assert!(!ws_missing.exists(), "missing folder must never be created");
        assert_eq!(snapshot_tree(&env.tmp.tmp_path("desktop")), before);
    }

    #[test]
    fn adopts_accounts_and_merges_teams_even_without_folders() {
        let env = Env::new("accounts-teams");
        let p_valid = env.source.data.join("profiles/claude/p_ok");
        std::fs::create_dir_all(&p_valid).unwrap();
        std::fs::write(p_valid.join("auth"), b"token").unwrap();
        // Existing profile in target with same id should not be replaced or counted.
        env.target_profiles
            .adopt(vec![Profile {
                id: "p_dup".into(),
                agent_id: "claude".into(),
                name: "TargetName".into(),
                home: Some(env.tmp.tmp_path("target_dup_home")),
            }])
            .unwrap();
        let p_dup = env.source.data.join("profiles/claude/p_dup");
        std::fs::create_dir_all(&p_dup).unwrap();
        // p_missing has no home dir on disk -> skipped; ../escape is unsafe -> skipped.
        write_json(
            &env.source.config.join("profiles.json"),
            &json!([
                { "id": "p_ok", "agentId": "claude", "name": "DesktopWork" },
                { "id": "p_dup", "agentId": "claude", "name": "SourceName" },
                { "id": "p_missing", "agentId": "claude", "name": "Gone" },
                { "id": "../escape", "agentId": "claude", "name": "Bad" }
            ]),
        );

        let mut existing = auto_team();
        existing.id = "team_keep".into();
        existing.name = "KeepMine".into();
        existing.builtin = false;
        env.target_teams.save_team(existing).unwrap();

        let mut src_keep = auto_team();
        src_keep.id = "team_keep".into();
        src_keep.name = "ShouldNotOverwrite".into();
        src_keep.builtin = false;
        let mut src_new = auto_team();
        src_new.id = "team_new".into();
        src_new.name = "FromDesktop".into();
        src_new.builtin = false;
        write_json(&env.source.config.join("teams.json"), &json!([src_keep, src_new]));

        let source_before = snapshot_tree(&env.tmp.tmp_path("desktop"));
        let p = preview(&env.source, &env.roots(), &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!((p.accounts, p.teams), (1, 1));

        let imported = apply(&env.source, &[], &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert!(imported.failed.is_empty(), "{:?}", imported.failed);
        assert_eq!((imported.accounts, imported.teams), (1, 1));
        assert_eq!(env.target_profiles.home("claude", "p_ok"), Some(p_valid));
        assert_eq!(env.target_profiles.list().iter().find(|p| p.id == "p_dup").unwrap().name, "TargetName");
        assert_eq!(env.target_teams.get("team_keep").name, "KeepMine");
        assert_eq!(env.target_teams.get("team_new").name, "FromDesktop");
        assert_eq!(snapshot_tree(&env.tmp.tmp_path("desktop")), source_before);

        // Running again adds nothing.
        let p2 = preview(&env.source, &env.roots(), &[], &env.target_profiles, &env.target_teams, "native-sessions");
        assert_eq!((p2.accounts, p2.teams), (0, 0));
    }

    #[test]
    fn async_import_preview_and_apply_use_core_state() {
        let env = Env::new("async");
        let ws = env.tmp.tmp_path("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_s = clean(&ws);
        write_json(&history::sessions_dir(&ws_s, "sessions").join("c.json"), &json!({ "key": "claude:c1", "updatedAt": 10 }));
        write_json(
            &env.source.agent_home.as_ref().unwrap().join(".claude.json"),
            &json!({ "projects": { ws_s.clone(): {} } }),
        );

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let core = crate::start(
            Dirs { config: env.tmp.tmp_path("core/config"), data: env.tmp.tmp_path("core/data") },
            "0.1.0",
            Arc::<Recorder>::default(),
            rt.handle().clone(),
            Options { migrate_legacy: false, sessions_dir: "native-sessions" },
        )
        .unwrap();

        let p = rt.block_on(import_preview(&core, env.source.clone(), Vec::new())).unwrap();
        assert_eq!(p.folders, vec![FolderPreview { path: ws_s.clone(), new: 1, updated: 0, diverged: 0 }]);

        let applied = rt.block_on(import_apply(&core, env.source, vec![ws_s.clone()], Vec::new())).unwrap();
        assert_eq!(applied.changed_keys, vec!["claude:c1"]);
        assert!(history::sessions_dir(&ws_s, "native-sessions").join("claude_c1.json").is_file());
    }
}
