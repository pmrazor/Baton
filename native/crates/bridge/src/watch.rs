//! Watches one workspace folder for outside file and Git changes.
//!
//! Setup, path canonicalization, and directory walks run on the watcher's own
//! thread so starting never blocks the UI. Changes are filtered and debounced
//! into a bounded(1) signal channel; dropping [`FolderWatch`] stops the OS
//! watcher and its thread.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use async_channel::TrySendError;
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use ignore::{Match, WalkBuilder};
use notify::event::{CreateKind, MetadataKind, ModifyKind, RemoveKind};
use notify::{Config, ErrorKind, Event, EventKind, EventKindMask, RecommendedWatcher, RecursiveMode, Watcher};

/// macOS (FSEvents) and Windows (ReadDirectoryChangesW) use one recursive watch;
/// Linux (inotify) and other Unix targets watch each non-ignored directory.
const USE_PER_DIR_WATCH: bool = cfg!(not(any(target_os = "macos", target_os = "windows")));

/// Upper bound on non-recursive directory watches on per-directory platforms.
const MAX_DIR_WATCHES: usize = 20_000;

/// Wait this long after the last event before signaling.
const QUIET_DELAY: Duration = Duration::from_millis(300);

/// Signal at most this long after the first event during continuous writes.
const MAX_DELAY: Duration = Duration::from_secs(1);

/// Minimum spacing between two consecutive signals.
const MIN_GAP: Duration = Duration::from_secs(1);

/// Watches one folder and emits `()` whenever relevant files or Git state change.
pub struct FolderWatch {
    rx: async_channel::Receiver<()>,
    stopped: Arc<AtomicBool>,
    control: Option<mpsc::Sender<Msg>>,
    #[cfg(test)]
    alive: Arc<AtomicBool>,
}

impl FolderWatch {
    /// Starts watching `root` on a background thread. Never blocks the caller.
    pub fn start(root: PathBuf) -> Self {
        let (out_tx, out_rx) = async_channel::bounded(1);
        let (msg_tx, msg_rx) = mpsc::channel();
        let stopped = Arc::new(AtomicBool::new(false));
        #[cfg(test)]
        let alive = Arc::new(AtomicBool::new(true));

        let thread_stopped = stopped.clone();
        let event_tx = msg_tx.clone();
        #[cfg(test)]
        let thread_alive = alive.clone();

        let spawned = thread::Builder::new().name("baton-watch".into()).spawn(move || {
            #[cfg(test)]
            let _alive_guard = AliveGuard(thread_alive);
            run_watch(root, out_tx, event_tx, msg_rx, thread_stopped);
        });
        if let Err(err) = spawned {
            eprintln!("baton-watch: failed to spawn watcher thread: {err}");
            #[cfg(test)]
            alive.store(false, Ordering::Release);
            out_rx.close();
        }

        Self {
            rx: out_rx,
            stopped,
            control: Some(msg_tx),
            #[cfg(test)]
            alive,
        }
    }

    /// Creates an in-memory watch and its trigger (for tests).
    pub fn channel() -> (WatchTrigger, Self) {
        let (tx, rx) = async_channel::bounded(1);
        (
            WatchTrigger(tx),
            Self {
                rx,
                stopped: Arc::new(AtomicBool::new(false)),
                control: None,
                #[cfg(test)]
                alive: Arc::new(AtomicBool::new(false)),
            },
        )
    }

    /// Waits for the next change signal, or `None` once the watch has stopped.
    pub async fn recv(&self) -> Option<()> {
        self.rx.recv().await.ok()
    }

    /// Returns a receiver handle that closes as soon as this [`FolderWatch`] is dropped.
    pub fn receiver(&self) -> WatchReceiver {
        WatchReceiver(self.rx.clone())
    }
}

/// Receives debounced change signals from a [`FolderWatch`].
#[derive(Clone)]
pub struct WatchReceiver(async_channel::Receiver<()>);

impl WatchReceiver {
    /// Waits for the next change signal, or `None` once the watch has stopped.
    pub async fn recv(&self) -> Option<()> {
        self.0.recv().await.ok()
    }
}

/// Sends synthetic change signals into a [`FolderWatch`] created with [`FolderWatch::channel`].
#[derive(Clone)]
pub struct WatchTrigger(async_channel::Sender<()>);

impl WatchTrigger {
    /// Emits one change signal; returns `false` once the watch has been dropped.
    pub fn signal(&self) -> bool {
        !matches!(self.0.try_send(()), Err(TrySendError::Closed(())))
    }

    /// Whether the watch has been dropped.
    pub fn is_closed(&self) -> bool {
        self.0.is_closed()
    }
}

impl Drop for FolderWatch {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(control) = self.control.take() {
            let _ = control.send(Msg::Stop);
        }
        self.rx.close();
    }
}

#[cfg(test)]
struct AliveGuard(Arc<AtomicBool>);

#[cfg(test)]
impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum Msg {
    Event(notify::Result<Event>),
    Stop,
}

trait WatchOps {
    fn watch_path(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()>;
}

impl WatchOps for RecommendedWatcher {
    fn watch_path(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
        for attempt in 0..3 {
            match self.watch(path, mode) {
                Ok(()) => return Ok(()),
                Err(err) if matches!(err.kind, ErrorKind::WatchStartFailed) && attempt < 2 => {
                    let _ = self.unwatch(path);
                    thread::sleep(Duration::from_millis(50 * (1 << attempt)));
                }
                Err(err) => return Err(err),
            }
        }
        unreachable!()
    }
}

/// Resolved Git directories for a workspace folder.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GitPaths {
    /// Working tree root containing `.git`.
    repo_root: PathBuf,
    /// Real `.git` directory (or `.git/worktrees/<name>` / `.git/modules/<name>`).
    git_dir: PathBuf,
    /// Shared `.git` directory for linked worktrees when distinct from `git_dir`.
    common_dir: Option<PathBuf>,
}

impl GitPaths {
    fn resolve(root: &Path) -> Option<Self> {
        let mut dir = Some(root);
        while let Some(cur) = dir {
            let dot_git = cur.join(".git");
            if dot_git.is_dir() {
                let git_dir = fs::canonicalize(&dot_git).unwrap_or(dot_git);
                let common_dir = read_commondir(&git_dir);
                return Some(Self { repo_root: cur.to_path_buf(), git_dir, common_dir });
            }
            if dot_git.is_file()
                && let Some(git_dir) = parse_gitdir_file(&dot_git, cur)
            {
                let common_dir = read_commondir(&git_dir);
                return Some(Self { repo_root: cur.to_path_buf(), git_dir, common_dir });
            }
            dir = cur.parent();
        }
        None
    }

    fn exclude_file(&self) -> PathBuf {
        self.common_dir.as_deref().unwrap_or(&self.git_dir).join("info").join("exclude")
    }
}

fn parse_gitdir_file(dot_git: &Path, base: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(dot_git).ok()?;
    let line = text.lines().next()?.trim();
    let rest = line.strip_prefix("gitdir:")?.trim();
    if rest.is_empty() {
        return None;
    }
    let raw = {
        let p = Path::new(rest);
        if p.is_absolute() { p.to_path_buf() } else { base.join(p) }
    };
    let resolved = fs::canonicalize(&raw).unwrap_or(raw);
    resolved.is_dir().then_some(resolved)
}

fn read_commondir(git_dir: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(git_dir.join("commondir")).ok()?;
    let rel = text.lines().next()?.trim();
    if rel.is_empty() {
        return None;
    }
    let raw = {
        let p = Path::new(rel);
        if p.is_absolute() { p.to_path_buf() } else { git_dir.join(p) }
    };
    let resolved = fs::canonicalize(&raw).unwrap_or(raw);
    (resolved != git_dir && resolved.is_dir()).then_some(resolved)
}

struct ScopedIgnore {
    dir: PathBuf,
    matcher: Gitignore,
}

/// Evaluates root, ancestor, and nested `.gitignore` files plus `.git/info/exclude`.
struct IgnoreRules {
    root: PathBuf,
    /// Sorted deepest directory first so nested `.gitignore` overrides shallower ones.
    scoped: Vec<ScopedIgnore>,
    /// `$GIT_DIR/info/exclude` (or `$COMMON_DIR/info/exclude`), lowest precedence.
    exclude: Option<ScopedIgnore>,
}

impl IgnoreRules {
    #[cfg(test)]
    fn empty(root: PathBuf) -> Self {
        Self { root, scoped: Vec::new(), exclude: None }
    }

    fn from_parts(root: PathBuf, mut scoped: Vec<ScopedIgnore>, exclude: Option<ScopedIgnore>) -> Self {
        scoped.sort_by(|a, b| {
            b.dir.components().count().cmp(&a.dir.components().count()).then_with(|| a.dir.cmp(&b.dir))
        });
        Self { root, scoped, exclude }
    }

    fn load(root: &Path, git: Option<&GitPaths>, stopped: &AtomicBool) -> Self {
        let mut seen = HashSet::new();
        let mut scoped = Vec::new();

        // Ancestor `.gitignore` files when `root` is a subfolder of a repo.
        if let Some(git) = git
            && strip_prefix_norm(root, &git.repo_root).is_some()
        {
            let mut cur = root.parent();
            while let Some(dir) = cur {
                add_gitignore_in_dir(dir, &mut seen, &mut scoped);
                if dir == git.repo_root {
                    break;
                }
                cur = dir.parent();
            }
        }

        // Root `.gitignore` directly (even if ignored by a rule like `.*`).
        add_gitignore_in_dir(root, &mut seen, &mut scoped);

        // Nested `.gitignore` files inside non-ignored directories.
        for entry in workspace_walk(root) {
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_some_and(|ft| ft.is_file())
                && entry.file_name() == OsStr::new(".gitignore")
                && let Some(dir) = entry.path().parent()
            {
                add_gitignore_in_dir(dir, &mut seen, &mut scoped);
            }
        }

        let exclude = git.and_then(|git| {
            let path = git.exclude_file();
            build_gitignore(&git.repo_root, &path).map(|matcher| ScopedIgnore {
                dir: git.repo_root.clone(),
                matcher,
            })
        });

        Self::from_parts(root.to_path_buf(), scoped, exclude)
    }

    /// Checks `path` and every ancestor directory between `root` and `path`.
    fn is_ignored(&self, path: &Path, is_dir: bool) -> bool {
        let Some(rel) = strip_prefix_norm(path, &self.root) else {
            return false;
        };
        if rel.as_os_str().is_empty() {
            return false;
        }
        let mut cur = self.root.clone();
        let mut comps = rel.components().peekable();
        while let Some(comp) = comps.next() {
            cur.push(comp);
            let cur_is_dir = comps.peek().is_some() || is_dir;
            if self.matches_single(&cur, cur_is_dir) {
                return true;
            }
        }
        false
    }

    fn matches_single(&self, candidate: &Path, is_dir: bool) -> bool {
        for scope in &self.scoped {
            if let Some(rel) = strip_prefix_norm(candidate, &scope.dir) {
                if rel.as_os_str().is_empty() {
                    continue;
                }
                match scope.matcher.matched(rel, is_dir) {
                    Match::Ignore(_) => return true,
                    Match::Whitelist(_) => return false,
                    Match::None => {}
                }
            }
        }
        if let Some(exclude) = &self.exclude
            && let Some(rel) = strip_prefix_norm(candidate, &exclude.dir)
            && !rel.as_os_str().is_empty()
        {
            return matches!(exclude.matcher.matched(rel, is_dir), Match::Ignore(_));
        }
        false
    }
}

fn add_gitignore_in_dir(dir: &Path, seen: &mut HashSet<PathBuf>, out: &mut Vec<ScopedIgnore>) {
    let dir_buf = dir.to_path_buf();
    if !seen.insert(dir_buf.clone()) {
        return;
    }
    let file = dir.join(".gitignore");
    if let Some(matcher) = build_gitignore(dir, &file) {
        out.push(ScopedIgnore { dir: dir_buf, matcher });
    }
}

fn build_gitignore(dir: &Path, file: &Path) -> Option<Gitignore> {
    if !file.is_file() {
        return None;
    }
    let mut builder = GitignoreBuilder::new(dir);
    let _ = builder.add(file);
    let matcher = builder.build().ok()?;
    (!matcher.is_empty()).then_some(matcher)
}

fn workspace_walk(root: &Path) -> ignore::Walk {
    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .git_ignore(true)
        .git_global(false)
        .git_exclude(true)
        .parents(true)
        .ignore(false)
        .require_git(false)
        .filter_entry(|entry| {
            if entry.depth() == 0 {
                return true;
            }
            let name = entry.file_name();
            name != OsStr::new(".git") && name != OsStr::new(".baton")
        });
    builder.build()
}

struct FilterState {
    root: PathBuf,
    git: Option<GitPaths>,
    ignores: IgnoreRules,
}

impl FilterState {
    fn load(root: PathBuf, stopped: &AtomicBool) -> Self {
        let git = GitPaths::resolve(&root);
        let ignores = IgnoreRules::load(&root, git.as_ref(), stopped);
        Self { root, git, ignores }
    }

    fn reload_ignores(&mut self, stopped: &AtomicBool) {
        self.ignores = IgnoreRules::load(&self.root, self.git.as_ref(), stopped);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct EventAction {
    relevant: bool,
    rebuild_ignores: bool,
    reload_git: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GitHit {
    Ignore,
    Relevant,
    RebuildIgnores,
}

/// Classifies one `notify::Event` without touching the filesystem (uses `is_dir`).
fn classify_event(event: &Event, state: &FilterState, is_dir: impl Fn(&Path) -> bool) -> EventAction {
    if event.need_rescan() {
        return EventAction { relevant: true, rebuild_ignores: false, reload_git: false };
    }
    if event.kind.is_access()
        || matches!(event.kind, EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)))
    {
        return EventAction::default();
    }

    let mut action = EventAction::default();
    let dot_git = state.root.join(".git");
    let kind_is_dir = matches!(
        event.kind,
        EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)
    );

    for path in &event.paths {
        if path == &dot_git {
            action.relevant = true;
            action.reload_git = true;
            continue;
        }

        if let Some(git) = &state.git {
            if let Some(rel) = strip_prefix_norm(path, &git.git_dir) {
                if rel.as_os_str().is_empty() {
                    if event.kind.is_create() || event.kind.is_remove() {
                        action.relevant = true;
                        action.reload_git = true;
                    }
                } else {
                    apply_git_hit(classify_git_rel(rel, false), &mut action);
                }
                continue;
            }
            if let Some(common) = &git.common_dir
                && let Some(rel) = strip_prefix_norm(path, common)
            {
                if !rel.as_os_str().is_empty() {
                    apply_git_hit(classify_git_rel(rel, true), &mut action);
                }
                continue;
            }
        }

        let Some(rel) = strip_prefix_norm(path, &state.root) else {
            continue;
        };
        if rel.as_os_str().is_empty() {
            if event.kind.is_remove() {
                action.relevant = true;
            }
            continue;
        }

        if let Some(Component::Normal(first)) = rel.components().next() {
            if first == OsStr::new(".baton") {
                continue;
            }
            if first == OsStr::new(".git") {
                if state.git.is_none() {
                    action.reload_git = true;
                    if let Ok(git_rel) = rel.strip_prefix(".git") {
                        apply_git_hit(classify_git_rel(git_rel, false), &mut action);
                    }
                }
                continue;
            }
        }

        if path.file_name() == Some(OsStr::new(".gitignore")) {
            let parent_ignored = path
                .parent()
                .filter(|parent| *parent != state.root)
                .is_some_and(|parent| state.ignores.is_ignored(parent, true));
            if !parent_ignored {
                action.rebuild_ignores = true;
                action.relevant = true;
            }
            continue;
        }

        let path_is_dir = kind_is_dir || is_dir(path);
        if state.ignores.is_ignored(path, path_is_dir) {
            // The file tree lists ignored entries too, so one that comes or goes matters; what is below it doesn't.
            let listed = event.kind.is_create()
                || event.kind.is_remove()
                || matches!(event.kind, EventKind::Modify(ModifyKind::Name(_)));
            if !listed || path.parent().is_some_and(|parent| state.ignores.is_ignored(parent, true)) {
                continue;
            }
        }
        action.relevant = true;
    }

    action
}

fn apply_git_hit(hit: GitHit, action: &mut EventAction) {
    match hit {
        GitHit::Ignore => {}
        GitHit::Relevant => action.relevant = true,
        GitHit::RebuildIgnores => action.rebuild_ignores = true,
    }
}

fn classify_git_rel(rel: &Path, common_only: bool) -> GitHit {
    if rel
        .file_name()
        .and_then(OsStr::to_str)
        .is_some_and(|name| name.ends_with(".lock"))
    {
        return GitHit::Ignore;
    }
    let mut comps = rel.components().filter_map(|c| match c {
        Component::Normal(name) => Some(name),
        _ => None,
    });
    let Some(first) = comps.next() else {
        return GitHit::Ignore;
    };
    let second = comps.next();
    let third = comps.next();

    if first == OsStr::new("refs") {
        return GitHit::Relevant;
    }
    if first == OsStr::new("info") && second == Some(OsStr::new("exclude")) && third.is_none() {
        return GitHit::RebuildIgnores;
    }
    if second.is_some() {
        return GitHit::Ignore;
    }
    if first == OsStr::new("packed-refs") {
        return GitHit::Relevant;
    }
    if !common_only
        && matches!(
            first.to_str(),
            Some("HEAD" | "index" | "MERGE_HEAD" | "REBASE_HEAD" | "CHERRY_PICK_HEAD")
        )
    {
        return GitHit::Relevant;
    }
    GitHit::Ignore
}

fn strip_prefix_norm<'a>(path: &'a Path, base: &Path) -> Option<&'a Path> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel);
    }
    #[cfg(windows)]
    {
        let base_str = base.to_str()?;
        let path_str = path.to_str()?;
        if let Some(stripped_base) = base_str.strip_prefix(r"\\?\") {
            return path.strip_prefix(Path::new(stripped_base)).ok();
        }
        if let Some(stripped_path) = path_str.strip_prefix(r"\\?\") {
            return Path::new(stripped_path).strip_prefix(base).ok();
        }
    }
    None
}

/// Manages one recursive watch per root on macOS/Windows.
struct RecursiveWatchSet {
    roots: Vec<PathBuf>,
}

impl RecursiveWatchSet {
    fn new() -> Self {
        Self { roots: Vec::new() }
    }

    fn setup(&mut self, ops: &mut impl WatchOps, root: &Path, git: Option<&GitPaths>) -> notify::Result<()> {
        ops.watch_path(root, RecursiveMode::Recursive)?;
        self.roots.push(root.to_path_buf());
        if let Some(git) = git {
            self.watch_git(ops, git);
        }
        Ok(())
    }

    fn watch_git(&mut self, ops: &mut impl WatchOps, git: &GitPaths) {
        // Watch common_dir first so git_dir inside common_dir/worktrees/... shares its watch.
        for dir in git.common_dir.iter().chain(std::iter::once(&git.git_dir)) {
            if self.roots.iter().any(|existing| strip_prefix_norm(dir, existing).is_some()) {
                continue;
            }
            match ops.watch_path(dir, RecursiveMode::Recursive) {
                Ok(()) => self.roots.push(dir.clone()),
                Err(err) => eprintln!("baton-watch: failed to watch git dir {}: {err}", dir.display()),
            }
        }
    }
}

/// Manages per-directory non-recursive watches (used on Linux/inotify, unit-tested everywhere).
struct DirWatchSet {
    watched: HashSet<PathBuf>,
    cap: usize,
    limit_warned: bool,
}

impl DirWatchSet {
    fn new(cap: usize) -> Self {
        Self { watched: HashSet::new(), cap, limit_warned: false }
    }

    fn setup(
        &mut self,
        ops: &mut impl WatchOps,
        state: &FilterState,
        stopped: &AtomicBool,
    ) -> notify::Result<()> {
        if !self.watched.contains(&state.root) {
            ops.watch_path(&state.root, RecursiveMode::NonRecursive)?;
            self.watched.insert(state.root.clone());
        }
        self.watch_tree(ops, &state.root, state, stopped);
        if let Some(git) = &state.git {
            self.watch_git(ops, git, stopped);
        }
        Ok(())
    }

    fn watch_one(&mut self, ops: &mut impl WatchOps, dir: &Path) -> bool {
        if self.watched.contains(dir) {
            return true;
        }
        if self.watched.len() >= self.cap {
            if !self.limit_warned {
                self.limit_warned = true;
                eprintln!("baton-watch: reached directory watch cap ({})", self.cap);
            }
            return false;
        }
        match ops.watch_path(dir, RecursiveMode::NonRecursive) {
            Ok(()) => {
                self.watched.insert(dir.to_path_buf());
                true
            }
            Err(err) if matches!(err.kind, ErrorKind::MaxFilesWatch) => {
                if !self.limit_warned {
                    self.limit_warned = true;
                    eprintln!("baton-watch: OS watch limit reached: {err}");
                }
                false
            }
            Err(err) if matches!(err.kind, ErrorKind::PathNotFound) => true,
            Err(err) => {
                eprintln!("baton-watch: skipping {}: {err}", dir.display());
                true
            }
        }
    }

    fn watch_tree(&mut self, ops: &mut impl WatchOps, start: &Path, state: &FilterState, stopped: &AtomicBool) {
        if !start.is_dir() {
            return;
        }
        for entry in workspace_walk(start) {
            if stopped.load(Ordering::Relaxed) {
                break;
            }
            let Ok(entry) = entry else { continue };
            if !entry.file_type().is_some_and(|ft| ft.is_dir()) {
                continue;
            }
            let path = entry.path();
            if path != state.root && state.ignores.is_ignored(path, true) {
                continue;
            }
            if !self.watch_one(ops, path) {
                break;
            }
        }
    }

    fn watch_git(&mut self, ops: &mut impl WatchOps, git: &GitPaths, stopped: &AtomicBool) {
        for base in std::iter::once(&git.git_dir).chain(git.common_dir.iter()) {
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            if !self.watch_one(ops, base) {
                return;
            }
            let info = base.join("info");
            if info.is_dir() && !self.watch_one(ops, &info) {
                return;
            }
            self.watch_plain_tree(ops, &base.join("refs"), stopped);
        }
    }

    fn watch_plain_tree(&mut self, ops: &mut impl WatchOps, dir: &Path, stopped: &AtomicBool) {
        if !dir.is_dir() || stopped.load(Ordering::Relaxed) {
            return;
        }
        let mut stack = vec![dir.to_path_buf()];
        while let Some(cur) = stack.pop() {
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            if !self.watch_one(ops, &cur) {
                return;
            }
            let Ok(entries) = fs::read_dir(&cur) else { continue };
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|ft| ft.is_dir()) {
                    stack.push(entry.path());
                }
            }
        }
    }

    fn on_event(&mut self, ops: &mut impl WatchOps, event: &Event, state: &FilterState, stopped: &AtomicBool) {
        if event.kind.is_remove() || matches!(event.kind, EventKind::Modify(ModifyKind::Name(notify::event::RenameMode::From))) {
            for path in &event.paths {
                self.watched.retain(|watched| strip_prefix_norm(watched, path).is_none());
            }
            return;
        }
        if !matches!(
            event.kind,
            EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(_)) | EventKind::Any
        ) {
            return;
        }

        for path in &event.paths {
            if self.watched.contains(path) || !path.is_dir() {
                continue;
            }
            if is_git_watched_subdir(path, state.git.as_ref()) {
                self.watch_plain_tree(ops, path, stopped);
                continue;
            }
            let Some(rel) = strip_prefix_norm(path, &state.root) else { continue };
            if rel.as_os_str().is_empty() {
                continue;
            }
            if let Some(Component::Normal(first)) = rel.components().next()
                && (first == OsStr::new(".baton") || first == OsStr::new(".git"))
            {
                continue;
            }
            if state.ignores.is_ignored(path, true) {
                continue;
            }
            self.watch_tree(ops, path, state, stopped);
        }
    }
}

fn is_git_watched_subdir(path: &Path, git: Option<&GitPaths>) -> bool {
    let Some(git) = git else { return false };
    for base in std::iter::once(&git.git_dir).chain(git.common_dir.iter()) {
        if let Some(rel) = strip_prefix_norm(path, base)
            && let Some(Component::Normal(first)) = rel.components().next()
            && (first == OsStr::new("refs") || first == OsStr::new("info"))
        {
            return true;
        }
    }
    false
}

/// Debounce state: quiet delay, max wait under continuous writes, and min gap between signals.
struct Debouncer {
    pending: Option<(Instant, Instant)>,
    last_sent: Option<Instant>,
}

impl Debouncer {
    fn new() -> Self {
        Self { pending: None, last_sent: None }
    }

    fn note_change(&mut self, now: Instant) {
        match &mut self.pending {
            Some((_, last)) => *last = now,
            None => self.pending = Some((now, now)),
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let (first, last) = self.pending?;
        let wanted = (last + QUIET_DELAY).min(first + MAX_DELAY);
        Some(match self.last_sent {
            Some(sent) => wanted.max(sent + MIN_GAP),
            None => wanted,
        })
    }

    fn mark_sent(&mut self, now: Instant) {
        self.pending = None;
        self.last_sent = Some(now);
    }
}

enum WatchMode {
    Recursive(RecursiveWatchSet),
    PerDir(DirWatchSet),
}

impl WatchMode {
    fn new() -> Self {
        if USE_PER_DIR_WATCH {
            Self::PerDir(DirWatchSet::new(MAX_DIR_WATCHES))
        } else {
            Self::Recursive(RecursiveWatchSet::new())
        }
    }

    fn setup(
        &mut self,
        ops: &mut impl WatchOps,
        state: &FilterState,
        stopped: &AtomicBool,
    ) -> notify::Result<()> {
        match self {
            Self::Recursive(set) => set.setup(ops, &state.root, state.git.as_ref()),
            Self::PerDir(set) => set.setup(ops, state, stopped),
        }
    }

    fn watch_git(&mut self, ops: &mut impl WatchOps, git: &GitPaths, stopped: &AtomicBool) {
        match self {
            Self::Recursive(set) => set.watch_git(ops, git),
            Self::PerDir(set) => set.watch_git(ops, git, stopped),
        }
    }

    fn on_ignores_rebuilt(&mut self, ops: &mut impl WatchOps, state: &FilterState, stopped: &AtomicBool) {
        if let Self::PerDir(set) = self {
            set.watch_tree(ops, &state.root, state, stopped);
        }
    }

    fn on_event(&mut self, ops: &mut impl WatchOps, event: &Event, state: &FilterState, stopped: &AtomicBool) {
        if let Self::PerDir(set) = self {
            set.on_event(ops, event, state, stopped);
        }
    }
}

fn run_watch(
    root: PathBuf,
    out_tx: async_channel::Sender<()>,
    event_tx: mpsc::Sender<Msg>,
    rx: mpsc::Receiver<Msg>,
    stopped: Arc<AtomicBool>,
) {
    if stopped.load(Ordering::Acquire) {
        return;
    }
    let root = match fs::canonicalize(&root) {
        Ok(path) if path.is_dir() => path,
        Ok(path) => {
            eprintln!("baton-watch: not a directory: {}", path.display());
            return;
        }
        Err(err) => {
            eprintln!("baton-watch: cannot watch {}: {err}", root.display());
            return;
        }
    };
    if stopped.load(Ordering::Acquire) {
        return;
    }

    let mut state = FilterState::load(root, &stopped);
    if stopped.load(Ordering::Acquire) {
        return;
    }

    let config = Config::default().with_event_kinds(EventKindMask::CORE);
    let mut watcher = match RecommendedWatcher::new(
        move |res| {
            let _ = event_tx.send(Msg::Event(res));
        },
        config,
    ) {
        Ok(watcher) => watcher,
        Err(err) => {
            eprintln!("baton-watch: failed to create watcher: {err}");
            return;
        }
    };

    let mut mode = WatchMode::new();
    if let Err(err) = mode.setup(&mut watcher, &state, &stopped) {
        eprintln!("baton-watch: failed to watch {}: {err}", state.root.display());
        return;
    }
    if stopped.load(Ordering::Acquire) {
        return;
    }

    // Signal once after setup so changes made while initial setup was running are not missed.
    if matches!(out_tx.try_send(()), Err(TrySendError::Closed(()))) {
        return;
    }

    let mut debouncer = Debouncer::new();
    let mut logged_error = false;

    loop {
        if stopped.load(Ordering::Acquire) {
            break;
        }
        let msg = match debouncer.next_deadline() {
            Some(deadline) => {
                let now = Instant::now();
                if now >= deadline {
                    debouncer.mark_sent(now);
                    match out_tx.try_send(()) {
                        Ok(()) | Err(TrySendError::Full(())) => continue,
                        Err(TrySendError::Closed(())) => break,
                    }
                }
                match rx.recv_timeout(deadline - now) {
                    Ok(msg) => msg,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match rx.recv() {
                Ok(msg) => msg,
                Err(_) => break,
            },
        };

        match msg {
            Msg::Stop => break,
            Msg::Event(Ok(event)) => {
                let action = classify_event(&event, &state, |p| p.is_dir());
                if action.reload_git {
                    let next_git = GitPaths::resolve(&state.root);
                    if next_git != state.git {
                        state.git = next_git;
                        if let Some(git) = &state.git {
                            mode.watch_git(&mut watcher, git, &stopped);
                        }
                        state.reload_ignores(&stopped);
                    }
                }
                if action.rebuild_ignores {
                    state.reload_ignores(&stopped);
                    mode.on_ignores_rebuilt(&mut watcher, &state, &stopped);
                }
                mode.on_event(&mut watcher, &event, &state, &stopped);
                if action.relevant {
                    debouncer.note_change(Instant::now());
                }
            }
            Msg::Event(Err(err)) => {
                if !logged_error {
                    logged_error = true;
                    eprintln!("baton-watch: watcher error: {err}");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{AccessKind, AccessMode, DataChange, Flag, RenameMode};
    use std::process::Command;
    use std::sync::atomic::AtomicU64;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("baton-watch-{name}-{}-{id}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(fs::canonicalize(&dir).unwrap())
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn write(&self, rel: &str, text: &str) -> PathBuf {
            let path = self.0.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, text).unwrap();
            path
        }

        fn git(&self, args: &[&str]) {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn event(kind: EventKind, paths: Vec<PathBuf>) -> Event {
        let mut ev = Event::new(kind);
        ev.paths = paths;
        ev
    }

    fn make_gitignore(dir: &Path, rules: &str) -> ScopedIgnore {
        let mut builder = GitignoreBuilder::new(dir);
        for line in rules.lines() {
            builder.add_line(None, line).unwrap();
        }
        ScopedIgnore { dir: dir.to_path_buf(), matcher: builder.build().unwrap() }
    }

    fn recv_within(watch: &FolderWatch, timeout: Duration) -> Option<()> {
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async { tokio::time::timeout(timeout, watch.recv()).await.ok().flatten() })
    }

    fn wait_ready(watch: &FolderWatch) {
        assert_eq!(recv_within(watch, Duration::from_secs(10)), Some(()), "watcher did not become ready");
    }

    #[test]
    fn filter_ignores_access_baton_gitignored_and_noisy_git_files() {
        let root = PathBuf::from("/proj");
        let git_dir = root.join(".git");
        let state = FilterState {
            root: root.clone(),
            git: Some(GitPaths {
                repo_root: root.clone(),
                git_dir: git_dir.clone(),
                common_dir: None,
            }),
            ignores: IgnoreRules::from_parts(
                root.clone(),
                vec![
                    make_gitignore(&root, "target/\nnode_modules/\n*.log\n"),
                    make_gitignore(&root.join("sub"), "gen/\n!keep.log\n"),
                ],
                Some(make_gitignore(&root, "local-secret/\n")),
            ),
        };

        let check = |ev: &Event| classify_event(ev, &state, |_| false);

        // Access events are always ignored.
        assert!(!check(&event(EventKind::Access(AccessKind::Read), vec![root.join("src/main.rs")])).relevant);
        assert!(!check(&event(EventKind::Access(AccessKind::Open(AccessMode::Read)), vec![root.join("src/main.rs")])).relevant);
        assert!(!check(&event(EventKind::Modify(ModifyKind::Metadata(MetadataKind::AccessTime)), vec![root.join("src/main.rs")])).relevant);

        // Rescan flag is always relevant, even with no paths.
        let rescan = Event::new(EventKind::Other).set_flag(Flag::Rescan);
        assert!(check(&rescan).relevant);

        // Anything under .baton/ is ignored.
        assert!(!check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), vec![root.join(".baton/native-sessions/a.json")])).relevant);
        assert!(!check(&event(EventKind::Create(CreateKind::File), vec![root.join(".baton/edit-history.json")])).relevant);

        // Gitignored paths and children of ignored parent dirs are ignored.
        assert!(!check(&event(EventKind::Create(CreateKind::File), vec![root.join("target/debug/app")])).relevant);
        assert!(!check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), vec![root.join("node_modules/pkg/index.js")])).relevant);
        // An ignored entry itself matters when it comes or goes, not when it is written to.
        assert!(!check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), vec![root.join("debug.log")])).relevant);
        assert!(check(&event(EventKind::Create(CreateKind::File), vec![root.join("debug.log")])).relevant);
        assert!(check(&event(EventKind::Remove(RemoveKind::Folder), vec![root.join("target")])).relevant);
        assert!(!check(&event(EventKind::Create(CreateKind::File), vec![root.join("sub/gen/out.rs")])).relevant);
        assert!(!check(&event(EventKind::Create(CreateKind::File), vec![root.join("local-secret/key")])).relevant);

        // Nested whitelist overrides root ignore; normal files pass.
        assert!(check(&event(EventKind::Create(CreateKind::File), vec![root.join("sub/keep.log")])).relevant);
        assert!(check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), vec![root.join("src/lib.rs")])).relevant);
        assert!(check(&event(EventKind::Create(CreateKind::File), vec![root.join("gen/out.rs")])).relevant);

        // Editing .gitignore triggers rebuild_ignores and is relevant, unless under ignored parent.
        let gi = check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Content)), vec![root.join(".gitignore")]));
        assert!(gi.relevant && gi.rebuild_ignores);
        let nested_gi = check(&event(EventKind::Create(CreateKind::File), vec![root.join("sub/.gitignore")]));
        assert!(nested_gi.relevant && nested_gi.rebuild_ignores);
        let ignored_gi = check(&event(EventKind::Create(CreateKind::File), vec![root.join("target/.gitignore")]));
        assert!(!ignored_gi.relevant && !ignored_gi.rebuild_ignores);

        // Git dir: only specific files and refs/** are relevant; never *.lock, objects/, logs/.
        for ok in [
            "HEAD",
            "index",
            "packed-refs",
            "MERGE_HEAD",
            "REBASE_HEAD",
            "CHERRY_PICK_HEAD",
            "refs/heads/main",
            "refs/heads/feat/x",
            "refs/tags/v1",
        ] {
            let ev = event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), vec![git_dir.join(ok)]);
            assert!(check(&ev).relevant, "expected git path {ok} to be relevant");
        }
        for skip in [
            "index.lock",
            "HEAD.lock",
            "packed-refs.lock",
            "refs/heads/main.lock",
            "objects/ab/1234",
            "logs/HEAD",
            "logs/refs/heads/main",
            "COMMIT_EDITMSG",
            "FETCH_HEAD",
            "config",
        ] {
            let ev = event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), vec![git_dir.join(skip)]);
            assert!(!check(&ev).relevant, "expected git path {skip} to be ignored");
        }
        let exclude = check(&event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), vec![git_dir.join("info/exclude")]));
        assert!(!exclude.relevant && exclude.rebuild_ignores);

        // Rename from lock to real index is relevant because one path passes.
        let rename = event(
            EventKind::Modify(ModifyKind::Name(RenameMode::Both)),
            vec![git_dir.join("index.lock"), git_dir.join("index")],
        );
        assert!(check(&rename).relevant);
    }

    #[test]
    fn filter_handles_worktree_common_dir_and_git_init() {
        let wt = PathBuf::from("/wt");
        let git_dir = PathBuf::from("/main/.git/worktrees/wt");
        let common_dir = PathBuf::from("/main/.git");
        let state = FilterState {
            root: wt.clone(),
            git: Some(GitPaths {
                repo_root: wt.clone(),
                git_dir: git_dir.clone(),
                common_dir: Some(common_dir.clone()),
            }),
            ignores: IgnoreRules::empty(wt.clone()),
        };
        let check = |p: PathBuf| classify_event(&event(EventKind::Modify(ModifyKind::Data(DataChange::Any)), vec![p]), &state, |_| false);

        assert!(check(git_dir.join("index")).relevant);
        assert!(check(git_dir.join("HEAD")).relevant);
        assert!(check(common_dir.join("refs/heads/main")).relevant);
        assert!(check(common_dir.join("packed-refs")).relevant);
        // Main worktree's index or another worktree's files do not affect this worktree.
        assert!(!check(common_dir.join("index")).relevant);
        assert!(!check(common_dir.join("worktrees/other/index")).relevant);
        assert!(!check(common_dir.join("objects/pack/a")).relevant);

        // Plain folder sees `git init` via `.git` creation.
        let plain = FilterState { root: wt.clone(), git: None, ignores: IgnoreRules::empty(wt.clone()) };
        let init_ev = classify_event(&event(EventKind::Create(CreateKind::Folder), vec![wt.join(".git")]), &plain, |_| true);
        assert!(init_ev.relevant && init_ev.reload_git);
    }

    #[test]
    fn debouncer_enforces_quiet_max_delay_and_min_gap() {
        let mut d = Debouncer::new();
        let t0 = Instant::now();
        assert_eq!(d.next_deadline(), None);

        // Quiet: 300 ms after last event.
        d.note_change(t0);
        assert_eq!(d.next_deadline(), Some(t0 + QUIET_DELAY));
        d.note_change(t0 + Duration::from_millis(100));
        assert_eq!(d.next_deadline(), Some(t0 + Duration::from_millis(400)));

        // Continuous writes cap at 1 s from the first event.
        d.note_change(t0 + Duration::from_millis(800));
        assert_eq!(d.next_deadline(), Some(t0 + MAX_DELAY));
        d.mark_sent(t0 + MAX_DELAY);
        assert_eq!(d.next_deadline(), None);

        // Next event cannot fire sooner than 1 s after the previous signal.
        d.note_change(t0 + Duration::from_millis(1100));
        assert_eq!(d.next_deadline(), Some(t0 + Duration::from_secs(2)));
    }

    #[derive(Default)]
    struct FakeWatchOps {
        watched: HashSet<PathBuf>,
        calls: Vec<(PathBuf, RecursiveMode)>,
    }

    impl WatchOps for FakeWatchOps {
        fn watch_path(&mut self, path: &Path, mode: RecursiveMode) -> notify::Result<()> {
            self.watched.insert(path.to_path_buf());
            self.calls.push((path.to_path_buf(), mode));
            Ok(())
        }
    }

    #[test]
    fn dir_watch_set_walks_non_ignored_tracks_new_dirs_and_caps() {
        let tmp = TempDir::new("per-dir");
        tmp.write(".gitignore", "target/\nnode_modules/\n");
        tmp.write("src/sub/a.rs", "fn a() {}");
        tmp.write(".github/workflows/ci.yml", "name: ci");
        tmp.write("target/debug/bin", "bin");
        tmp.write("node_modules/pkg/index.js", "js");
        tmp.write(".baton/native-sessions/s.json", "{}");
        tmp.git(&["init", "-q"]);

        let stopped = AtomicBool::new(false);
        let state = FilterState::load(tmp.path().to_path_buf(), &stopped);
        let mut fake = FakeWatchOps::default();
        let mut set = DirWatchSet::new(MAX_DIR_WATCHES);
        set.setup(&mut fake, &state, &stopped).unwrap();

        assert!(fake.calls.iter().all(|(_, m)| *m == RecursiveMode::NonRecursive));
        assert!(set.watched.contains(tmp.path()));
        assert!(set.watched.contains(&tmp.path().join("src")));
        assert!(set.watched.contains(&tmp.path().join("src/sub")));
        // Hidden non-git dirs are watched; ignored/.baton/git objects are not.
        assert!(set.watched.contains(&tmp.path().join(".github/workflows")));
        assert!(!set.watched.contains(&tmp.path().join("target")));
        assert!(!set.watched.contains(&tmp.path().join("target/debug")));
        assert!(!set.watched.contains(&tmp.path().join("node_modules")));
        assert!(!set.watched.contains(&tmp.path().join(".baton")));
        assert!(set.watched.contains(&tmp.path().join(".git")));
        assert!(set.watched.contains(&tmp.path().join(".git/refs")));
        assert!(!set.watched.contains(&tmp.path().join(".git/objects")));

        // Creating a nested directory tree adds watches for both outer and inner dirs.
        tmp.write("added/inner/file.txt", "hi");
        set.on_event(&mut fake, &event(EventKind::Create(CreateKind::Folder), vec![tmp.path().join("added")]), &state, &stopped);
        assert!(set.watched.contains(&tmp.path().join("added")));
        assert!(set.watched.contains(&tmp.path().join("added/inner")));

        // Removing a directory cleans up watched entries.
        set.on_event(&mut fake, &event(EventKind::Remove(RemoveKind::Folder), vec![tmp.path().join("added")]), &state, &stopped);
        assert!(!set.watched.contains(&tmp.path().join("added")));
        assert!(!set.watched.contains(&tmp.path().join("added/inner")));

        // Cap stops adding watches once reached.
        let mut capped_fake = FakeWatchOps::default();
        let mut capped = DirWatchSet::new(3);
        capped.setup(&mut capped_fake, &state, &stopped).unwrap();
        assert_eq!(capped.watched.len(), 3);
    }

    #[test]
    fn real_fs_signals_on_create_nested_and_git_ignores_target_and_stops_on_drop() {
        let tmp = TempDir::new("real-fs");
        tmp.write(".gitignore", "target/\n");
        tmp.write("target/debug/old.o", "ignored");
        tmp.write("a.txt", "v1\n");
        tmp.git(&["init", "-q"]);
        tmp.git(&["add", "."]);
        tmp.git(&["commit", "-q", "-m", "init"]);

        let watch = FolderWatch::start(tmp.path().to_path_buf());
        wait_ready(&watch);
        // Drain any pre-setup FSEvents jitter before asserting silence on ignored writes.
        let _ = recv_within(&watch, Duration::from_millis(450));

        // 1. Writing into an existing ignored target/ produces no signal.
        tmp.write("target/debug/out.o", "ignored");
        assert_eq!(recv_within(&watch, Duration::from_millis(800)), None, "ignored target/ should not signal");

        // 2. Creating a normal file signals promptly.
        let t_create = Instant::now();
        tmp.write("created.txt", "hello");
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));
        let create_ms = t_create.elapsed().as_millis();
        println!("watch latency (create -> signal): {create_ms} ms");
        assert!(create_ms < 10_000);

        // 3. Nested new folder + file signals.
        tmp.write("nested/deep/file.txt", "hi");
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));

        // 4. `git add` and `git commit` run by shell signal.
        tmp.git(&["add", "created.txt"]);
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));
        tmp.git(&["commit", "-q", "-m", "add created"]);
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));

        // 5. Dropping FolderWatch stops the background thread cleanly.
        let alive = watch.alive.clone();
        drop(watch);
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "watcher thread did not stop on drop");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn real_fs_missing_folder_fails_cleanly_without_panic() {
        let missing = std::env::temp_dir().join(format!("baton-watch-missing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&missing);
        let watch = FolderWatch::start(missing);
        assert_eq!(recv_within(&watch, Duration::from_secs(5)), None);
    }

    #[test]
    fn real_fs_git_init_and_gitignore_edit_are_noticed() {
        let tmp = TempDir::new("real-git-init");
        tmp.write("hello.txt", "hi");
        let watch = FolderWatch::start(tmp.path().to_path_buf());
        wait_ready(&watch);
        let _ = recv_within(&watch, Duration::from_millis(450));

        // Folder becomes a git repo after watcher started.
        tmp.git(&["init", "-q"]);
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));

        // Editing .gitignore rebuilds matcher so newly ignored dir goes quiet.
        tmp.write(".gitignore", "build/\n");
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));
        tmp.write("build/out.bin", "ignored");
        assert_eq!(recv_within(&watch, Duration::from_millis(800)), None, "newly gitignored build/ should not signal");
    }

    #[test]
    fn real_fs_worktree_and_subfolder_resolve_git_dirs() {
        let main = TempDir::new("wt-main");
        main.write("sub/file.txt", "v1\n");
        main.git(&["init", "-q"]);
        main.git(&["add", "."]);
        main.git(&["commit", "-q", "-m", "init"]);

        // Subfolder resolves parent repo's .git.
        let sub_git = GitPaths::resolve(&main.path().join("sub")).unwrap();
        assert_eq!(sub_git.repo_root, main.path());
        assert_eq!(sub_git.git_dir, main.path().join(".git"));
        assert_eq!(sub_git.common_dir, None);

        // Linked worktree resolves git_dir and common_dir.
        let wt_parent = TempDir::new("wt-link");
        let wt_dir = wt_parent.path().join("wt");
        // Git for Windows can't make folders at the `\\?\` paths that `canonicalize` gives.
        let wt_arg = wt_dir.to_str().unwrap().trim_start_matches(r"\\?\");
        main.git(&["worktree", "add", "-q", "-b", "wt-branch", wt_arg]);
        let wt_canon = fs::canonicalize(&wt_dir).unwrap();
        let wt_git = GitPaths::resolve(&wt_canon).unwrap();
        assert_eq!(wt_git.repo_root, wt_canon);
        assert!(wt_git.git_dir.starts_with(main.path().join(".git/worktrees")));
        assert_eq!(wt_git.common_dir.as_deref(), Some(main.path().join(".git").as_path()));

        // Watching the linked worktree sees `git commit` inside it.
        let watch = FolderWatch::start(wt_canon.clone());
        wait_ready(&watch);
        let _ = recv_within(&watch, Duration::from_millis(450));
        fs::write(wt_canon.join("sub/file.txt"), "v2\n").unwrap();
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));
        let out = Command::new("git")
            .arg("-C")
            .arg(&wt_canon)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false", "commit", "-aq", "-m", "wt"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert_eq!(recv_within(&watch, Duration::from_secs(10)), Some(()));
    }
}
