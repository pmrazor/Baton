//! Per-folder edit history: tracks which files of the open folder were modified, by whom and when.
//!
//! Collects edits from four sources:
//! 1. Editor saves (`CodeEvent::Saved`),
//! 2. Agent tool calls with diffs completing during a live turn,
//! 3. Team tasks merged into the workspace,
//! 4. Files changed by shell commands during an agent's turn (via git status + mtime).
//!
//! Keeps the latest [`MAX_ENTRIES`] entries per folder and persists them to
//! `<folder>/.baton/edit-history.json` (debounced off the main thread, plus on quit).

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use baton_bridge::{EditEntry, EditKind, LoadedHistory};
use baton_model::{AppState, Changes, ChatItem, ItemChange, MergeState, Session, TaskInfo, ToolCallContent};
use gpui::{AppContext as _, Context, Entity, EventEmitter, Subscription, Task};

use crate::{
    chat_tool::relative_to,
    code::{Code, CodeEvent},
    code_diff::line_counts,
    git_model::path_in_folder,
    recent_folders::same_folder,
    shell_tabs::home,
    store::{Store, StoreEvent},
};

/// Maximum number of entries kept per folder.
pub const MAX_ENTRIES: usize = baton_core::edit_history::MAX_ENTRIES;
/// Edits to the same file by the same author and session within this window merge into one entry.
pub const MERGE_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Debounce delay before writing `<folder>/.baton/edit-history.json`.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// Maximum combined bytes of old+new diff text counted inline on the main thread.
const INLINE_DIFF_LIMIT: usize = 256_000;
/// Maximum number of changed files from git status to stat per turn end.
const SHELL_STAT_LIMIT: usize = MAX_ENTRIES;
/// Author label for the user's own editor saves.
pub const USER_WHO: &str = "나";

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64
}

fn is_absolute_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/')
        || path.starts_with('\\')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

/// Normalises a path into a folder-relative `/`-separated path, ignoring anything outside `folder`,
/// anything with `..`, and anything inside `.baton/`.
pub fn normalize_path(folder: &str, raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let rel = if is_absolute_path(raw) {
        relative_to(folder, raw)?
    } else {
        let unix = raw.replace('\\', "/");
        let parts: Vec<&str> = unix.split('/').filter(|seg| !seg.is_empty() && *seg != ".").collect();
        if parts.is_empty() || parts.contains(&"..") {
            return None;
        }
        parts.join("/")
    };
    if rel == ".baton" || rel.starts_with(".baton/") {
        return None;
    }
    Some(rel)
}

/// Resolves a path reported by a tool call inside `session_cwd` against the workspace `home_folder`.
/// Relative paths from an isolated worktree (`session_cwd != home_folder`) are ignored.
pub fn resolve_tool_path(home_folder: &str, session_cwd: &str, raw: &str) -> Option<String> {
    if is_absolute_path(raw) || same_folder(session_cwd, home_folder) {
        normalize_path(home_folder, raw)
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ParsedChange {
    path: String,
    kind: EditKind,
    added: Option<u32>,
    removed: Option<u32>,
}

/// Parses one line of `TaskInfo::changes` (e.g. `"M src/a.rs (+12 -3)"`, `"A img.png (binary)"`, `"D old.txt"`).
fn parse_change_line(line: &str) -> Option<ParsedChange> {
    let line = line.trim();
    let (status, rest) = line.split_once(char::is_whitespace)?;
    let rest = rest.trim();
    if rest.is_empty() {
        return None;
    }
    let kind = match status {
        "A" => EditKind::Added,
        "D" => EditKind::Deleted,
        _ => EditKind::Modified,
    };
    let (path, added, removed) = if let Some(stripped) = rest.strip_suffix(" (binary)") {
        (stripped, None, None)
    } else if let Some(without_paren) = rest.strip_suffix(')')
        && let Some((head, counts)) = without_paren.rsplit_once(" (+")
        && let Some((a, d)) = counts.split_once(" -")
        && let (Ok(a), Ok(d)) = (a.parse::<u32>(), d.parse::<u32>())
    {
        (head, Some(a), Some(d))
    } else {
        (rest, None, None)
    };
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    Some(ParsedChange { path: path.to_owned(), kind, added, removed })
}

fn sum_opt(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.saturating_add(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn merge_kind(existing: EditKind, incoming: EditKind) -> EditKind {
    match (existing, incoming) {
        (EditKind::Added, EditKind::Modified) => EditKind::Added,
        (EditKind::Deleted, EditKind::Added) => EditKind::Modified,
        (_, next) => next,
    }
}

/// Inserts `incoming` into `entries` (newest first), merging with a matching entry for the same
/// path, author and session within [`MERGE_WINDOW_MS`] of that entry's last time, and caps at
/// [`MAX_ENTRIES`].
pub fn record_entry(entries: &mut Vec<EditEntry>, incoming: EditEntry) {
    let match_pos = entries.iter().position(|e| {
        e.path == incoming.path
            && e.who == incoming.who
            && e.session_key == incoming.session_key
            && incoming.time.abs_diff(e.time) <= MERGE_WINDOW_MS
    });
    let entry = if let Some(pos) = match_pos {
        let mut existing = entries.remove(pos);
        existing.added = sum_opt(existing.added, incoming.added);
        existing.removed = sum_opt(existing.removed, incoming.removed);
        existing.time = existing.time.max(incoming.time);
        existing.kind = merge_kind(existing.kind, incoming.kind);
        existing.line = incoming.line.or(existing.line);
        existing
    } else {
        incoming
    };
    // Files changed by a command are found after the turn, with the time they were written.
    let at = entries.iter().position(|e| e.time <= entry.time).unwrap_or(entries.len());
    entries.insert(at, entry);
    entries.truncate(MAX_ENTRIES);
}

/// Combines entries loaded from disk with entries recorded in memory before the load finished.
/// `pending` is in chronological arrival order (oldest first).
pub fn merge_loaded(mut loaded: Vec<EditEntry>, pending: Vec<EditEntry>) -> Vec<EditEntry> {
    loaded.truncate(MAX_ENTRIES);
    for entry in pending {
        record_entry(&mut loaded, entry);
    }
    loaded
}

/// Local calendar date.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

/// Local date and wall-clock time (24-hour).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDateTime {
    pub date: LocalDate,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// Converts epoch milliseconds to local calendar date and time.
pub fn local_datetime(ms: u64) -> LocalDateTime {
    let secs = (ms / 1000) as i64;
    if let Some(dt) = os_local_datetime(secs) {
        return dt;
    }
    // UTC fallback if OS conversion fails (e.g. out-of-range timestamp).
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let date = civil_from_days(days);
    LocalDateTime {
        date,
        hour: (rem / 3600) as u32,
        minute: ((rem % 3600) / 60) as u32,
        second: (rem % 60) as u32,
    }
}

#[cfg(unix)]
fn os_local_datetime(secs: i64) -> Option<LocalDateTime> {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let ptr = unsafe { libc::localtime_r(&t, &mut tm) };
    if ptr.is_null() {
        return None;
    }
    Some(LocalDateTime {
        date: LocalDate {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1).max(1) as u32,
            day: tm.tm_mday.max(1) as u32,
        },
        hour: tm.tm_hour.clamp(0, 23) as u32,
        minute: tm.tm_min.clamp(0, 59) as u32,
        second: tm.tm_sec.clamp(0, 59) as u32,
    })
}

#[cfg(windows)]
fn os_local_datetime(secs: i64) -> Option<LocalDateTime> {
    let t = secs as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let err = unsafe { libc::localtime_s(&mut tm, &t) };
    if err != 0 {
        return None;
    }
    Some(LocalDateTime {
        date: LocalDate {
            year: tm.tm_year + 1900,
            month: (tm.tm_mon + 1).max(1) as u32,
            day: tm.tm_mday.max(1) as u32,
        },
        hour: tm.tm_hour.clamp(0, 23) as u32,
        minute: tm.tm_min.clamp(0, 59) as u32,
        second: tm.tm_sec.clamp(0, 59) as u32,
    })
}

#[cfg(not(any(unix, windows)))]
fn os_local_datetime(_secs: i64) -> Option<LocalDateTime> {
    None
}

/// Days since 1970-01-01 (Howard Hinnant's proleptic Gregorian algorithm).
pub fn days_from_civil(date: LocalDate) -> i64 {
    let y = i64::from(date.year) - i64::from(date.month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(date.month);
    let d = i64::from(date.day);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> LocalDate {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    LocalDate { year: (y + i64::from(m <= 2)) as i32, month: m as u32, day: d as u32 }
}

/// Korean day heading: `"오늘"`, `"어제"`, `"12월 24일"` (or `"2025년 12월 24일"` for another year).
pub fn day_heading(date: LocalDate, today: LocalDate) -> String {
    match days_from_civil(today) - days_from_civil(date) {
        0 => "오늘".to_owned(),
        1 => "어제".to_owned(),
        _ if date.year == today.year => format!("{}월 {}일", date.month, date.day),
        _ => format!("{}년 {}월 {}일", date.year, date.month, date.day),
    }
}

/// `"14:05"` 24-hour wall-clock time.
pub fn format_time(hour: u32, minute: u32) -> String {
    format!("{hour:02}:{minute:02}")
}

fn agent_display_name(state: &AppState, agent_id: &str) -> String {
    state.agents.iter().find(|a| a.id == agent_id).map_or(agent_id, |a| a.name.as_str()).to_owned()
}

fn session_who(session: &Session, state: &AppState) -> String {
    if let Some(parent) = &session.parent
        && let Some(task) = state.task(&parent.key, &parent.task_id)
        && !task.member_name.is_empty()
    {
        return task.member_name.clone();
    }
    agent_display_name(state, &session.agent_id)
}

fn task_who(task: &TaskInfo, state: &AppState) -> String {
    if !task.member_name.is_empty() {
        task.member_name.clone()
    } else {
        agent_display_name(state, &task.agent_id)
    }
}

struct ActiveTurn {
    folder: String,
    started_ms: u64,
    who: String,
    /// True when the session works directly in `folder` (not an isolated worktree).
    tracks_shell: bool,
}

#[derive(Clone, Debug)]
struct SeenTask {
    merge_state: Option<MergeState>,
    merged: Vec<String>,
    /// Details of every file seen in `changes` for this task, keyed by normalised path.
    changes_by_path: HashMap<String, ParsedChange>,
    /// The latest non-empty `changes` list, for tasks that transition to `Merged` without populating `merged`.
    last_changes: Vec<ParsedChange>,
}

impl SeenTask {
    fn from_task(task: &TaskInfo) -> Self {
        let mut this = Self {
            merge_state: task.merge_state,
            merged: task.merged.clone(),
            changes_by_path: HashMap::new(),
            last_changes: Vec::new(),
        };
        this.remember_changes(&task.changes);
        this
    }

    fn remember_changes(&mut self, lines: &[String]) {
        let parsed: Vec<ParsedChange> = lines.iter().filter_map(|line| parse_change_line(line)).collect();
        for item in &parsed {
            self.changes_by_path.insert(item.path.replace('\\', "/"), item.clone());
        }
        if !parsed.is_empty() {
            self.last_changes = parsed;
        }
    }
}

#[derive(Default)]
struct FolderHistory {
    entries: Vec<EditEntry>,
    /// Incremented whenever `entries` changes, so the view only redraws when needed.
    version: u64,
    loaded: bool,
    loading: bool,
    newer_version: bool,
    /// Entries recorded while the initial file load was still in flight (oldest first).
    pending_before_load: Vec<EditEntry>,
    dirty: bool,
    save_version: u64,
    save_task: Option<Task<()>>,
}

/// A file was just written, by an agent, a merge or the editor.
pub struct Recorded {
    pub folder: String,
    pub path: String,
}

impl EventEmitter<Recorded> for History {}

/// Per-folder edit history owned by [`crate::shell_frame::Frame`].
pub struct History {
    store: Entity<Store>,
    code: Entity<Code>,
    /// False in `--demo` and offline frame tests: nothing is written to disk.
    persist: bool,
    folder: Option<String>,
    folders: HashMap<String, FolderHistory>,
    active_turns: HashMap<String, ActiveTurn>,
    seen_tools: HashSet<(String, String)>,
    seen_tasks: HashMap<String, SeenTask>,
    clock: fn() -> u64,
    _subscriptions: [Subscription; 2],
}

impl History {
    pub fn new(store: Entity<Store>, code: Entity<Code>, persist: bool, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
                let StoreEvent::Changed(changes) = event;
                this.on_store_changed(changes, cx);
            }),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if let CodeEvent::Saved { folder, path, added, removed } = event {
                    this.on_editor_saved(folder, path, *added, *removed, cx);
                }
            }),
        ];
        let mut this = Self {
            store: store.clone(),
            code,
            persist,
            folder: None,
            folders: HashMap::new(),
            active_turns: HashMap::new(),
            seen_tools: HashSet::new(),
            seen_tasks: HashMap::new(),
            clock: now_ms,
            _subscriptions: subscriptions,
        };
        let state = &store.read(cx).state;
        this.seed_existing(state);
        this
    }

    /// Seeds tracking tables from sessions already present at startup without recording edits.
    fn seed_existing(&mut self, state: &AppState) {
        let now = (self.clock)();
        for session in &state.sessions {
            for task in &session.tasks {
                self.seen_tasks.entry(task.id.clone()).or_insert_with(|| SeenTask::from_task(task));
            }
            if session.busy {
                self.see_tools(&session.key, &session.items);
                let home_folder = home(session, state).to_owned();
                self.active_turns.entry(session.key.clone()).or_insert_with(|| ActiveTurn {
                    tracks_shell: same_folder(&session.cwd, &home_folder),
                    folder: home_folder,
                    started_ms: now,
                    who: session_who(session, state),
                });
            }
        }
    }

    /// Remembers the finished tool calls among `items`, which are older than what is recorded.
    fn see_tools(&mut self, key: &str, items: &[ChatItem]) {
        for item in items {
            if let ChatItem::Tool { tool_call_id, status, .. } = item
                && status == "completed"
            {
                self.seen_tools.insert((key.to_owned(), tool_call_id.clone()));
            }
        }
    }

    /// Selects the active folder and loads its history file if not already loaded.
    pub fn set_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        if folder == self.folder {
            return;
        }
        self.folder = folder.clone();
        if let Some(folder) = folder {
            self.ensure_loaded(&folder, cx);
        }
        cx.notify();
    }

    pub fn folder(&self) -> Option<&str> {
        self.folder.as_deref()
    }

    pub fn entries(&self) -> &[EditEntry] {
        self.folder.as_deref().map_or(&[], |folder| self.entries_of(folder))
    }

    pub fn entries_of(&self, folder: &str) -> &[EditEntry] {
        self.folders.get(folder).map_or(&[], |f| &f.entries)
    }

    /// Monotonic version of the currently selected folder's entries.
    pub fn current_version(&self) -> u64 {
        self.folder.as_deref().and_then(|f| self.folders.get(f)).map_or(0, |f| f.version)
    }

    /// Flushes any dirty folders to disk when quitting.
    pub fn flush(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let pending: Vec<(String, Vec<EditEntry>)> = if self.persist {
            self.folders
                .iter_mut()
                .filter_map(|(folder, data)| {
                    if data.dirty && data.loaded && !data.newer_version {
                        data.dirty = false;
                        data.save_task = None;
                        Some((folder.clone(), data.entries.clone()))
                    } else {
                        None
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let task = (!pending.is_empty()).then(|| {
            cx.background_spawn(async move {
                for (folder, entries) in pending {
                    if let Err(err) = baton_core::edit_history::save(&folder, &entries) {
                        eprintln!("편집 히스토리를 저장하지 못했어요 ({folder}): {err}");
                    }
                }
            })
        });
        async move {
            if let Some(task) = task {
                task.await;
            }
        }
    }

    fn ensure_loaded(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.persist {
            let data = self.folders.entry(folder.to_owned()).or_default();
            data.loaded = true;
            return;
        }
        let data = self.folders.entry(folder.to_owned()).or_default();
        if data.loaded || data.loading {
            return;
        }
        data.loading = true;
        let folder = folder.to_owned();
        let work = self.code.read(cx).work.clone();
        cx.spawn(async move |this, cx| {
            let loaded = work.load_edit_history(&folder).await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| this.finish_load(&folder, loaded, cx));
        })
        .detach();
    }

    fn finish_load(&mut self, folder: &str, loaded: LoadedHistory, cx: &mut Context<Self>) {
        let data = self.folders.entry(folder.to_owned()).or_default();
        data.loading = false;
        data.loaded = true;
        if loaded.newer_version {
            data.newer_version = true;
            data.pending_before_load.clear();
            data.dirty = false;
            return;
        }
        let pending = std::mem::take(&mut data.pending_before_load);
        let had_pending = !pending.is_empty();
        let merged = merge_loaded(loaded.entries, pending);
        let changed = merged != data.entries;
        data.entries = merged;
        if changed {
            data.version += 1;
            if self.folder.as_deref() == Some(folder) {
                cx.notify();
            }
        }
        if had_pending {
            self.schedule_save(folder, cx);
        }
    }

    fn push(&mut self, folder: &str, entry: EditEntry, cx: &mut Context<Self>) {
        self.ensure_loaded(folder, cx);
        let data = self.folders.entry(folder.to_owned()).or_default();
        if !data.loaded {
            data.pending_before_load.push(entry.clone());
        }
        cx.emit(Recorded { folder: folder.to_owned(), path: entry.path.clone() });
        record_entry(&mut data.entries, entry);
        data.version += 1;
        if self.folder.as_deref() == Some(folder) {
            cx.notify();
        }
        if data.loaded {
            self.schedule_save(folder, cx);
        }
    }

    fn schedule_save(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.persist {
            return;
        }
        let Some(data) = self.folders.get_mut(folder) else { return };
        if !data.loaded || data.newer_version {
            return;
        }
        data.dirty = true;
        data.save_version += 1;
        let version = data.save_version;
        let folder_owned = folder.to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let snapshot = this.update(cx, |this, cx| {
                let data = this.folders.get(&folder_owned)?;
                if !data.dirty || data.newer_version || data.save_version != version {
                    return None;
                }
                Some((this.code.read(cx).work.clone(), data.entries.clone()))
            });
            let Some((work, entries)) = snapshot.ok().flatten() else { return };
            let result = work.save_edit_history(&folder_owned, entries).await;
            if let Err(err) = result {
                eprintln!("편집 히스토리를 저장하지 못했어요 ({folder_owned}): {err}");
            }
            let _ = this.update(cx, |this, _| {
                if let Some(data) = this.folders.get_mut(&folder_owned)
                    && data.save_version == version
                {
                    data.dirty = false;
                    data.save_task = None;
                }
            });
        });
        data.save_task = Some(task);
    }

    /// Source 1: user saved a file in the editor.
    fn on_editor_saved(&mut self, folder: &str, path: &str, added: u32, removed: u32, cx: &mut Context<Self>) {
        let Some(rel) = normalize_path(folder, path) else { return };
        let entry = EditEntry {
            path: rel,
            who: USER_WHO.to_owned(),
            session_key: None,
            kind: EditKind::Modified,
            added: Some(added),
            removed: Some(removed),
            line: None,
            time: (self.clock)(),
        };
        self.push(folder, entry, cx);
    }

    /// Sources 2, 3, and 4: react to `StoreEvent::Changed(changes)`.
    fn on_store_changed(&mut self, changes: &Changes, cx: &mut Context<Self>) {
        if !changes.session_list_changed && changes.sessions.is_empty() {
            return;
        }
        let store = self.store.read(cx);
        let state = &store.state;

        // Seed newly loaded/restored/imported sessions without recording their pre-existing history.
        if changes.session_list_changed {
            let live_keys: HashSet<&str> = state.sessions.iter().map(|s| s.key.as_str()).collect();
            self.active_turns.retain(|k, _| live_keys.contains(k.as_str()));
            for session in &state.sessions {
                for task in &session.tasks {
                    self.seen_tasks.entry(task.id.clone()).or_insert_with(|| SeenTask::from_task(task));
                }
            }
        }

        let mut recorded: Vec<(String, EditEntry)> = Vec::new();
        let mut ended_turns: Vec<(String, ActiveTurn)> = Vec::new();
        let now = (self.clock)();

        for (key, change) in &changes.sessions {
            let Some(session) = state.session(key) else {
                self.active_turns.remove(key);
                continue;
            };
            let home_folder = home(session, state).to_owned();
            let was_busy = self.active_turns.contains_key(key);
            let working = (session.busy || was_busy) && !store.is_attaching(key);

            // What the chat did before this turn, e.g. read from disk, isn't news.
            if session.busy && !was_busy {
                let new_from = match change.items {
                    ItemChange::None => session.items.len(),
                    ItemChange::One(ix) | ItemChange::From(ix) => ix.min(session.items.len()),
                };
                self.see_tools(key, &session.items[..new_from]);
            }

            // Source 2: completed tool calls with diffs during a live turn.
            if working && change.items != ItemChange::None {
                let slice: &[ChatItem] = match change.items {
                    ItemChange::None => &[],
                    ItemChange::One(ix) => session.items.get(ix).map(std::slice::from_ref).unwrap_or(&[]),
                    ItemChange::From(ix) => session.items.get(ix..).unwrap_or(&[]),
                };
                let who = session_who(session, state);
                for item in slice {
                    let ChatItem::Tool { tool_call_id, status, content, locations, .. } = item else { continue };
                    if status != "completed" {
                        continue;
                    }
                    if !self.seen_tools.insert((key.clone(), tool_call_id.clone())) {
                        continue;
                    }
                    for part in content {
                        let ToolCallContent::Diff { path, old_text, new_text, .. } = part else { continue };
                        let Some(rel) = resolve_tool_path(&home_folder, &session.cwd, path) else { continue };
                        let kind = if old_text.is_none() { EditKind::Added } else { EditKind::Modified };
                        let (added, removed) = match old_text.as_deref() {
                            None => (Some(new_text.split_inclusive('\n').count() as u32), Some(0)),
                            Some(old) if old.len() + new_text.len() <= INLINE_DIFF_LIMIT => {
                                let (a, r) = line_counts(old, new_text);
                                (Some(a), Some(r))
                            }
                            Some(_) => (None, None),
                        };
                        // Not from the diff: its texts may be only the replaced part of the file.
                        let line = locations.iter().find_map(|loc| {
                            let same = resolve_tool_path(&home_folder, &session.cwd, &loc.path).as_deref()
                                == Some(rel.as_str());
                            same.then(|| loc.line.filter(|&l| l > 0).map(|l| l as u32)).flatten()
                        });
                        recorded.push((
                            home_folder.clone(),
                            EditEntry {
                                path: rel,
                                who: who.clone(),
                                session_key: Some(key.clone()),
                                kind,
                                added,
                                removed,
                                line,
                                time: now,
                            },
                        ));
                    }
                }
            }

            // Source 3: merged team tasks.
            if change.meta && !session.tasks.is_empty() {
                for task in &session.tasks {
                    self.collect_task_merges(&home_folder, &session.key, task, state, now, &mut recorded);
                }
            }

            // Source 4: track turn start / end for sessions working in the folder.
            if session.busy && !was_busy {
                self.active_turns.insert(
                    key.clone(),
                    ActiveTurn {
                        tracks_shell: same_folder(&session.cwd, &home_folder),
                        folder: home_folder,
                        started_ms: now,
                        who: session_who(session, state),
                    },
                );
            } else if !session.busy && was_busy
                && let Some(turn) = self.active_turns.remove(key)
                && turn.tracks_shell
            {
                ended_turns.push((key.clone(), turn));
            }
        }

        // Release borrow on `store` before mutating `self` / spawning tasks.
        for (folder, entry) in recorded {
            self.push(&folder, entry, cx);
        }
        for (key, turn) in ended_turns {
            self.check_shell_changes(key, turn, cx);
        }
    }

    fn collect_task_merges(
        &mut self,
        folder: &str,
        lead_key: &str,
        task: &TaskInfo,
        state: &AppState,
        now: u64,
        out: &mut Vec<(String, EditEntry)>,
    ) {
        let Some(prev) = self.seen_tasks.get_mut(&task.id) else {
            // First time seeing this task: remember its state without recording (restored tasks stay quiet).
            self.seen_tasks.insert(task.id.clone(), SeenTask::from_task(task));
            return;
        };

        prev.remember_changes(&task.changes);

        let new_merged: Vec<String> = task.merged.iter().filter(|p| !prev.merged.contains(p)).cloned().collect();
        let became_merged = prev.merge_state != Some(MergeState::Merged) && task.merge_state == Some(MergeState::Merged);

        let who = task_who(task, state);
        let session_key = task.chat_key().or_else(|| Some(lead_key.to_owned()));

        if !new_merged.is_empty() {
            for raw_path in &new_merged {
                let Some(rel) = normalize_path(folder, raw_path) else { continue };
                let info = prev.changes_by_path.get(&raw_path.replace('\\', "/")).or_else(|| prev.changes_by_path.get(&rel));
                out.push((
                    folder.to_owned(),
                    EditEntry {
                        path: rel,
                        who: who.clone(),
                        session_key: session_key.clone(),
                        kind: info.map_or(EditKind::Modified, |c| c.kind),
                        added: info.and_then(|c| c.added),
                        removed: info.and_then(|c| c.removed),
                        line: None,
                        time: now,
                    },
                ));
            }
        } else if became_merged {
            let current_changes: Vec<ParsedChange> = task.changes.iter().filter_map(|l| parse_change_line(l)).collect();
            let list = if !current_changes.is_empty() { &current_changes } else { &prev.last_changes };
            for item in list {
                let Some(rel) = normalize_path(folder, &item.path) else { continue };
                out.push((
                    folder.to_owned(),
                    EditEntry {
                        path: rel,
                        who: who.clone(),
                        session_key: session_key.clone(),
                        kind: item.kind,
                        added: item.added,
                        removed: item.removed,
                        line: None,
                        time: now,
                    },
                ));
            }
        }

        prev.merge_state = task.merge_state;
        prev.merged.clone_from(&task.merged);
    }

    /// Source 4: checks git status and mtimes after a turn ends to catch files modified by shell commands.
    fn check_shell_changes(&self, key: String, turn: ActiveTurn, cx: &mut Context<Self>) {
        let work = self.code.read(cx).work.clone();
        let folder = turn.folder.clone();
        cx.spawn(async move |this, cx| {
            let Ok(status) = work.git_status(&folder).await else { return };
            if !status.repo {
                return;
            }
            let mut candidates: Vec<(String, EditKind)> = Vec::new();
            let mut seen = HashSet::new();
            for file in &status.files {
                if candidates.len() >= SHELL_STAT_LIMIT {
                    break;
                }
                if file.worktree == "D" || file.index == "D" {
                    continue;
                }
                let Some(in_folder) = path_in_folder(&file.path, &status.prefix) else { continue };
                let Some(rel) = normalize_path(&folder, in_folder) else { continue };
                if !seen.insert(rel.clone()) {
                    continue;
                }
                let kind = if file.untracked || file.index == "A" || file.worktree == "A" {
                    EditKind::Added
                } else {
                    EditKind::Modified
                };
                candidates.push((rel, kind));
            }
            if candidates.is_empty() {
                return;
            }
            let paths: Vec<String> = candidates.iter().map(|(p, _)| p.clone()).collect();
            let Ok(mtimes) = work.stat_files(&folder, &paths).await else { return };
            let _ = this.update(cx, |this, cx| {
                for ((path, kind), mtime_us) in candidates.into_iter().zip(mtimes) {
                    let Some(mtime_us) = mtime_us else { continue };
                    let mtime_ms = mtime_us / 1_000;
                    if mtime_ms < turn.started_ms {
                        continue;
                    }
                    let already_recorded = this
                        .entries_of(&folder)
                        .iter()
                        .any(|e| e.path == path && e.time >= turn.started_ms);
                    if already_recorded {
                        continue;
                    }
                    this.push(
                        &folder,
                        EditEntry {
                            path,
                            who: turn.who.clone(),
                            session_key: Some(key.clone()),
                            kind,
                            added: None,
                            removed: None,
                            line: None,
                            time: mtime_ms,
                        },
                        cx,
                    );
                }
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        code::{Doc, tests::TempFolder},
        code_view::CodeView,
        store::tests as fake_store,
    };
    use baton_bridge::Work;
    use baton_model::{Action, AgentUpdate, Launch, Lead, TaskStatus};
    use gpui::TestAppContext;
    use serde_json::json;
    use std::prelude::v1::test;

    fn entry(path: &str, who: &str, session: Option<&str>, added: Option<u32>, removed: Option<u32>, time: u64) -> EditEntry {
        EditEntry {
            path: path.into(),
            who: who.into(),
            session_key: session.map(str::to_owned),
            kind: EditKind::Modified,
            added,
            removed,
            line: None,
            time,
        }
    }

    #[test]
    fn merges_same_file_who_session_within_ten_minutes() {
        let mut entries = Vec::new();
        let t0 = 1_000_000;
        record_entry(&mut entries, entry("a.rs", "나", None, Some(3), Some(1), t0));
        record_entry(&mut entries, entry("b.rs", "나", None, Some(1), Some(0), t0 + 1_000));
        // Same file, same author, within 10 min -> merges, sums counts, moves to top.
        record_entry(&mut entries, entry("a.rs", "나", None, Some(4), Some(2), t0 + MERGE_WINDOW_MS));
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].path, "a.rs");
        assert_eq!((entries[0].added, entries[0].removed), (Some(7), Some(3)));
        assert_eq!(entries[0].time, t0 + MERGE_WINDOW_MS);

        // Beyond 10 min from last merged time -> new entry.
        record_entry(&mut entries, entry("a.rs", "나", None, Some(2), Some(0), t0 + 2 * MERGE_WINDOW_MS + 1));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].added, Some(2));

        // Different author or different session -> does not merge.
        record_entry(&mut entries, entry("a.rs", "Claude Code", Some("claude:1"), Some(5), Some(0), t0 + 2 * MERGE_WINDOW_MS + 10));
        record_entry(&mut entries, entry("a.rs", "Claude Code", Some("claude:2"), Some(6), Some(0), t0 + 2 * MERGE_WINDOW_MS + 20));
        assert_eq!(entries.len(), 5);
    }

    #[test]
    fn stays_newest_first_when_an_older_change_is_found_later() {
        let mut entries = Vec::new();
        for (path, time) in [("a.rs", 1_000), ("b.rs", 3_000), ("c.rs", 2_000), ("d.rs", 3_000)] {
            record_entry(&mut entries, entry(path, "Codex", None, None, None, time));
        }
        let paths: Vec<_> = entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(paths, ["d.rs", "b.rs", "c.rs", "a.rs"]);
    }

    #[test]
    fn caps_entries_at_200() {
        let mut entries = Vec::new();
        for i in 0..230u64 {
            record_entry(&mut entries, entry(&format!("file_{i}.rs"), "나", None, Some(1), Some(0), i * 1_000));
        }
        assert_eq!(entries.len(), MAX_ENTRIES);
        assert_eq!(entries[0].path, "file_229.rs");
        assert_eq!(entries[MAX_ENTRIES - 1].path, "file_30.rs");
    }

    #[test]
    fn filters_outside_baton_and_windows_paths() {
        assert_eq!(normalize_path("/work/app", "src/main.rs"), Some("src/main.rs".into()));
        assert_eq!(normalize_path("/work/app", "/work/app/src/main.rs"), Some("src/main.rs".into()));
        assert_eq!(normalize_path("/work/app", "/other/src/main.rs"), None);
        assert_eq!(normalize_path("/work/app", "../outside.rs"), None);
        assert_eq!(normalize_path("/work/app", ".baton/edit-history.json"), None);
        assert_eq!(normalize_path("/work/app", "/work/app/.baton/sessions/a.json"), None);
        assert_eq!(normalize_path("/work/app", ".baton"), None);
        // Windows separators and drive-letter case.
        assert_eq!(normalize_path(r"C:\Work\App", r"c:\Work\App\src\lib.rs"), Some("src/lib.rs".into()));
        assert_eq!(normalize_path(r"C:\Work\App", r"src\nested\a.rs"), Some("src/nested/a.rs".into()));
        assert_eq!(normalize_path(r"C:\Work\App", r"D:\Work\App\a.rs"), None);
        assert_eq!(normalize_path(r"C:\Work\App", r".baton\edit-history.json"), None);
        // Isolated worktree relative path is ignored; worktree absolute path is ignored.
        assert_eq!(resolve_tool_path("/work/app", "/tmp/worktree/t1", "src/a.rs"), None);
        assert_eq!(resolve_tool_path("/work/app", "/tmp/worktree/t1", "/tmp/worktree/t1/src/a.rs"), None);
        assert_eq!(resolve_tool_path("/work/app", "/work/app", "src/a.rs"), Some("src/a.rs".into()));
    }

    #[test]
    fn formats_day_headings_and_times() {
        let today = LocalDate { year: 2026, month: 12, day: 26 };
        assert_eq!(day_heading(LocalDate { year: 2026, month: 12, day: 26 }, today), "오늘");
        assert_eq!(day_heading(LocalDate { year: 2026, month: 12, day: 25 }, today), "어제");
        assert_eq!(day_heading(LocalDate { year: 2026, month: 12, day: 24 }, today), "12월 24일");
        assert_eq!(day_heading(LocalDate { year: 2025, month: 12, day: 24 }, today), "2025년 12월 24일");
        // Year boundary: Jan 1 -> Dec 31 is still "어제".
        let jan1 = LocalDate { year: 2027, month: 1, day: 1 };
        assert_eq!(day_heading(LocalDate { year: 2026, month: 12, day: 31 }, jan1), "어제");
        assert_eq!(format_time(9, 5), "09:05");
        assert_eq!(format_time(14, 5), "14:05");
    }

    #[test]
    fn parses_task_change_lines() {
        assert_eq!(
            parse_change_line("M src/a.rs (+12 -3)"),
            Some(ParsedChange { path: "src/a.rs".into(), kind: EditKind::Modified, added: Some(12), removed: Some(3) })
        );
        assert_eq!(
            parse_change_line("A img.png (binary)"),
            Some(ParsedChange { path: "img.png".into(), kind: EditKind::Added, added: None, removed: None })
        );
        assert_eq!(
            parse_change_line("D old file.txt"),
            Some(ParsedChange { path: "old file.txt".into(), kind: EditKind::Deleted, added: None, removed: None })
        );
    }

    #[test]
    fn merge_loaded_keeps_entries_recorded_before_load() {
        let loaded = vec![entry("old.rs", "나", None, Some(1), Some(0), 1_000)];
        let pending = vec![entry("new.rs", "나", None, Some(2), Some(0), 2_000)];
        let merged = merge_loaded(loaded, pending);
        assert_eq!(merged.iter().map(|e| e.path.as_str()).collect::<Vec<_>>(), ["new.rs", "old.rs"]);
    }

    #[gpui::test]
    fn completed_live_edit_recorded_once_and_loaded_chat_ignored(cx: &mut TestAppContext) {
        let api = fake_store::fake();
        let folder = api.folder();
        let abs = format!("{folder}/src/app.rs");
        // Put a saved chat on disk that already contains a completed diff tool call.
        fake_store::put(
            &api,
            "old1",
            json!({
                "items": [{
                    "id": "i1",
                    "kind": "tool",
                    "toolCallId": "tc-old",
                    "title": "Edit",
                    "toolKind": "edit",
                    "status": "completed",
                    "content": [{ "type": "diff", "path": abs, "oldText": "a\n", "newText": "b\n" }],
                    "locations": []
                }]
            }),
        );
        let store = fake_store::open(&api, Some("claude:old1"), cx);
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.clone()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), false, cx);
            h.set_folder(Some(folder.clone()), cx);
            h
        });
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()), "loaded chat must not be recorded");

        // Replayed tool call while attaching / NOT busy must not be recorded either.
        let diff_update = |session_id: &str, tc_id: &str, status: &str, path: &str| {
            Action::Update(AgentUpdate {
                agent_id: "claude".into(),
                profile_id: "default".into(),
                session_id: session_id.into(),
                update: json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": tc_id,
                    "title": "Edit",
                    "kind": "edit",
                    "status": status,
                    "content": [{ "type": "diff", "path": path, "oldText": "one\ntwo\n", "newText": "one\nTWO\nthree\n" }],
                    "locations": [{ "path": path, "line": 2 }]
                }),
            })
        };
        store.update(cx, |s, cx| s.apply(diff_update("old1", "tc-replay", "completed", &abs), cx));
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()), "replayed edit while attaching must not be recorded");

        // Complete resume_session so the session is attached, then start a live turn.
        api.opens.borrow()[0].give(fake_store::opened("old1"));
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()), "attached replay must not be recorded");

        // Start a live turn (busy = true): in_progress isn't recorded, completed is recorded once.
        store.update(cx, |s, cx| {
            s.apply(Action::Busy { key: "claude:old1".into(), busy: true }, cx);
            s.apply(diff_update("old1", "tc-live", "in_progress", &abs), cx);
        });
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()));

        store.update(cx, |s, cx| s.apply(diff_update("old1", "tc-live", "completed", &abs), cx));
        cx.run_until_parked();
        // Sending the same completed tool call again must not duplicate or double-count it.
        store.update(cx, |s, cx| s.apply(diff_update("old1", "tc-live", "completed", &abs), cx));
        cx.run_until_parked();

        history.read_with(cx, |h, _| {
            assert_eq!(h.entries().len(), 1);
            let e = &h.entries()[0];
            assert_eq!(e.path, "src/app.rs");
            assert_eq!(e.who, "claude");
            assert_eq!(e.session_key.as_deref(), Some("claude:old1"));
            assert_eq!(e.kind, EditKind::Modified);
            assert_eq!((e.added, e.removed), (Some(2), Some(1)));
            assert_eq!(e.line, Some(2));
        });
    }

    #[gpui::test]
    fn merged_task_recorded_once_and_restored_task_ignored(cx: &mut TestAppContext) {
        let api = fake_store::fake();
        let folder = api.folder();
        fake_store::put(
            &api,
            "lead1",
            json!({
                "lead": { "teamId": "auto" },
                "tasks": [{
                    "id": "t-restored",
                    "leadAgentId": "claude",
                    "leadSessionId": "lead1",
                    "title": "Old",
                    "memberId": "m1",
                    "memberName": "Codex",
                    "agentId": "codex",
                    "sessionId": "sub0",
                    "status": "done",
                    "writes": true,
                    "isolated": true,
                    "changes": [],
                    "mergeState": "merged",
                    "merged": ["old.rs"]
                }]
            }),
        );
        let store = fake_store::open(&api, Some("claude:lead1"), cx);
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.clone()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), false, cx);
            h.set_folder(Some(folder.clone()), cx);
            h
        });
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()), "restored merged task must not be recorded");

        let make_task = |state: MergeState, changes: Vec<&str>, merged: Vec<&str>| TaskInfo {
            id: "t-live".into(),
            lead_agent_id: "claude".into(),
            lead_session_id: "lead1".into(),
            title: "Live".into(),
            member_id: "m2".into(),
            member_name: "구현 담당".into(),
            agent_id: "codex".into(),
            session_id: Some("sub1".into()),
            status: TaskStatus::Done,
            writes: true,
            isolated: true,
            changes: changes.into_iter().map(str::to_owned).collect(),
            merge_state: Some(state),
            merged: merged.into_iter().map(str::to_owned).collect(),
            ..TaskInfo::default()
        };

        // First seen as Pending -> nothing recorded yet.
        store.update(cx, |s, cx| {
            s.apply(
                Action::TaskUpdate {
                    task: make_task(MergeState::Pending, vec!["M src/a.rs (+4 -1)", "A src/b.rs (+8 -0)"], vec![]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        assert!(history.read_with(cx, |h, _| h.entries().is_empty()));

        // Partial merge of src/a.rs -> records src/a.rs once.
        store.update(cx, |s, cx| {
            s.apply(
                Action::TaskUpdate {
                    task: make_task(MergeState::Pending, vec!["A src/b.rs (+8 -0)"], vec!["src/a.rs"]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        history.read_with(cx, |h, _| {
            assert_eq!(h.entries().len(), 1);
            assert_eq!(h.entries()[0].path, "src/a.rs");
            assert_eq!(h.entries()[0].who, "구현 담당");
            assert_eq!((h.entries()[0].added, h.entries()[0].removed), (Some(4), Some(1)));
        });

        // Remaining merge of src/b.rs -> records src/b.rs without duplicating src/a.rs.
        store.update(cx, |s, cx| {
            s.apply(
                Action::TaskUpdate {
                    task: make_task(MergeState::Merged, vec![], vec!["src/a.rs", "src/b.rs"]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        // Repeated identical Merged update -> still no duplicate.
        store.update(cx, |s, cx| {
            s.apply(
                Action::TaskUpdate {
                    task: make_task(MergeState::Merged, vec![], vec!["src/a.rs", "src/b.rs"]),
                },
                cx,
            );
        });
        cx.run_until_parked();
        history.read_with(cx, |h, _| {
            let paths: Vec<_> = h.entries().iter().map(|e| (e.path.as_str(), e.kind, e.added, e.removed)).collect();
            assert_eq!(
                paths,
                [
                    ("src/b.rs", EditKind::Added, Some(8), Some(0)),
                    ("src/a.rs", EditKind::Modified, Some(4), Some(1)),
                ]
            );
        });
    }

    #[gpui::test]
    fn editor_save_is_recorded_and_persisted(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::code_view::bind_keys);
        let folder = TempFolder::new("history-editor-save", &[("a.rs", "one\ntwo\n")]);
        let store = cx.new(|_| Store::offline(AppState::new()));
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.path().to_owned()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), true, cx);
            h.set_folder(Some(folder.path().to_owned()), cx);
            h
        });
        let (view, cx) = cx.add_window_view(|window, cx| CodeView::new(code.clone(), window, cx));
        cx.run_until_parked();

        code.update(cx, |c, cx| c.open(Doc::file("a.rs"), None, cx));
        view.update_in(cx, |view, window, cx| view.focus(window, cx));
        cx.run_until_parked();
        cx.simulate_input("new\n");
        cx.run_until_parked();
        cx.simulate_keystrokes(if cfg!(target_os = "macos") { "cmd-s" } else { "ctrl-s" });
        cx.run_until_parked();

        history.read_with(cx, |h, _| {
            assert_eq!(h.entries().len(), 1);
            let e = &h.entries()[0];
            assert_eq!(e.path, "a.rs");
            assert_eq!(e.who, USER_WHO);
            assert_eq!(e.session_key, None);
            assert_eq!(e.kind, EditKind::Modified);
            assert_eq!((e.added, e.removed), (Some(1), Some(0)));
        });

        // Debounced save writes `<folder>/.baton/edit-history.json`.
        cx.executor().advance_clock(SAVE_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        let loaded = baton_core::edit_history::load(folder.path()).unwrap();
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries[0].path, "a.rs");
    }

    #[gpui::test]
    fn shell_changes_detected_on_turn_end_without_duplicating_tool_edits(cx: &mut TestAppContext) {
        let folder = TempFolder::new("history-shell", &[("tracked.rs", "a\n"), ("tool.rs", "x\n")]);
        folder.git(&["init"]);
        folder.git(&["add", "."]);
        folder.git(&["commit", "-m", "init"]);

        let mut state = AppState::new();
        state.apply(Action::WorkspaceAdd { path: folder.path().to_owned() });
        state.apply(Action::SessionCreated {
            agent_id: "claude".into(),
            session_id: "s1".into(),
            cwd: folder.path().to_owned(),
            title: "t".into(),
            launch: Launch::new(),
            config_options: vec![],
            modes: None,
            lead: Some(Lead { team_id: "auto".into() }),
        });
        let store = cx.new(|_| Store::offline(state));
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.path().to_owned()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), false, cx);
            h.set_folder(Some(folder.path().to_owned()), cx);
            h
        });
        cx.run_until_parked();

        // Start a turn, simulate a tool edit on tool.rs AND a shell edit on tracked.rs + new.rs.
        store.update(cx, |s, cx| s.apply(Action::Busy { key: "claude:s1".into(), busy: true }, cx));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(25));
        folder.write("tool.rs", "y\n");
        folder.write("tracked.rs", "b\n");
        folder.write("new.rs", "hello\n");
        let tool_abs = format!("{}/tool.rs", folder.path());
        store.update(cx, |s, cx| {
            s.apply(
                Action::Update(AgentUpdate {
                    agent_id: "claude".into(),
                    profile_id: "default".into(),
                    session_id: "s1".into(),
                    update: json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": "tc1",
                        "title": "Edit",
                        "kind": "edit",
                        "status": "completed",
                        "content": [{ "type": "diff", "path": tool_abs, "oldText": "x\n", "newText": "y\n" }],
                        "locations": []
                    }),
                }),
                cx,
            );
            s.apply(Action::Busy { key: "claude:s1".into(), busy: false }, cx);
        });
        cx.run_until_parked();

        history.read_with(cx, |h, _| {
            let by_path: HashMap<&str, &EditEntry> = h.entries().iter().map(|e| (e.path.as_str(), e)).collect();
            assert_eq!(h.entries().len(), 3, "tool.rs must not be duplicated: {:?}", h.entries());
            assert_eq!(by_path["tool.rs"].added, Some(1));
            assert_eq!(by_path["tracked.rs"].kind, EditKind::Modified);
            assert_eq!(by_path["tracked.rs"].added, None);
            assert_eq!(by_path["new.rs"].kind, EditKind::Added);
        });
    }

    #[gpui::test]
    fn no_write_in_demo_mode(cx: &mut TestAppContext) {
        let folder = TempFolder::new("history-demo", &[("a.rs", "one\n")]);
        let store = cx.new(|_| Store::offline(AppState::new()));
        let code = cx.new(|cx| {
            let mut c = Code::new(Work::inline());
            c.set_folder(Some(folder.path().to_owned()), cx);
            c
        });
        let history = cx.new(|cx| {
            let mut h = History::new(store.clone(), code.clone(), false, cx);
            h.set_folder(Some(folder.path().to_owned()), cx);
            h
        });
        code.update(cx, |c, cx| c.saved(folder.path(), "a.rs", 1, 0, cx));
        cx.executor().advance_clock(SAVE_DELAY + Duration::from_millis(50));
        cx.run_until_parked();
        assert_eq!(history.read_with(cx, |h, _| h.entries().len()), 1);
        assert!(!folder.0.join(".baton/edit-history.json").exists(), "demo mode must never write files");
    }
}
