//! What the parts of the window share: the open tabs, their saving, and the actions on them.
//!
//! [`Frame`] listens to the store, skips streamed text, and notifies its observers (title bar, left
//! bar, tab strip, content) after anything else. Each of those compares what it would draw with
//! what it drew last and redraws only when that differs.

use std::time::Duration;

use baton_bridge::LoginRequest;
use baton_model::{Changes, Launch};
use gpui::{AppContext as _, Context, Entity, EventEmitter, PathPromptOptions, Pixels, Subscription, WindowBounds};
use serde_json::Value;

use crate::{
    shell_saved::{Saved, Writer},
    shell_tabs::{Tabs, parent_key},
    store::{Store, StoreEvent},
    terminal_panel::DEFAULT_HEIGHT,
    terminals::{Terminal, Terminals},
};

const SAVE_DELAY: Duration = Duration::from_millis(500);

/// Something went wrong that the user should read.
pub struct Problem(pub String);

pub struct Frame {
    pub store: Entity<Store>,
    pub tabs: Tabs,
    pub terminals: Entity<Terminals>,
    /// Whether the bottom panel with the terminals is shown.
    pub panel_open: bool,
    /// The height the user gave it; less is shown in a low window.
    pub panel_height: Pixels,
    /// The selected folder, to notice a change.
    folder: Option<String>,
    connecting: Option<String>,
    window: Option<WindowBounds>,
    /// `None` in tests and in the demo: nothing is saved.
    writer: Option<Writer>,
    /// The content `shell.json` should have, and how many times that has changed.
    to_save: Value,
    version: u64,
    saving: bool,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<Problem> for Frame {}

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
        let subscriptions = [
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
            store,
            tabs: Tabs::new(saved.tabs, saved.last_shown),
            terminals: cx.new(|_| Terminals::default()),
            panel_open: saved.panel_open,
            panel_height: saved.panel_height.unwrap_or(DEFAULT_HEIGHT),
            folder: None,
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
        let folder = self.store.read(cx).state.workspace.clone();
        if folder != self.folder {
            self.folder = folder;
            self.fill_panel(cx);
        }
        self.changed(cx);
    }

    /// After a change here: redraw and save what differs.
    fn changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        self.save(cx);
    }

    /// Shows the conversation in its folder's tabs.
    pub fn open(&mut self, key: &str, cx: &mut Context<Self>) {
        self.tabs.open(key, &self.store.read(cx).state);
        self.store.update(cx, |store, cx| store.activate(key.to_owned(), cx));
        self.sync(cx);
    }

    /// Closes the tab only; the conversation stays and its agent keeps working.
    pub fn close(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(next) = self.tabs.close(key, &self.store.read(cx).state) {
            self.store.update(cx, |store, cx| store.activate(next, cx));
        }
        self.changed(cx);
    }

    pub fn close_shown(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.tabs.shown(&self.store.read(cx).state).map(str::to_owned) {
            self.close(&key, cx);
        }
    }

    /// Goes back or forward through the conversations shown recently.
    pub fn step(&mut self, back: bool, cx: &mut Context<Self>) {
        if let Some(key) = self.tabs.step(back, &self.store.read(cx).state) {
            self.store.update(cx, |store, cx| store.activate(key, cx));
            self.changed(cx);
        }
    }

    /// Shows or hides the terminals.
    pub fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).state.workspace.is_none() {
            return;
        }
        self.panel_open = !self.panel_open;
        self.fill_panel(cx);
        self.changed(cx);
    }

    /// Opens a shell if the panel is shown and the folder has no terminal.
    fn fill_panel(&mut self, cx: &mut Context<Self>) {
        let folder = self.store.read(cx).state.workspace.clone();
        if let Some(folder) = folder.filter(|folder| self.panel_open && self.terminals.read(cx).tabs(folder).is_empty()) {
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

    /// Shows the panel with a new tab that runs the login.
    pub fn login(&mut self, login: LoginRequest, title: String, cx: &mut Context<Self>) {
        let Some(folder) = self.store.read(cx).state.workspace.clone() else { return };
        self.panel_open = true;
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

    pub fn remove_folder(&mut self, path: String, cx: &mut Context<Self>) {
        self.terminals.update(cx, |terminals, cx| terminals.close_folder(&path, cx));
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
        let saved = Saved { tabs, last_shown, window: self.window, panel_open: self.panel_open, panel_height };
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

    /// Writes changes that are still waiting. Called when the app quits.
    pub fn flush(&mut self, cx: &mut Context<Self>) -> impl Future<Output = ()> + use<> {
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
