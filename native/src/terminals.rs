//! The open terminals: for each folder a list of tabs, each a [`Terminal`] with its own emulator.
//!
//! [`Terminals`] is notified when a tab list or a tab's label, status or selection changes; a
//! [`Terminal`] when there is something new to draw. Output never touches the conversations' store.

use std::{collections::HashMap, rc::Rc, time::Duration};

use baton_bridge::{LoginRequest, RunRequest, TermEvent, TermKind, TerminalBackend};
use baton_term::{Emulator, Request};
use gpui::{App, AppContext as _, ClipboardItem, Context, Entity, EntityId, EventEmitter, WeakEntity};

use crate::store_api::Reply;

const BATCH_PAUSE: Duration = Duration::from_millis(1);

/// What the terminals need from the backend, so tests can stand in for the shells.
pub trait TermApi {
    fn open(&self, id: &str, cwd: &str, kind: TermKind, cols: u16, rows: u16) -> Reply<Result<(), String>>;
    fn write(&self, id: &str, data: String);
    fn resize(&self, id: &str, cols: u16, rows: u16);
    fn close(&self, id: &str);
}

impl TermApi for TerminalBackend {
    fn open(&self, id: &str, cwd: &str, kind: TermKind, cols: u16, rows: u16) -> Reply<Result<(), String>> {
        Box::pin(TerminalBackend::open(self, id.to_owned(), cwd.to_owned(), kind, cols, rows))
    }

    fn write(&self, id: &str, data: String) {
        // Fails only when the shell has just ended, which its exit event reports.
        let _ = TerminalBackend::write(self, id, data);
    }

    fn resize(&self, id: &str, cols: u16, rows: u16) {
        let _ = TerminalBackend::resize(self, id, cols, rows);
    }

    fn close(&self, id: &str) {
        // The work goes on without the reply.
        drop(TerminalBackend::close(self, id.to_owned()));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// Starts once the view knows how many columns and rows there are.
    Idle,
    Starting,
    Running,
    /// Enter starts it again.
    Ended,
}

pub struct Terminal {
    /// Changes with every start, so late events of an earlier shell find nobody.
    id: String,
    pub cwd: String,
    /// Of the default label, "터미널 n".
    pub number: u32,
    /// Given by the user.
    pub name: Option<String>,
    /// The default label of a login or run tab, such as "Codex 로그인" or "cargo run".
    pub title: Option<String>,
    pub status: Status,
    /// What this tab runs: interactive shell, agent login, or user run command.
    pub kind: TermKind,
    /// Identifies a run tab so rerunning the same command reuses it and stop finds it.
    pub run_key: Option<String>,
    pub emulator: Emulator,
    api: Option<Rc<dyn TermApi>>,
    owner: WeakEntity<Terminals>,
    /// Typed before the shell runs; sent once it does.
    waiting: String,
    /// The tab is gone, so a shell that still starts must be killed.
    closed: bool,
}

pub enum TerminalsEvent {
    /// The command of a login tab ended; `code` 0 is success.
    LoginEnded { tab: Entity<Terminal>, code: u32 },
    /// A run command started in `folder`; the shell should reveal the bottom terminal panel.
    RunStarted { folder: String },
}

#[derive(Default)]
struct Folder {
    tabs: Vec<Entity<Terminal>>,
    active: usize,
    /// The highest number handed out since the folder last had no tabs.
    last: u32,
}

#[derive(Default)]
pub struct Terminals {
    api: Option<Rc<dyn TermApi>>,
    folders: HashMap<String, Folder>,
    /// Running or starting terminals by backend id.
    by_id: HashMap<String, WeakEntity<Terminal>>,
    next_id: u64,
}

impl EventEmitter<TerminalsEvent> for Terminals {}

impl Terminal {
    pub fn is_login(&self) -> bool {
        matches!(self.kind, TermKind::Login(_))
    }

    pub fn is_run(&self) -> bool {
        matches!(self.kind, TermKind::Run(_))
    }

    pub fn login(&self) -> Option<&LoginRequest> {
        match &self.kind {
            TermKind::Login(login) => Some(login),
            _ => None,
        }
    }

    pub fn label(&self) -> String {
        match (&self.name, &self.kind) {
            (Some(name), _) => name.clone(),
            (None, TermKind::Login(_)) => self.title.clone().unwrap_or_else(|| "로그인".into()),
            (None, TermKind::Run(_)) => self.title.clone().unwrap_or_else(|| "실행".into()),
            (None, TermKind::Shell) => format!("터미널 {}", self.number),
        }
    }

    /// The view's size in cells. The first call starts the shell.
    pub fn resize(&mut self, cols: u16, rows: u16, cx: &mut Context<Self>) {
        if self.status == Status::Idle {
            self.emulator.resize(cols, rows);
            return self.start(cx);
        }
        if self.emulator.size() == (cols, rows) {
            return;
        }
        self.emulator.resize(cols, rows);
        if let Some(api) = self.api.as_ref().filter(|_| self.status == Status::Running) {
            api.resize(&self.id, cols, rows);
        }
        cx.notify();
    }

    /// Sends typed or pasted text, already encoded. After the shell has ended, enter starts it again.
    pub fn send(&mut self, data: String, cx: &mut Context<Self>) {
        match (self.status, &self.api) {
            (Status::Running, Some(api)) => api.write(&self.id, data),
            (Status::Idle | Status::Starting, _) => self.waiting.push_str(&data),
            (Status::Ended, _) if data.contains('\r') => {
                if self.is_run() {
                    let (cols, rows) = self.emulator.size();
                    self.emulator = Emulator::new(cols, rows);
                }
                self.start(cx);
            }
            _ => return,
        }
        self.emulator.scroll_to_bottom();
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        let Ok(Some((api, id))) = self.owner.update(cx, |owner, _| owner.register(&self.cwd, this)) else { return };
        self.start_with(api, id, true, cx);
    }

    fn start_with(&mut self, api: Rc<dyn TermApi>, id: String, notify_owner: bool, cx: &mut Context<Self>) {
        self.api = Some(api.clone());
        self.id = id.clone();
        self.status = Status::Starting;
        cx.notify();
        if notify_owner {
            let _ = self.owner.update(cx, |_, cx| cx.notify());
        }
        let size = self.emulator.size();
        let opening = api.open(&id, &self.cwd, self.kind.clone(), size.0, size.1);
        cx.spawn(async move |this, cx| {
            let opened = opening.await;
            let alive = this.update(cx, |this, cx| {
                // Closed, stopped, or restarted under a fresh id in the meantime.
                if this.closed || this.id != id {
                    return false;
                }
                match opened {
                    // It may have ended already.
                    Ok(()) if this.status == Status::Starting => {
                        this.set_status(Status::Running, cx);
                        let now = this.emulator.size();
                        if now != size {
                            api.resize(&this.id, now.0, now.1);
                        }
                        let typed = std::mem::take(&mut this.waiting);
                        if !typed.is_empty() {
                            api.write(&this.id, typed);
                        }
                    }
                    Ok(()) => {}
                    Err(error) => {
                        let _ = this.owner.update(cx, |owner, _| owner.by_id.remove(&id));
                        this.waiting.clear();
                        this.note(&format!("\r\n\x1b[31m터미널을 열지 못했어요: {error}\x1b[0m\r\n\x1b[2m[Enter를 누르면 다시 시도해요.]\x1b[0m\r\n"));
                        this.set_status(Status::Ended, cx);
                    }
                }
                true
            });
            if !alive.unwrap_or(false) {
                // The tab was closed or restarted while the shell started.
                api.close(&id);
            }
        })
        .detach();
    }

    /// Forgets the lines above the cursor's ("지우기").
    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.emulator.clear();
        cx.notify();
    }

    fn set_status(&mut self, status: Status, cx: &mut Context<Self>) {
        self.status = status;
        cx.notify();
        let _ = self.owner.update(cx, |_, cx| cx.notify());
    }

    /// Text of our own, shown in the terminal.
    fn note(&mut self, text: &str) {
        self.emulator.feed(text);
    }

    fn output(&mut self, data: &str, cx: &mut Context<Self>) {
        for request in self.emulator.feed(data) {
            match request {
                Request::Reply(text) => {
                    if let Some(api) = &self.api {
                        api.write(&self.id, text);
                    }
                }
                Request::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
                Request::Title(_) | Request::Bell => {}
            }
        }
        cx.notify();
    }

    fn ended(&mut self, code: u32, cx: &mut Context<Self>) {
        let message = match &self.kind {
            TermKind::Login(_) => {
                format!("\r\n\x1b[2m[로그인 명령이 끝났어요 (코드 {code}). Enter를 누르면 다시 실행해요.]\x1b[0m\r\n")
            }
            TermKind::Run(_) => {
                format!("\r\n\x1b[2m[실행이 끝났어요 (코드 {code}). Enter를 누르면 다시 실행해요.]\x1b[0m\r\n")
            }
            TermKind::Shell => {
                format!("\r\n\x1b[2m[셸이 종료됐어요 (코드 {code}). Enter를 누르면 다시 시작해요.]\x1b[0m\r\n")
            }
        };
        self.note(&message);
        self.waiting.clear();
        self.set_status(Status::Ended, cx);
    }
}

impl Terminals {
    /// Starts following the backend. Without this (tests, demo) no shell runs.
    pub fn connect(&mut self, backend: TerminalBackend, cx: &mut Context<Self>) {
        self.use_api(Rc::new(backend.clone()));
        cx.spawn(async move |this, cx| {
            while let Some(batch) = backend.recv_batch().await {
                if this.update(cx, |this, cx| this.receive(batch, cx)).is_err() {
                    return;
                }
                // Under a flood the next batch is ready at once: let the window draw and take input.
                cx.background_executor().timer(BATCH_PAUSE).await;
            }
        })
        .detach();
    }

    pub fn use_api(&mut self, api: Rc<dyn TermApi>) {
        self.api = Some(api);
    }

    pub fn tabs(&self, folder: &str) -> &[Entity<Terminal>] {
        self.folders.get(folder).map_or(&[], |f| &f.tabs)
    }

    pub fn active(&self, folder: &str) -> Option<&Entity<Terminal>> {
        let folder = self.folders.get(folder)?;
        folder.tabs.get(folder.active)
    }

    /// Adds a tab and selects it. Its shell starts when it is first drawn.
    pub fn add(&mut self, folder: &str, kind: TermKind, cx: &mut Context<Self>) -> Entity<Terminal> {
        let entry = self.folders.entry(folder.to_owned()).or_default();
        if matches!(kind, TermKind::Shell) {
            entry.last += 1;
        }
        let (number, api, owner, cwd) = (entry.last, self.api.clone(), cx.weak_entity(), folder.to_owned());
        let tab = cx.new(|_| Terminal {
            id: String::new(),
            cwd,
            number,
            name: None,
            title: None,
            status: Status::Idle,
            kind,
            run_key: None,
            emulator: Emulator::new(80, 24),
            api,
            owner,
            waiting: String::new(),
            closed: false,
        });
        entry.tabs.push(tab.clone());
        entry.active = entry.tabs.len() - 1;
        cx.notify();
        tab
    }

    /// Runs `req` in a tab identified by `key`, reusing its existing tab if present.
    /// If the tab is still running or starting, it is killed without asking, its old output is
    /// cleared, and a fresh backend id is started.
    pub fn run(
        &mut self,
        folder: &str,
        key: String,
        title: String,
        req: RunRequest,
        cx: &mut Context<Self>,
    ) -> Entity<Terminal> {
        let existing = self.folders.get(folder).and_then(|entry| {
            entry.tabs.iter().position(|tab| tab.read(cx).run_key.as_deref() == Some(key.as_str()))
        });
        if let Some(index) = existing {
            let tab = {
                let entry = self.folders.get_mut(folder).unwrap();
                entry.active = index;
                entry.tabs[index].clone()
            };
            let old_id = tab.update(cx, |tab, _| {
                let old = std::mem::take(&mut tab.id);
                tab.kind = TermKind::Run(req);
                tab.title = Some(title);
                tab.waiting.clear();
                let (cols, rows) = tab.emulator.size();
                tab.emulator = Emulator::new(cols, rows);
                old
            });
            if !old_id.is_empty()
                && self.by_id.remove(&old_id).is_some()
                && let Some(api) = &self.api
            {
                api.close(&old_id);
            }
            if tab.read(cx).status != Status::Idle {
                if let Some((api, id)) = self.register(folder, tab.downgrade()) {
                    tab.update(cx, |tab, cx| tab.start_with(api, id, false, cx));
                }
            } else {
                tab.update(cx, |_, cx| cx.notify());
            }
            cx.emit(TerminalsEvent::RunStarted { folder: folder.to_owned() });
            cx.notify();
            return tab;
        }
        let entry = self.folders.entry(folder.to_owned()).or_default();
        let (number, api, owner, cwd) = (entry.last, self.api.clone(), cx.weak_entity(), folder.to_owned());
        let tab = cx.new(|_| Terminal {
            id: String::new(),
            cwd,
            number,
            name: None,
            title: Some(title),
            status: Status::Idle,
            kind: TermKind::Run(req),
            run_key: Some(key),
            emulator: Emulator::new(80, 24),
            api,
            owner,
            waiting: String::new(),
            closed: false,
        });
        entry.tabs.push(tab.clone());
        entry.active = entry.tabs.len() - 1;
        cx.emit(TerminalsEvent::RunStarted { folder: folder.to_owned() });
        cx.notify();
        tab
    }

    /// Stops a running command tab identified by `(folder, key)`, leaving its tab open as ended.
    pub fn stop_run(&mut self, folder: &str, key: &str, cx: &mut Context<Self>) -> bool {
        let tab = self.folders.get(folder).and_then(|entry| {
            entry.tabs.iter().find(|tab| tab.read(cx).run_key.as_deref() == Some(key)).cloned()
        });
        let Some(tab) = tab else { return false };
        if !matches!(tab.read(cx).status, Status::Starting | Status::Running) {
            return false;
        }
        let old_id = tab.update(cx, |tab, _| std::mem::take(&mut tab.id));
        if !old_id.is_empty()
            && self.by_id.remove(&old_id).is_some()
            && let Some(api) = &self.api
        {
            api.close(&old_id);
        }
        tab.update(cx, |tab, cx| {
            tab.note("\r\n\x1b[2m[실행을 중지했어요. Enter를 누르면 다시 실행해요.]\x1b[0m\r\n");
            tab.waiting.clear();
            tab.status = Status::Ended;
            cx.notify();
        });
        cx.notify();
        true
    }

    /// Whether `(folder, key)` currently has a starting or running command tab.
    pub fn is_run_active(&self, folder: &str, key: &str, cx: &App) -> bool {
        self.folders.get(folder).is_some_and(|entry| {
            entry.tabs.iter().any(|tab| {
                let state = tab.read(cx);
                state.run_key.as_deref() == Some(key) && matches!(state.status, Status::Starting | Status::Running)
            })
        })
    }

    pub fn select(&mut self, folder: &str, index: usize, cx: &mut Context<Self>) {
        if let Some(folder) = self.folders.get_mut(folder).filter(|f| index < f.tabs.len() && f.active != index) {
            folder.active = index;
            cx.notify();
        }
    }

    /// An empty name brings the default label back.
    pub fn rename(&mut self, tab: &Entity<Terminal>, name: &str, cx: &mut Context<Self>) {
        let name = Some(name.trim()).filter(|name| !name.is_empty()).map(str::to_owned);
        tab.update(cx, |tab, _| tab.name = name);
        cx.notify();
    }

    /// Closes the tab and kills what runs in it. The right neighbour of an active tab becomes active.
    pub fn close(&mut self, folder: &str, index: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.folders.get_mut(folder).filter(|f| index < f.tabs.len()) else { return };
        let tab = entry.tabs.remove(index);
        if index < entry.active || entry.active == entry.tabs.len() {
            entry.active = entry.active.saturating_sub(1);
        }
        if entry.tabs.is_empty() {
            self.folders.remove(folder);
        }
        let id = tab.update(cx, |tab, _| {
            tab.closed = true;
            tab.id.clone()
        });
        if self.by_id.remove(&id).is_some()
            && let Some(api) = &self.api
        {
            api.close(&id);
        }
        cx.notify();
    }

    /// Closes the tab wherever it is; false if it is closed already.
    pub fn close_tab(&mut self, tab: &Entity<Terminal>, cx: &mut Context<Self>) -> bool {
        let folder = tab.read(cx).cwd.clone();
        let index = self.tabs(&folder).iter().position(|t| t == tab);
        if let Some(index) = index {
            self.close(&folder, index, cx);
        }
        index.is_some()
    }

    pub fn close_folder(&mut self, folder: &str, cx: &mut Context<Self>) {
        for tab in self.tabs(folder).to_vec() {
            self.close_tab(&tab, cx);
        }
    }

    /// Whether the terminal is still a tab of some folder.
    pub fn contains(&self, terminal: EntityId) -> bool {
        self.folders.values().flat_map(|folder| &folder.tabs).any(|tab| tab.entity_id() == terminal)
    }

    /// Ids are never reused: the backend may still report the end of a closed one.
    fn register(&mut self, cwd: &str, tab: WeakEntity<Terminal>) -> Option<(Rc<dyn TermApi>, String)> {
        let api = self.api.clone()?;
        self.next_id += 1;
        let id = format!("{cwd}#{}", self.next_id);
        self.by_id.insert(id.clone(), tab);
        Some((api, id))
    }

    pub(crate) fn receive(&mut self, batch: Vec<TermEvent>, cx: &mut Context<Self>) {
        for event in batch {
            match event {
                TermEvent::Output { id, data } => {
                    if let Some(tab) = self.by_id.get(&id).and_then(WeakEntity::upgrade) {
                        tab.update(cx, |tab, cx| tab.output(&data, cx));
                    }
                }
                TermEvent::Exit { id, code, gone } => {
                    let Some(tab) = self.by_id.remove(&id).and_then(|tab| tab.upgrade()) else { continue };
                    // Nothing is left to start again in a folder that is gone.
                    if gone {
                        self.close_tab(&tab, cx);
                        continue;
                    }
                    if tab.read(cx).is_login() {
                        cx.emit(TerminalsEvent::LoginEnded { tab: tab.clone(), code });
                    }
                    // Later, because it notifies this entity.
                    cx.defer(move |cx| tab.update(cx, |tab, cx| tab.ended(code, cx)));
                }
            }
        }
    }
}

#[cfg(test)]
pub mod tests {
    use std::{
        cell::RefCell,
        pin::Pin,
        sync::{Arc, Mutex},
        task::{Context as TaskContext, Poll, Waker},
    };

    use gpui::TestAppContext;

    use super::*;

    type OpenResult = Result<(), String>;

    /// The reply to an `open`, which the test gives when it likes.
    #[derive(Clone, Default)]
    pub struct Opening(Arc<Mutex<(Option<OpenResult>, Option<Waker>)>>);

    impl Opening {
        pub fn give(&self, result: OpenResult) {
            let mut slot = self.0.lock().unwrap();
            slot.0 = Some(result);
            if let Some(waker) = slot.1.take() {
                waker.wake();
            }
        }
    }

    impl Future for Opening {
        type Output = OpenResult;
        fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<OpenResult> {
            let mut slot = self.0.lock().unwrap();
            slot.1 = Some(cx.waker().clone());
            slot.0.take().map_or(Poll::Pending, Poll::Ready)
        }
    }

    /// Stands in for the shells.
    #[derive(Default)]
    pub struct FakeTerm {
        pub calls: RefCell<Vec<String>>,
        /// Shells being started, oldest first.
        pub opens: RefCell<Vec<Opening>>,
        /// The ids handed out, in the order of `opens`.
        pub ids: RefCell<Vec<String>>,
    }

    impl FakeTerm {
        pub fn id(&self, at: usize) -> String {
            self.ids.borrow()[at].clone()
        }

        fn take(&self) -> Vec<String> {
            std::mem::take(&mut self.calls.borrow_mut())
        }
    }

    impl TermApi for FakeTerm {
        fn open(&self, id: &str, _: &str, kind: TermKind, cols: u16, rows: u16) -> Reply<OpenResult> {
            let suffix = match kind {
                TermKind::Shell => String::new(),
                TermKind::Login(login) => format!(" login {} {:?}", login.agent_id, login.args),
                TermKind::Run(run) => format!(" run {:?} cwd={:?}", run.command, run.cwd),
            };
            self.calls.borrow_mut().push(format!("open {id} {cols}x{rows}{suffix}"));
            self.ids.borrow_mut().push(id.to_owned());
            let opening = Opening::default();
            self.opens.borrow_mut().push(opening.clone());
            Box::pin(opening)
        }

        fn write(&self, id: &str, data: String) {
            self.calls.borrow_mut().push(format!("write {id} {data:?}"));
        }

        fn resize(&self, id: &str, cols: u16, rows: u16) {
            self.calls.borrow_mut().push(format!("resize {id} {cols}x{rows}"));
        }

        fn close(&self, id: &str) {
            self.calls.borrow_mut().push(format!("close {id}"));
        }
    }

    fn setup(cx: &mut TestAppContext) -> (Rc<FakeTerm>, Entity<Terminals>) {
        let fake = Rc::new(FakeTerm::default());
        let api = fake.clone();
        let terminals = cx.new(|_| {
            let mut terminals = Terminals::default();
            terminals.use_api(api);
            terminals
        });
        (fake, terminals)
    }

    fn add(terminals: &Entity<Terminals>, kind: TermKind, cx: &mut TestAppContext) -> Entity<Terminal> {
        terminals.update(cx, |terminals, cx| terminals.add("/f", kind, cx))
    }

    fn resize(tab: &Entity<Terminal>, cols: u16, rows: u16, cx: &mut TestAppContext) {
        tab.update(cx, |tab, cx| tab.resize(cols, rows, cx));
    }

    fn send(tab: &Entity<Terminal>, data: &str, cx: &mut TestAppContext) {
        tab.update(cx, |tab, cx| tab.send(data.to_owned(), cx));
    }

    /// Adds a tab whose shell runs.
    fn started(fake: &FakeTerm, terminals: &Entity<Terminals>, kind: TermKind, cx: &mut TestAppContext) -> Entity<Terminal> {
        let tab = add(terminals, kind, cx);
        resize(&tab, 100, 30, cx);
        fake.opens.borrow().last().unwrap().give(Ok(()));
        cx.run_until_parked();
        fake.take();
        tab
    }

    fn receive(terminals: &Entity<Terminals>, events: Vec<TermEvent>, cx: &mut TestAppContext) {
        terminals.update(cx, |terminals, cx| terminals.receive(events, cx));
        cx.run_until_parked();
    }

    fn output(id: String, data: &str) -> TermEvent {
        TermEvent::Output { id, data: data.into() }
    }

    fn exit(id: String, code: u32, gone: bool) -> TermEvent {
        TermEvent::Exit { id, code, gone }
    }

    fn status(tab: &Entity<Terminal>, cx: &mut TestAppContext) -> Status {
        tab.read_with(cx, |tab, _| tab.status)
    }

    fn screen(tab: &Entity<Terminal>, cx: &mut TestAppContext) -> String {
        tab.read_with(cx, |tab, _| {
            let frame = tab.emulator.frame();
            frame
                .rows
                .iter()
                .map(|row| {
                    let mut buf: Vec<Option<char>> = vec![Some(' '); frame.cols];
                    for run in row {
                        let mut c = run.col;
                        for ch in run.text.chars() {
                            if c < frame.cols {
                                buf[c] = Some(ch);
                            }
                            if run.wide && c + 1 < frame.cols {
                                buf[c + 1] = None;
                            }
                            c += if run.wide { 2 } else { 1 };
                        }
                    }
                    buf.into_iter().flatten().collect::<String>().trim_end().to_owned()
                })
                .filter(|line| !line.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
    }

    fn numbers(terminals: &Entity<Terminals>, cx: &mut TestAppContext) -> (Vec<u32>, Option<u32>) {
        terminals.read_with(cx, |terminals, cx| {
            let numbers = terminals.tabs("/f").iter().map(|tab| tab.read(cx).number).collect();
            (numbers, terminals.active("/f").map(|tab| tab.read(cx).number))
        })
    }

    #[gpui::test]
    fn the_shell_starts_on_the_first_resize(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = add(&terminals, TermKind::Shell, cx);
        assert_eq!(status(&tab, cx), Status::Idle);
        assert!(fake.take().is_empty());

        resize(&tab, 100, 30, cx);
        assert_eq!(fake.take(), ["open /f#1 100x30"]);
        assert_eq!(status(&tab, cx), Status::Starting);
        resize(&tab, 90, 20, cx);
        assert!(fake.take().is_empty(), "there is nothing to resize yet");

        fake.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        assert_eq!(status(&tab, cx), Status::Running);
        assert_eq!(fake.take(), ["resize /f#1 90x20"]);
    }

    #[gpui::test]
    fn what_is_typed_while_starting_is_sent_once_the_shell_runs(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = add(&terminals, TermKind::Shell, cx);
        send(&tab, "l", cx);
        resize(&tab, 80, 24, cx);
        send(&tab, "s\r", cx);
        assert_eq!(fake.take(), ["open /f#1 80x24"]);
        fake.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        assert_eq!(fake.take(), ["write /f#1 \"ls\\r\""]);
        send(&tab, "x", cx);
        assert_eq!(fake.take(), ["write /f#1 \"x\""]);
    }

    #[gpui::test]
    fn output_and_exit_reach_their_tab(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let login = LoginRequest { agent_id: "codex".into(), profile_id: "default".into(), args: None };
        let first = started(&fake, &terminals, TermKind::Shell, cx);
        let second = started(&fake, &terminals, TermKind::Login(login), cx);
        let ended = Rc::new(RefCell::new(Vec::new()));
        let seen = ended.clone();
        cx.update(|cx| {
            cx.subscribe(&terminals, move |_, event, _| {
                if let TerminalsEvent::LoginEnded { tab, code } = event {
                    seen.borrow_mut().push((tab.clone(), *code));
                }
            })
            .detach();
        });

        receive(&terminals, vec![output(fake.id(1), "second"), output("/f#9".into(), "nobody")], cx);
        assert_eq!((screen(&first, cx), screen(&second, cx)), (String::new(), "second".into()));
        receive(&terminals, vec![exit(fake.id(0), 0, false)], cx);
        assert_eq!((status(&first, cx), status(&second, cx)), (Status::Ended, Status::Running));
        assert!(ended.borrow().is_empty(), "a shell is no login");
        receive(&terminals, vec![exit(fake.id(1), 3, false)], cx);
        assert_eq!(*ended.borrow(), [(second.clone(), 3)]);
        assert_eq!(status(&second, cx), Status::Ended);
    }

    #[gpui::test]
    fn enter_starts_an_ended_shell_again_with_a_new_id(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = started(&fake, &terminals, TermKind::Shell, cx);
        receive(&terminals, vec![exit(fake.id(0), 0, false)], cx);
        send(&tab, "a", cx);
        assert!(fake.take().is_empty());
        send(&tab, "\r", cx);
        assert_eq!(fake.take(), ["open /f#2 100x30"]);
        receive(&terminals, vec![output(fake.id(0), "late")], cx);
        assert!(!screen(&tab, cx).contains("late"));
    }

    #[gpui::test]
    fn a_shell_that_cannot_start_says_so_and_can_be_retried(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = add(&terminals, TermKind::Shell, cx);
        resize(&tab, 80, 24, cx);
        send(&tab, "lost", cx);
        fake.opens.borrow()[0].give(Err("nope".into()));
        cx.run_until_parked();
        assert_eq!(status(&tab, cx), Status::Ended);
        assert!(screen(&tab, cx).contains("nope"));
        terminals.read_with(cx, |terminals, _| assert!(terminals.by_id.is_empty()));
        fake.take();
        send(&tab, "\r", cx);
        fake.opens.borrow()[1].give(Ok(()));
        cx.run_until_parked();
        assert_eq!(fake.take(), ["open /f#2 80x24"], "what was typed before is dropped");
    }

    #[gpui::test]
    fn closing_while_starting_kills_the_late_shell(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = add(&terminals, TermKind::Shell, cx);
        resize(&tab, 80, 24, cx);
        terminals.update(cx, |terminals, cx| assert!(terminals.close_tab(&tab, cx)));
        fake.take();
        // The tab is still held, as a view about to be dropped would hold it.
        fake.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        assert_eq!(fake.take(), ["close /f#1"]);
        terminals.update(cx, |terminals, cx| assert!(!terminals.close_tab(&tab, cx)));
    }

    #[gpui::test]
    fn a_shell_of_a_removed_folder_takes_its_tab_along(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let tab = started(&fake, &terminals, TermKind::Shell, cx);
        receive(&terminals, vec![exit(fake.id(0), 1, true)], cx);
        terminals.read_with(cx, |terminals, _| {
            assert!(terminals.tabs("/f").is_empty() && !terminals.contains(tab.entity_id()));
        });
    }

    #[gpui::test]
    fn closing_a_folder_kills_its_shells(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        started(&fake, &terminals, TermKind::Shell, cx);
        started(&fake, &terminals, TermKind::Shell, cx);
        let other = terminals.update(cx, |terminals, cx| terminals.add("/g", TermKind::Shell, cx));
        terminals.update(cx, |terminals, cx| terminals.close_folder("/f", cx));
        assert_eq!(fake.take(), ["close /f#1", "close /f#2"]);
        terminals.read_with(cx, |terminals, _| assert!(terminals.contains(other.entity_id())));
    }

    #[gpui::test]
    fn tabs_are_numbered_and_selected_like_in_the_react_app(cx: &mut TestAppContext) {
        let (_, terminals) = setup(cx);
        for _ in 0..3 {
            add(&terminals, TermKind::Shell, cx);
        }
        let close = |index: usize, cx: &mut TestAppContext| {
            terminals.update(cx, |terminals, cx| terminals.close("/f", index, cx));
        };
        close(0, cx);
        assert_eq!(numbers(&terminals, cx), (vec![2, 3], Some(3)), "the active tab stays");
        add(&terminals, TermKind::Shell, cx);
        add(&terminals, TermKind::Shell, cx);
        terminals.update(cx, |terminals, cx| terminals.select("/f", 1, cx));
        close(1, cx);
        assert_eq!(numbers(&terminals, cx), (vec![2, 4, 5], Some(4)), "then its right neighbour");
        terminals.update(cx, |terminals, cx| terminals.select("/f", 2, cx));
        close(2, cx);
        assert_eq!(numbers(&terminals, cx), (vec![2, 4], Some(4)), "or the left one at the end");
        add(&terminals, TermKind::Shell, cx);
        assert_eq!(numbers(&terminals, cx).1, Some(6), "closed numbers don't come back");
        for _ in 0..3 {
            close(0, cx);
        }
        add(&terminals, TermKind::Shell, cx);
        assert_eq!(numbers(&terminals, cx), (vec![1], Some(1)));
    }

    #[gpui::test]
    fn run_tab_reuses_kills_clears_ignores_late_events_and_stops(cx: &mut TestAppContext) {
        let (fake, terminals) = setup(cx);
        let req = |cmd: &str| RunRequest { command: cmd.into(), cwd: "sub".into() };
        let tab = terminals.update(cx, |t, cx| t.run("/f", "saved:1".into(), "서버".into(), req("cargo run"), cx));
        assert_eq!(tab.read_with(cx, |t, _| t.label()), "서버");
        resize(&tab, 100, 30, cx);
        fake.opens.borrow()[0].give(Ok(()));
        cx.run_until_parked();
        assert!(terminals.read_with(cx, |t, cx| t.is_run_active("/f", "saved:1", cx)));
        fake.take();

        receive(&terminals, vec![output(fake.id(0), "old-output")], cx);
        assert!(screen(&tab, cx).contains("old-output"));

        // Rerunning the same key reuses the tab, kills the old process, clears output, and uses a fresh id.
        let reused = terminals.update(cx, |t, cx| t.run("/f", "saved:1".into(), "서버".into(), req("cargo run --release"), cx));
        assert_eq!(tab, reused);
        assert_eq!(terminals.read_with(cx, |t, _| t.tabs("/f").len()), 1);
        assert!(!screen(&tab, cx).contains("old-output"), "old output cleared");
        assert_eq!(
            fake.take(),
            ["close /f#1", "open /f#2 100x30 run \"cargo run --release\" cwd=\"sub\""]
        );
        fake.opens.borrow()[1].give(Ok(()));
        cx.run_until_parked();

        // Late output and exit from the killed process are ignored.
        receive(&terminals, vec![output(fake.id(0), "late-output"), exit(fake.id(0), 9, false)], cx);
        assert!(!screen(&tab, cx).contains("late-output"));
        assert_eq!(status(&tab, cx), Status::Running);

        // Stopping kills the running process and leaves the tab open as Ended.
        assert!(terminals.update(cx, |t, cx| t.stop_run("/f", "saved:1", cx)));
        assert_eq!(fake.take(), ["close /f#2"]);
        assert_eq!(status(&tab, cx), Status::Ended);
        assert!(!terminals.read_with(cx, |t, cx| t.is_run_active("/f", "saved:1", cx)));
        assert!(screen(&tab, cx).contains("실행을 중지했어요"));

        // Enter in an ended run tab clears output and reruns with a new id.
        send(&tab, "\r", cx);
        assert_eq!(fake.take(), ["open /f#3 100x30 run \"cargo run --release\" cwd=\"sub\""]);
        fake.opens.borrow()[2].give(Ok(()));
        cx.run_until_parked();
        receive(&terminals, vec![exit(fake.id(2), 0, false)], cx);
        assert_eq!(status(&tab, cx), Status::Ended);
        assert!(screen(&tab, cx).contains("[실행이 끝났어요 (코드 0). Enter를 누르면 다시 실행해요.]"));
    }
}
