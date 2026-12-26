//! What the parts of the window share: the open tabs, their saving, and the actions on them.
//!
//! [`Frame`] listens to the store, skips streamed text, and notifies its observers (title bar, left
//! bar, tab strip, content) after anything else. Each of those compares what it would draw with
//! what it drew last and redraws only when that differs.

use std::{
    collections::{BTreeMap, HashSet},
    time::Duration,
};

use baton_bridge::{Admin, LoginRequest};
use baton_model::{AppState, Changes, Launch, MergeState};
use gpui::{AppContext as _, Context, Entity, EventEmitter, PathPromptOptions, Pixels, Subscription, WindowBounds, px};
use serde_json::Value;

use crate::{
    code::Code,
    history::History,
    import_offer::ImportOffer,
    recent_folders,
    shell_saved::{Saved, Writer},
    shell_tabs::{Tabs, home, parent_key},
    store::{Store, StoreEvent},
    terminal_panel::{Close, DEFAULT_HEIGHT},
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
/// In a narrower window the conversation is only shown in its tab.
pub const DOCK_WINDOW: Pixels = px(1100.);

/// What the side bar shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SideView {
    #[default]
    Files,
    Search,
    Git,
    History,
}

impl SideView {
    pub const ALL: [Self; 4] = [Self::Files, Self::Search, Self::Git, Self::History];

    /// Its name in `shell.json`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Files => "files",
            Self::Search => "search",
            Self::Git => "git",
            Self::History => "history",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|view| view.id() == id)
    }
}

/// Moves `view` to `to`'s place in `order`, shifting the views between them.
pub(crate) fn move_side_order(order: &mut [SideView; 4], view: SideView, to: SideView) -> bool {
    if view == to {
        return false;
    }
    let (Some(from), Some(to)) = (order.iter().position(|v| *v == view), order.iter().position(|v| *v == to)) else {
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
}

impl PanelTab {
    pub const ALL: [Self; 3] = [Self::Terminal, Self::Activity, Self::Logs];

    /// Its name in `shell.json`.
    pub fn id(self) -> &'static str {
        match self {
            Self::Terminal => "terminal",
            Self::Activity => "activity",
            Self::Logs => "logs",
        }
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
    /// The order of the side view icons in the left bar.
    pub side_order: [SideView; 4],
    /// Whether the conversation is shown beside a document, if the window is wide enough.
    pub chat_beside: bool,
    /// Whether the window is at least [`DOCK_WINDOW`] wide.
    wide: bool,
    /// Whether the shell should move focus to the conversation on the next refresh.
    focus_chat: bool,
    /// The width the user gave it there; less is shown in a narrow window.
    pub dock_width: Pixels,
    /// A message to scroll to, once the window shows its conversation: the conversation's key and the item's id.
    reveal: Option<(String, String)>,
    /// Whether the question about unsaved files is on screen.
    pub asking: bool,
    /// The selected folder, to notice a change.
    folder: Option<String>,
    working: Working,
    connecting: Option<String>,
    window: Option<WindowBounds>,
    /// `None` in tests and in the demo: nothing is saved.
    writer: Option<Writer>,
    /// The content `shell.json` should have, and how many times that has changed.
    to_save: Value,
    version: u64,
    saving: bool,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<Problem> for Frame {}

/// The keys go to this view of the side bar.
pub struct FocusSide(pub SideView);

impl EventEmitter<FocusSide> for Frame {}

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
        let subscriptions = [
            cx.observe(&code, |this, _, cx| this.changed(cx)),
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
        ];
        let to_save = saved.to_json();
        let mut this = Self {
            import_offer: cx.new(|cx| ImportOffer::new(store.clone(), cx)),
            store,
            tabs: Tabs::new(saved.tabs, saved.last_shown),
            terminals: cx.new(|_| Terminals::default()),
            code,
            history,
            updates: cx.new(|_| Updates::default()),
            admin: None,
            panel_open: saved.panel_open,
            panel_tab: saved.panel_tab,
            panel_height: saved.panel_height.unwrap_or(DEFAULT_HEIGHT),
            side: saved.side,
            last_side: saved.last_side,
            side_width: saved.side_width.unwrap_or(SIDE_WIDTH),
            side_order: saved.side_order,
            chat_beside: saved.chat_beside,
            wide: false,
            focus_chat: false,
            dock_width: saved.dock_width.unwrap_or(DOCK_WIDTH),
            reveal: None,
            asking: false,
            folder: None,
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

    fn sync(&mut self, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        self.connecting.clone_from(&store.connecting);
        let next = self.tabs.sync(&store.state, self.connecting.is_some());
        if let Some(key) = next {
            self.store.update(cx, |store, cx| store.activate(key, cx));
        }
        let state = &self.store.read(cx).state;
        let (folder, workspaces, working) = (state.workspace.clone(), state.workspaces.clone(), Working::of(state));
        let before = std::mem::replace(&mut self.working, working);
        if folder != self.folder {
            self.folder = folder.clone();
            recent_folders::record(&workspaces, folder.as_deref(), cx);
            self.code.update(cx, |code, cx| code.set_folder(folder.clone(), cx));
            self.history.update(cx, |history, cx| history.set_folder(folder, cx));
            if self.is_split() {
                self.code.update(cx, Code::show_doc);
            }
            self.fill_panel(cx);
        } else if before.ended(&self.working) {
            self.disk_changed(cx);
        }
        self.changed(cx);
    }

    /// Files of the selected folder may have changed.
    pub fn disk_changed(&mut self, cx: &mut Context<Self>) {
        if let Some(folder) = &self.folder {
            self.code.update(cx, |code, cx| code.disk_changed(folder, cx));
        }
    }

    /// Shows the conversation instead of a document, or focuses it in the right card when split.
    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        self.focus_chat = true;
        if self.is_split() {
            cx.notify();
        } else {
            self.code.update(cx, Code::show_chat);
        }
    }

    /// Returns whether the conversation should receive keyboard focus and clears the request.
    pub fn take_focus_chat(&mut self) -> bool {
        std::mem::take(&mut self.focus_chat)
    }

    /// After a change here: redraw and save what differs.
    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.save(cx);
    }

    /// Shows the conversation in its folder's tabs.
    pub fn open(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tabs.open(key, &self.store.read(cx).state);
        self.show_chat(cx);
        self.store.update(cx, |store, cx| store.activate(key.to_owned(), cx));
        self.sync(cx);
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

    /// Whether conversations live in the right card and documents in the middle card.
    pub fn is_split(&self) -> bool {
        self.chat_beside && self.wide && self.folder.is_some()
    }

    /// Updates whether the window is wide enough for split mode.
    pub fn set_wide(&mut self, wide: bool, cx: &mut Context<Self>) {
        if wide != self.wide {
            self.wide = wide;
            if self.is_split() {
                self.code.update(cx, Code::show_doc);
            }
            cx.notify();
        }
    }

    /// Closes the tab only; the conversation stays and its agent keeps working.
    pub fn close(&mut self, key: &str, cx: &mut Context<Self>) {
        self.close_tabs(key, Close::One, cx);
    }

    /// Closes the tabs `what` selects around `key` in one step so the window changes once.
    pub fn close_tabs(&mut self, key: &str, what: Close, cx: &mut Context<Self>) {
        let key = self.store.read(cx).current_key(key).to_owned();
        let Some(next) = self.tabs.close_many(&key, what, &self.store.read(cx).state) else { return };
        if let Some(next) = next {
            self.store.update(cx, |store, cx| store.activate(next, cx));
        }
        self.changed(cx);
    }

    /// Moves a conversation tab to another tab's place in the same folder.
    pub fn move_tab(&mut self, key: &str, to_key: &str, cx: &mut Context<Self>) {
        let moved = {
            let store = self.store.read(cx);
            self.tabs.move_tab(store.current_key(key), store.current_key(to_key), &store.state)
        };
        if moved {
            self.changed(cx);
        }
    }

    /// Closes the tabs of the selected folder's task conversations that are over (not working, not
    /// waiting for the user). The conversations stay.
    pub fn close_finished_tasks(&mut self, cx: &mut Context<Self>) {
        let state = &self.store.read(cx).state;
        let Some(folder) = state.workspace.clone() else { return };
        let Some(next) = self.tabs.close_finished_tasks(&folder, state) else { return };
        if let Some(next) = next {
            self.store.update(cx, |store, cx| store.activate(next, cx));
        }
        self.changed(cx);
    }

    /// Closes the conversation when `in_dock`, else the document in front (or the conversation when not split).
    pub fn close_shown(&mut self, in_dock: bool, cx: &mut Context<Self>) {
        if in_dock {
            if let Some(key) = self.tabs.shown(&self.store.read(cx).state).map(str::to_owned) {
                self.close(&key, cx);
            }
            return;
        }
        if let Some(doc) = self.code.read(cx).front().cloned() {
            self.code.update(cx, |code, cx| code.close(&doc, cx));
        } else if !self.is_split()
            && let Some(key) = self.tabs.shown(&self.store.read(cx).state).map(str::to_owned)
        {
            self.close(&key, cx);
        }
    }

    /// Goes back or forward through the conversations shown recently.
    pub fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(key) = self.tabs.step(back, &self.store.read(cx).state) {
            self.show_chat(cx);
            self.store.update(cx, |store, cx| store.activate(key, cx));
            self.changed(cx);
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
                terminals.add(&folder, None, cx);
            });
        }
    }

    pub fn new_terminal(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.store.read(cx).state.workspace.clone() else { return };
        self.terminals.update(cx, |terminals, cx| {
            terminals.add(&folder, None, cx);
        });
    }

    /// Saved but not announced: only the window redraws while the panel is resized.
    pub fn set_panel_height(&mut self, height: Pixels, cx: &mut Context<Self>) {
        self.panel_height = height;
        self.save(cx);
    }

    /// Shows the view in the side bar, or hides the bar if it shows it already.
    pub fn show_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        self.set_side((self.side != Some(view)).then_some(view), cx);
    }

    pub fn reveal_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        self.set_side(Some(view), cx);
    }

    /// For the shortcuts: shows the view and gives it the keys, also when it was shown already.
    pub fn go_to_side(&mut self, view: SideView, cx: &mut Context<Self>) {
        self.reveal_side(view, cx);
        cx.emit(FocusSide(view));
    }

    pub fn toggle_side(&mut self, cx: &mut Context<Self>) {
        self.set_side(if self.side.is_some() { None } else { Some(self.last_side) }, cx);
    }

    /// Without a folder there is nothing to show, and the bar stays as it was.
    fn set_side(&mut self, side: Option<SideView>, cx: &mut Context<Self>) {
        if side != self.side && self.folder.is_some() {
            self.last_side = side.unwrap_or(self.last_side);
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
        if move_side_order(&mut self.side_order, view, to) {
            self.changed(cx);
        }
    }

    pub fn toggle_chat_beside(&mut self, cx: &mut Context<Self>) {
        self.chat_beside = !self.chat_beside;
        if self.is_split() {
            self.code.update(cx, Code::show_doc);
        }
        self.changed(cx);
    }

    /// Saved but not announced, like the panel's height.
    pub fn set_dock_width(&mut self, width: Pixels, cx: &mut Context<Self>) {
        self.dock_width = width.clamp(DOCK_MIN, DOCK_MAX);
        self.save(cx);
    }

    /// Shows the panel with a new tab that runs the login.
    pub fn login(&mut self, login: LoginRequest, title: String, cx: &mut Context<Self>) {
        let Some(folder) = self.store.read(cx).state.workspace.clone() else { return };
        (self.panel_open, self.panel_tab) = (true, PanelTab::Terminal);
        self.terminals.update(cx, |terminals, cx| {
            terminals.add(&folder, Some(login), cx).update(cx, |tab, _| tab.title = Some(title));
        });
        self.changed(cx);
    }

    /// Closes the login tab and tries again in its folder. Does nothing if the tab is closed already.
    pub fn finish_login(&mut self, tab: &Entity<Terminal>, cx: &mut Context<Self>) {
        let Some(login) = tab.read(cx).login.clone() else { return };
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

    pub fn window_moved(&mut self, bounds: WindowBounds, cx: &mut Context<Self>) {
        self.window = Some(bounds);
        self.save(cx);
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let (tabs, last_shown) = self.tabs.to_save(&self.store.read(cx).state);
        let panel_height = Some(self.panel_height).filter(|height| *height != DEFAULT_HEIGHT);
        let saved = Saved {
            tabs,
            last_shown,
            window: self.window,
            panel_open: self.panel_open,
            panel_tab: self.panel_tab,
            panel_height,
            side: self.side,
            last_side: self.last_side,
            side_width: Some(self.side_width).filter(|width| *width != SIDE_WIDTH),
            side_order: self.side_order,
            chat_beside: self.chat_beside,
            dock_width: Some(self.dock_width).filter(|width| *width != DOCK_WIDTH),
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

    #[test]
    fn move_side_order_shifts_views_down_and_up_and_ignores_same_target() {
        let mut order = SideView::ALL;
        assert!(!move_side_order(&mut order, SideView::Files, SideView::Files));
        assert_eq!(order, SideView::ALL);

        assert!(move_side_order(&mut order, SideView::Files, SideView::Git));
        assert_eq!(order, [SideView::Search, SideView::Git, SideView::Files, SideView::History]);

        assert!(move_side_order(&mut order, SideView::History, SideView::Search));
        assert_eq!(order, [SideView::History, SideView::Search, SideView::Git, SideView::Files]);

        assert!(move_side_order(&mut order, SideView::Git, SideView::Files));
        assert_eq!(order, [SideView::History, SideView::Search, SideView::Files, SideView::Git]);

        assert!(move_side_order(&mut order, SideView::Files, SideView::Search));
        assert_eq!(order, [SideView::History, SideView::Files, SideView::Search, SideView::Git]);
    }
}
