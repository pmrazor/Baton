//! The language servers as the window sees them: which files they have open, what they found in them
//! and how they are doing.
//!
//! [`Lsp`] is the only caller of the backend. The editors tell it about every edit; the text goes to
//! the servers a moment after the last one, or right before a question about it. It never touches an
//! editor: views read it and redraw on [`LspUpdate`].

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{Context as TaskContext, Poll, Waker},
    time::Duration,
};

use baton_bridge::{
    LspBackend, LspEvent, LspReceiver, Work,
    lsp::{
        Capabilities, DocumentSymbol, FileEdits, Location, PrepareRename, ServerId, ServerState, TriggerCharacters,
        WorkspaceSymbol,
        types::{CompletionItem, CompletionList, Diagnostic, DiagnosticSeverity, Hover, Position, TextEdit},
    },
};
use baton_core::lang_servers::{ServerSource, ServerSpec, ServerStatus};
use gpui::{App, AppContext as _, Context, Entity, EventEmitter, Global, Task};
use gpui_component::input::Rope;

use crate::{extensions_store::ServersChanged, history::Recorded, shell_frame::Frame, store_api::Reply};

/// How long typing has to pause before the servers get the text.
pub const CHANGE_DELAY: Duration = Duration::from_millis(150);
/// Changed files are reported together.
const FILES_DELAY: Duration = Duration::from_millis(100);
/// Longer files stay without a server.
pub const MAX_BYTES: usize = 1024 * 1024;

pub const NO_SERVER: &str = "이 파일에 쓸 언어 서버가 없어요. 확장 탭에서 설치할 수 있어요.";

pub type Answer<T> = Result<Option<T>, String>;

/// What the editor needs from the backend, so tests can stand in for the servers. The work starts with
/// the call; dropping a reply cancels the question.
pub trait LspApi {
    fn set_servers(&self, servers: Vec<ServerStatus>);
    fn open(&self, folder: &str, path: &str, text: Arc<str>);
    fn change(&self, folder: &str, path: &str, text: Arc<str>);
    fn save(&self, folder: &str, path: &str);
    fn close(&self, folder: &str, path: &str);
    fn files_changed(&self, folder: &str, paths: Vec<String>);
    fn restart(&self, folder: &str);
    fn capabilities(&self, folder: &str, path: &str) -> Capabilities;
    fn trigger_characters(&self, folder: &str, path: &str) -> TriggerCharacters;
    fn completion(&self, folder: &str, path: &str, at: Position, typed: Option<char>) -> Reply<Answer<CompletionList>>;
    fn resolve_completion(&self, folder: &str, path: &str, item: CompletionItem) -> Reply<Answer<CompletionItem>>;
    fn hover(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Hover>>;
    fn definition(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Vec<Location>>>;
    fn references(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Vec<Location>>>;
    fn document_symbols(&self, folder: &str, path: &str) -> Reply<Answer<Vec<DocumentSymbol>>>;
    fn workspace_symbols(&self, folder: &str, query: &str) -> Reply<Answer<Vec<WorkspaceSymbol>>>;
    fn prepare_rename(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<PrepareRename>>;
    fn rename(&self, folder: &str, path: &str, at: Position, name: &str) -> Reply<Answer<Vec<FileEdits>>>;
    fn formatting(&self, folder: &str, path: &str, tab_size: u32, spaces: bool) -> Reply<Answer<Vec<TextEdit>>>;
}

impl LspApi for LspBackend {
    fn set_servers(&self, servers: Vec<ServerStatus>) {
        LspBackend::set_servers(self, servers);
    }

    fn open(&self, folder: &str, path: &str, text: Arc<str>) {
        LspBackend::open(self, folder, path, text);
    }

    fn change(&self, folder: &str, path: &str, text: Arc<str>) {
        LspBackend::change(self, folder, path, text);
    }

    fn save(&self, folder: &str, path: &str) {
        LspBackend::save(self, folder, path);
    }

    fn close(&self, folder: &str, path: &str) {
        LspBackend::close(self, folder, path);
    }

    fn files_changed(&self, folder: &str, paths: Vec<String>) {
        LspBackend::files_changed(self, folder, paths);
    }

    fn restart(&self, folder: &str) {
        LspBackend::restart(self, folder);
    }

    fn capabilities(&self, folder: &str, path: &str) -> Capabilities {
        LspBackend::capabilities(self, folder, path)
    }

    fn trigger_characters(&self, folder: &str, path: &str) -> TriggerCharacters {
        LspBackend::trigger_characters(self, folder, path)
    }

    fn completion(&self, folder: &str, path: &str, at: Position, typed: Option<char>) -> Reply<Answer<CompletionList>> {
        Box::pin(LspBackend::completion(self, folder, path, at, typed))
    }

    fn resolve_completion(&self, folder: &str, path: &str, item: CompletionItem) -> Reply<Answer<CompletionItem>> {
        Box::pin(LspBackend::resolve_completion(self, folder, path, item))
    }

    fn hover(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Hover>> {
        Box::pin(LspBackend::hover(self, folder, path, at))
    }

    fn definition(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Vec<Location>>> {
        Box::pin(LspBackend::definition(self, folder, path, at))
    }

    fn references(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<Vec<Location>>> {
        Box::pin(LspBackend::references(self, folder, path, at, true))
    }

    fn document_symbols(&self, folder: &str, path: &str) -> Reply<Answer<Vec<DocumentSymbol>>> {
        Box::pin(LspBackend::document_symbols(self, folder, path))
    }

    fn workspace_symbols(&self, folder: &str, query: &str) -> Reply<Answer<Vec<WorkspaceSymbol>>> {
        Box::pin(LspBackend::workspace_symbols(self, folder, query))
    }

    fn prepare_rename(&self, folder: &str, path: &str, at: Position) -> Reply<Answer<PrepareRename>> {
        Box::pin(LspBackend::prepare_rename(self, folder, path, at))
    }

    fn rename(&self, folder: &str, path: &str, at: Position, name: &str) -> Reply<Answer<Vec<FileEdits>>> {
        Box::pin(LspBackend::rename(self, folder, path, at, name))
    }

    fn formatting(&self, folder: &str, path: &str, tab_size: u32, spaces: bool) -> Reply<Answer<Vec<TextEdit>>> {
        Box::pin(LspBackend::formatting(self, folder, path, tab_size, spaces))
    }
}

pub enum LspUpdate {
    /// What is known about one file changed; it may be none that is open.
    Problems { folder: String, path: String },
    /// A server started, stopped or has something to tell, or the list of servers changed.
    Servers,
}

/// What the header of a document says about its servers. Nothing while all of them are ready.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocState {
    /// Name of the server, and what it is doing.
    Working(String),
    Failed { name: String, message: String },
}

/// Is done once something else is, for as many as wait for it; for example once the servers have a text.
#[derive(Clone, Default)]
pub struct Sent(Rc<RefCell<(bool, Vec<Waker>)>>);

impl Sent {
    pub fn done(&self) {
        let wakers = {
            let mut state = self.0.borrow_mut();
            state.0 = true;
            std::mem::take(&mut state.1)
        };
        wakers.into_iter().for_each(Waker::wake);
    }
}

impl Future for Sent {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let mut state = self.0.borrow_mut();
        if state.0 {
            return Poll::Ready(());
        }
        state.1.push(cx.waker().clone());
        Poll::Pending
    }
}

struct OpenDoc {
    id: u64,
    /// The servers know the file.
    opened: bool,
    /// The text they don't have yet.
    pending: Option<Rope>,
    /// The last text that is on its way.
    sent: Sent,
    delay: Task<()>,
}

struct Server {
    name: String,
    state: ServerState,
}

type DocKey = (String, String);

#[derive(Default)]
pub struct Lsp {
    api: Option<Rc<dyn LspApi>>,
    work: Work,
    /// Those that can be started.
    specs: Vec<ServerSpec>,
    docs: HashMap<DocKey, OpenDoc>,
    next_id: u64,
    problems: HashMap<String, BTreeMap<String, Rc<[Diagnostic]>>>,
    servers: HashMap<String, BTreeMap<ServerId, Server>>,
    /// Modification times of the files that describe a project, per folder.
    markers: HashMap<String, HashMap<String, Option<u64>>>,
    changed: BTreeMap<String, BTreeSet<String>>,
    changed_task: Option<Task<()>>,
    _events: Option<Task<()>>,
}

impl EventEmitter<LspUpdate> for Lsp {}

struct GlobalLsp(Entity<Lsp>);

impl Global for GlobalLsp {}

impl Lsp {
    /// The one of this app; none in the demo and in tests that don't need it.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalLsp>().map(|lsp| lsp.0.clone())
    }

    pub fn install(cx: &mut App) -> Entity<Self> {
        let lsp = cx.new(|_| Self::default());
        cx.set_global(GlobalLsp(lsp.clone()));
        lsp
    }

    pub fn connect(&mut self, api: Rc<dyn LspApi>, work: Work, events: LspReceiver, cx: &mut Context<Self>) {
        self.api = Some(api);
        self.work = work;
        self._events = Some(cx.spawn(async move |this, cx| {
            while let Some(batch) = events.recv_batch().await {
                if this.update(cx, |this, cx| batch.into_iter().for_each(|event| this.on_event(event, cx))).is_err() {
                    break;
                }
            }
        }));
    }

    #[cfg(test)]
    pub fn connect_fake(&mut self, api: Rc<dyn LspApi>) {
        self.api = Some(api);
    }

    /// Which servers there are now: at start, and whenever one was installed, removed, turned on or off.
    pub fn set_servers(&mut self, servers: Vec<ServerStatus>, cx: &mut Context<Self>) {
        let usable = servers.iter().filter(|s| s.enabled && s.source != ServerSource::Missing);
        self.specs = usable.map(|s| s.spec.clone()).collect();
        // A server that is gone doesn't report it.
        let known: Vec<(&str, &str)> = servers
            .iter()
            .filter(|s| s.enabled && s.source != ServerSource::Missing)
            .map(|s| (&*s.extension, &*s.spec.id))
            .collect();
        for servers in self.servers.values_mut() {
            servers.retain(|id, _| known.contains(&(&*id.extension, &*id.server)));
        }
        if let Some(api) = &self.api {
            api.set_servers(servers);
        }
        let folders: BTreeSet<String> = self.docs.keys().map(|(folder, _)| folder.clone()).collect();
        self.markers.clear();
        folders.iter().for_each(|folder| self.look_at_markers(folder, cx));
        cx.emit(LspUpdate::Servers);
    }

    pub fn on_event(&mut self, event: LspEvent, cx: &mut Context<Self>) {
        match event {
            LspEvent::Diagnostics { folder, path, items, .. } => {
                let known = self.problems.entry(folder.clone()).or_default();
                if items.is_empty() {
                    if known.remove(&path).is_none() {
                        return;
                    }
                } else {
                    known.insert(path.clone(), items.into());
                }
                cx.emit(LspUpdate::Problems { folder, path });
            }
            LspEvent::Status { folder, server, name, state } => {
                let servers = self.servers.entry(folder).or_default();
                if state == ServerState::Stopped {
                    servers.remove(&server);
                } else {
                    servers.insert(server, Server { name, state });
                }
                cx.emit(LspUpdate::Servers);
            }
        }
    }

    // ---- files ----

    /// A file was loaded into an editor.
    pub fn open(&mut self, folder: &str, path: &str, text: Rope, cx: &mut Context<Self>) {
        if self.api.is_none() || text.len() > MAX_BYTES {
            return;
        }
        self.close(folder, path);
        self.next_id += 1;
        let doc = OpenDoc {
            id: self.next_id,
            opened: false,
            pending: Some(text),
            sent: Sent::default(),
            delay: Task::ready(()),
        };
        doc.sent.done();
        self.docs.insert((folder.to_owned(), path.to_owned()), doc);
        self.look_at_markers(folder, cx);
        self.flush(folder, path, cx);
    }

    /// The text was edited, or read again.
    pub fn change(&mut self, folder: &str, path: &str, text: Rope, cx: &mut Context<Self>) {
        let key = (folder.to_owned(), path.to_owned());
        // The limit holds for a file that grows, too.
        if text.len() > MAX_BYTES {
            return self.close(folder, path);
        }
        let Some(doc) = self.docs.get_mut(&key) else { return };
        doc.pending = Some(text);
        doc.delay = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CHANGE_DELAY).await;
            let _ = this.update(cx, |this, cx| this.flush(&key.0, &key.1, cx));
        });
    }

    /// Sends the text that waits. The result is done when the servers have it.
    fn flush(&mut self, folder: &str, path: &str, cx: &mut Context<Self>) -> Sent {
        let key = (folder.to_owned(), path.to_owned());
        let Some(doc) = self.docs.get_mut(&key) else {
            let nothing = Sent::default();
            nothing.done();
            return nothing;
        };
        let Some(text) = doc.pending.take() else { return doc.sent.clone() };
        // Not replaced here: this may run in it.
        let (id, sent) = (doc.id, Sent::default());
        let before = std::mem::replace(&mut doc.sent, sent.clone());
        let text = cx.background_spawn(async move { Arc::<str>::from(text.to_string()) });
        let done = sent.clone();
        cx.spawn(async move |this, cx| {
            let text = text.await;
            before.await;
            let _ = this.update(cx, |this, _| {
                let Some(api) = this.api.clone() else { return };
                let Some(doc) = this.docs.get_mut(&key).filter(|doc| doc.id == id) else { return };
                if std::mem::replace(&mut doc.opened, true) {
                    api.change(&key.0, &key.1, text);
                } else {
                    api.open(&key.0, &key.1, text);
                }
            });
            done.done();
        })
        .detach();
        sent
    }

    pub fn close(&mut self, folder: &str, path: &str) {
        let Some(doc) = self.docs.remove(&(folder.to_owned(), path.to_owned())) else { return };
        if let Some(api) = self.api.as_ref().filter(|_| doc.opened) {
            api.close(folder, path);
        }
    }

    pub fn saved(&mut self, folder: &str, path: &str, cx: &mut Context<Self>) {
        let sent = self.flush(folder, path, cx);
        let (folder, path) = (folder.to_owned(), path.to_owned());
        cx.spawn(async move |this, cx| {
            sent.await;
            let _ = this.update(cx, |this, _| {
                let open = this.docs.contains_key(&(folder.clone(), path.clone()));
                if let Some(api) = this.api.as_ref().filter(|_| open) {
                    api.save(&folder, &path);
                }
            });
        })
        .detach();
    }

    pub fn is_open(&self, folder: &str, path: &str) -> bool {
        self.docs.contains_key(&(folder.to_owned(), path.to_owned()))
    }

    /// Files that were written, made, moved or deleted, whoever did it.
    pub fn files_changed(&mut self, folder: &str, paths: impl IntoIterator<Item = String>, cx: &mut Context<Self>) {
        if self.api.is_none() {
            return;
        }
        let known = self.changed.entry(folder.to_owned()).or_default();
        known.extend(paths);
        if self.changed_task.is_some() {
            return;
        }
        self.changed_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FILES_DELAY).await;
            let _ = this.update(cx, |this, _| {
                this.changed_task = None;
                let Some(api) = this.api.clone() else { return };
                for (folder, paths) in std::mem::take(&mut this.changed) {
                    if !paths.is_empty() {
                        api.files_changed(&folder, paths.into_iter().collect());
                    }
                }
            });
        }));
    }

    /// Something in the folder changed, but nobody knows what: at least the files that describe the
    /// project are looked at.
    pub fn disk_changed(&mut self, folder: &str, cx: &mut Context<Self>) {
        if self.markers.contains_key(folder) {
            self.look_at_markers(folder, cx);
        }
    }

    fn look_at_markers(&mut self, folder: &str, cx: &mut Context<Self>) {
        let names: BTreeSet<&String> = self.specs.iter().flat_map(|spec| &spec.root_markers).collect();
        let names: Vec<String> = names.into_iter().filter(|name| !name.contains(['*', '/', '\\'])).cloned().collect();
        if names.is_empty() {
            return;
        }
        let (stat, folder) = (self.work.stat_files(folder, &names), folder.to_owned());
        cx.spawn(async move |this, cx| {
            let Ok(times) = stat.await else { return };
            let _ = this.update(cx, |this, cx| {
                let now: HashMap<_, _> = names.into_iter().zip(times).collect();
                let Some(before) = this.markers.insert(folder.clone(), now.clone()) else { return };
                let changed = now.into_iter().filter(|(name, time)| before.get(name).is_some_and(|old| old != time));
                let changed: Vec<String> = changed.map(|(name, _)| name).collect();
                this.files_changed(&folder, changed, cx);
            });
        })
        .detach();
    }

    // ---- what is known ----

    pub fn capabilities(&self, folder: &str, path: &str) -> Capabilities {
        match &self.api {
            Some(api) if self.is_open(folder, path) => api.capabilities(folder, path),
            _ => Capabilities::default(),
        }
    }

    pub fn trigger_characters(&self, folder: &str, path: &str) -> TriggerCharacters {
        self.api.as_ref().map(|api| api.trigger_characters(folder, path)).unwrap_or_default()
    }

    /// Why a question can't be asked now.
    pub fn missing(&self, folder: &str, path: &str) -> &'static str {
        if !self.specs.iter().any(|spec| covers(spec, path)) || !self.is_open(folder, path) {
            NO_SERVER
        } else if self.capabilities(folder, path).has_server {
            "언어 서버가 이 기능을 지원하지 않아요"
        } else {
            match self.doc_state(folder, path) {
                Some(DocState::Failed { .. }) => "언어 서버를 시작하지 못했어요",
                _ => "언어 서버가 아직 준비되고 있어요",
            }
        }
    }

    pub fn doc_state(&self, folder: &str, path: &str) -> Option<DocState> {
        let servers = self.servers.get(folder)?;
        let mut working = None;
        for (id, server) in servers {
            if !self.specs.iter().any(|spec| spec.id == id.server && covers(spec, path)) {
                continue;
            }
            match &server.state {
                ServerState::Failed(message) => {
                    return Some(DocState::Failed { name: server.name.clone(), message: message.clone() });
                }
                ServerState::Starting => working = Some(format!("{}: 시작하고 있어요", server.name)),
                ServerState::Busy(what) if what.trim().is_empty() => {
                    working = Some(format!("{}: 작업하고 있어요", server.name));
                }
                ServerState::Busy(what) => working = Some(format!("{}: {what}", server.name)),
                ServerState::Ready | ServerState::Stopped => {}
            }
        }
        working.map(DocState::Working)
    }

    pub fn problems_of(&self, folder: &str, path: &str) -> Rc<[Diagnostic]> {
        self.problems.get(folder).and_then(|files| files.get(path)).cloned().unwrap_or_default()
    }

    /// The files of a folder that have problems, by path.
    pub fn problems_in(&self, folder: &str) -> impl Iterator<Item = (&String, &Rc<[Diagnostic]>)> {
        self.problems.get(folder).into_iter().flatten()
    }

    pub fn has_servers(&self) -> bool {
        !self.specs.is_empty()
    }

    pub fn restart(&mut self, folder: &str) {
        if let Some(api) = &self.api {
            api.restart(folder);
        }
    }

    // ---- questions ----

    /// Asks once the servers have the text as it is now. Dropping the task cancels the question.
    pub fn ask<T: 'static>(
        &mut self,
        folder: &str,
        path: &str,
        cx: &mut Context<Self>,
        question: impl FnOnce(&dyn LspApi, &str, &str) -> Reply<Answer<T>> + 'static,
    ) -> Task<Answer<T>> {
        let Some(api) = self.api.clone() else { return Task::ready(Ok(None)) };
        let sent = self.flush(folder, path, cx);
        let (folder, path) = (folder.to_owned(), path.to_owned());
        cx.spawn(async move |_, _| {
            sent.await;
            let reply = question(&*api, &folder, &path);
            reply.await
        })
    }

    pub fn workspace_symbols(&self, folder: &str, query: &str) -> Option<Reply<Answer<Vec<WorkspaceSymbol>>>> {
        Some(self.api.as_ref()?.workspace_symbols(folder, query))
    }
}

/// Connects the backend, follows which servers are installed, and reports the files the agents write.
/// Call it before the first read of the extensions is over.
pub fn start((api, events): (LspBackend, LspReceiver), work: Work, frame: &Entity<Frame>, cx: &mut App) {
    let lsp = Lsp::install(cx);
    lsp.update(cx, |lsp, cx| lsp.connect(Rc::new(api), work, events, cx));
    let (extensions, history) = (frame.read(cx).extensions.clone(), frame.read(cx).history.clone());
    let servers = lsp.clone();
    cx.subscribe(&extensions, move |_, ServersChanged(list), cx| {
        servers.update(cx, |lsp, cx| lsp.set_servers(list.clone(), cx));
    })
    .detach();
    cx.subscribe(&history, move |_, written: &Recorded, cx| {
        lsp.update(cx, |lsp, cx| lsp.files_changed(&written.folder, [written.path.clone()], cx));
    })
    .detach();
}

/// Whether the server is for files like this one.
fn covers(spec: &ServerSpec, path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ending = name.rfind('.').filter(|&at| at > 0).map(|at| name[at..].to_ascii_lowercase());
    spec.languages.iter().any(|language| {
        let same_name = |known: &String| known == name || (cfg!(windows) && known.eq_ignore_ascii_case(name));
        let same_ending = |known: &String| {
            ending.as_deref().is_some_and(|ending| known.trim_start_matches('.').eq_ignore_ascii_case(&ending[1..]))
        };
        language.filenames.iter().any(same_name) || language.extensions.iter().any(same_ending)
    })
}

/// Errors first; one without a severity counts as an error.
pub fn severity(problem: &Diagnostic) -> DiagnosticSeverity {
    problem.severity.unwrap_or(DiagnosticSeverity::ERROR)
}

/// How many errors and warnings there are; hints and notes are not counted.
pub fn counts<'a>(problems: impl IntoIterator<Item = &'a Diagnostic>) -> (usize, usize) {
    problems.into_iter().fold((0, 0), |(errors, warnings), problem| match severity(problem) {
        DiagnosticSeverity::ERROR => (errors + 1, warnings),
        DiagnosticSeverity::WARNING => (errors, warnings + 1),
        _ => (errors, warnings),
    })
}

#[cfg(test)]
#[path = "lsp_tests.rs"]
pub mod tests;
