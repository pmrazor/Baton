//! "대화 이전하기": after a project folder moved (OS reinstall, restored files),
//! rewrite its old path to the new one so Baton chats show up and the agents
//! can resume their own sessions.
//!
//! What gets rewritten (only string values under keys named `cwd`, never free text):
//! - Baton chats `<workspace>/.baton/sessions/*.json`
//! - Claude `projects/<folder>/**/*.jsonl` (the folder itself is renamed/merged) and the
//!   `projects` key of `.claude.json` (`~/.claude.json`, or `<profile dir>/.claude.json`)
//! - Codex `sessions/**/*.jsonl` (best effort)
//!
//! Everything that is modified or moved is copied to `<app data>/migrate-backups/<ms>/` first.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::Value;
use crate::context::Core;
use crate::files::FsError;
use crate::profiles::Profiles;

/// Scanning stays fast on huge histories.
const MAX_FILES: usize = 20_000;
/// Lines read per file when looking for a recorded `cwd`.
const CWD_PROBE_LINES: usize = 200;

// ---------------------------------------------------------------- path helpers

fn is_windows_like(s: &str) -> bool {
    let b = s.as_bytes();
    (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') || s.starts_with("\\\\")
}

/// Comparison form: `/` separators, no trailing separator, lower-case for Windows-looking paths.
pub fn normalize_path(s: &str) -> String {
    let mut t = s.replace('\\', "/");
    while t.len() > 1 && t.ends_with('/') {
        t.pop();
    }
    if is_windows_like(s) {
        t = t.to_lowercase();
    }
    t
}

fn trim_trailing_sep(s: &str) -> String {
    let mut t = s.to_string();
    while t.len() > 1 && (t.ends_with('/') || t.ends_with('\\')) {
        t.pop();
    }
    t
}

/// `value` with the `old` prefix replaced by `new` (exact match, or `old` followed by a
/// separator). The remainder takes the separators `new` uses.
pub fn rewrite_path(value: &str, old: &str, new: &str) -> Option<String> {
    let o = normalize_path(old);
    if o.is_empty() {
        return None;
    }
    let nv = normalize_path(value);
    let new_t = trim_trailing_sep(new);
    if nv == o {
        return Some(new_t);
    }
    let prefix = if o.ends_with('/') { o.clone() } else { format!("{o}/") };
    if !nv.starts_with(&prefix) {
        return None;
    }
    let slashed = value.replace('\\', "/");
    let mut rest: String = slashed.chars().skip(prefix.chars().count()).collect();
    while rest.ends_with('/') {
        rest.pop();
    }
    let native_backslash = new_t.contains('\\') && !new_t.contains('/');
    let rest = if native_backslash { rest.replace('/', "\\") } else { rest };
    let sep = if native_backslash { "\\" } else { "/" };
    let base = if new_t.ends_with('/') || new_t.ends_with('\\') { new_t } else { format!("{new_t}{sep}") };
    Some(format!("{base}{rest}"))
}

pub(crate) fn under(value: &str, root: &str) -> bool {
    rewrite_path(value, root, "x").is_some()
}

/// Claude Code's project folder name for a path: every non-alphanumeric char becomes `-`.
pub fn claude_project_dir_name(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

// ------------------------------------------------------------------- JSON bits

fn find_cwd(v: &Value) -> Option<String> {
    match v {
        Value::Object(m) => {
            if let Some(Value::String(s)) = m.get("cwd") {
                return Some(s.clone());
            }
            m.values().find_map(find_cwd)
        }
        Value::Array(a) => a.iter().find_map(find_cwd),
        _ => None,
    }
}

fn collect_cwds(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(m) => {
            for (k, val) in m {
                match (k.as_str(), val) {
                    ("cwd", Value::String(s)) => out.push(s.clone()),
                    _ => collect_cwds(val, out),
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| collect_cwds(x, out)),
        _ => {}
    }
}

/// Rewrites `cwd` strings under `old` to `new`; values for which `skip` is true are left alone.
fn rewrite_cwds(v: &mut Value, old: &str, new: &str, skip: Option<&dyn Fn(&str) -> bool>) -> usize {
    let mut n = 0;
    match v {
        Value::Object(m) => {
            for (k, val) in m.iter_mut() {
                if k == "cwd" {
                    if let Value::String(s) = val {
                        if skip.is_some_and(|f| f(s)) {
                            continue;
                        }
                        if let Some(r) = rewrite_path(s, old, new) {
                            if r != *s {
                                *s = r;
                                n += 1;
                            }
                        }
                        continue;
                    }
                }
                n += rewrite_cwds(val, old, new, skip);
            }
        }
        Value::Array(a) => {
            for x in a {
                n += rewrite_cwds(x, old, new, skip);
            }
        }
        _ => {}
    }
    n
}

fn split_eol(seg: &str) -> (&str, &str) {
    let end = seg.trim_end_matches(['\n', '\r']).len();
    seg.split_at(end)
}

/// Rewrites a JSON-lines text. Non-JSON lines, unchanged lines and line endings stay byte-identical.
fn rewrite_jsonl(text: &str, old: &str, new: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut changed = false;
    for seg in text.split_inclusive('\n') {
        let (body, eol) = split_eol(seg);
        if body.contains("\"cwd\"") && body.trim_start().starts_with('{') {
            if let Ok(mut v) = serde_json::from_str::<Value>(body) {
                if rewrite_cwds(&mut v, old, new, None) > 0 {
                    if let Ok(s) = serde_json::to_string(&v) {
                        out.push_str(&s);
                        out.push_str(eol);
                        changed = true;
                        continue;
                    }
                }
            }
        }
        out.push_str(seg);
    }
    changed.then_some(out)
}

fn jsonl_matches(text: &str, old: &str) -> bool {
    text.lines().any(|line| {
        line.contains("\"cwd\"")
            && serde_json::from_str::<Value>(line.trim()).is_ok_and(|v| {
                let mut c = Vec::new();
                collect_cwds(&v, &mut c);
                c.iter().any(|s| under(s, old))
            })
    })
}

fn merge_missing(existing: &mut Value, extra: Value) {
    if let (Value::Object(e), Value::Object(x)) = (existing, extra) {
        for (k, v) in x {
            match e.get_mut(&k) {
                Some(cur) => merge_missing(cur, v),
                None => {
                    e.insert(k, v);
                }
            }
        }
    }
}

/// Renames matching keys of `.claude.json`'s `projects` object, merging into an existing key
/// (its values win, missing ones are added).
fn rewrite_settings(v: &mut Value, old: &str, new: &str) -> bool {
    let Some(projects) = v.get_mut("projects").and_then(Value::as_object_mut) else { return false };
    let keys: Vec<String> = projects.keys().filter(|k| under(k, old)).cloned().collect();
    let mut changed = false;
    for k in keys {
        // Keep the key's own separator style (Claude writes `C:/…` on Windows).
        let styled = if k.contains('/') && !k.contains('\\') { new.replace('\\', "/") } else { new.to_string() };
        let Some(nk) = rewrite_path(&k, old, &styled) else { continue };
        if nk == k {
            continue;
        }
        let Some(val) = projects.remove(&k) else { continue };
        match projects.get_mut(&nk) {
            Some(existing) => merge_missing(existing, val),
            None => {
                projects.insert(nk, val);
            }
        }
        changed = true;
    }
    changed
}

fn settings_matches(path: &Path, old: &str) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("projects").and_then(Value::as_object).map(|p| p.keys().any(|k| under(k, old))))
        .unwrap_or(false)
}

// -------------------------------------------------------------------- file bits

fn io_err(what: &str, path: &Path, e: impl std::fmt::Display) -> FsError {
    FsError::io(format!("{what}: {} ({e})", path.display()))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".baton-tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, bytes).map_err(|e| io_err("파일을 쓰지 못했어요", &tmp, e))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        io_err("파일을 바꾸지 못했어요", path, e)
    })
}

fn walk_files(dir: &Path, budget: &mut usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        if *budget == 0 {
            return;
        }
        let Ok(ft) = e.file_type() else { continue };
        let p = e.path();
        if ft.is_dir() {
            walk_files(&p, budget, out);
        } else if ft.is_file() {
            *budget -= 1;
            out.push(p);
        }
    }
}

fn files_with_ext(dir: &Path, ext: &str, budget: &mut usize) -> Vec<PathBuf> {
    let mut all = Vec::new();
    walk_files(dir, budget, &mut all);
    all.retain(|p| p.extension().and_then(|e| e.to_str()) == Some(ext));
    all
}

fn top_level_jsonl(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.path())
                .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn mtime_ms(p: &Path) -> u64 {
    std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as u64)
}

/// `<backup>/<absolute path without root/drive colon>`.
fn mirror_path(backup: &Path, abs: &Path) -> PathBuf {
    let mut out = backup.to_path_buf();
    for c in abs.components() {
        match c {
            Component::Normal(s) => out.push(s),
            Component::Prefix(p) => out.push(p.as_os_str().to_string_lossy().replace([':', '\\', '?'], "")),
            _ => {}
        }
    }
    out
}

fn backup_file(backup: &Path, src: &Path) -> Result<(), FsError> {
    let dst = mirror_path(backup, src);
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("백업 폴더를 만들지 못했어요", parent, e))?;
    }
    std::fs::copy(src, &dst).map_err(|e| io_err("백업하지 못했어요", src, e))?;
    Ok(())
}

// ---------------------------------------------------------------------- roots

pub struct ClaudeRoot {
    pub dir: PathBuf,
    pub settings: PathBuf,
}

/// Where agent data lives on this machine.
pub struct Roots {
    pub claude: Vec<ClaudeRoot>,
    pub codex: Vec<PathBuf>,
    /// Task worktrees of this and the sibling Baton apps (`<app data>/worktrees`); paths below are never migrated.
    pub worktrees: Vec<PathBuf>,
    pub backups: PathBuf,
    /// Subfolder under `<workspace>/.baton/` where chat transcripts live.
    pub sessions_dir: &'static str,
}

/// Data folders of the Baton apps, which sit side by side (old Agent Hub, Tauri app, native app).
const SIBLING_APPS: [&str; 3] = ["app.baton.desktop", "app.baton.native", "app.agenthub.desktop"];

impl Roots {
    pub(crate) fn detect(data: &Path, profiles: &Profiles, sessions_dir: &'static str, home: Option<&Path>) -> Self {
        let home = home
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from));
        let mut claude = Vec::new();
        let mut codex = Vec::new();
        if let Some(h) = &home {
            claude.push(ClaudeRoot { dir: h.join(".claude"), settings: h.join(".claude.json") });
            codex.push(h.join(".codex"));
        }
        for p in profiles.list() {
            let Some(dir) = profiles.home(&p.agent_id, &p.id) else { continue };
            match p.agent_id.as_str() {
                "claude" => claude.push(ClaudeRoot { settings: dir.join(".claude.json"), dir }),
                "codex" => codex.push(dir),
                _ => {}
            }
        }
        let mut worktrees = vec![data.join("worktrees")];
        if let Some(parent) = data.parent() {
            for app in SIBLING_APPS {
                let sibling = parent.join(app);
                if sibling != data {
                    worktrees.push(sibling.join("worktrees"));
                }
            }
        }
        Self { claude, codex, worktrees, backups: data.join("migrate-backups"), sessions_dir }
    }

    /// Whether `path` lies in a task worktree of any Baton app.
    pub(crate) fn in_worktree(&self, path: &str) -> bool {
        self.worktrees.iter().any(|w| under(path, &w.to_string_lossy()))
    }
}

pub(crate) struct Folder {
    pub(crate) path: PathBuf,
    name: String,
    pub(crate) cwd: Option<String>,
}

/// First `cwd` recorded within the first `CWD_PROBE_LINES` JSON lines of `file`.
pub(crate) fn probe_cwd(file: &Path) -> Option<String> {
    let f = std::fs::File::open(file).ok()?;
    for line in std::io::BufReader::new(f).lines().take(CWD_PROBE_LINES).map_while(Result::ok) {
        if !line.contains("\"cwd\"") {
            continue;
        }
        if let Some(c) = serde_json::from_str::<Value>(line.trim()).ok().as_ref().and_then(find_cwd) {
            return Some(c);
        }
    }
    None
}

/// The `cwd` a Claude project folder recorded (first JSON line that has one).
fn recorded_cwd(dir: &Path) -> Option<String> {
    top_level_jsonl(dir).into_iter().take(5).find_map(|file| probe_cwd(&file))
}

pub(crate) fn claude_folders(root: &ClaudeRoot) -> Vec<Folder> {
    let Ok(rd) = std::fs::read_dir(root.dir.join("projects")) else { return Vec::new() };
    let mut v: Vec<Folder> = rd
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| Folder { name: e.file_name().to_string_lossy().into_owned(), cwd: recorded_cwd(&e.path()), path: e.path() })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    v
}

/// True when every folder with a recorded cwd matches `claude_project_dir_name` (and there is at least one).
fn encoding_verified(folders: &[Folder]) -> bool {
    let mut checked = 0;
    for f in folders {
        if let Some(c) = &f.cwd {
            checked += 1;
            if claude_project_dir_name(c) != f.name {
                return false;
            }
        }
    }
    checked > 0
}

/// Folders that belong to `old` (or below it): by recorded cwd; without one, only through a verified encoding.
fn matching_folders<'a>(folders: &'a [Folder], verified: bool, old: &str) -> Vec<&'a Folder> {
    folders
        .iter()
        .filter(|f| match &f.cwd {
            Some(c) => under(c, old),
            None => verified && f.name == claude_project_dir_name(old),
        })
        .collect()
}

fn sessions_dir(workspace: &str, dir: &str) -> PathBuf {
    Path::new(workspace).join(".baton").join(dir)
}

fn baton_files(workspace: &str, dir: &str) -> Vec<PathBuf> {
    let Ok(rd) = std::fs::read_dir(sessions_dir(workspace, dir)) else { return Vec::new() };
    rd.flatten().map(|e| e.path()).filter(|p| p.extension().and_then(|e| e.to_str()) == Some("json")).collect()
}

pub(crate) fn codex_files(roots: &Roots) -> Vec<PathBuf> {
    let mut budget = MAX_FILES;
    let mut out = Vec::new();
    for c in &roots.codex {
        for sub in ["sessions", "archived_sessions"] {
            out.extend(files_with_ext(&c.join(sub), "jsonl", &mut budget));
        }
    }
    out
}

// ------------------------------------------------------------------- scan / API

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub old_path: String,
    pub baton_chats: usize,
    pub claude_sessions: usize,
    pub codex_sessions: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ScanResult {
    pub candidates: Vec<Candidate>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Orphan {
    pub old_path: String,
    pub claude_sessions: usize,
    pub last_modified: u64,
}

#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub baton_chats: usize,
    pub claude_sessions: usize,
    pub claude_settings: usize,
    pub codex_sessions: usize,
    pub backup_dir: String,
    /// Things the user should know (e.g. the Claude folder name could not be verified).
    pub notes: Vec<String>,
}

fn session_cwds(path: &Path) -> Vec<String> {
    let mut c = Vec::new();
    if let Some(v) = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        collect_cwds(&v, &mut c);
    }
    c
}

/// The cwds of a chat file, or `None` for a task chat (non-null top-level `parent`):
/// its folder is a worktree of a run that is gone, never a moved project.
fn project_chat_cwds(path: &Path) -> Option<Vec<String>> {
    let v = std::fs::read(path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok())?;
    if v.get("parent").is_some_and(|p| !p.is_null()) {
        return None;
    }
    let mut c = Vec::new();
    collect_cwds(&v, &mut c);
    Some(c)
}

pub fn scan(roots: &Roots, workspace: &str) -> ScanResult {
    let per_file: Vec<Vec<String>> = baton_files(workspace, roots.sessions_dir).iter().filter_map(|p| project_chat_cwds(p)).collect();
    let mut cwds: Vec<String> = per_file
        .iter()
        .flatten()
        .filter(|c| !c.trim().is_empty() && !under(c, workspace) && !roots.in_worktree(c) && !Path::new(c.as_str()).is_dir())
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    cwds.sort_by_key(|c| normalize_path(c).len());
    let mut olds: Vec<String> = Vec::new();
    for c in cwds {
        if !olds.iter().any(|o| under(&c, o)) {
            olds.push(c);
        }
    }
    if olds.is_empty() {
        return ScanResult { candidates: Vec::new() };
    }
    let claude: Vec<(Vec<Folder>, bool)> = roots
        .claude
        .iter()
        .map(|r| {
            let f = claude_folders(r);
            let v = encoding_verified(&f);
            (f, v)
        })
        .collect();
    let codex = codex_files(roots);
    let codex_texts: Vec<String> = codex.iter().filter_map(|p| std::fs::read_to_string(p).ok()).collect();
    let candidates = olds
        .into_iter()
        .map(|old| Candidate {
            baton_chats: per_file.iter().filter(|cs| cs.iter().any(|c| under(c, &old))).count(),
            claude_sessions: claude
                .iter()
                .flat_map(|(f, v)| matching_folders(f, *v, &old))
                .map(|f| top_level_jsonl(&f.path).len())
                .sum(),
            codex_sessions: codex_texts.iter().filter(|t| jsonl_matches(t, &old)).count(),
            old_path: old,
        })
        .collect();
    ScanResult { candidates }
}

pub fn orphans(roots: &Roots) -> Vec<Orphan> {
    let mut by_path: BTreeMap<String, Orphan> = BTreeMap::new();
    for root in &roots.claude {
        for f in claude_folders(root) {
            let Some(cwd) = f.cwd else { continue };
            if cwd.trim().is_empty() || roots.in_worktree(&cwd) || Path::new(&cwd).is_dir() {
                continue;
            }
            let files = top_level_jsonl(&f.path);
            if files.is_empty() {
                continue;
            }
            let last = files.iter().map(|p| mtime_ms(p)).max().unwrap_or(0);
            let e = by_path.entry(normalize_path(&cwd)).or_insert(Orphan { old_path: cwd.clone(), claude_sessions: 0, last_modified: 0 });
            e.claude_sessions += files.len();
            e.last_modified = e.last_modified.max(last);
        }
    }
    let mut v: Vec<Orphan> = by_path.into_values().collect();
    v.sort_by_key(|o| std::cmp::Reverse(o.last_modified));
    v
}

/// Moves `src` into `dst`; where `dst` exists only files missing there are moved.
/// Every file that ended up at the destination is pushed to `moved`.
fn move_tree(src: &Path, dst: &Path, moved: &mut Vec<PathBuf>) -> Result<(), FsError> {
    if !dst.exists() {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io_err("폴더를 만들지 못했어요", parent, e))?;
        }
        std::fs::rename(src, dst).map_err(|e| io_err("폴더를 옮기지 못했어요", src, e))?;
        if dst.is_file() {
            moved.push(dst.to_path_buf());
        } else {
            let mut budget = usize::MAX;
            walk_files(dst, &mut budget, moved);
        }
        return Ok(());
    }
    if src.is_file() {
        return Ok(()); // exists at destination: keep that one
    }
    let Ok(rd) = std::fs::read_dir(src) else { return Ok(()) };
    for e in rd.flatten() {
        move_tree(&e.path(), &dst.join(e.file_name()), moved)?;
    }
    let _ = std::fs::remove_dir(src); // only succeeds when empty
    Ok(())
}

struct FolderMove {
    src: PathBuf,
    dst: PathBuf,
}

pub fn apply(roots: &Roots, old: &str, new: &str, workspace: Option<&str>, now_ms: u128) -> Result<Summary, FsError> {
    let (old, new) = (old.trim(), new.trim());
    if old.is_empty() {
        return Err(FsError::invalid_path("예전 경로가 비어 있어요."));
    }
    if !Path::new(new).is_dir() {
        return Err(FsError::not_found("새 폴더를 찾을 수 없어요. 폴더가 있는지 확인해 주세요."));
    }
    if normalize_path(old) == normalize_path(new) {
        return Err(FsError::invalid_path("예전 경로와 새 경로가 같아요."));
    }
    let mut notes = Vec::new();

    // ---- plan
    let ws = workspace.unwrap_or(new);
    let baton: Vec<PathBuf> = baton_files(ws, roots.sessions_dir)
        .into_iter()
        .filter(|p| session_cwds(p).iter().any(|c| under(c, old) && !roots.in_worktree(c)))
        .collect();
    let mut folder_moves: Vec<FolderMove> = Vec::new();
    let mut claude_in_place: Vec<PathBuf> = Vec::new();
    let mut claude_backup: Vec<PathBuf> = Vec::new();
    for root in &roots.claude {
        let folders = claude_folders(root);
        let verified = encoding_verified(&folders);
        let matched = matching_folders(&folders, verified, old);
        if matched.is_empty() {
            continue;
        }
        if !verified {
            let msg = format!("{}: Claude 폴더 이름 규칙을 확인하지 못해 폴더 이름은 그대로 두고 내용만 고쳤어요.", root.dir.display());
            eprintln!("migrate: {msg}");
            notes.push(msg);
        }
        for f in matched {
            let mut budget = MAX_FILES;
            walk_files(&f.path, &mut budget, &mut claude_backup);
            let new_cwd = f.cwd.as_deref().and_then(|c| rewrite_path(c, old, new)).unwrap_or_else(|| new.to_string());
            let dst_name = if verified { claude_project_dir_name(&new_cwd) } else { f.name.clone() };
            if dst_name == f.name {
                claude_in_place.push(f.path.clone());
            } else {
                folder_moves.push(FolderMove { src: f.path.clone(), dst: f.path.with_file_name(dst_name) });
            }
        }
    }
    let settings: Vec<&Path> = roots.claude.iter().map(|r| r.settings.as_path()).filter(|p| settings_matches(p, old)).collect();
    let codex: Vec<PathBuf> =
        codex_files(roots).into_iter().filter(|p| std::fs::read_to_string(p).is_ok_and(|t| jsonl_matches(&t, old))).collect();

    // ---- backup (nothing is touched before this succeeds)
    let mut summary = Summary { notes, ..Default::default() };
    let to_backup: Vec<&Path> = baton
        .iter()
        .chain(claude_backup.iter())
        .chain(codex.iter())
        .map(PathBuf::as_path)
        .chain(settings.iter().copied())
        .collect();
    if !to_backup.is_empty() {
        let dir = roots.backups.join(now_ms.to_string());
        for p in &to_backup {
            backup_file(&dir, p)?;
        }
        summary.backup_dir = dir.to_string_lossy().into_owned();
    }

    // ---- apply
    for p in &baton {
        let Some(mut v) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        if rewrite_cwds(&mut v, old, new, Some(&|c| roots.in_worktree(c))) > 0 {
            write_atomic(p, &serde_json::to_vec(&v).map_err(|e| FsError::io(e.to_string()))?)?;
            summary.baton_chats += 1;
        }
    }
    let rewrite_file = |p: &Path| -> Result<bool, FsError> {
        let Ok(text) = std::fs::read_to_string(p) else { return Ok(false) };
        match rewrite_jsonl(&text, old, new) {
            Some(out) => write_atomic(p, out.as_bytes()).map(|_| true),
            None => Ok(false),
        }
    };
    let mut claude_files: Vec<PathBuf> = Vec::new();
    for dir in &claude_in_place {
        let mut budget = MAX_FILES;
        claude_files.extend(files_with_ext(dir, "jsonl", &mut budget));
    }
    for m in &folder_moves {
        let mut moved = Vec::new();
        move_tree(&m.src, &m.dst, &mut moved)?;
        claude_files.extend(moved.into_iter().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl")));
    }
    for p in &claude_files {
        if rewrite_file(p)? && p.parent().and_then(Path::file_name).is_some_and(|n| {
            folder_moves.iter().any(|m| m.dst.file_name() == Some(n)) || claude_in_place.iter().any(|d| d.file_name() == Some(n))
        }) {
            summary.claude_sessions += 1;
        }
    }
    for p in &settings {
        let Some(mut v) = std::fs::read(p).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else { continue };
        if rewrite_settings(&mut v, old, new) {
            let text = serde_json::to_string_pretty(&v).map_err(|e| FsError::io(e.to_string()))?;
            write_atomic(p, text.as_bytes())?;
            summary.claude_settings += 1;
        }
    }
    for p in &codex {
        if rewrite_file(p)? {
            summary.codex_sessions += 1;
        }
    }
    Ok(summary)
}

// -------------------------------------------------------------------- commands

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, FsError> + Send + 'static) -> Result<T, FsError> {
    tokio::task::spawn_blocking(f).await.map_err(|e| FsError::io(format!("작업이 중단됐어요: {e}")))?
}

fn detect_roots(core: &Core) -> Roots {
    Roots::detect(core.data_dir(), &core.state::<Arc<Profiles>>(), core.options().sessions_dir, None)
}

pub async fn migrate_scan(core: &Core, workspace: String) -> Result<ScanResult, FsError> {
    let roots = detect_roots(core);
    blocking(move || Ok(scan(&roots, &workspace))).await
}

pub async fn migrate_orphans(core: &Core) -> Result<Vec<Orphan>, FsError> {
    let roots = detect_roots(core);
    blocking(move || Ok(orphans(&roots))).await
}

pub async fn migrate_apply(
    core: &Core,
    old_path: String,
    new_path: String,
    workspace: Option<String>,
) -> Result<Summary, FsError> {
    let roots = detect_roots(core);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
    blocking(move || apply(&roots, &old_path, &new_path, workspace.as_deref(), now)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rewrites_between_windows_and_linux() {
        // Windows → Linux: drive and case don't matter, the rest keeps its names with `/`.
        assert_eq!(
            rewrite_path(r"c:\Users\Razor\Proj\src\main.rs", r"C:\Users\razor\proj", "/home/razor/proj").as_deref(),
            Some("/home/razor/proj/src/main.rs")
        );
        assert_eq!(rewrite_path(r"C:\Users\razor\proj", r"C:\Users\razor\proj", "/home/razor/proj/").as_deref(), Some("/home/razor/proj"));
        // Linux → Windows: the remainder takes backslashes.
        assert_eq!(
            rewrite_path("/home/razor/proj/src/main.rs", "/home/razor/proj", r"D:\work\proj").as_deref(),
            Some(r"D:\work\proj\src\main.rs")
        );
        // Linux paths stay case-sensitive, and siblings with a shared prefix don't match.
        assert_eq!(rewrite_path("/home/razor/Proj/a", "/home/razor/proj", "/x"), None);
        assert_eq!(rewrite_path("/home/razor/proj2/a", "/home/razor/proj", "/x"), None);
        assert_eq!(claude_project_dir_name("/home/razor/proj"), "-home-razor-proj");
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baton-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(p: &Path, text: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    struct Env {
        base: PathBuf,
        roots: Roots,
        new: PathBuf,
    }

    fn env(name: &str) -> Env {
        let base = temp(name);
        let new = base.join("work").join("proj");
        std::fs::create_dir_all(&new).unwrap();
        let roots = Roots {
            claude: vec![ClaudeRoot { dir: base.join("home/.claude"), settings: base.join("home/.claude.json") }],
            codex: vec![base.join("home/.codex")],
            worktrees: vec![base.join("data/worktrees"), base.join("app.baton.desktop/worktrees")],
            backups: base.join("data/migrate-backups"),
            sessions_dir: "sessions",
        };
        Env { base, roots, new }
    }

    fn jsonl(cwd: &str) -> String {
        format!("{}\n", json!({"type":"user","cwd":cwd,"message":{"content":"hi /Users/me/proj"}}))
    }

    #[test]
    fn normalizes_and_rewrites_paths() {
        assert_eq!(normalize_path("/Users/me/proj/"), "/Users/me/proj");
        assert_eq!(normalize_path(r"C:\Users\Me\Proj\"), "c:/users/me/proj");
        assert_eq!(normalize_path("/Users/Me"), "/Users/Me");
        assert_eq!(rewrite_path("/Users/me/proj", "/Users/me/proj", "/work/p").as_deref(), Some("/work/p"));
        assert_eq!(rewrite_path("/Users/me/proj/src/a.rs", "/Users/me/proj/", "/work/p").as_deref(), Some("/work/p/src/a.rs"));
        assert_eq!(rewrite_path("/Users/me/project", "/Users/me/proj", "/work/p"), None);
        assert_eq!(rewrite_path("/users/me/proj", "/Users/me/proj", "/work/p"), None);
        // Windows -> Windows, case-insensitive, either separator
        assert_eq!(rewrite_path(r"C:\Users\me\proj\src", r"c:/users/ME/proj", r"D:\work\proj").as_deref(), Some(r"D:\work\proj\src"));
        // mac -> Windows keeps the new separators for the remainder
        assert_eq!(rewrite_path("/Users/me/proj/a/b", "/Users/me/proj", r"D:\work\proj").as_deref(), Some(r"D:\work\proj\a\b"));
        // Windows -> mac
        assert_eq!(rewrite_path(r"C:\Users\me\proj\a\b", r"C:\Users\me\proj", "/Users/me/proj").as_deref(), Some("/Users/me/proj/a/b"));
        assert_eq!(rewrite_path("/x", "", "/y"), None);
    }

    #[test]
    fn claude_names() {
        assert_eq!(claude_project_dir_name("/Users/me/proj"), "-Users-me-proj");
        assert_eq!(claude_project_dir_name(r"C:\Users\me\proj"), "C--Users-me-proj");
        assert_eq!(claude_project_dir_name("/Users/me/my.app_x"), "-Users-me-my-app-x");
    }

    #[test]
    fn jsonl_rewrite_keeps_other_lines_and_crlf() {
        let text = format!("not json\r\n{}\r\n{{\"cwd\":\"/other\"}}\r\n{{\"a\":{{\"cwd\":\"/old/p/sub\"}}}}", r#"{"cwd":"/old/p","t":1}"#);
        let out = rewrite_jsonl(&text, "/old/p", "/new/p").unwrap();
        let lines: Vec<&str> = out.split("\r\n").collect();
        assert_eq!(lines[0], "not json");
        assert_eq!(serde_json::from_str::<Value>(lines[1]).unwrap()["cwd"], "/new/p");
        assert_eq!(lines[2], r#"{"cwd":"/other"}"#);
        assert_eq!(serde_json::from_str::<Value>(lines[3]).unwrap()["a"]["cwd"], "/new/p/sub");
        assert!(rewrite_jsonl("{\"cwd\":\"/z\"}\n", "/old/p", "/new/p").is_none());
    }

    #[test]
    fn settings_key_is_renamed_or_merged() {
        let mut v = json!({"projects": {"/old/p": {"a": 1, "x": {"k": 1}}, "/new/p": {"a": 2, "x": {"j": 3}}, "/old/p/sub": {"b": 1}, "/zzz": {}}, "other": 1});
        assert!(rewrite_settings(&mut v, "/old/p", "/new/p"));
        let p = v["projects"].as_object().unwrap();
        assert_eq!(p["/new/p"], json!({"a": 2, "x": {"k": 1, "j": 3}}));
        assert_eq!(p["/new/p/sub"], json!({"b": 1}));
        assert!(!p.contains_key("/old/p") && p.contains_key("/zzz"));
        // Windows keys written with forward slashes stay that way
        let mut w = json!({"projects": {"C:/Users/me/proj": {"a": 1}}});
        assert!(rewrite_settings(&mut w, r"C:\Users\me\proj", r"D:\work\proj"));
        assert!(w["projects"].get("D:/work/proj").is_some());
    }

    #[test]
    fn applies_to_baton_chats_skipping_worktrees() {
        let e = env("baton");
        let wt = e.roots.worktrees[0].join("run1/task");
        let ws = e.new.to_string_lossy().into_owned();
        write(&sessions_dir(&ws, "sessions").join("a.json"), &json!({"key":"a","cwd":"/old/p","tasks":[{"cwd": wt.to_string_lossy()}]}).to_string());
        write(&sessions_dir(&ws, "sessions").join("b.json"), &json!({"key":"b","cwd":"/elsewhere"}).to_string());
        write(&sessions_dir(&ws, "sessions").join("c.json"), &json!({"key":"c","cwd":wt.to_string_lossy()}).to_string());

        let scanned = scan(&e.roots, &ws);
        let olds: Vec<_> = scanned.candidates.iter().map(|c| c.old_path.as_str()).collect();
        assert_eq!(olds, vec!["/old/p", "/elsewhere"]); // shortest first
        assert_eq!(scanned.candidates[0].baton_chats, 1);

        let s = apply(&e.roots, "/old/p", &ws, None, 1).unwrap();
        assert_eq!(s.baton_chats, 1);
        let a: Value = serde_json::from_slice(&std::fs::read(sessions_dir(&ws, "sessions").join("a.json")).unwrap()).unwrap();
        assert_eq!(a["cwd"], ws.as_str());
        assert_eq!(a["tasks"][0]["cwd"], wt.to_string_lossy().as_ref());
        // original kept in the backup
        let backed = mirror_path(Path::new(&s.backup_dir), &sessions_dir(&ws, "sessions").join("a.json"));
        assert!(std::fs::read_to_string(backed).unwrap().contains("/old/p"));
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn detect_lists_sibling_app_worktrees() {
        let base = temp("detect_wt");
        let data = base.join("app.baton.native");
        let profiles = Profiles::load(&base.join("config"), &data);
        let r = Roots::detect(&data, &profiles, "sessions", Some(&base.join("home")));
        assert_eq!(r.worktrees[0], data.join("worktrees"));
        assert!(r.worktrees.contains(&base.join("app.baton.desktop/worktrees")));
        assert!(r.worktrees.contains(&base.join("app.agenthub.desktop/worktrees")));
        assert_eq!(r.worktrees.iter().filter(|w| **w == data.join("worktrees")).count(), 1);
        assert!(r.in_worktree(&base.join("app.baton.desktop/worktrees/run/task").to_string_lossy()));
        assert!(!r.in_worktree(&base.join("elsewhere/run").to_string_lossy()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn sibling_worktrees_and_task_chats_are_never_offered() {
        let e = env("sibling_wt");
        let ws = e.new.to_string_lossy().into_owned();
        let sibling = e.base.join("app.baton.desktop/worktrees/run1/task").to_string_lossy().into_owned();
        let dir = sessions_dir(&ws, "sessions");
        // (a) task chat in a vanished sibling worktree, and in a vanished folder of its own
        write(&dir.join("t.json"), &json!({"key":"t","parent":"lead","cwd":sibling}).to_string());
        write(&dir.join("t2.json"), &json!({"key":"t2","parent":{"key":"lead"},"cwd":"/gone/task-only"}).to_string());
        // (b) ordinary chat whose cwd is in the sibling worktrees
        write(&dir.join("n.json"), &json!({"key":"n","parent":null,"cwd":sibling}).to_string());
        assert!(scan(&e.roots, &ws).candidates.is_empty());

        // (c) a Claude record in the sibling worktrees is no orphan; a moved project still is
        let projects = e.roots.claude[0].dir.join("projects");
        write(&projects.join(claude_project_dir_name(&sibling)).join("s.jsonl"), &jsonl(&sibling));
        write(&projects.join("-old-p").join("s.jsonl"), &jsonl("/old/p"));
        let o = orphans(&e.roots);
        assert_eq!(o.len(), 1);
        assert_eq!(o[0].old_path, "/old/p");

        // (d) a normal moved folder still gives a candidate, counted without the task chat
        write(&dir.join("a.json"), &json!({"key":"a","cwd":"/old/p"}).to_string());
        write(&dir.join("t3.json"), &json!({"key":"t3","parent":"lead","cwd":"/old/p"}).to_string());
        let c = scan(&e.roots, &ws).candidates;
        assert_eq!(c.len(), 1);
        assert_eq!((c[0].old_path.as_str(), c[0].baton_chats), ("/old/p", 1));
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn moves_claude_folder_and_rewrites_everything_mac() {
        let e = env("claude");
        let ws = e.new.to_string_lossy().into_owned();
        let projects = e.roots.claude[0].dir.join("projects");
        let old_dir = projects.join("-old-p");
        write(&old_dir.join("s1.jsonl"), &format!("{}{}", "plain text\r\n", jsonl("/old/p").replace('\n', "\r\n")));
        write(&old_dir.join("s2.jsonl"), &jsonl("/old/p"));
        // another, unrelated project that verifies the encoding
        write(&projects.join("-other").join("o.jsonl"), &jsonl("/other"));
        write(&e.roots.claude[0].settings, &json!({"projects": {"/old/p": {"allowedTools": []}}}).to_string());
        write(&e.roots.codex[0].join("sessions/2025/01/r.jsonl"), &format!("{}\n", json!({"payload": {"cwd": "/old/p"}})));

        let sc = scan(&e.roots, &ws);
        assert!(sc.candidates.is_empty(), "no baton chats -> no candidates");
        assert_eq!(orphans(&e.roots).len(), 2);

        let s = apply(&e.roots, "/old/p", &ws, Some(&ws), 7).unwrap();
        assert_eq!((s.claude_sessions, s.claude_settings, s.codex_sessions), (2, 1, 1));
        let new_name = claude_project_dir_name(&ws);
        let moved = projects.join(&new_name);
        assert!(moved.join("s1.jsonl").exists() && !old_dir.exists());
        let s1 = std::fs::read_to_string(moved.join("s1.jsonl")).unwrap();
        assert!(s1.starts_with("plain text\r\n") && s1.ends_with("\r\n") && s1.contains(&format!("\"cwd\":{}", json!(ws))));
        assert!(s1.contains("hi /Users/me/proj"), "free text untouched");
        let st: Value = serde_json::from_slice(&std::fs::read(&e.roots.claude[0].settings).unwrap()).unwrap();
        // An existing `/`-style key keeps `/` separators (Claude writes `C:/…` keys on Windows).
        assert!(st["projects"].get(ws.replace('\\', "/")).is_some(), "{st}");
        // Compare in JSON form: on Windows the path's backslashes are escaped in the file.
        let codex = std::fs::read_to_string(e.roots.codex[0].join("sessions/2025/01/r.jsonl")).unwrap();
        assert!(codex.contains(&json!(ws).to_string()), "{codex}");
        assert!(mirror_path(Path::new(&s.backup_dir), &old_dir.join("s1.jsonl")).exists());
        assert!(s.notes.is_empty());
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn merges_into_existing_destination_folder() {
        let e = env("merge");
        let ws = e.new.to_string_lossy().into_owned();
        let projects = e.roots.claude[0].dir.join("projects");
        let new_dir = projects.join(claude_project_dir_name(&ws));
        write(&projects.join("-old-p/a.jsonl"), &jsonl("/old/p"));
        write(&projects.join("-old-p/b.jsonl"), &jsonl("/old/p"));
        write(&new_dir.join("b.jsonl"), &jsonl(&ws));
        let s = apply(&e.roots, "/old/p", &ws, None, 1).unwrap();
        assert_eq!(s.claude_sessions, 1, "only the moved file counts");
        assert!(new_dir.join("a.jsonl").exists());
        assert_eq!(std::fs::read_to_string(new_dir.join("b.jsonl")).unwrap(), jsonl(&ws), "existing file wins");
        assert!(projects.join("-old-p/b.jsonl").exists(), "conflicting file stays behind");
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn windows_style_paths_in_claude_data() {
        let e = env("win");
        let ws = e.new.to_string_lossy().into_owned();
        let old = r"C:\Users\me\proj";
        let projects = e.roots.claude[0].dir.join("projects");
        write(&projects.join("C--Users-me-proj/s.jsonl"), &jsonl(old));
        write(&projects.join("C--Users-me-proj-sub/s.jsonl"), &jsonl(r"C:\Users\me\proj\sub"));
        write(&e.roots.claude[0].settings, &json!({"projects": {"C:/Users/me/proj": {"x": 1}}}).to_string());
        let s = apply(&e.roots, "c:/users/me/proj", &ws, None, 1).unwrap();
        assert_eq!(s.claude_sessions, 2);
        assert!(projects.join(claude_project_dir_name(&ws)).join("s.jsonl").exists());
        let sub = projects.join(claude_project_dir_name(&format!("{ws}/sub")));
        // The remainder takes the new path's separators (`\\` when the temp dir is a Windows path).
        let sep = if ws.contains('\\') && !ws.contains('/') { "\\" } else { "/" };
        let want = json!(format!("{ws}{sep}sub")).to_string();
        let text = std::fs::read_to_string(sub.join("s.jsonl")).unwrap();
        assert!(text.contains(&format!("\"cwd\":{want}")), "{text}");
        assert_eq!(s.claude_settings, 1);
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn unverified_encoding_keeps_folder_name() {
        let e = env("fallback");
        let ws = e.new.to_string_lossy().into_owned();
        let projects = e.roots.claude[0].dir.join("projects");
        // folder name does not follow the assumed rule
        write(&projects.join("weird-name/s.jsonl"), &jsonl("/old/p"));
        let folders = claude_folders(&e.roots.claude[0]);
        assert!(!encoding_verified(&folders));
        let s = apply(&e.roots, "/old/p", &ws, None, 1).unwrap();
        assert_eq!(s.claude_sessions, 1);
        assert_eq!(s.notes.len(), 1);
        let text = std::fs::read_to_string(projects.join("weird-name/s.jsonl")).unwrap();
        assert!(text.contains(&format!("\"cwd\":{}", json!(ws))));
        let _ = std::fs::remove_dir_all(&e.base);
    }

    #[test]
    fn rejects_bad_targets() {
        let e = env("bad");
        let missing = e.base.join("nope").to_string_lossy().into_owned();
        assert_eq!(apply(&e.roots, "/old/p", &missing, None, 1).unwrap_err().kind, "not_found");
        let ws = e.new.to_string_lossy().into_owned();
        assert_eq!(apply(&e.roots, &ws, &ws, None, 1).unwrap_err().kind, "invalid_path");
        let _ = std::fs::remove_dir_all(&e.base);
    }
}
