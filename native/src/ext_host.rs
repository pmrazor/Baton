//! Host entity for code extensions (`Frame::ext_host`): lifecycle, lazy start, page caching,
//! throttling, command execution, and handling requests from the helper process.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    pin::Pin,
    rc::Rc,
    task::{Context as TaskContext, Poll, Waker},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use baton_bridge::{ExtBackend, ExtEvent, ExtReceiver, Work};
use baton_core::extensions::InstalledExtension;
use baton_ext::{
    manifest::{CommandSpec, Contributions, Place, ViewSpec},
    page::{MAX_TEXT, OpenView, Page, Tone},
    protocol::{Call, Level},
};
use gpui::{AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task};
use serde::Deserialize;
use serde_json::Value;

use crate::{extensions_store::ExtensionsStore, store_api::Reply, themes};

/// Single-value async signal without an extra crate dependency.
#[derive(Clone)]
struct OneShot<T>(Rc<RefCell<(Option<T>, Option<Waker>)>>);

impl<T> OneShot<T> {
    fn new() -> Self {
        Self(Rc::new(RefCell::new((None, None))))
    }

    fn send(&self, value: T) {
        let mut inner = self.0.borrow_mut();
        if inner.0.is_none() {
            inner.0 = Some(value);
            if let Some(waker) = inner.1.take() {
                waker.wake();
            }
        }
    }
}

impl<T> Future for OneShot<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        let mut inner = self.0.borrow_mut();
        if let Some(value) = inner.0.take() {
            Poll::Ready(value)
        } else {
            inner.1 = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Minimum gap between two refresh requests for the same page.
pub const REFRESH_MIN_GAP: Duration = Duration::from_millis(100);
/// Window during which repeated unexpected stops block automatic restarts.
pub const CRASH_WINDOW: Duration = Duration::from_secs(300);
/// Number of unexpected stops within [`CRASH_WINDOW`] before blocking automatic starts.
pub const MAX_CRASHES: usize = 3;
/// Window for toast rate limiting per extension.
pub const TOAST_WINDOW: Duration = Duration::from_secs(10);
/// Maximum toasts allowed per extension in [`TOAST_WINDOW`].
pub const MAX_TOASTS: usize = 3;
/// Window for counting the tabs and files an extension opens and the dialogs it shows by itself.
pub const OPEN_WINDOW: Duration = Duration::from_secs(30);
/// Maximum of those in [`OPEN_WINDOW`], so that a loop can't lock the window up.
pub const MAX_OPENS: usize = 15;
/// Maximum queued dialogs waiting behind the active one.
pub const MAX_WAITING_DIALOGS: usize = 5;
/// Maximum log entries retained per extension.
pub const MAX_LOGS: usize = 200;
/// Maximum characters kept per log entry (preserving line breaks for stack traces).
pub const MAX_LOG_CHARS: usize = 4_000;
/// Marker text inserted into a dev extension's logs on each live reload.
pub const RELOAD_LOG_MARKER: &str = "— 다시 불러왔어요 —";
/// Maximum serialized byte size of tab params persisted in `shell.json`.
pub const MAX_SAVED_PARAMS_BYTES: usize = 64 * 1024;
const MAX_KEY_LEN: usize = 256;

/// What the UI needs from the extension helper backend; faked in tests.
pub trait ExtHostApi {
    fn start(&self, ext: String, main: String, folder: Option<String>) -> Reply<Result<(), String>>;
    fn stop(&self, ext: &str);
    fn set_folder(&self, folder: Option<String>);
    fn call(&self, ext: &str, call: Call) -> Reply<Result<Value, String>>;
    fn reply(&self, id: u64, result: Result<Value, String>);
}

impl ExtHostApi for ExtBackend {
    fn start(&self, ext: String, main: String, folder: Option<String>) -> Reply<Result<(), String>> {
        Box::pin(ExtBackend::start(self, ext, main, folder))
    }

    fn stop(&self, ext: &str) {
        ExtBackend::stop(self, ext);
    }

    fn set_folder(&self, folder: Option<String>) {
        ExtBackend::set_folder(self, folder);
    }

    fn call(&self, ext: &str, call: Call) -> Reply<Result<Value, String>> {
        Box::pin(ExtBackend::call(self, ext, call))
    }

    fn reply(&self, id: u64, result: Result<Value, String>) {
        ExtBackend::reply(self, id, result);
    }
}

/// Lifecycle state of a single code extension.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ExtState {
    #[default]
    Idle,
    Starting,
    Running,
    Failed(String),
}

/// One view contributed by an enabled code extension.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtViewEntry {
    pub ext_id: String,
    pub ext_name: String,
    pub spec: ViewSpec,
}

/// One command contributed by an enabled code extension.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtCommandEntry {
    pub ext_id: String,
    pub ext_name: String,
    pub spec: CommandSpec,
}

/// One log entry emitted by an extension (or a live-reload divider).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// Grows with every entry of any extension, so that a page notices new ones also when the buffer is full.
    pub seq: u64,
    /// Local wall-clock time formatted as `"HH:MM:SS"`.
    pub time: String,
    pub level: Level,
    pub text: SharedString,
    /// True for the separator line added on each live reload.
    pub divider: bool,
}

/// Identifies one rendered page (side views use `key = ""`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PageKey {
    pub ext: String,
    pub view: String,
    pub key: String,
}

impl PageKey {
    pub fn side(ext: impl Into<String>, view: impl Into<String>) -> Self {
        Self { ext: ext.into(), view: view.into(), key: String::new() }
    }

    pub fn tab(ext: impl Into<String>, view: impl Into<String>, key: impl Into<String>) -> Self {
        Self { ext: ext.into(), view: view.into(), key: key.into() }
    }
}

/// Snapshot of a page's cached data and status for views.
#[derive(Clone, Debug)]
pub struct PageSnapshot {
    pub page: Option<Rc<Page>>,
    pub loading: bool,
    pub error: Option<String>,
}

/// Dialog requested by an extension via `ui.confirm` or `ui.input`.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtDialogKind {
    Confirm {
        title: String,
        text: Option<String>,
        ok: Option<String>,
        danger: bool,
    },
    Input {
        title: String,
        value: Option<String>,
        placeholder: Option<String>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExtDialogRequest {
    pub request_id: u64,
    pub ext_id: String,
    pub ext_name: String,
    pub kind: ExtDialogKind,
}

/// Events emitted by [`ExtHost`] for `Frame` and `Shell`.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtHostEvent {
    /// Installed/enabled code extensions or their views/commands changed.
    ContributionsChanged,
    /// An extension was uninstalled, disabled, or its manifest became invalid.
    Removed { ext: String },
    /// An extension asked to open or focus one of its own tab views.
    OpenView { ext: String, view: String, key: String },
    /// An extension asked to open a validated workspace file.
    OpenFile { folder: String, path: String, line: Option<u32> },
    /// An extension asked to show a toast notification (already prefixed with extension name).
    Toast { text: String, tone: Tone },
    /// Show the next extension dialog in the window.
    ShowDialog(ExtDialogRequest),
    /// Close the active dialog with this request id (e.g. extension stopped).
    CloseDialog { request_id: u64 },
}

#[derive(Clone, PartialEq, Eq)]
struct ExtSig {
    version: String,
    main: String,
    installed_at: u64,
}

struct PendingCommand {
    command: String,
    args: Value,
    done: OneShot<Result<Value, String>>,
}

struct ExtEntry {
    name: String,
    sig: ExtSig,
    contrib: Contributions,
    state: ExtState,
    run_gen: u64,
    stops: VecDeque<Instant>,
    auto_start_blocked: bool,
    /// The last log entry before this run.
    start_seq: u64,
    toast_times: VecDeque<Instant>,
    open_times: VecDeque<Instant>,
    pending_commands: Vec<PendingCommand>,
}

struct PageEntry {
    page: Option<Rc<Page>>,
    loading: bool,
    error: Option<String>,
    stale: bool,
    params: Value,
    open_title: Option<String>,
    in_flight: bool,
    waiting: bool,
    last_requested: Option<Instant>,
    throttle_task: Option<Task<()>>,
    generation: u64,
}

impl Default for PageEntry {
    fn default() -> Self {
        Self {
            page: None,
            loading: false,
            error: None,
            stale: false,
            params: Value::Null,
            open_title: None,
            in_flight: false,
            waiting: false,
            last_requested: None,
            throttle_task: None,
            generation: 0,
        }
    }
}

type Clock = Rc<dyn Fn() -> Instant>;

pub struct ExtHost {
    api: Option<Rc<dyn ExtHostApi>>,
    work: Work,
    folder: Option<String>,
    folder_gen: u64,
    /// Whether `ExtensionsStore` has completed at least one read of installed extensions.
    loaded: bool,
    /// Enabled code extensions with valid manifests.
    exts: HashMap<String, ExtEntry>,
    /// Preserves manifest order of enabled extensions for deterministic listing.
    ext_order: Vec<String>,
    /// Manifest errors for installed extensions whose `Contributions::read` failed.
    manifest_errors: HashMap<String, String>,
    /// Cached pages by `(ext, view, key)`.
    pages: HashMap<PageKey, PageEntry>,
    /// Pages currently on screen (side bar or visible split panes).
    visible: HashSet<PageKey>,
    /// Per-extension ring buffer of recent logs.
    logs: HashMap<String, VecDeque<LogEntry>>,
    log_seq: u64,
    /// Currently open dialog request, if any.
    active_dialog: Option<ExtDialogRequest>,
    /// Queued dialogs waiting for the active one to close (max [`MAX_WAITING_DIALOGS`]).
    dialog_queue: VecDeque<ExtDialogRequest>,
    /// Request ids already answered, guarding against double replies.
    pending_requests: HashSet<u64>,
    /// UI buttons currently executing a command (prevents concurrent double-runs of the same button).
    running_buttons: HashSet<String>,
    clock: Clock,
    _events: Option<Task<()>>,
    _store_sub: Option<Subscription>,
}

impl EventEmitter<ExtHostEvent> for ExtHost {}

impl Default for ExtHost {
    fn default() -> Self {
        Self {
            api: None,
            work: Work::default(),
            folder: None,
            folder_gen: 0,
            loaded: false,
            exts: HashMap::new(),
            ext_order: Vec::new(),
            manifest_errors: HashMap::new(),
            pages: HashMap::new(),
            visible: HashSet::new(),
            logs: HashMap::new(),
            log_seq: 0,
            active_dialog: None,
            dialog_queue: VecDeque::new(),
            pending_requests: HashSet::new(),
            running_buttons: HashSet::new(),
            clock: Rc::new(Instant::now),
            _events: None,
            _store_sub: None,
        }
    }
}

impl ExtHost {
    pub fn new(extensions: &Entity<ExtensionsStore>, cx: &mut Context<Self>) -> Self {
        let store_sub = cx.observe(extensions, |this, store, cx| {
            let loaded = store.read(cx).has_loaded();
            let list = themes::installed(cx).to_vec();
            this.sync_installed(&list, loaded, cx);
        });
        let mut this = Self { _store_sub: Some(store_sub), ..Self::default() };
        let loaded = extensions.read(cx).has_loaded();
        let list = themes::installed(cx).to_vec();
        this.sync_installed(&list, loaded, cx);
        this
    }

    pub fn connect(&mut self, api: Rc<dyn ExtHostApi>, work: Work, events: ExtReceiver, cx: &mut Context<Self>) {
        self.api = Some(api);
        self.work = work;
        if self.folder.is_some()
            && let Some(api) = &self.api
        {
            api.set_folder(self.folder.clone());
        }
        self._events = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                if this.update(cx, |this, cx| this.on_event(event, cx)).is_err() {
                    break;
                }
            }
        }));
    }

    pub fn set_work(&mut self, work: Work) {
        self.work = work;
    }

    #[cfg(test)]
    pub fn connect_fake(&mut self, api: Rc<dyn ExtHostApi>, work: Work) {
        self.api = Some(api);
        self.work = work;
    }

    #[cfg(test)]
    pub fn set_clock(&mut self, clock: Clock) {
        self.clock = clock;
    }

    fn now(&self) -> Instant {
        (self.clock)()
    }

    pub fn has_loaded(&self) -> bool {
        self.loaded
    }

    /// Reconciles enabled code extensions from the installed list.
    pub fn sync_installed(&mut self, installed: &[InstalledExtension], loaded: bool, cx: &mut Context<Self>) {
        self.loaded = loaded;
        let mut next_errors = HashMap::new();
        let mut next_enabled: HashMap<String, (String, ExtSig, Contributions, bool)> = HashMap::new();
        let mut next_order = Vec::new();

        for one in installed {
            let id = one.manifest.id.clone();
            let is_dev = one.dev_folder().is_some();
            match Contributions::read(&one.manifest.contributes) {
                Ok(None) => {}
                Err(error) => {
                    // Its author saved a mistake: what runs goes on, with its tabs, until the next save.
                    if let Some(cur) = self.exts.get(&id).filter(|_| is_dev && one.enabled) {
                        next_order.push(id.clone());
                        next_enabled.insert(id.clone(), (cur.name.clone(), cur.sig.clone(), cur.contrib.clone(), true));
                    }
                    next_errors.insert(id, error);
                }
                Ok(Some(contrib)) => {
                    if one.enabled {
                        let sig = ExtSig {
                            version: one.manifest.version.clone(),
                            main: contrib.code.main.clone(),
                            installed_at: one.installed_at,
                        };
                        next_order.push(id.clone());
                        next_enabled.insert(id, (one.manifest.name.clone(), sig, contrib, is_dev));
                    }
                }
            }
        }

        let mut removed = Vec::new();
        let mut updated = Vec::new();
        let old_ids: Vec<String> = self.exts.keys().cloned().collect();
        for id in old_ids {
            match next_enabled.get(&id) {
                None => removed.push(id),
                Some((_, sig, _, _)) if self.exts.get(&id).is_some_and(|cur| cur.sig != *sig) => {
                    updated.push(id);
                }
                Some(_) => {}
            }
        }

        let mut changed = self.manifest_errors != next_errors || self.ext_order != next_order;
        self.manifest_errors = next_errors;

        for id in &removed {
            self.stop_and_drop(id, "확장이 비활성화되거나 삭제됐어요.", cx);
            self.exts.remove(id);
            changed = true;
            cx.emit(ExtHostEvent::Removed { ext: id.clone() });
        }

        let mut restarts = Vec::new();
        let mut run_gens = HashMap::new();
        for id in &updated {
            let was_active = self.exts.get(id).is_some_and(|cur| !matches!(cur.state, ExtState::Idle));
            let is_dev = next_enabled.get(id).is_some_and(|(_, _, _, dev)| *dev);
            // Its side view and tabs stay, keeping the previous page visible until the new one arrives
            // so a live reload never flashes empty or shows an error state in between.
            let kept: Vec<(PageKey, PageEntry)> = self
                .pages
                .iter()
                .filter(|(key, _)| key.ext == *id)
                .map(|(key, page)| {
                    (
                        key.clone(),
                        PageEntry {
                            page: page.page.clone(),
                            params: page.params.clone(),
                            open_title: page.open_title.clone(),
                            stale: true,
                            ..PageEntry::default()
                        },
                    )
                })
                .collect();
            self.stop_and_drop(id, "확장이 업데이트되어 중지됐어요.", cx);
            self.pages.extend(kept);
            // Goes on counting, so that late answers to the old run aren't taken for the new one's.
            if let Some(old) = self.exts.remove(id) {
                run_gens.insert(id.clone(), old.run_gen);
            }
            if is_dev {
                self.push_entry(id, Level::Info, RELOAD_LOG_MARKER.into(), true);
                if was_active {
                    restarts.push(id.clone());
                }
            }
            changed = true;
        }

        for id in &next_order {
            if let Some((name, sig, contrib, _)) = next_enabled.remove(id) {
                match self.exts.get_mut(id) {
                    Some(entry) => {
                        if entry.name != name || entry.contrib != contrib {
                            entry.name = name;
                            entry.contrib = contrib;
                            changed = true;
                        }
                    }
                    None => {
                        self.exts.insert(
                            id.clone(),
                            ExtEntry {
                                name,
                                sig,
                                contrib,
                                state: ExtState::Idle,
                                run_gen: run_gens.get(id).copied().unwrap_or_default(),
                                stops: VecDeque::new(),
                                auto_start_blocked: false,
                                start_seq: 0,
                                toast_times: VecDeque::new(),
                                open_times: VecDeque::new(),
                                pending_commands: Vec::new(),
                            },
                        );
                        changed = true;
                    }
                }
            }
        }
        self.ext_order = next_order;

        if changed {
            cx.emit(ExtHostEvent::ContributionsChanged);
            // One that its author saved runs again, also if it had failed or was blocked for failing.
            for id in restarts {
                if self.exts.contains_key(&id) {
                    self.start_ext(&id, cx);
                }
            }
            // Any already-visible page of a newly loaded extension can now lazily start.
            let visible: Vec<PageKey> = self.visible.iter().cloned().collect();
            for key in visible {
                if self.exts.contains_key(&key.ext) {
                    self.request_page(key, true, cx);
                }
            }
            cx.notify();
        }
    }

    fn stop_and_drop(&mut self, ext: &str, reason: &str, cx: &mut Context<Self>) {
        if let Some(entry) = self.exts.get_mut(ext) {
            if matches!(entry.state, ExtState::Starting | ExtState::Running)
                && let Some(api) = &self.api
            {
                api.stop(ext);
            }
            entry.run_gen += 1;
            entry.state = ExtState::Idle;
            entry.stops.clear();
            entry.auto_start_blocked = false;
            for pending in entry.pending_commands.drain(..) {
                pending.done.send(Err(reason.to_owned()));
            }
        }
        self.pages.retain(|key, _| key.ext != ext);
        self.cancel_dialogs_for(Some(ext), reason, cx);
    }

    /// Every view contributed by enabled code extensions.
    pub fn views(&self) -> Vec<ExtViewEntry> {
        let mut out = Vec::new();
        for id in &self.ext_order {
            let Some(entry) = self.exts.get(id) else { continue };
            for spec in &entry.contrib.views {
                out.push(ExtViewEntry { ext_id: id.clone(), ext_name: entry.name.clone(), spec: spec.clone() });
            }
        }
        out
    }

    /// Side-bar views contributed by enabled code extensions.
    pub fn side_views(&self) -> Vec<ExtViewEntry> {
        self.views().into_iter().filter(|view| view.spec.place == Place::Side).collect()
    }

    /// Every command contributed by enabled code extensions.
    pub fn commands(&self) -> Vec<ExtCommandEntry> {
        let mut out = Vec::new();
        for id in &self.ext_order {
            let Some(entry) = self.exts.get(id) else { continue };
            for spec in &entry.contrib.commands {
                out.push(ExtCommandEntry { ext_id: id.clone(), ext_name: entry.name.clone(), spec: spec.clone() });
            }
        }
        out
    }

    pub fn view_spec(&self, ext: &str, view: &str) -> Option<&ViewSpec> {
        self.exts.get(ext)?.contrib.views.iter().find(|spec| spec.id == view)
    }

    pub fn ext_name(&self, ext: &str) -> Option<&str> {
        self.exts.get(ext).map(|entry| entry.name.as_str())
    }

    pub fn contributions(&self, ext: &str) -> Option<&Contributions> {
        self.exts.get(ext).map(|entry| &entry.contrib)
    }

    pub fn state(&self, ext: &str) -> ExtState {
        self.exts.get(ext).map_or(ExtState::Idle, |entry| entry.state.clone())
    }

    pub fn auto_start_blocked(&self, ext: &str) -> bool {
        self.exts.get(ext).is_some_and(|entry| entry.auto_start_blocked)
    }

    pub fn manifest_error(&self, ext: &str) -> Option<&str> {
        self.manifest_errors.get(ext).map(String::as_str)
    }

    pub fn logs(&self, ext: &str) -> Vec<LogEntry> {
        self.logs.get(ext).map(|buf| buf.iter().cloned().collect()).unwrap_or_default()
    }

    /// The number of the last entry, to notice new ones.
    pub fn last_log(&self, ext: &str) -> Option<u64> {
        self.logs.get(ext)?.back().map(|entry| entry.seq)
    }

    pub fn clear_logs(&mut self, ext: &str, cx: &mut Context<Self>) {
        if self.logs.remove(ext).is_some() {
            cx.notify();
        }
    }

    /// Cached state of one page for drawing.
    pub fn page(&self, ext: &str, view: &str, key: &str) -> PageSnapshot {
        let k = PageKey { ext: ext.to_owned(), view: view.to_owned(), key: key.to_owned() };
        match self.pages.get(&k) {
            Some(entry) => PageSnapshot {
                page: entry.page.clone(),
                loading: entry.loading,
                error: entry.error.clone(),
            },
            None => PageSnapshot { page: None, loading: false, error: None },
        }
    }

    /// Effective tab title: `Page.title`, else `views.open` title, else `ViewSpec.title`, else view id.
    pub fn tab_title(&self, ext: &str, view: &str, key: &str) -> String {
        let k = PageKey { ext: ext.to_owned(), view: view.to_owned(), key: key.to_owned() };
        if let Some(entry) = self.pages.get(&k) {
            if let Some(title) = entry.page.as_ref().and_then(|page| page.title.as_deref()).filter(|t| !t.is_empty()) {
                return title.to_owned();
            }
            if let Some(title) = entry.open_title.as_deref().filter(|t| !t.is_empty()) {
                return title.to_owned();
            }
        }
        self.view_spec(ext, view).map_or_else(|| view.to_owned(), |spec| spec.title.clone())
    }

    /// Metadata of an open tab view for saving to `shell.json` (`None` when params exceed 64 KB).
    pub fn tab_saved_meta(&self, ext: &str, view: &str, key: &str) -> Option<(Option<String>, Value)> {
        let k = PageKey { ext: ext.to_owned(), view: view.to_owned(), key: key.to_owned() };
        let Some(entry) = self.pages.get(&k) else {
            return Some((None, Value::Null));
        };
        let params = if entry.params.is_null()
            || serde_json::to_vec(&entry.params).is_ok_and(|bytes| bytes.len() <= MAX_SAVED_PARAMS_BYTES)
        {
            entry.params.clone()
        } else {
            return None;
        };
        Some((entry.open_title.clone(), params))
    }

    /// Registers a restored tab's saved title and params before it becomes visible.
    pub fn restore_tab_meta(&mut self, ext: &str, view: &str, key: &str, title: Option<String>, params: Value) {
        let k = PageKey::tab(ext, view, key);
        let entry = self.pages.entry(k).or_default();
        if entry.open_title.is_none() {
            entry.open_title = title;
        }
        if entry.params.is_null() && !params.is_null() {
            entry.params = params;
        }
    }

    /// Drops cached page entry when a tab is closed.
    pub fn close_tab(&mut self, ext: &str, view: &str, key: &str) {
        let k = PageKey::tab(ext, view, key);
        self.visible.remove(&k);
        self.pages.remove(&k);
    }

    /// Updates which pages are currently visible on screen, triggering lazy start and stale refreshes.
    pub fn set_visible(&mut self, next: HashSet<PageKey>, cx: &mut Context<Self>) {
        let newly_shown: Vec<PageKey> = next.difference(&self.visible).cloned().collect();
        self.visible = next;
        for key in newly_shown {
            if !self.exts.contains_key(&key.ext) {
                continue;
            }
            let needs_fetch = match self.pages.get(&key) {
                None => true,
                Some(entry) => entry.stale || (entry.page.is_none() && !entry.in_flight),
            };
            let state = self.state(&key.ext);
            if needs_fetch || matches!(state, ExtState::Idle) || (matches!(state, ExtState::Failed(_)) && !self.auto_start_blocked(&key.ext)) {
                self.request_page(key, true, cx);
            }
        }
    }

    /// Notifies running extensions of a folder change, drops side-view pages, and re-requests visible ones.
    pub fn set_folder(&mut self, folder: Option<String>, cx: &mut Context<Self>) {
        if folder == self.folder {
            return;
        }
        self.folder = folder.clone();
        self.folder_gen += 1;
        if let Some(api) = &self.api {
            api.set_folder(folder.clone());
        }
        if folder.is_none() {
            self.cancel_dialogs_for(None, "열린 폴더가 닫혔어요.", cx);
        }
        // Drop pages of side views; bump generation so any in-flight responses from the old folder are dropped.
        let side_keys: Vec<PageKey> = self
            .pages
            .keys()
            .filter(|k| self.view_spec(&k.ext, &k.view).is_none_or(|spec| spec.place == Place::Side))
            .cloned()
            .collect();
        for key in side_keys {
            self.pages.remove(&key);
        }
        for entry in self.pages.values_mut() {
            entry.generation += 1;
            entry.page = None;
            entry.error = None;
            entry.in_flight = false;
            entry.waiting = false;
            entry.loading = false;
            entry.throttle_task = None;
            entry.stale = true;
        }
        if self.folder.is_some() {
            let visible: Vec<PageKey> = self.visible.iter().cloned().collect();
            for key in visible {
                if self.exts.contains_key(&key.ext) {
                    self.request_page(key, true, cx);
                }
            }
        }
        cx.notify();
    }

    /// Explicitly restarts an extension (user pressed "다시 시작"); clears the auto-start block.
    pub fn restart(&mut self, ext: &str, cx: &mut Context<Self>) {
        let Some(entry) = self.exts.get_mut(ext) else { return };
        if matches!(entry.state, ExtState::Starting | ExtState::Running)
            && let Some(api) = &self.api
        {
            api.stop(ext);
        }
        entry.stops.clear();
        entry.auto_start_blocked = false;
        entry.state = ExtState::Idle;
        for (k, page) in &mut self.pages {
            if k.ext == ext {
                page.generation += 1;
                page.in_flight = false;
                page.waiting = false;
                page.loading = false;
                page.throttle_task = None;
                page.error = None;
                page.stale = true;
            }
        }
        self.start_ext(ext, cx);
    }

    /// Manually retries loading one page (e.g. "다시 시도" button after a page error).
    pub fn retry_page(&mut self, ext: &str, view: &str, key: &str, cx: &mut Context<Self>) {
        let page_key = PageKey::tab(ext, view, key);
        if let Some(entry) = self.pages.get_mut(&page_key) {
            entry.error = None;
            entry.stale = true;
        }
        self.request_page(page_key, true, cx);
    }

    fn start_ext(&mut self, ext: &str, cx: &mut Context<Self>) {
        let Some(api) = self.api.clone() else {
            if let Some(entry) = self.exts.get_mut(ext) {
                entry.state = ExtState::Failed("확장 실행기가 연결되지 않았어요.".into());
                for pending in entry.pending_commands.drain(..) {
                    pending.done.send(Err("확장 실행기가 연결되지 않았어요.".into()));
                }
                cx.notify();
            }
            return;
        };
        let Some(entry) = self.exts.get_mut(ext) else { return };
        if matches!(entry.state, ExtState::Starting | ExtState::Running) {
            return;
        }
        entry.run_gen += 1;
        entry.start_seq = self.log_seq;
        let run_gen = entry.run_gen;
        let main = entry.contrib.code.main.clone();
        let ext_id = ext.to_owned();
        let folder = self.folder.clone();
        entry.state = ExtState::Starting;
        cx.notify();

        let fut = api.start(ext_id.clone(), main, folder);
        cx.spawn(async move |this, cx| {
            let result = fut.await;
            let _ = this.update(cx, |this, cx| {
                let Some(entry) = this.exts.get_mut(&ext_id) else { return };
                if entry.run_gen != run_gen {
                    return;
                }
                if let Err(error) = result {
                    entry.state = ExtState::Failed(error.clone());
                    for pending in entry.pending_commands.drain(..) {
                        pending.done.send(Err(error.clone()));
                    }
                    this.log_failure(&ext_id, error);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Requests a page from its extension, applying visibility, lazy-start, in-flight+waiting=1, and 100 ms throttle.
    fn request_page(&mut self, key: PageKey, allow_auto_start: bool, cx: &mut Context<Self>) {
        if self.view_spec(&key.ext, &key.view).is_none() {
            return;
        }
        if !self.visible.contains(&key) {
            self.pages.entry(key).or_default().stale = true;
            return;
        }
        let state = self.state(&key.ext);
        let blocked = self.auto_start_blocked(&key.ext);
        match state {
            ExtState::Idle => {
                self.pages.entry(key.clone()).or_default().stale = true;
                if allow_auto_start && !blocked {
                    self.start_ext(&key.ext, cx);
                }
                return;
            }
            ExtState::Starting => {
                self.pages.entry(key).or_default().stale = true;
                return;
            }
            ExtState::Failed(_) => {
                if allow_auto_start && !blocked {
                    self.pages.entry(key.clone()).or_default().stale = true;
                    self.start_ext(&key.ext, cx);
                }
                return;
            }
            ExtState::Running => {}
        }

        let Some(api) = self.api.clone() else { return };
        let run_gen = self.exts.get(&key.ext).map_or(0, |e| e.run_gen);
        let folder_gen = self.folder_gen;
        let now = self.now();

        let entry = self.pages.entry(key.clone()).or_default();
        if entry.in_flight {
            // At most one waiting request per page.
            entry.waiting = true;
            return;
        }
        if let Some(last) = entry.last_requested {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < REFRESH_MIN_GAP {
                entry.waiting = true;
                if entry.throttle_task.is_none() {
                    let wait = REFRESH_MIN_GAP - elapsed;
                    let key_for_task = key.clone();
                    entry.throttle_task = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(wait).await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some(entry) = this.pages.get_mut(&key_for_task) {
                                entry.throttle_task = None;
                                if entry.waiting {
                                    entry.waiting = false;
                                    this.request_page(key_for_task, false, cx);
                                }
                            }
                        });
                    }));
                }
                return;
            }
        }

        entry.in_flight = true;
        entry.waiting = false;
        entry.loading = true;
        entry.stale = false;
        entry.last_requested = Some(now);
        let page_gen = entry.generation;
        let params = entry.params.clone();
        cx.notify();

        let call = Call::View { view: key.view.clone(), key: key.key.clone(), params };
        let fut = api.call(&key.ext, call);
        cx.spawn(async move |this, cx| {
            let raw = fut.await;
            let parsed = match raw {
                Ok(value) => {
                    let read = cx.background_spawn(async move { Page::read(value) }).await;
                    read.map_err(|error| (format!("화면의 형식이 맞지 않아요: {error}"), true))
                }
                // What the function threw was logged by the helper.
                Err(error) => Err((error, false)),
            };
            let _ = this.update(cx, |this, cx| {
                // Drop late pages from an old folder, stopped run, or invalidated page.
                if this.folder_gen != folder_gen {
                    return;
                }
                let still_running = this
                    .exts
                    .get(&key.ext)
                    .is_some_and(|ext| ext.run_gen == run_gen && ext.state == ExtState::Running);
                if !still_running {
                    return;
                }
                let Some(entry) = this.pages.get_mut(&key) else { return };
                if entry.generation != page_gen {
                    return;
                }
                entry.in_flight = false;
                entry.loading = false;
                let mut log = None;
                match parsed {
                    Ok(page) => {
                        entry.page = Some(Rc::new(page));
                        entry.error = None;
                    }
                    Err((error, unlogged)) => {
                        // Once, not for every refresh.
                        log = (unlogged && entry.error.as_ref() != Some(&error)).then(|| error.clone());
                        entry.error = Some(error);
                    }
                }
                let again = std::mem::take(&mut entry.waiting);
                if let Some(error) = log {
                    this.push_log(&key.ext, Level::Error, format!("{}: {error}", key.view));
                }
                cx.notify();
                if again && this.visible.contains(&key) {
                    this.request_page(key, false, cx);
                }
            });
        })
        .detach();
    }

    pub fn is_button_busy(&self, button_key: &str) -> bool {
        self.running_buttons.contains(button_key)
    }

    /// Runs a command triggered by a UI button, preventing concurrent runs of the same `button_key`
    /// and showing a prefixed error toast on failure.
    pub fn run_button(
        &mut self,
        button_key: String,
        ext: &str,
        command: &str,
        args: Value,
        cx: &mut Context<Self>,
    ) {
        if self.running_buttons.contains(&button_key) {
            return;
        }
        self.running_buttons.insert(button_key.clone());
        cx.notify();
        let task = self.run_command(ext, command, args, true, cx);
        cx.spawn(async move |this, cx| {
            let _ = task.await;
            let _ = this.update(cx, |this, cx| {
                this.running_buttons.remove(&button_key);
                cx.notify();
            });
        })
        .detach();
    }

    /// Runs a command on an extension, starting it lazily if needed.
    /// If `toast_on_error` is true, failures emit a prefixed toast automatically.
    pub fn run_command(
        &mut self,
        ext: &str,
        command: &str,
        args: Value,
        toast_on_error: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let Some(entry) = self.exts.get_mut(ext) else {
            return Task::ready(Err("확장을 찾을 수 없어요.".into()));
        };
        let ext_name = entry.name.clone();
        if entry.auto_start_blocked && matches!(entry.state, ExtState::Failed(_)) {
            let err = "확장이 반복해서 중지되어 자동 시작을 멈췄어요. 확장 화면에서 다시 시작해 주세요.".to_owned();
            if toast_on_error {
                cx.emit(ExtHostEvent::Toast { text: format!("{ext_name}: {err}"), tone: Tone::Danger });
            }
            return Task::ready(Err(err));
        }

        let done = OneShot::new();
        match entry.state {
            ExtState::Running => {
                self.dispatch_command(ext, command.to_owned(), args, done.clone(), cx);
            }
            ExtState::Idle | ExtState::Failed(_) => {
                entry.pending_commands.push(PendingCommand { command: command.to_owned(), args, done: done.clone() });
                self.start_ext(ext, cx);
            }
            ExtState::Starting => {
                entry.pending_commands.push(PendingCommand { command: command.to_owned(), args, done: done.clone() });
            }
        }

        cx.spawn(async move |this, cx| {
            let result = done.await;
            if let Err(err) = &result
                && toast_on_error
            {
                let text = format!("{ext_name}: {err}");
                let _ = this.update(cx, |_, cx| {
                    cx.emit(ExtHostEvent::Toast { text, tone: Tone::Danger });
                });
            }
            result
        })
    }

    fn dispatch_command(
        &self,
        ext: &str,
        command: String,
        args: Value,
        done: OneShot<Result<Value, String>>,
        cx: &mut Context<Self>,
    ) {
        let Some(api) = self.api.clone() else {
            done.send(Err("확장 실행기가 연결되지 않았어요.".into()));
            return;
        };
        let fut = api.call(ext, Call::Command { command, args });
        cx.spawn(async move |_, _| {
            done.send(fut.await);
        })
        .detach();
    }

    /// Opens an extension's own tab view (used by `Row.open` and `views.open`).
    pub fn open_own_view(&mut self, ext: &str, open: OpenView, cx: &mut Context<Self>) -> Result<(), String> {
        if self.folder.is_none() {
            return Err("열린 폴더가 없어요.".into());
        }
        let Some(spec) = self.view_spec(ext, &open.view) else {
            return Err("이 확장의 화면이 아니에요.".into());
        };
        if spec.place != Place::Tab {
            return Err("탭으로 열 수 있는 화면이 아니에요.".into());
        }
        if open.key.len() > MAX_KEY_LEN || open.key.contains('\0') {
            return Err("올바르지 않은 탭 키예요.".into());
        }
        let page_key = PageKey::tab(ext, &open.view, &open.key);
        let entry = self.pages.entry(page_key.clone()).or_default();
        let params_changed = entry.params != open.params;
        entry.params = open.params;
        if let Some(title) = open.title {
            entry.open_title = Some(cut_line(&title));
        }
        if params_changed || entry.page.is_none() {
            entry.stale = true;
        }
        let already_visible = self.visible.contains(&page_key);
        cx.emit(ExtHostEvent::OpenView {
            ext: ext.to_owned(),
            view: open.view,
            key: open.key,
        });
        if already_visible && params_changed {
            self.request_page(page_key, true, cx);
        }
        cx.notify();
        Ok(())
    }

    /// Opens a workspace-relative file after validating it through `Work` (used by `Row.open`).
    pub fn open_workspace_file(&mut self, ext: &str, path: String, line: Option<u32>, cx: &mut Context<Self>) {
        let ext_name = self.ext_name(ext).unwrap_or(ext).to_owned();
        let Some(folder) = self.folder.clone() else {
            cx.emit(ExtHostEvent::Toast { text: format!("{ext_name}: 열린 폴더가 없어요."), tone: Tone::Danger });
            return;
        };
        let check = self.work.stat_files(&folder, std::slice::from_ref(&path));
        cx.spawn(async move |this, cx| {
            let res = check.await;
            let _ = this.update(cx, |this, cx| {
                if this.folder.as_deref() != Some(folder.as_str()) {
                    return;
                }
                match res {
                    Ok(times) if times.first().copied().flatten().is_some() => {
                        cx.emit(ExtHostEvent::OpenFile { folder, path, line });
                    }
                    Ok(_) => {
                        cx.emit(ExtHostEvent::Toast {
                            text: format!("{ext_name}: 파일을 찾을 수 없어요: {path}"),
                            tone: Tone::Danger,
                        });
                    }
                    Err(err) => {
                        cx.emit(ExtHostEvent::Toast {
                            text: format!("{ext_name}: {}", err.message),
                            tone: Tone::Danger,
                        });
                    }
                }
            });
        })
        .detach();
    }

    /// Handles one event from the helper process (also called directly in tests).
    pub fn on_event(&mut self, event: ExtEvent, cx: &mut Context<Self>) {
        match event {
            ExtEvent::Started { ext } => {
                let pending = {
                    let Some(entry) = self.exts.get_mut(&ext) else { return };
                    entry.state = ExtState::Running;
                    std::mem::take(&mut entry.pending_commands)
                };
                for cmd in pending {
                    self.dispatch_command(&ext, cmd.command, cmd.args, cmd.done, cx);
                }
                let visible: Vec<PageKey> = self.visible.iter().filter(|k| k.ext == ext).cloned().collect();
                for key in visible {
                    self.request_page(key, false, cx);
                }
                cx.notify();
            }
            ExtEvent::Stopped { ext, error } => {
                let now = self.now();
                let Some(entry) = self.exts.get_mut(&ext) else { return };
                entry.run_gen += 1;
                while entry.stops.front().is_some_and(|t| now.saturating_duration_since(*t) > CRASH_WINDOW) {
                    entry.stops.pop_front();
                }
                entry.stops.push_back(now);
                if entry.stops.len() >= MAX_CRASHES {
                    entry.auto_start_blocked = true;
                }
                let msg = if error.trim().is_empty() { "확장이 예기치 않게 중지됐어요.".to_owned() } else { error };
                entry.state = ExtState::Failed(msg.clone());
                for pending in entry.pending_commands.drain(..) {
                    pending.done.send(Err(msg.clone()));
                }
                for (k, page) in &mut self.pages {
                    if k.ext == ext {
                        page.generation += 1;
                        page.in_flight = false;
                        page.waiting = false;
                        page.loading = false;
                        page.throttle_task = None;
                    }
                }
                self.log_failure(&ext, msg);
                self.cancel_dialogs_for(Some(&ext), "확장이 중지됐어요.", cx);
                cx.notify();
            }
            ExtEvent::Request { id, ext, method, params } => {
                self.on_request(id, ext, method, params, cx);
            }
            ExtEvent::Log { ext, level, text } => {
                self.push_log(&ext, level, text);
                cx.notify();
            }
        }
    }

    /// A failed start is told up to three times: logged by the helper with its place, as the answer to the
    /// start, and as the end of the extension. The first is enough.
    fn log_failure(&mut self, ext: &str, error: String) {
        let started = self.exts.get(ext).map_or(0, |entry| entry.start_seq);
        let last = self.logs.get(ext).and_then(VecDeque::back).filter(|last| last.seq > started);
        if !last.is_some_and(|last| last.level == Level::Error && last.text.contains(error.trim())) {
            self.push_log(ext, Level::Error, error);
        }
    }

    fn push_log(&mut self, ext: &str, level: Level, text: String) {
        self.push_entry(ext, level, cut_log(&text).into(), false);
    }

    fn push_entry(&mut self, ext: &str, level: Level, text: SharedString, divider: bool) {
        self.log_seq += 1;
        let buf = self.logs.entry(ext.to_owned()).or_default();
        while buf.len() >= MAX_LOGS {
            buf.pop_front();
        }
        buf.push_back(LogEntry { seq: self.log_seq, time: now_hms(), level, text, divider });
    }

    fn reply_once(&mut self, id: u64, result: Result<Value, String>) {
        if self.pending_requests.remove(&id)
            && let Some(api) = &self.api
        {
            api.reply(id, result);
        }
    }

    fn on_request(&mut self, id: u64, ext: String, method: String, params: Value, cx: &mut Context<Self>) {
        self.pending_requests.insert(id);
        let Some(ext_name) = self.exts.get(&ext).map(|entry| entry.name.clone()) else {
            self.reply_once(id, Err("알 수 없는 확장이에요.".into()));
            return;
        };

        if matches!(method.as_str(), "views.open" | "editor.open" | "ui.confirm" | "ui.input") {
            let now = self.now();
            let entry = self.exts.get_mut(&ext);
            if !entry.is_some_and(|entry| take_slot(&mut entry.open_times, now, OPEN_WINDOW, MAX_OPENS)) {
                self.reply_once(id, Err("탭이나 창을 너무 자주 열었어요.".into()));
                return;
            }
        }

        match method.as_str() {
            "views.refresh" => {
                #[derive(Deserialize)]
                struct Params {
                    view: String,
                    #[serde(default)]
                    key: Option<String>,
                }
                let Ok(p) = serde_json::from_value::<Params>(params) else {
                    self.reply_once(id, Err("views.refresh 인자가 올바르지 않아요.".into()));
                    return;
                };
                if self.view_spec(&ext, &p.view).is_none() {
                    self.reply_once(id, Err("이 확장의 화면이 아니에요.".into()));
                    return;
                }
                self.refresh_view(&ext, &p.view, p.key.as_deref(), cx);
                self.reply_once(id, Ok(Value::Null));
            }
            "views.open" => {
                let Ok(open) = serde_json::from_value::<OpenView>(params) else {
                    self.reply_once(id, Err("views.open 인자가 올바르지 않아요.".into()));
                    return;
                };
                let res = self.open_own_view(&ext, open, cx).map(|()| Value::Null);
                self.reply_once(id, res);
            }
            "ui.toast" => {
                #[derive(Deserialize)]
                struct Params {
                    text: String,
                    #[serde(default)]
                    tone: Option<String>,
                }
                let Ok(p) = serde_json::from_value::<Params>(params) else {
                    self.reply_once(id, Err("ui.toast 인자가 올바르지 않아요.".into()));
                    return;
                };
                let now = self.now();
                let entry = self.exts.get_mut(&ext);
                if !entry.is_some_and(|entry| take_slot(&mut entry.toast_times, now, TOAST_WINDOW, MAX_TOASTS)) {
                    // Left out quietly: the command that ends with it has done its work.
                    let text = format!("알림을 너무 자주 보내서 띄우지 않았어요: {}", cut_line(&p.text));
                    self.push_log(&ext, Level::Warn, text);
                    self.reply_once(id, Ok(Value::Null));
                    return;
                }
                let tone = parse_tone(p.tone.as_deref());
                let text = format!("{ext_name}: {}", cut_line(&p.text));
                cx.emit(ExtHostEvent::Toast { text, tone });
                self.reply_once(id, Ok(Value::Null));
            }
            "ui.confirm" => {
                if self.folder.is_none() {
                    self.reply_once(id, Err("열린 폴더가 없어요.".into()));
                    return;
                }
                #[derive(Deserialize)]
                struct Params {
                    title: String,
                    #[serde(default)]
                    text: Option<String>,
                    #[serde(default)]
                    ok: Option<String>,
                    #[serde(default)]
                    danger: bool,
                }
                let Ok(p) = serde_json::from_value::<Params>(params) else {
                    self.reply_once(id, Err("ui.confirm 인자가 올바르지 않아요.".into()));
                    return;
                };
                self.enqueue_dialog(
                    ExtDialogRequest {
                        request_id: id,
                        ext_id: ext,
                        ext_name,
                        kind: ExtDialogKind::Confirm {
                            title: cut_line(&p.title),
                            text: p.text.map(|t| cut_text(&t)),
                            ok: p.ok.map(|o| cut_line(&o)),
                            danger: p.danger,
                        },
                    },
                    cx,
                );
            }
            "ui.input" => {
                if self.folder.is_none() {
                    self.reply_once(id, Err("열린 폴더가 없어요.".into()));
                    return;
                }
                #[derive(Deserialize)]
                struct Params {
                    title: String,
                    #[serde(default)]
                    value: Option<String>,
                    #[serde(default)]
                    placeholder: Option<String>,
                }
                let Ok(p) = serde_json::from_value::<Params>(params) else {
                    self.reply_once(id, Err("ui.input 인자가 올바르지 않아요.".into()));
                    return;
                };
                self.enqueue_dialog(
                    ExtDialogRequest {
                        request_id: id,
                        ext_id: ext,
                        ext_name,
                        kind: ExtDialogKind::Input {
                            title: cut_line(&p.title),
                            value: p.value.map(|v| cut_line(&v)),
                            placeholder: p.placeholder.map(|v| cut_line(&v)),
                        },
                    },
                    cx,
                );
            }
            "editor.open" => {
                let Some(folder) = self.folder.clone() else {
                    self.reply_once(id, Err("열린 폴더가 없어요.".into()));
                    return;
                };
                #[derive(Deserialize)]
                struct Params {
                    path: String,
                    #[serde(default)]
                    line: Option<u32>,
                }
                let Ok(p) = serde_json::from_value::<Params>(params) else {
                    self.reply_once(id, Err("editor.open 인자가 올바르지 않아요.".into()));
                    return;
                };
                let run_gen = self.exts.get(&ext).map_or(0, |e| e.run_gen);
                let path = p.path;
                let line = p.line;
                let check = self.work.stat_files(&folder, std::slice::from_ref(&path));
                cx.spawn(async move |this, cx| {
                    let res = check.await;
                    let _ = this.update(cx, |this, cx| {
                        let valid_context = this.folder.as_deref() == Some(folder.as_str())
                            && this.exts.get(&ext).is_some_and(|e| e.run_gen == run_gen);
                        if !valid_context {
                            this.reply_once(id, Err("열린 폴더가 바뀌었거나 확장이 중지됐어요.".into()));
                            return;
                        }
                        match res {
                            Ok(times) if times.first().copied().flatten().is_some() => {
                                cx.emit(ExtHostEvent::OpenFile { folder, path, line });
                                this.reply_once(id, Ok(Value::Null));
                            }
                            Ok(_) => this.reply_once(id, Err("파일을 찾을 수 없어요.".into())),
                            Err(err) => this.reply_once(id, Err(err.message)),
                        }
                    });
                })
                .detach();
            }
            _ => {
                self.reply_once(id, Err(format!("지원하지 않는 요청이에요: {method}")));
            }
        }
    }

    fn refresh_view(&mut self, ext: &str, view: &str, key: Option<&str>, cx: &mut Context<Self>) {
        let targets: Vec<PageKey> = match key {
            Some(key) => vec![PageKey::tab(ext, view, key)],
            None => {
                let mut set: HashSet<PageKey> = self
                    .pages
                    .keys()
                    .chain(&self.visible)
                    .filter(|k| k.ext == ext && k.view == view)
                    .cloned()
                    .collect();
                if self.view_spec(ext, view).is_some_and(|spec| spec.place == Place::Side) {
                    set.insert(PageKey::side(ext, view));
                }
                set.into_iter().collect()
            }
        };
        for target in targets {
            if self.visible.contains(&target) {
                self.request_page(target, false, cx);
            } else if let Some(entry) = self.pages.get_mut(&target) {
                // One never shown is asked for anyway when it is.
                entry.stale = true;
            }
        }
    }

    fn enqueue_dialog(&mut self, req: ExtDialogRequest, cx: &mut Context<Self>) {
        if self.active_dialog.is_none() {
            self.active_dialog = Some(req.clone());
            cx.emit(ExtHostEvent::ShowDialog(req));
            return;
        }
        if self.dialog_queue.len() >= MAX_WAITING_DIALOGS {
            self.reply_once(req.request_id, Err("대기 중인 대화 상자가 너무 많아요.".into()));
            return;
        }
        self.dialog_queue.push_back(req);
    }

    /// Called by the window when the user confirms, cancels, or closes an extension dialog.
    pub fn answer_dialog(&mut self, request_id: u64, result: Result<Value, String>, cx: &mut Context<Self>) {
        if self.active_dialog.as_ref().is_none_or(|active| active.request_id != request_id) {
            return;
        }
        self.active_dialog = None;
        self.reply_once(request_id, result);
        if let Some(next) = self.dialog_queue.pop_front() {
            self.active_dialog = Some(next.clone());
            cx.emit(ExtHostEvent::ShowDialog(next));
        }
    }

    fn cancel_dialogs_for(&mut self, ext: Option<&str>, reason: &str, cx: &mut Context<Self>) {
        let matches = |req: &ExtDialogRequest| ext.is_none_or(|id| req.ext_id == id);
        let mut closed_active = false;
        if let Some(active) = self.active_dialog.as_ref()
            && matches(active)
        {
            let id = active.request_id;
            self.active_dialog = None;
            closed_active = true;
            cx.emit(ExtHostEvent::CloseDialog { request_id: id });
            self.reply_once(id, Err(reason.to_owned()));
        }
        let mut kept = VecDeque::new();
        while let Some(req) = self.dialog_queue.pop_front() {
            if matches(&req) {
                self.reply_once(req.request_id, Err(reason.to_owned()));
            } else {
                kept.push_back(req);
            }
        }
        self.dialog_queue = kept;
        if closed_active && let Some(next) = self.dialog_queue.pop_front() {
            self.active_dialog = Some(next.clone());
            cx.emit(ExtHostEvent::ShowDialog(next));
        }
    }

    /// Stops all running extensions (on app shutdown).
    pub fn stop_all(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<String> = self.exts.keys().cloned().collect();
        for id in ids {
            self.stop_and_drop(&id, "앱이 종료됐어요.", cx);
        }
    }
}

/// Whether one more fits into the last `window`; counts it if so.
fn take_slot(times: &mut VecDeque<Instant>, now: Instant, window: Duration, max: usize) -> bool {
    while times.front().is_some_and(|t| now.saturating_duration_since(*t) >= window) {
        times.pop_front();
    }
    let free = times.len() < max;
    if free {
        times.push_back(now);
    }
    free
}

fn parse_tone(raw: Option<&str>) -> Tone {
    match raw.map(str::to_ascii_lowercase).as_deref() {
        Some("ok" | "success") => Tone::Ok,
        Some("warn" | "warning") => Tone::Warn,
        Some("danger" | "error") => Tone::Danger,
        Some("accent" | "info") => Tone::Accent,
        Some("muted") => Tone::Muted,
        _ => Tone::Normal,
    }
}

fn cut_line(text: &str) -> String {
    text.chars().take(MAX_TEXT).map(|c| if matches!(c, '\n' | '\r') { ' ' } else { c }).collect()
}

fn cut_text(text: &str) -> String {
    text.chars().take(MAX_TEXT).collect()
}

/// Unlike the other texts it keeps its lines: a stack has to be read in full.
fn cut_log(text: &str) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_end();
    match text.char_indices().nth(MAX_LOG_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

fn now_hms() -> String {
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    let dt = crate::history::local_datetime(ms);
    format!("{:02}:{:02}:{:02}", dt.hour, dt.minute, dt.second)
}

/// Validates an extension id (`[a-z0-9-]+`, 1..=64) matching `baton_core::extensions`.
pub fn valid_ext_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validates a view id via `baton_ext::manifest::valid_id`.
pub fn valid_view_id(id: &str) -> bool {
    baton_ext::manifest::valid_id(id)
}

#[cfg(test)]
#[path = "ext_host_tests.rs"]
pub mod tests;
