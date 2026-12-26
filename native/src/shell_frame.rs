//! What the parts of the window share: the open tabs, their saving, and the actions on them.
//!
//! [`Frame`] listens to the store, skips streamed text, and notifies its observers (title bar, left
//! bar, tab strip, content) after anything else. Each of those compares what it would draw with
//! what it drew last and redraws only when that differs.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    rc::Rc,
    time::Duration,
};

use baton_bridge::{Admin, FolderWatch, LoginRequest, TermKind, Work};
use baton_ext::manifest::Place as ExtPlace;
use baton_model::{AppState, Changes, Launch, MergeState};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, PathPromptOptions, Pixels, Size, Subscription, Task,
    WindowBounds, px, size,
};
use serde_json::Value;

use crate::{
    code::{Code, CodeEvent, Doc, DocKind, Place},
    ext_host::{ExtHost, ExtHostEvent, valid_ext_id, valid_view_id},
    extension_dev::MAIN,
    extensions_store::ExtensionsStore,
    history::History,
    import_offer::ImportOffer,
    panes::{DragLimits, GroupId, Item, Kind, Layout, Node, Sizes, SplitPath, Zone},
    recent_folders,
    shell_saved::{Saved, SavedExtTab, Writer},
    shell_tabs::{Tabs, home, parent_key},
    store::{Store, StoreEvent},
    terminal_panel::{Close, DEFAULT_HEIGHT, GAP, closing},
    terminals::{Terminal, Terminals},
    update::Updates,
};

const SAVE_DELAY: Duration = Duration::from_millis(500);

pub const SIDE_WIDTH: Pixels = px(260.);
pub const SIDE_MIN: Pixels = px(180.);
pub const SIDE_MAX: Pixels = px(480.);

/// The conversation beside a document, like `CHAT_PANEL_WIDTH` of the React app.
pub const DOCK_WIDTH: Pixels = px(380.);
pub const DOCK_MIN: Pixels = px(280.);
pub const DOCK_MAX: Pixels = px(640.);
/// In a narrower window split layouts collapse into a single card.
pub const DOCK_WINDOW: Pixels = px(1100.);
/// Minimum per-group dimensions for split panes.
pub const PANE_MIN_W: f32 = 280.0;
pub const PANE_MIN_H: f32 = 160.0;

/// Identifies a side-bar view contributed by a code extension (`ext:<ext>/<view>`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ExtViewId {
    pub ext: Rc<str>,
    pub view: Rc<str>,
}

impl ExtViewId {
    pub fn new(ext: impl AsRef<str>, view: impl AsRef<str>) -> Self {
        Self { ext: Rc::from(ext.as_ref()), view: Rc::from(view.as_ref()) }
    }
}

/// What the side bar shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum SideView {
    #[default]
    Files,
    Search,
    Git,
    History,
    /// The only one that needs no folder.
    Extensions,
    /// A side-bar view provided by a code extension.
    Extension(ExtViewId),
}

impl SideView {
    pub const ALL: [Self; 5] = [Self::Files, Self::Search, Self::Git, Self::History, Self::Extensions];

    /// Its name in `shell.json`.
    pub fn id(&self) -> Cow<'static, str> {
        match self {
            Self::Files => Cow::Borrowed("files"),
            Self::Search => Cow::Borrowed("search"),
            Self::Git => Cow::Borrowed("git"),
            Self::History => Cow::Borrowed("history"),
            Self::Extensions => Cow::Borrowed("extensions"),
            Self::Extension(id) => Cow::Owned(format!("ext:{}/{}", id.ext, id.view)),
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        match id {
            "files" => Some(Self::Files),
            "search" => Some(Self::Search),
            "git" => Some(Self::Git),
            "history" => Some(Self::History),
            "extensions" => Some(Self::Extensions),
            _ => {
                let rest = id.strip_prefix("ext:")?;
                let (ext, view) = rest.split_once('/')?;
                (valid_ext_id(ext) && valid_view_id(view)).then(|| Self::Extension(ExtViewId::new(ext, view)))
            }
        }
    }
}

/// Moves `view` to `to`'s place in `order`, shifting the views between them.
pub(crate) fn move_side_order(order: &mut [SideView], view: &SideView, to: &SideView) -> bool {
    if view == to {
        return false;
    }
    let (Some(from), Some(to)) = (order.iter().position(|v| v == view), order.iter().position(|v| v == to)) else {
        return false;
    };
    if from < to {
        order[from..=to].rotate_left(1);
    } else {
        order[to..=from].rotate_right(1);
    }
    true
}

/// What the bottom panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelTab {
    #[default]
    Terminal,
    /// The tool calls of the shown conversation.
    Activity,
    /// What its agent's process logs.
    Logs,
    /// What the language servers found in the folder.
    Problems,
}

impl PanelTab {
    pub const ALL: [Self; 4] = [Self::Terminal, Self::Problems, Self::Activity, Self::Logs];

    /// Its name in `shell.json`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Activity => "activity",
            Self::Logs => "logs",
            Self::Problems => "problems",
        }
    }

    /// Whether it shows something of a conversation.
    pub fn needs_chat(self) -> bool {
        matches!(self, Self::Activity | Self::Logs)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tab| tab.id() == id)
    }
}

/// Something went wrong that the user should read.
pub struct Problem(pub String);

/// The agents' work in the selected folder. When some of it ends, files may have changed.
#[derive(Default)]
struct Working {
    busy: HashSet<String>,
    merges: BTreeMap<String, MergeState>,
}

impl Working {
    fn of(state: &AppState) -> Self {
        let Some(folder) = state.workspace.as_deref() else { return Self::default() };
        let mut this = Self::default();
        for session in state.sessions.iter().filter(|session| home(session, state) == folder) {
            if session.busy {
                this.busy.insert(session.key.clone());
            }
            this.merges.extend(session.tasks.iter().filter_map(|task| Some((task.id.clone(), task.merge_state?))));
        }
        this
    }

    fn ended(&self, now: &Self) -> bool {
        self.merges != now.merges || !self.busy.is_subset(&now.busy)
    }
}

pub struct Frame {
    pub store: Entity<Store>,
    pub tabs: Tabs,
    pub terminals: Entity<Terminals>,
    /// The open files and diffs. Its commands run in place until `shell::run` gives it the backend's.
    pub code: Entity<Code>,
    /// Per-folder edit history (editor saves, agent edits, merged tasks, shell changes).
    pub history: Entity<History>,
    /// Installed and listed extensions and their language servers. Reads them once `shell::run` has
    /// connected it.
    pub extensions: Entity<ExtensionsStore>,
    /// Host for code extensions: lifecycle, pages, commands, dialogs, and logs.
    pub ext_host: Entity<ExtHost>,
    /// A newer version of the app. Looks for one once `shell::run` has connected it.
    pub updates: Entity<Updates>,
    /// Chats of the open folder that are still only in the other app. Looks for them once `move_in` is done.
    pub import_offer: Entity<ImportOffer>,
    /// What the settings change with. `None` in the demo and in tests.
    pub admin: Option<Admin>,
    /// Whether the bottom panel is shown.
    pub panel_open: bool,
    /// Its tab, also while it is hidden.
    pub panel_tab: PanelTab,
    /// The height the user gave it; less is shown in a low window.
    pub panel_height: Pixels,
    /// The view in the side bar; `None` while it is hidden.
    pub side: Option<SideView>,
    /// What the side bar shows when it comes back.
    last_side: SideView,
    /// The width the user gave it; less is shown in a narrow window.
    pub side_width: Pixels,
    /// The order of the side view icons in the left bar (may include not-yet-installed extension views).
    pub side_order: Vec<SideView>,
    /// Split-pane layout per folder.
    layouts: BTreeMap<String, Layout>,
    /// Default beside mode for folders without a saved layout.
    default_beside: bool,
    /// Legacy dock width from old `shell.json`, used as the initial share when entering beside mode.
    legacy_dock_width: Pixels,
    /// Folders whose beside layout was created before `pane_size` was measured and hasn't been resized yet.
    pending_beside_share: HashSet<String>,
    /// Saved open file paths waiting to be lazily restored when their folder is selected.
    pending_docs: BTreeMap<String, Vec<String>>,
    /// Saved extension view tabs waiting to be restored when their folder is selected and extensions load.
    pending_ext_tabs: BTreeMap<String, Vec<SavedExtTab>>,
    /// Folders currently checking saved file paths on disk.
    restoring_docs: HashSet<String>,
    /// Whether the window is at least [`DOCK_WINDOW`] wide.
    wide: bool,
    /// Measured size of the split-pane area; zero until the first layout pass.
    pane_size: Size<Pixels>,
    /// Whether the shell should move focus to the active group on the next refresh.
    focus_request: bool,
    /// A message to scroll to, once the window shows its conversation: the conversation's key and the item's id.
    reveal: Option<(String, String)>,
    /// Whether the question about unsaved files is on screen.
    pub asking: bool,
    /// The selected folder, to notice a change.
    folder: Option<String>,
    /// Workspaces seen so far, to forget removed folders' saved layouts/docs.
    known_folders: Vec<String>,
    /// Last active conversation key seen in `Store`, to detect external switches.
    seen_active: Option<String>,
    /// Re-entrancy guard while syncing `Layout` ↔ `Code`/`Store`.
    syncing: bool,
    /// Watches the selected folder for outside file and Git changes.
    watch: Option<(FolderWatch, Task<()>)>,
    working: Working,
    connecting: Option<String>,
    window: Option<WindowBounds>,
    /// `None` in tests and in the demo: nothing is saved.
    writer: Option<Writer>,
    /// The content `shell.json` should have, and how many times that has changed.
    to_save: Value,
    version: u64,
    saving: bool,
    _subscriptions: [Subscription; 5],
}

impl EventEmitter<Problem> for Frame {}

/// The keys go to this view of the side bar.
pub struct FocusSide(pub SideView);

impl EventEmitter<FocusSide> for Frame {}

/// Run-command requests from the palette or application menu, handled by `Shell` with `CodeView`.
pub enum RunAction {
    Run,
    Manage,
}

impl EventEmitter<RunAction> for Frame {}

/// Whether anything besides transcripts and usage numbers changed.
fn matters(changes: &Changes) -> bool {
    changes.session_list_changed
        || changes.active_changed
        || changes.workspaces_changed
        || changes.agents_changed
        || changes.permissions_changed
        || changes.elicitations_changed
        || changes.auth_prompt_changed
        || changes.sessions.values().any(|session| session.meta)
}

impl Frame {
    pub fn new(store: Entity<Store>, saved: Saved, writer: Option<Writer>, cx: &mut Context<Self>) -> Self {
        let code = cx.new(|_| Code::default());
        let history = cx.new(|cx| History::new(store.clone(), code.clone(), writer.is_some(), cx));
        let extensions = cx.new(|_| ExtensionsStore::default());
        let ext_host = cx.new(|cx| ExtHost::new(&extensions, cx));
        let subscriptions = [
            cx.observe(&code, |this, _, cx| this.on_code_changed(cx)),
            cx.subscribe(&code, |this, _, event: &CodeEvent, cx| {
                if let CodeEvent::Moved { folder, from, to } = event
                    && let Some(layout) = this.layouts.get_mut(folder)
                {
                    layout.moved(from, to);
                    this.changed(cx);
                }
            }),
            cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
                let StoreEvent::Changed(changes) = event;
                if matters(changes) {
                    this.sync(cx);
                }
            }),
            // `connecting` isn't part of `Changes`.
            cx.observe(&store, |this, store, cx| {
                if store.read(cx).connecting != this.connecting {
                    this.sync(cx);
                }
            }),
            cx.subscribe(&ext_host, |this, _, event: &ExtHostEvent, cx| {
                this.on_ext_host(event, cx);
            }),
        ];
        let to_save = saved.to_json();
        // Ensure any file paths present in saved layouts are also queued for lazy restoration.
        let mut pending_docs = saved.docs;
        let pending_ext_tabs = saved.ext_tabs;
        for (folder, layout) in &saved.layouts {
            let entry = pending_docs.entry(folder.clone()).or_default();
            for item in layout.all_items() {
                if let Item::Doc(doc) = item
                    && doc.is_file()
                    && !doc.path.is_empty()
                    && !entry.contains(&doc.path)
                {
                    entry.push(doc.path.clone());
                }
            }
            if entry.is_empty() {
                pending_docs.remove(folder);
            }
        }
        let mut this = Self {
            import_offer: cx.new(|cx| ImportOffer::new(store.clone(), cx)),
            store,
            tabs: Tabs::new(saved.tabs, saved.last_shown),
            terminals: cx.new(|_| Terminals::default()),
            code,
            history,
            extensions,
            ext_host,
            updates: cx.new(|_| Updates::default()),
            admin: None,
            panel_open: saved.panel_open,
            panel_tab: saved.panel_tab,
            panel_height: saved.panel_height.unwrap_or(DEFAULT_HEIGHT),
            side: saved.side,
            last_side: saved.last_side,
            side_width: saved.side_width.unwrap_or(SIDE_WIDTH),
            side_order: saved.side_order,
            layouts: saved.layouts,
            default_beside: saved.chat_beside,
            legacy_dock_width: saved.dock_width.unwrap_or(DOCK_WIDTH),
            pending_beside_share: HashSet::new(),
            pending_docs,
            pending_ext_tabs,
            restoring_docs: HashSet::new(),
            wide: false,
            pane_size: size(px(0.), px(0.)),
            focus_request: false,
            reveal: None,
            asking: false,
            folder: None,
            known_folders: Vec::new(),
            seen_active: None,
            syncing: false,
            watch: None,
            working: Working::default(),
            connecting: None,
            window: saved.window,
            writer,
            to_save,
            version: 0,
            saving: false,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    fn on_code_changed(&mut self, cx: &mut Context<Self>) {
        if self.syncing {
            return;
        }
        self.sync_layout(false, false, cx);
        self.changed(cx);
    }

    fn on_ext_host(&mut self, event: &ExtHostEvent, cx: &mut Context<Self>) {
        match event {
            ExtHostEvent::ContributionsChanged => {
                self.sync_ext_views(cx);
            }
            ExtHostEvent::Removed { ext } => {
                let mut changed = false;
                if matches!(&self.side, Some(SideView::Extension(id)) if id.ext.as_ref() == ext) {
                    self.side = Some(SideView::Files);
                    changed = true;
                }
                if matches!(&self.last_side, SideView::Extension(id) if id.ext.as_ref() == ext) {
                    self.last_side = SideView::Files;
                    changed = true;
                }
                let closed = self.code.update(cx, |code, cx| code.close_ext_views_where(|e, _| e == ext, cx));
                if closed {
                    self.sync_layout(false, false, cx);
                    changed = true;
                }
                if changed {
                    self.changed(cx);
                }
            }
            ExtHostEvent::OpenView { ext, view, key } => {
                let doc = Doc::ext_view(ext.clone(), view.clone(), key.clone());
                self.code.update(cx, |code, cx| code.open(doc, None, cx));
            }
            ExtHostEvent::OpenFile { folder, path, line } => {
                if self.folder.as_deref() == Some(folder.as_str()) {
                    let place = line.map(|l| Place { line: l.max(1) as usize, column: 1 });
                    self.code.update(cx, |code, cx| code.open(Doc::file(path.clone()), place, cx));
                }
            }
            ExtHostEvent::Toast { .. } | ExtHostEvent::ShowDialog(_) | ExtHostEvent::CloseDialog { .. } => {}
        }
    }

    /// Reconciles `side_order`, active `side`/`last_side`, and open/pending extension tabs with `ext_host`.
    fn sync_ext_views(&mut self, cx: &mut Context<Self>) {
        let (loaded, side_views) = {
            let host = self.ext_host.read(cx);
            (host.has_loaded(), host.side_views())
        };
        let mut changed = false;
        for entry in &side_views {
            let view = SideView::Extension(ExtViewId::new(&entry.ext_id, &entry.spec.id));
            if !self.side_order.contains(&view) {
                self.side_order.push(view);
                changed = true;
            }
        }
        if loaded {
            let invalid_docs: Vec<(String, String)> = {
                let host = self.ext_host.read(cx);
                let is_valid_side = |view: &SideView| match view {
                    SideView::Extension(id) => host.view_spec(&id.ext, &id.view).is_some_and(|s| s.place == ExtPlace::Side),
                    _ => true,
                };
                if self.side.as_ref().is_some_and(|view| !is_valid_side(view)) {
                    self.side = Some(SideView::Files);
                    changed = true;
                }
                if !is_valid_side(&self.last_side) {
                    self.last_side = SideView::Files;
                    changed = true;
                }
                let valid_tab = |ext: &str, view: &str| {
                    host.view_spec(ext, view).is_some_and(|s| s.place == ExtPlace::Tab)
                };
                let mut out = Vec::new();
                for (_, open) in self.code.read(cx).all() {
                    if let DocKind::ExtView { ext, view, .. } = &open.doc.kind
                        && !valid_tab(ext, view)
                    {
                        out.push((ext.clone(), view.clone()));
                    }
                }
                out
            };
            if !invalid_docs.is_empty() {
                let closed = self.code.update(cx, |code, cx| {
                    code.close_ext_views_where(|e, v| invalid_docs.iter().any(|(ie, iv)| ie == e && iv == v), cx)
                });
                if closed {
                    self.sync_layout(false, false, cx);
                    changed = true;
                }
            }
            if let Some(folder) = self.folder.clone() {
                self.restore_folder_ext_tabs(&folder, cx);
            }
        }
        if changed {
            self.changed(cx);
        } else {
            cx.notify();
        }
    }

    fn restore_folder_ext_tabs(&mut self, folder: &str, cx: &mut Context<Self>) {
        if !self.ext_host.read(cx).has_loaded() {
            return;
        }
        let Some(tabs) = self.pending_ext_tabs.remove(folder).filter(|tabs| !tabs.is_empty()) else {
            return;
        };
        let mut docs = Vec::new();
        for tab in tabs {
            let valid = self
                .ext_host
                .read(cx)
                .view_spec(&tab.ext, &tab.view)
                .is_some_and(|spec| spec.place == ExtPlace::Tab);
            if !valid {
                continue;
            }
            self.ext_host.update(cx, |host, _| {
                host.restore_tab_meta(&tab.ext, &tab.view, &tab.key, tab.title, tab.params);
            });
            docs.push(Doc::ext_view(tab.ext, tab.view, tab.key));
        }
        if !docs.is_empty() {
            self.syncing = true;
            self.code.update(cx, |code, cx| code.restore_docs(folder, docs, cx));
            self.syncing = false;
            self.sync_layout(false, false, cx);
            self.changed(cx);
        }
    }

    /// Side views currently available in the rail, in user order (skipping uninstalled extension views).
    pub fn visible_side_views(&self, cx: &App) -> Vec<SideView> {
        let host = self.ext_host.read(cx);
        let mut out: Vec<SideView> = self
            .side_order
            .iter()
            .filter(|view| match view {
                SideView::Extension(id) => host.view_spec(&id.ext, &id.view).is_some_and(|s| s.place == ExtPlace::Side),
                _ => true,
            })
            .cloned()
            .collect();
        for entry in host.side_views() {
            let view = SideView::Extension(ExtViewId::new(&entry.ext_id, &entry.spec.id));
            if !out.contains(&view) {
                out.push(view);
            }
        }
        out
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.syncing {
            return;
        }
        let prev_active = self.seen_active.clone();
        let prev_connecting = self.connecting.clone();
        let store = self.store.read(cx);
        self.connecting.clone_from(&store.connecting);
        let next = self.tabs.sync(&store.state, self.connecting.is_some());
        if let Some(key) = next {
            self.store.update(cx, |store, cx| store.activate(key, cx));
        }
        let state = &self.store.read(cx).state;
        let (folder, workspaces, working, now_active) =
            (state.workspace.clone(), state.workspaces.clone(), Working::of(state), state.active_key.clone());
        let now_is_draft = now_active.as_deref().and_then(|k| state.session(k)).is_some_and(|s| s.draft);
        let before = std::mem::replace(&mut self.working, working);
        let folder_changed = folder != self.folder;
        let active_changed = !folder_changed
            && now_active != prev_active
            && (prev_active.is_some() || prev_connecting.is_some() || now_is_draft);
        self.seen_active = now_active;

        // Forget layouts and pending docs of removed workspaces.
        for removed in self.known_folders.iter().filter(|f| !workspaces.contains(f)).cloned().collect::<Vec<_>>() {
            self.layouts.remove(&removed);
            self.pending_docs.remove(&removed);
            self.pending_ext_tabs.remove(&removed);
            self.pending_beside_share.remove(&removed);
            self.restoring_docs.remove(&removed);
        }
        self.known_folders = workspaces.clone();

        if folder_changed {
            self.folder = folder.clone();
            recent_folders::record(&workspaces, folder.as_deref(), cx);
            self.syncing = true;
            self.code.update(cx, |code, cx| code.set_folder(folder.clone(), cx));
            self.syncing = false;
            self.history.update(cx, |history, cx| history.set_folder(folder.clone(), cx));
            self.ext_host.update(cx, |host, cx| host.set_folder(folder.clone(), cx));
            self.start_watch(cx);
            if let Some(folder) = folder {
                self.restore_folder_docs(folder.clone(), cx);
                self.restore_folder_ext_tabs(&folder, cx);
            }
            self.fill_panel(cx);
        } else if before.ended(&self.working) {
            self.disk_changed(cx);
        }
        self.sync_layout(folder_changed, active_changed, cx);
        self.changed(cx);
    }

    /// Lazily checks saved file paths for `folder` on disk and reopens the ones that still exist,
    /// without stealing focus or reading files of unselected folders.
    fn restore_folder_docs(&mut self, folder: String, cx: &mut Context<Self>) {
        let Some(paths) = self.pending_docs.remove(&folder).filter(|paths| !paths.is_empty()) else {
            return;
        };
        self.restoring_docs.insert(folder.clone());
        let work = self.code.read(cx).work.clone();
        let stat = work.stat_files(&folder, &paths);
        cx.spawn(async move |this, cx| {
            let times = stat.await.unwrap_or_default();
            let existing: Vec<String> = paths
                .into_iter()
                .zip(times)
                .filter_map(|(path, mtime)| mtime.map(|_| path))
                .collect();
            let _ = this.update(cx, |this, cx| {
                this.restoring_docs.remove(&folder);
                if this.folder.as_deref() != Some(folder.as_str()) {
                    // User switched away before stat finished; keep existing paths for next visit.
                    if !existing.is_empty() {
                        this.pending_docs.insert(folder, existing);
                    }
                    return;
                }
                if !existing.is_empty() {
                    this.syncing = true;
                    this.code.update(cx, |code, cx| code.restore_files(&folder, existing, cx));
                    this.syncing = false;
                }
                this.sync_layout(false, false, cx);
                this.changed(cx);
            });
        })
        .detach();
    }

    /// Reconciles the active folder's [`Layout`] with `Tabs` and `Code`, and derives `Code::front()`
    /// and `Store::active_key` from the layout.
    fn sync_layout(&mut self, folder_changed: bool, active_changed: bool, cx: &mut Context<Self>) {
        if self.syncing {
            return;
        }
        self.syncing = true;

        // 1. Follow any conversation renames across all folder layouts.
        let mut renames = self.tabs.take_renames();
        {
            let store = self.store.read(cx);
            for layout in self.layouts.values() {
                for item in layout.all_items() {
                    if let Item::Chat(key) = item {
                        let current = store.current_key(key);
                        if current != key {
                            renames.push((key.clone(), current.to_owned()));
                        }
                    }
                }
            }
        }
        for (old, new) in renames {
            for layout in self.layouts.values_mut() {
                layout.rename_chat(&old, &new);
            }
        }

        let Some(folder) = self.folder.clone() else {
            self.syncing = false;
            return;
        };

        // 2. Ensure the selected folder has a layout.
        if !self.layouts.contains_key(&folder) {
            let layout = if self.default_beside {
                if self.pane_size.width <= px(0.) {
                    self.pending_beside_share.insert(folder.clone());
                }
                Layout::beside(self.beside_share())
            } else {
                Layout::single()
            };
            self.layouts.insert(folder.clone(), layout);
        }

        // 3. Reconcile open tabs with authoritative `Tabs` and `Code`.
        let chat_keys: Vec<String> = {
            let store = self.store.read(cx);
            let mut keys: Vec<String> = self.tabs.list(&store.state).into_iter().map(|s| s.key.clone()).collect();
            if !store.is_loaded()
                && let Some(layout) = self.layouts.get(&folder)
            {
                // Keep saved conversations in their groups until the chats were read from disk.
                keys.extend(layout.all_items().into_iter().filter_map(|item| match item {
                    Item::Chat(key) if store.state.session(key).is_none() && self.tabs.is_open(&folder, key) => {
                        Some(key.clone())
                    }
                    _ => None,
                }));
            }
            keys
        };
        let mut doc_list: Vec<Doc> = self.code.read(cx).docs().iter().map(|open| open.doc.clone()).collect();
        if self.restoring_docs.contains(&folder)
            && let Some(layout) = self.layouts.get(&folder)
        {
            // Keep saved file items in place while `stat_files` is still checking them.
            for item in layout.all_items() {
                if let Item::Doc(doc) = item
                    && doc.is_file()
                    && !doc_list.contains(doc)
                {
                    doc_list.push(doc.clone());
                }
            }
        }
        if !self.ext_host.read(cx).has_loaded()
            && let Some(layout) = self.layouts.get(&folder)
        {
            // Keep saved extension tab items in their split slots until installed extensions are read.
            for item in layout.all_items() {
                if let Item::Doc(doc) = item
                    && matches!(doc.kind, DocKind::ExtView { .. })
                    && !doc_list.contains(doc)
                {
                    doc_list.push(doc.clone());
                }
            }
        }
        let opened_doc = self.code.update(cx, |code, _| code.take_opened());
        let show_chat_req = self.code.update(cx, |code, _| code.take_show_chat());
        let focus_doc_req = self.code.update(cx, |code, _| code.take_focus());

        let collapsed = self.collapsed();
        let active_chat = self.store.read(cx).state.active_key.clone();
        if let Some(layout) = self.layouts.get_mut(&folder) {
            layout.sync(&chat_keys, &doc_list);
            if let Some(doc) = opened_doc {
                layout.show(&Item::Doc(doc));
                if focus_doc_req {
                    self.focus_request = true;
                }
            } else if focus_doc_req {
                if let Some(id) = layout.last_used(Kind::Doc).or_else(|| layout.last_holding(Kind::Doc)) {
                    let doc = layout
                        .front_of(id)
                        .filter(|item| item.kind() == Kind::Doc)
                        .cloned()
                        .or_else(|| layout.group_items_of_kind(id, Kind::Doc).into_iter().next().cloned());
                    if let Some(doc) = doc {
                        layout.show(&doc);
                        self.focus_request = true;
                    }
                }
            } else if show_chat_req {
                if layout.is_single() || collapsed {
                    let preferred = active_chat
                        .as_ref()
                        .filter(|k| chat_keys.contains(k))
                        .map(|k| Item::Chat(k.clone()))
                        .or_else(|| chat_keys.first().map(|k| Item::Chat(k.clone())));
                    if let Some(item) = preferred {
                        layout.show(&item);
                    }
                }
            } else if !folder_changed
                && active_changed
                && let Some(key) = active_chat.as_ref().filter(|k| chat_keys.contains(k))
            {
                layout.show(&Item::Chat(key.clone()));
                self.focus_request = true;
            }
        }

        self.sync_derived_fronts(cx);
        self.syncing = false;
    }

    /// Updates `Code::front()` and `Store::active_key` from the active folder's layout.
    fn sync_derived_fronts(&mut self, cx: &mut Context<Self>) {
        let collapsed = self.collapsed();
        let (derived_doc, derived_chat) = match self.layout() {
            Some(layout) if collapsed => (
                match layout.active_item() {
                    Some(Item::Doc(doc)) => Some(doc.clone()),
                    _ => None,
                },
                match layout.active_item() {
                    Some(Item::Chat(key)) => Some(key.clone()),
                    _ => None,
                },
            ),
            Some(layout) => (
                layout.last_used(Kind::Doc).and_then(|id| match layout.front_of(id) {
                    Some(Item::Doc(doc)) => Some(doc.clone()),
                    _ => None,
                }),
                layout.last_used(Kind::Chat).and_then(|id| match layout.front_of(id) {
                    Some(Item::Chat(key)) => Some(key.clone()),
                    _ => None,
                }),
            ),
            None => (None, None),
        };
        let prev_syncing = std::mem::replace(&mut self.syncing, true);
        self.code.update(cx, |code, cx| code.set_front(derived_doc, cx));
        if let Some(chat) = derived_chat
            && self.store.read(cx).state.active_key.as_deref() != Some(chat.as_str())
        {
            self.store.update(cx, |store, cx| store.activate(chat, cx));
            self.seen_active = self.store.read(cx).state.active_key.clone();
        }
        self.syncing = prev_syncing;
    }

    fn beside_share(&self) -> f32 {
        let gap = f32::from(GAP);
        let avail = (f32::from(self.pane_size.width) - gap).max(0.0);
        let wanted = f32::from(self.legacy_dock_width);
        if avail > PANE_MIN_W * 2.0 {
            (wanted / avail).clamp(0.1, 0.9)
        } else {
            (wanted / 1220.0).clamp(0.1, 0.9)
        }
    }

    /// Connects the backend's folder commands and starts watching the selected folder.
    pub fn set_work(&mut self, work: Work, cx: &mut Context<Self>) {
        self.code.update(cx, |code, _| code.work = work.clone());
        self.ext_host.update(cx, |host, _| host.set_work(work));
        self.start_watch(cx);
    }

    fn start_watch(&mut self, cx: &mut Context<Self>) {
        self.watch = None;
        let Some(folder) = self.folder.clone() else { return };
        let Some(watch) = self.code.read(cx).work.watch(&folder) else { return };
        let rx = watch.receiver();
        let task = cx.spawn(async move |this, cx| {
            while rx.recv().await.is_some() {
                let keep = this
                    .update(cx, |this, cx| {
                        if this.folder.as_deref() == Some(folder.as_str()) {
                            this.code.update(cx, |code, cx| code.disk_changed(&folder, cx));
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        });
        self.watch = Some((watch, task));
    }

    /// Files of the selected folder may have changed.
    pub fn disk_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = &self.folder {
            self.code.update(cx, |code, cx| code.disk_changed(folder, cx));
        }
    }

    /// The selected folder's split-pane layout, if a folder is open.
    pub fn layout(&self) -> Option<&Layout> {
        self.layouts.get(self.folder.as_ref()?)
    }

    fn layout_mut(&mut self) -> Option<&mut Layout> {
        let folder = self.folder.clone()?;
        self.layouts.get_mut(&folder)
    }

    /// Viewport dimensions and per-group minimums for geometry and fit checks.
    pub fn sizes(&self) -> Sizes {
        Sizes::new(
            f32::from(self.pane_size.width),
            f32::from(self.pane_size.height),
            PANE_MIN_W,
            PANE_MIN_H,
            f32::from(GAP),
        )
    }

    /// Whether the split layout is collapsed into a single card due to narrow window or tight room.
    pub fn collapsed(&self) -> bool {
        let Some(layout) = self.layout() else { return false };
        if layout.is_single() {
            return false;
        }
        if !self.wide {
            return true;
        }
        self.pane_size.width > px(0.) && self.pane_size.height > px(0.) && !layout.fits(self.sizes())
    }

    /// Whether beside mode is on for the current folder (or the default when no folder is open).
    pub fn is_beside(&self) -> bool {
        self.layout().map_or(self.default_beside, Layout::is_beside)
    }

    /// Updates whether the window is wide enough for split layouts.
    pub fn set_wide(&mut self, wide: bool, cx: &mut Context<Self>) {
        if wide != self.wide {
            let was = self.collapsed();
            self.wide = wide;
            if self.collapsed() != was {
                self.sync_derived_fronts(cx);
            }
            cx.notify();
        }
    }

    /// Updates the measured split-pane area size. Notifies only when collapse state or initial beside share changes.
    pub fn set_pane_size(&mut self, next: Size<Pixels>, cx: &mut Context<Self>) {
        if (next.width - self.pane_size.width).abs() < px(0.5) && (next.height - self.pane_size.height).abs() < px(0.5) {
            return;
        }
        let was_collapsed = self.collapsed();
        self.pane_size = next;
        let mut adjusted = false;
        if let Some(folder) = self.folder.clone()
            && self.pending_beside_share.remove(&folder)
            && next.width > px(0.)
        {
            let share = self.beside_share();
            let sizes = self.sizes();
            if let Some(layout) = self.layouts.get_mut(&folder)
                && layout.is_beside()
                && let Some(limits) = layout.divider_drag_info(&SplitPath::root(), 0, sizes)
            {
                let target_left = 1.0 - share;
                adjusted = layout.resize_from(
                    &SplitPath::root(),
                    0,
                    limits,
                    target_left - limits.start_left,
                );
            }
        }
        if self.collapsed() != was_collapsed {
            self.sync_derived_fronts(cx);
            cx.notify();
        } else if adjusted {
            cx.notify();
        }
    }

    /// Conversations currently shown on screen across all visible groups.
    pub fn visible_chats(&self) -> Vec<String> {
        let Some(layout) = self.layout() else { return Vec::new() };
        if self.collapsed() {
            return match layout.active_item() {
                Some(Item::Chat(key)) => vec![key.clone()],
                _ => Vec::new(),
            };
        }
        layout
            .groups()
            .into_iter()
            .filter_map(|g| match &g.front {
                Some(Item::Chat(key)) => Some(key.clone()),
                _ => None,
            })
            .collect()
    }

    /// Documents currently shown on screen across all visible groups.
    pub fn visible_docs(&self) -> Vec<(String, Doc)> {
        let (Some(folder), Some(layout)) = (&self.folder, self.layout()) else { return Vec::new() };
        if self.collapsed() {
            return match layout.active_item() {
                Some(Item::Doc(doc)) => vec![(folder.clone(), doc.clone())],
                _ => Vec::new(),
            };
        }
        layout
            .groups()
            .into_iter()
            .filter_map(|g| match &g.front {
                Some(Item::Doc(doc)) => Some((folder.clone(), doc.clone())),
                _ => None,
            })
            .collect()
    }

    /// Shows and focuses a conversation (the MRU chat group, or switches to a chat in the active group).
    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        self.focus_request = true;
        if let Some(layout) = self.layout_mut() {
            if let Some(id) = layout.last_used(Kind::Chat).or_else(|| layout.last_holding(Kind::Chat)) {
                let item = layout
                    .front_of(id)
                    .filter(|it| it.kind() == Kind::Chat)
                    .cloned()
                    .or_else(|| layout.group_items_of_kind(id, Kind::Chat).into_iter().next().cloned());
                if let Some(item) = item {
                    layout.show(&item);
                } else {
                    layout.activate(id);
                }
            } else if let Some(home) = layout.home(Kind::Chat) {
                layout.activate(home);
            }
        }
        self.sync_derived_fronts(cx);
        self.changed(cx);
    }

    /// Shows and focuses a document (the MRU doc group, or switches to a doc in the active group).
    pub fn focus_doc(&mut self, cx: &mut Context<Self>) {
        if let Some(layout) = self.layout_mut()
            && let Some(id) = layout.last_used(Kind::Doc).or_else(|| layout.last_holding(Kind::Doc))
        {
            let item = layout
                .front_of(id)
                .filter(|it| it.kind() == Kind::Doc)
                .cloned()
                .or_else(|| layout.group_items_of_kind(id, Kind::Doc).into_iter().next().cloned());
            if let Some(item) = item {
                layout.show(&item);
                self.focus_request = true;
                self.sync_derived_fronts(cx);
                self.changed(cx);
            }
        }
    }

    /// Returns whether the active group should receive keyboard focus and clears the request.
    pub fn take_focus_request(&mut self) -> bool {
        std::mem::take(&mut self.focus_request)
    }

    /// Activates `id` without moving keyboard focus (used on capture mouse-down or focus-in).
    pub fn activate_group(&mut self, id: GroupId, cx: &mut Context<Self>) {
        if self.layout().is_none_or(|l| l.active() == id) {
            return;
        }
        if let Some(layout) = self.layout_mut()
            && layout.activate(id)
        {
            self.sync_derived_fronts(cx);
            self.changed(cx);
        }
    }

    /// Shows `item` in its group, activates that group, and requests focus.
    pub fn open_item(&mut self, item: &Item, cx: &mut Context<Self>) {
        match item {
            Item::Chat(key) => self.open(key, cx),
            Item::Doc(doc) => {
                if let Some(layout) = self.layout_mut()
                    && layout.show(item)
                {
                    self.focus_request = true;
                    self.sync_derived_fronts(cx);
                    self.changed(cx);
                } else {
                    self.code.update(cx, |code, cx| code.open(doc.clone(), None, cx));
                }
            }
        }
    }

    /// Whether dropping an existing tab `item` onto `zone` of `target` is valid and fits.
    pub fn can_drop_tab(&self, item: &Item, target: GroupId, zone: Zone) -> bool {
        if self.collapsed() {
            return false;
        }
        let Some(layout) = self.layout() else { return false };
        let sizes = self.sizes();
        if sizes.width <= 0.0 || sizes.height <= 0.0 {
            return false;
        }
        if !self.wide && zone != Zone::Center {
            return false;
        }
        layout.can_drop(item, target, zone, sizes)
    }

    /// Drops an existing tab `item` onto `zone` of `target` and focuses it.
    pub fn drop_tab(&mut self, item: &Item, target: GroupId, zone: Zone, cx: &mut Context<Self>) -> bool {
        if !self.can_drop_tab(item, target, zone) {
            return false;
        }
        if let Some(folder) = &self.folder {
            self.pending_beside_share.remove(folder);
        }
        let changed = self.layout_mut().is_some_and(|l| l.drop_item(item, target, zone));
        if changed {
            self.focus_request = true;
            self.sync_derived_fronts(cx);
            self.changed(cx);
        }
        changed
    }

    /// Whether dragging file `path` from the file tree onto `zone` of `target` is valid and fits.
    pub fn can_open_file_at(&self, path: &str, target: GroupId, zone: Zone) -> bool {
        if self.collapsed() {
            return false;
        }
        let Some(layout) = self.layout() else { return false };
        let sizes = self.sizes();
        if sizes.width <= 0.0 || sizes.height <= 0.0 {
            return false;
        }
        if !self.wide && zone != Zone::Center {
            return false;
        }
        layout.can_open_at(&Item::Doc(Doc::file(path)), target, zone, sizes)
    }

    /// Opens file `path` into `target` at `zone` (splitting if on an edge) and focuses it.
    pub fn open_file_at(&mut self, path: &str, target: GroupId, zone: Zone, cx: &mut Context<Self>) -> bool {
        if !self.can_open_file_at(path, target, zone) {
            return false;
        }
        let doc = Doc::file(path);
        let item = Item::Doc(doc.clone());
        if let Some(folder) = &self.folder {
            self.pending_beside_share.remove(folder);
        }
        self.syncing = true;
        self.code.update(cx, |code, cx| {
            code.open(doc, None, cx);
            code.take_opened();
            code.take_focus();
        });
        self.syncing = false;
        let changed = self.layout_mut().is_some_and(|l| l.open_at(&item, target, zone));
        if changed {
            self.focus_request = true;
            self.sync_derived_fronts(cx);
            self.changed(cx);
        }
        changed
    }

    /// Reorders `item` to `to`'s place (within the same group or across groups).
    pub fn reorder_tab(&mut self, item: &Item, to: &Item, cx: &mut Context<Self>) -> bool {
        let same_group = self
            .layout()
            .is_some_and(|l| l.group_of(item).is_some() && l.group_of(item) == l.group_of(to));
        let collapsed = self.collapsed();
        let moved = if collapsed {
            match (item, to) {
                (Item::Chat(from), Item::Chat(to_key)) => {
                    let store = self.store.read(cx);
                    self.tabs.move_tab(store.current_key(from), store.current_key(to_key), &store.state)
                }
                (Item::Doc(from), Item::Doc(to_doc)) => {
                    self.syncing = true;
                    let ok = self.code.update(cx, |code, cx| code.move_doc(from, to_doc, cx));
                    self.syncing = false;
                    ok
                }
                _ => false,
            }
        } else {
            let ok = self.layout_mut().is_some_and(|l| l.reorder(item, to));
            if ok && same_group {
                match (item, to) {
                    (Item::Chat(from), Item::Chat(to_key)) => {
                        let store = self.store.read(cx);
                        self.tabs.move_tab(store.current_key(from), store.current_key(to_key), &store.state);
                    }
                    (Item::Doc(from), Item::Doc(to_doc)) => {
                        self.syncing = true;
                        self.code.update(cx, |code, cx| {
                            code.move_doc(from, to_doc, cx);
                        });
                        self.syncing = false;
                    }
                    _ => {}
                }
            }
            ok
        };
        if moved {
            if !same_group && !collapsed {
                self.focus_request = true;
            }
            self.sync_derived_fronts(cx);
            self.changed(cx);
        }
        moved
    }

    /// Whether `item` in `group` can be split along `zone` (`Zone::Right` or `Zone::Bottom`).
    pub fn can_split_item(&self, group: GroupId, item: &Item, zone: Zone) -> bool {
        self.can_drop_tab(item, group, zone)
    }

    /// Splits `item` out of `group` into a new group along `zone`.
    pub fn split_item(&mut self, group: GroupId, item: &Item, zone: Zone, cx: &mut Context<Self>) -> bool {
        self.drop_tab(item, group, zone, cx)
    }

    /// Whether the active group's front tab can be split along `zone`.
    pub fn can_split_active(&self, zone: Zone) -> bool {
        let Some(layout) = self.layout() else { return false };
        let Some(item) = layout.active_item() else { return false };
        self.can_split_item(layout.active(), item, zone)
    }

    /// Splits the active group's front tab along `zone`.
    pub fn split_active(&mut self, zone: Zone, cx: &mut Context<Self>) -> bool {
        let Some((group, item)) = self.layout().and_then(|l| Some((l.active(), l.active_item()?.clone()))) else {
            return false;
        };
        self.split_item(group, &item, zone, cx)
    }

    /// Resizes a split divider from its drag-start limits without notifying observers (only Shell redraws).
    pub fn resize_pane(
        &mut self,
        split: &SplitPath,
        divider: usize,
        limits: DragLimits,
        delta_share: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(folder) = &self.folder {
            self.pending_beside_share.remove(folder);
        }
        let changed = self.layout_mut().is_some_and(|l| l.resize_from(split, divider, limits, delta_share));
        if changed {
            self.save(cx);
        }
        changed
    }

    /// Gives every child of `split` an equal share.
    pub fn equalize_split(&mut self, split: &SplitPath, cx: &mut Context<Self>) {
        if let Some(folder) = &self.folder {
            self.pending_beside_share.remove(folder);
        }
        if self.layout_mut().is_some_and(|l| l.equalize(split)) {
            self.changed(cx);
        }
    }

    /// After a change here: redraw and save what differs.
    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.save(cx);
    }

    /// Shows the conversation in its folder's tabs.
    pub fn open(&mut self, key: &str, cx: &mut Context<Self>) {
        let key = self.store.read(cx).current_key(key).to_owned();
        self.tabs.open(&key, &self.store.read(cx).state);
        self.focus_request = true;
        self.syncing = true;
        self.store.update(cx, |store, cx| store.activate(key.clone(), cx));
        self.seen_active = self.store.read(cx).state.active_key.clone();
        self.syncing = false;
        self.sync_layout(false, false, cx);
        if let Some(layout) = self.layout_mut() {
            layout.show(&Item::Chat(key));
        }
        self.sync_derived_fronts(cx);
        self.changed(cx);
    }

    /// Opens the conversation and scrolls to one of its messages, if given.
    pub fn open_at(&mut self, key: &str, item: Option<String>, cx: &mut Context<Self>) {
        self.reveal = item.map(|item| (key.to_owned(), item));
        self.open(key, cx);
    }

    /// The message to scroll to, for the window that has just followed this.
    pub fn take_reveal(&mut self) -> Option<(String, String)> {
        self.reveal.take()
    }

    /// Closes the tab only; the conversation stays and its agent keeps working.
    pub fn close(&mut self, key: &str, cx: &mut Context<Self>) {
        self.close_tabs(key, Close::One, cx);
    }

    /// Closes the tabs `what` selects around `key` in its folder (or within `group` when given).
    pub fn close_group_chats(&mut self, group: Option<GroupId>, key: &str, what: Close, cx: &mut Context<Self>) {
        let key = self.store.read(cx).current_key(key).to_owned();
        let Some(folder) = self.folder.clone() else { return };
        let doomed: HashSet<String> = match group.and_then(|id| self.layout().map(|l| l.group_items_of_kind(id, Kind::Chat))) {
            Some(items) => {
                let keys: Vec<String> = items
                    .into_iter()
                    .filter_map(|item| match item {
                        Item::Chat(k) => Some(k.clone()),
                        _ => None,
                    })
                    .collect();
                let Some(at) = keys.iter().position(|k| *k == key) else { return };
                closing(keys.len(), at, what).into_iter().map(|i| keys[i].clone()).collect()
            }
            None => {
                let Some(next) = self.tabs.close_many(&key, what, &self.store.read(cx).state) else { return };
                if let Some(next) = next {
                    self.syncing = true;
                    self.store.update(cx, |store, cx| store.activate(next, cx));
                    self.seen_active = self.store.read(cx).state.active_key.clone();
                    self.syncing = false;
                }
                self.sync_layout(false, false, cx);
                self.changed(cx);
                return;
            }
        };
        if doomed.is_empty() {
            return;
        }
        let closed_group_front = group
            .and_then(|id| self.layout()?.front_of(id))
            .is_some_and(|f| matches!(f, Item::Chat(k) if doomed.contains(k)));
        let closed_all_except_target = !matches!(what, Close::One | Close::All) && !doomed.contains(&key);
        let Some(next) = self.tabs.close_keys(&folder, &doomed, &self.store.read(cx).state) else { return };
        let chat_keys: Vec<String> = self.tabs.list(&self.store.read(cx).state).into_iter().map(|s| s.key.clone()).collect();
        let doc_list: Vec<Doc> = self.code.read(cx).docs().iter().map(|open| open.doc.clone()).collect();
        if let Some(layout) = self.layout_mut() {
            layout.sync(&chat_keys, &doc_list);
            if closed_all_except_target && closed_group_front && group.is_some_and(|id| layout.group(id).is_some()) {
                layout.show(&Item::Chat(key.clone()));
            }
        }
        if let Some(next) = next
            && self.layout().and_then(|l| l.last_used(Kind::Chat)).is_none()
        {
            self.syncing = true;
            self.store.update(cx, |store, cx| store.activate(next, cx));
            self.seen_active = self.store.read(cx).state.active_key.clone();
            self.syncing = false;
        }
        self.sync_derived_fronts(cx);
        self.changed(cx);
    }

    /// Documents that `what` closes around `doc` within `group` (or the whole folder if `None`).
    pub(crate) fn closing_docs_in(&self, group: Option<GroupId>, doc: &Doc, what: Close, cx: &App) -> Option<(String, Vec<crate::code::OpenDoc>)> {
        let folder = self.folder.clone()?;
        let Some(gid) = group else {
            return self.code.read(cx).closing_docs(doc, what);
        };
        let layout = self.layout()?;
        let docs: Vec<Doc> = layout
            .group_items_of_kind(gid, Kind::Doc)
            .into_iter()
            .filter_map(|item| match item {
                Item::Doc(d) => Some(d.clone()),
                _ => None,
            })
            .collect();
        let at = docs.iter().position(|d| d == doc)?;
        let selected: Vec<Doc> = closing(docs.len(), at, what).into_iter().map(|i| docs[i].clone()).collect();
        let entries = self.code.read(cx).open_entries(&folder, &selected);
        Some((folder, entries))
    }

    /// Closes `docs` in `folder` and preserves `prefer` as the group's front if its front closed.
    pub(crate) fn close_docs_now(
        &mut self,
        folder: &str,
        group: Option<GroupId>,
        docs: &[Doc],
        prefer: Option<&Doc>,
        cx: &mut Context<Self>,
    ) {
        if docs.is_empty() {
            return;
        }
        for doc in docs {
            if let DocKind::ExtView { ext, view, key } = &doc.kind {
                self.ext_host.update(cx, |host, _| host.close_tab(ext, view, key));
            }
        }
        let closed_group_front = group
            .and_then(|id| self.layout()?.front_of(id))
            .is_some_and(|f| matches!(f, Item::Doc(d) if docs.contains(d)));
        self.syncing = true;
        self.code.update(cx, |code, cx| code.close_now_many(folder, docs, prefer, cx));
        self.syncing = false;
        self.sync_layout(false, false, cx);
        if closed_group_front
            && let Some(prefer) = prefer
            && let Some(layout) = self.layout_mut()
            && layout.group_of(&Item::Doc(prefer.clone())) == group
        {
            layout.show(&Item::Doc(prefer.clone()));
            self.sync_derived_fronts(cx);
        }
        self.changed(cx);
    }

    /// Closes the tabs `what` selects around `key` in one step so the window changes once.
    pub fn close_tabs(&mut self, key: &str, what: Close, cx: &mut Context<Self>) {
        self.close_group_chats(None, key, what, cx);
    }

    /// Closes the tabs of the selected folder's task conversations that are over (not working, not
    /// waiting for the user). The conversations stay.
    pub fn close_finished_tasks(&mut self, cx: &mut Context<Self>) {
        let state = &self.store.read(cx).state;
        let Some(folder) = state.workspace.clone() else { return };
        let Some(next) = self.tabs.close_finished_tasks(&folder, state) else { return };
        if let Some(next) = next {
            self.syncing = true;
            self.store.update(cx, |store, cx| store.activate(next, cx));
            self.seen_active = self.store.read(cx).state.active_key.clone();
            self.syncing = false;
        }
        self.sync_layout(false, false, cx);
        self.changed(cx);
    }

    /// Closes the active group's front tab, if any.
    pub fn close_shown(&mut self, cx: &mut Context<Self>) {
        let active = self.layout().and_then(|l| l.active_item().cloned());
        match active {
            Some(Item::Doc(doc)) => self.code.update(cx, |code, cx| code.close(&doc, cx)),
            Some(Item::Chat(key)) => self.close(&key, cx),
            None => {}
        }
    }

    /// Goes back or forward through the conversations shown recently.
    pub fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(key) = self.tabs.step(back, &self.store.read(cx).state) {
            self.open(&key, cx);
        }
    }

    /// Shows or hides the bottom panel with the tab it had last.
    pub fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).state.workspace.is_none() {
            return;
        }
        self.panel_open = !self.panel_open;
        self.fill_panel(cx);
        self.changed(cx);
    }

    /// Shows the panel with this tab.
    pub fn open_panel(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if self.store.read(cx).state.workspace.is_none() || (self.panel_open, self.panel_tab) == (true, tab) {
            return;
        }
        (self.panel_open, self.panel_tab) = (true, tab);
        self.fill_panel(cx);
        self.changed(cx);
    }

    /// Opens a shell if the terminals are shown and the folder has none.
    fn fill_panel(&mut self, cx: &mut Context<Self>) {
        let folder = self.store.read(cx).state.workspace.clone();
        let shown = self.panel_open && self.panel_tab == PanelTab::Terminal;
        if let Some(folder) = folder.filter(|folder| shown && self.terminals.read(cx).tabs(folder).is_empty()) {
            self.terminals.update(cx, |terminals, cx| {
                terminals.add(&folder, TermKind::Shell, cx);
            });
        }
    }

    pub fn new_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.store.read(cx).state.workspace.clone() else { return };
        self.terminals.update(cx, |terminals, cx| {
            terminals.add(&folder, TermKind::Shell, cx);
        });
    }

    /// Saved but not announced: only the window redraws while the panel is resized.
    pub fn set_panel_height(&mut self, height: Pixels, cx: &mut Context<Self>) {
        self.panel_height = height;
        self.save(cx);
    }

    /// Shows the view in the side bar, or hides the bar if it shows it already.
    pub fn show_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        let next = (self.side.as_ref() != Some(&view)).then_some(view);
        self.set_side(next, cx);
    }

    pub fn reveal_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        self.set_side(Some(view), cx);
    }

    /// For the shortcuts: shows the view and gives it the keys, also when it was shown already.
    pub fn go_to_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        self.reveal_side(view.clone(), cx);
        cx.emit(FocusSide(view));
    }

    pub fn toggle_side(&mut self, cx: &mut Context<Self>) {
        let next = if self.side.is_some() { None } else { Some(self.last_side.clone()) };
        self.set_side(next, cx);
    }

    /// Without a folder only the extensions can be shown (and hidden again); otherwise the bar stays as
    /// it was.
    fn set_side(&mut self, side: Option<SideView>, cx: &mut Context<Self>) {
        let extensions = Some(SideView::Extensions);
        let possible = self.folder.is_some() || side == extensions || (side.is_none() && self.side == extensions);
        if side != self.side && possible {
            if let Some(ref view) = side {
                self.last_side = view.clone();
            }
            self.side = side;
            self.changed(cx);
        }
    }

    /// Saved but not announced, like the panel's height.
    pub fn set_side_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        self.side_width = width.clamp(SIDE_MIN, SIDE_MAX);
        self.save(cx);
    }

    /// Moves a side view icon to another icon's place in the left bar.
    pub fn move_side(&mut self, view: SideView, to: SideView, cx: &mut Context<Self>) {
        if !self.side_order.contains(&view) {
            self.side_order.push(view.clone());
        }
        if !self.side_order.contains(&to) {
            self.side_order.push(to.clone());
        }
        if move_side_order(&mut self.side_order, &view, &to) {
            self.changed(cx);
        }
    }

    pub fn toggle_chat_beside(&mut self, cx: &mut Context<Self>) {
        let next = !self.is_beside();
        self.default_beside = next;
        let share = self.beside_share();
        if let Some(folder) = self.folder.clone() {
            self.pending_beside_share.remove(&folder);
            if let Some(layout) = self.layouts.get_mut(&folder) {
                layout.set_beside(next, share);
            }
        }
        self.sync_derived_fronts(cx);
        self.changed(cx);
    }

    /// Shows the panel with a new tab that runs the login.
    pub fn login(&mut self, login: LoginRequest, title: String, cx: &mut Context<Self>) {
        let Some(folder) = self.store.read(cx).state.workspace.clone() else { return };
        (self.panel_open, self.panel_tab) = (true, PanelTab::Terminal);
        self.terminals.update(cx, |terminals, cx| {
            terminals.add(&folder, TermKind::Login(login), cx).update(cx, |tab, _| tab.title = Some(title));
        });
        self.changed(cx);
    }

    /// Closes the login tab and tries again in its folder. Does nothing if the tab is closed already.
    pub fn finish_login(&mut self, tab: &Entity<Terminal>, cx: &mut Context<Self>) {
        let Some(login) = tab.read(cx).login().cloned() else { return };
        let folder = tab.read(cx).cwd.clone();
        if self.terminals.update(cx, |terminals, cx| terminals.close_tab(tab, cx)) {
            if self.store.read(cx).state.workspace.as_ref() != Some(&folder) {
                self.select_folder(folder, cx);
            }
            self.retry(login.agent_id, login.profile_id, cx);
        }
    }

    /// Starts a new conversation with the agent and account whose login was asked for.
    pub fn retry(&mut self, agent_id: String, profile_id: String, cx: &mut Context<Self>) {
        self.show_chat(cx);
        self.store.update(cx, |store, cx| {
            store.dismiss_auth(cx);
            store.new_chat_with(Some(agent_id), Launch::from([("profile".to_owned(), profile_id)]), cx);
        });
    }

    /// Without a folder there is nowhere to start a conversation, so that is asked first.
    pub fn new_chat(&mut self, agent_id: Option<String>, cx: &mut Context<Self>) {
        if self.store.read(cx).state.workspace.is_none() {
            return self.pick_folder(cx);
        }
        self.show_chat(cx);
        self.store.update(cx, |store, cx| store.new_chat(agent_id, cx));
    }

    /// Deletes the conversation and, for a lead, its task conversations. The user has already agreed.
    pub fn delete(&mut self, key: &str, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.delete_chat(key.to_owned(), cx);
            let tasks = store.state.sessions.iter().filter(|s| parent_key(s) == Some(key));
            for task in tasks.map(|s| s.key.clone()).collect::<Vec<_>>() {
                store.delete_chat(task, cx);
            }
        });
    }

    pub fn select_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.select_workspace(path, cx));
    }

    pub fn open_recent_folder(&mut self, path: String, cx: &mut Context<Self>) {
        let existing =
            self.store.read(cx).state.workspaces.iter().find(|workspace| recent_folders::same_folder(workspace, &path)).cloned();
        if let Some(existing) = existing {
            return self.select_folder(existing, cx);
        }
        let check = path.clone();
        cx.spawn(async move |this, cx| {
            let exists = cx.background_spawn(async move { std::path::Path::new(&check).is_dir() }).await;
            let _ = this.update(cx, |this, cx| {
                if !exists {
                    recent_folders::remove(&path, cx);
                    cx.emit(Problem(format!("폴더를 찾을 수 없어요: {path}")));
                    return;
                }
                let existing = this
                    .store
                    .read(cx)
                    .state
                    .workspaces
                    .iter()
                    .find(|workspace| recent_folders::same_folder(workspace, &path))
                    .cloned();
                match existing {
                    Some(existing) => this.select_folder(existing, cx),
                    None => this.store.update(cx, |store, cx| store.open_workspace(path, cx)),
                }
            });
        })
        .detach();
    }

    pub fn clear_recent_folders(&mut self, cx: &mut Context<Self>) {
        recent_folders::clear(cx);
    }

    pub fn remove_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.terminals.update(cx, |terminals, cx| terminals.close_folder(&path, cx));
        self.code.update(cx, |code, cx| code.forget(&path, cx));
        self.store.update(cx, |store, cx| store.remove_workspace(path, cx));
    }

    pub fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("폴더 열기".into()),
        });
        cx.spawn(async move |this, cx| {
            let paths = match picked.await {
                Ok(Ok(paths)) => paths.unwrap_or_default(),
                Ok(Err(error)) => {
                    let problem = Problem(format!("폴더 선택 창을 열 수 없어요: {error}"));
                    let _ = this.update(cx, |_, cx| cx.emit(problem));
                    return;
                }
                Err(_) => return,
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    match path.into_os_string().into_string() {
                        Ok(path) => this.store.update(cx, |store, cx| store.open_workspace(path, cx)),
                        Err(_) => cx.emit(Problem("폴더 이름에 읽을 수 없는 글자가 있어서 열 수 없어요.".into())),
                    }
                }
            });
        })
        .detach();
    }

    /// Opens the folder of an extension that was just made: its script, and in front of it the page of
    /// the extension if it could be loaded.
    pub fn open_new_extension(&mut self, folder: String, id: Option<&str>, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| store.open_workspace(folder, cx));
        // The store's event comes only later, and the documents belong to the new folder.
        self.sync(cx);
        self.code.update(cx, |code, cx| code.open(Doc::file(MAIN), None, cx));
        if let Some(id) = id {
            self.open_extension_page(id, cx);
        }
    }

    /// Shows the page of an extension; without a folder there is no place for it.
    pub fn open_extension_page(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        self.code.update(cx, |code, cx| {
            let possible = code.folder().is_some();
            code.open(Doc::extension(id), None, cx);
            possible
        })
    }

    pub fn window_moved(&mut self, bounds: WindowBounds, cx: &mut Context<Self>) {
        self.window = Some(bounds);
        self.save(cx);
    }

    fn is_default_layout(&self, layout: &Layout) -> bool {
        if !self.default_beside {
            return layout.is_single() && !layout.is_beside();
        }
        if !layout.is_beside() {
            return false;
        }
        let Node::Split { axis: crate::panes::Axis::Row, children } = layout.root() else {
            return false;
        };
        if children.len() != 2 {
            return false;
        }
        matches!((&children[0].1, &children[1].1), (Node::Group(_), Node::Group(_)))
            && (children[1].0 - self.beside_share()).abs() < 0.01
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let state = &self.store.read(cx).state;
        let (tabs, last_shown) = self.tabs.to_save(state);
        let code = self.code.read(cx);
        let ext_host = self.ext_host.read(cx);
        let mut docs: BTreeMap<String, Vec<String>> = self.pending_docs.clone();
        let mut ext_tabs: BTreeMap<String, Vec<SavedExtTab>> = self.pending_ext_tabs.clone();
        for folder in &state.workspaces {
            if !self.pending_docs.contains_key(folder) && !self.restoring_docs.contains(folder) {
                let files = code.folder_files(folder);
                if files.is_empty() {
                    docs.remove(folder);
                } else {
                    docs.insert(folder.clone(), files);
                }
            }
            if !self.pending_ext_tabs.contains_key(folder) {
                let open_ext: Vec<SavedExtTab> = code
                    .folder_ext_views(folder)
                    .into_iter()
                    .filter_map(|(ext, view, key)| {
                        let (title, params) = ext_host.tab_saved_meta(&ext, &view, &key)?;
                        Some(SavedExtTab { ext, view, key, title, params })
                    })
                    .collect();
                if open_ext.is_empty() {
                    ext_tabs.remove(folder);
                } else {
                    ext_tabs.insert(folder.clone(), open_ext);
                }
            }
        }
        let layouts: BTreeMap<String, Layout> = self
            .layouts
            .iter()
            .filter(|(_, layout)| !self.is_default_layout(layout))
            .map(|(folder, layout)| (folder.clone(), layout.clone()))
            .collect();
        let panel_height = Some(self.panel_height).filter(|height| *height != DEFAULT_HEIGHT);
        let saved = Saved {
            tabs,
            last_shown,
            docs,
            ext_tabs,
            layouts,
            window: self.window,
            panel_open: self.panel_open,
            panel_tab: self.panel_tab,
            panel_height,
            side: self.side.clone(),
            last_side: self.last_side.clone(),
            side_width: Some(self.side_width).filter(|width| *width != SIDE_WIDTH),
            side_order: self.side_order.clone(),
            chat_beside: self.default_beside,
            dock_width: None,
        };
        let value = saved.to_json();
        if value == self.to_save {
            return;
        }
        self.to_save = value;
        self.version += 1;
        let Some(writer) = self.writer.clone().filter(|_| !self.saving) else { return };
        self.saving = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(SAVE_DELAY).await;
                let Ok((version, value)) = this.update(cx, |this, _| (this.version, this.to_save.clone())) else { return };
                let writer = writer.clone();
                cx.background_spawn(async move { writer.write(version, &value) }).await;
                let done = this.update(cx, |this, _| {
                    this.saving = this.version != version;
                    !this.saving
                });
                if done.unwrap_or(true) {
                    return;
                }
            }
        })
        .detach();
    }

    /// What `shell.json` should say.
    #[cfg(test)]
    pub fn saved(&self) -> &Value {
        &self.to_save
    }

    /// Saves everything and stops the agents and terminals: when the app quits, or before an
    /// installer replaces it. `shell.json` is written once the future has ended.
    pub fn shutdown(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        self.watch = None;
        self.ext_host.update(cx, |host, cx| host.stop_all(cx));
        let saved = self.flush(cx);
        let history_saved = self.history.update(cx, |history, cx| history.flush(cx));
        self.store.update(cx, |store, _| store.shutdown());
        async move {
            saved.await;
            history_saved.await;
        }
    }

    /// Writes changes that are still waiting.
    fn flush(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
        let pending = self.writer.clone().filter(|_| self.saving).map(|writer| {
            let (version, value) = (self.version, self.to_save.clone());
            cx.background_spawn(async move { writer.write(version, &value) })
        });
        async move {
            if let Some(pending) = pending {
                pending.await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::CodeEvent;
    use baton_bridge::{FolderWatch, WatchTrigger};
    use baton_model::Action;
    use gpui::TestAppContext;
    use std::{cell::RefCell, collections::HashMap, prelude::v1::test, rc::Rc, sync::Mutex};

    #[test]
    fn move_side_order_shifts_views_down_and_up_and_ignores_same_target() {
        let mut order = SideView::ALL.to_vec();
        assert!(!move_side_order(&mut order, &SideView::Files, &SideView::Files));
        assert_eq!(order, SideView::ALL.to_vec());

        assert!(move_side_order(&mut order, &SideView::Files, &SideView::Git));
        assert_eq!(order, vec![SideView::Search, SideView::Git, SideView::Files, SideView::History, SideView::Extensions]);

        assert!(move_side_order(&mut order, &SideView::History, &SideView::Search));
        assert_eq!(order, vec![SideView::History, SideView::Search, SideView::Git, SideView::Files, SideView::Extensions]);

        assert!(move_side_order(&mut order, &SideView::Git, &SideView::Files));
        assert_eq!(order, vec![SideView::History, SideView::Search, SideView::Files, SideView::Git, SideView::Extensions]);

        assert!(move_side_order(&mut order, &SideView::Files, &SideView::Search));
        assert_eq!(order, vec![SideView::History, SideView::Files, SideView::Search, SideView::Git, SideView::Extensions]);
    }

    #[gpui::test]
    fn folder_watch_signals_only_selected_folder_and_stops_when_left(cx: &mut TestAppContext) {
        let mut state = AppState::default();
        state.workspaces = vec!["/fake-a".into(), "/fake-b".into()];
        state.workspace = Some("/fake-a".into());
        let store = cx.new(|_| Store::offline(state));
        let frame = cx.new(|cx| Frame::new(store.clone(), Saved::default(), None, cx));

        let events = Rc::new(RefCell::new(Vec::<String>::new()));
        let code = frame.read_with(cx, |frame, _| frame.code.clone());
        let events_sub = events.clone();
        let _sub = cx.update(|cx| {
            cx.subscribe(&code, move |_, event: &CodeEvent, _| {
                if let CodeEvent::DiskChanged { folder } = event {
                    events_sub.borrow_mut().push(folder.clone());
                }
            })
        });

        let triggers = std::sync::Arc::new(Mutex::new(HashMap::<String, WatchTrigger>::new()));
        let factory_triggers = triggers.clone();
        let work = Work::with_watch(move |folder| {
            let (tx, watch) = FolderWatch::channel();
            factory_triggers.lock().unwrap().insert(folder.to_owned(), tx);
            Some(watch)
        });
        frame.update(cx, |frame, cx| frame.set_work(work, cx));
        cx.run_until_parked();

        // Signal on selected folder emits DiskChanged for it.
        let tx_a = triggers.lock().unwrap().get("/fake-a").cloned().expect("watch for /fake-a");
        assert!(tx_a.signal());
        cx.run_until_parked();
        assert_eq!(*events.borrow(), vec!["/fake-a"]);

        // Queue a signal for /fake-a while leaving for /fake-b: /fake-a is dropped and ignored.
        assert!(tx_a.signal());
        store.update(cx, |store, cx| {
            let changes = store.state.apply(Action::WorkspaceSelect { path: "/fake-b".into() });
            cx.emit(StoreEvent::Changed(changes));
        });
        cx.run_until_parked();
        assert!(tx_a.is_closed(), "leaving /fake-a must drop its watch");
        assert_eq!(*events.borrow(), vec!["/fake-a"]);

        // New folder /fake-b receives signals.
        let tx_b = triggers.lock().unwrap().get("/fake-b").cloned().expect("watch for /fake-b");
        assert!(tx_b.signal());
        cx.run_until_parked();
        assert_eq!(*events.borrow(), vec!["/fake-a", "/fake-b"]);

        // Shutdown drops the watch task.
        drop(frame.update(cx, Frame::shutdown));
        assert!(tx_b.is_closed(), "shutdown must drop the active watch");
    }
}
