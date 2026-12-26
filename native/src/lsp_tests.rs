use std::{cell::Cell, path::PathBuf, prelude::v1::test, sync::Mutex};

use baton_bridge::lsp::types::Range;
use baton_core::lang_servers::{ServerCommand, ServerLanguage};
use gpui::TestAppContext;

use super::*;

/// An answer that the test gives when it likes.
pub struct Held<T>(Arc<Mutex<(Option<T>, Option<Waker>)>>);

impl<T> Clone for Held<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

impl<T> Held<T> {
    pub fn give(&self, answer: T) {
        let mut slot = self.0.lock().unwrap();
        slot.0 = Some(answer);
        if let Some(waker) = slot.1.take() {
            waker.wake();
        }
    }
}

impl<T> Future for Held<T> {
    type Output = T;
    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<T> {
        let mut slot = self.0.lock().unwrap();
        slot.1 = Some(cx.waker().clone());
        slot.0.take().map_or(Poll::Pending, Poll::Ready)
    }
}

/// What the server says to one kind of question: always the same at once, or whatever the test gives.
pub struct Answers<T> {
    pub ready: RefCell<Answer<T>>,
    pub hold: Cell<bool>,
    pub held: RefCell<Vec<Held<Answer<T>>>>,
}

impl<T> Default for Answers<T> {
    fn default() -> Self {
        Self { ready: RefCell::new(Ok(None)), hold: Cell::default(), held: RefCell::default() }
    }
}

impl<T: Clone + Send + 'static> Answers<T> {
    pub fn set(&self, answer: T) {
        *self.ready.borrow_mut() = Ok(Some(answer));
    }

    fn reply(&self) -> Reply<Answer<T>> {
        if self.hold.get() {
            let held = Held(Arc::default());
            self.held.borrow_mut().push(held.clone());
            return Box::pin(held);
        }
        let answer = self.ready.borrow().clone();
        Box::pin(async move { answer })
    }
}

/// Stands in for the servers.
#[derive(Default)]
pub struct FakeLsp {
    pub calls: RefCell<Vec<String>>,
    pub can: RefCell<Capabilities>,
    pub triggers: RefCell<Vec<char>>,
    pub completion: Answers<CompletionList>,
    pub resolve: Answers<CompletionItem>,
    pub hover: Answers<Hover>,
    pub definition: Answers<Vec<Location>>,
    pub references: Answers<Vec<Location>>,
    pub symbols: Answers<Vec<DocumentSymbol>>,
    pub folder_symbols: Answers<Vec<WorkspaceSymbol>>,
    pub prepare: Answers<PrepareRename>,
    pub rename: Answers<Vec<FileEdits>>,
    pub format: Answers<Vec<TextEdit>>,
}

impl FakeLsp {
    fn call(&self, call: String) {
        self.calls.borrow_mut().push(call);
    }

    /// What was called since the last time.
    pub fn take(&self) -> Vec<String> {
        self.calls.take()
    }
}

fn at(place: Position) -> String {
    format!("{}:{}", place.line, place.character)
}

impl LspApi for FakeLsp {
    fn set_servers(&self, servers: Vec<ServerStatus>) {
        self.call(format!("servers {}", servers.len()));
    }
    fn open(&self, _: &str, path: &str, text: Arc<str>) {
        self.call(format!("open {path} {text}"));
    }
    fn change(&self, _: &str, path: &str, text: Arc<str>) {
        self.call(format!("change {path} {text}"));
    }
    fn save(&self, _: &str, path: &str) {
        self.call(format!("save {path}"));
    }
    fn close(&self, _: &str, path: &str) {
        self.call(format!("close {path}"));
    }
    fn files_changed(&self, _: &str, paths: Vec<String>) {
        self.call(format!("files {}", paths.join(" ")));
    }
    fn restart(&self, _: &str) {
        self.call("restart".into());
    }
    fn capabilities(&self, _: &str, _: &str) -> Capabilities {
        self.can.borrow().clone()
    }
    fn trigger_characters(&self, _: &str, _: &str) -> TriggerCharacters {
        TriggerCharacters { completion: self.triggers.borrow().clone(), ..TriggerCharacters::default() }
    }
    fn completion(&self, _: &str, _: &str, place: Position, typed: Option<char>) -> Reply<Answer<CompletionList>> {
        self.call(format!("completion {} {}", at(place), typed.map(String::from).unwrap_or_default()).trim_end().to_owned());
        self.completion.reply()
    }
    fn resolve_completion(&self, _: &str, _: &str, item: CompletionItem) -> Reply<Answer<CompletionItem>> {
        self.call(format!("resolve {}", item.label));
        self.resolve.reply()
    }
    fn hover(&self, _: &str, _: &str, place: Position) -> Reply<Answer<Hover>> {
        self.call(format!("hover {}", at(place)));
        self.hover.reply()
    }
    fn definition(&self, _: &str, _: &str, place: Position) -> Reply<Answer<Vec<Location>>> {
        self.call(format!("definition {}", at(place)));
        self.definition.reply()
    }
    fn references(&self, _: &str, _: &str, place: Position) -> Reply<Answer<Vec<Location>>> {
        self.call(format!("references {}", at(place)));
        self.references.reply()
    }
    fn document_symbols(&self, _: &str, path: &str) -> Reply<Answer<Vec<DocumentSymbol>>> {
        self.call(format!("symbols {path}"));
        self.symbols.reply()
    }
    fn workspace_symbols(&self, _: &str, query: &str) -> Reply<Answer<Vec<WorkspaceSymbol>>> {
        self.call(format!("find {query}"));
        self.folder_symbols.reply()
    }
    fn prepare_rename(&self, _: &str, _: &str, place: Position) -> Reply<Answer<PrepareRename>> {
        self.call(format!("prepare {}", at(place)));
        self.prepare.reply()
    }
    fn rename(&self, _: &str, _: &str, place: Position, name: &str) -> Reply<Answer<Vec<FileEdits>>> {
        self.call(format!("rename {} {name}", at(place)));
        self.rename.reply()
    }
    fn formatting(&self, _: &str, _: &str, tab_size: u32, spaces: bool) -> Reply<Answer<Vec<TextEdit>>> {
        self.call(format!("format {tab_size} {spaces}"));
        self.format.reply()
    }
}

pub fn server(id: &str, ending: &str, markers: &[&str]) -> ServerStatus {
    let language = ServerLanguage { id: id.into(), extensions: vec![ending.into()], filenames: Vec::new() };
    ServerStatus {
        extension: format!("lsp-{id}"),
        spec: ServerSpec {
            id: id.into(),
            name: id.into(),
            languages: vec![language],
            root_markers: markers.iter().map(|name| (*name).to_owned()).collect(),
            command: ServerCommand { program: id.into(), args: Vec::new() },
            install: None,
            initialization_options: None,
            settings: None,
            snippets: false,
        },
        enabled: true,
        source: ServerSource::System { path: PathBuf::from("/bin/server") },
        can_install: false,
        blocked: None,
        size: None,
    }
}

/// Installs an [`Lsp`] with a server for `.rs` files that can do everything.
pub fn install(cx: &mut TestAppContext) -> (Entity<Lsp>, Rc<FakeLsp>) {
    let fake = Rc::new(FakeLsp::default());
    fake.can.replace(Capabilities {
        has_server: true,
        completion: true,
        completion_resolve: false,
        hover: true,
        definition: true,
        references: true,
        document_symbols: true,
        workspace_symbols: true,
        signature_help: false,
        rename: true,
        prepare_rename: true,
        formatting: true,
    });
    fake.triggers.replace(vec!['.']);
    let lsp = cx.update(Lsp::install);
    lsp.update(cx, |lsp, cx| {
        lsp.connect_fake(fake.clone());
        lsp.set_servers(vec![server("rust", ".rs", &[])], cx);
    });
    fake.take();
    (lsp, fake)
}

pub fn range(from: (u32, u32), to: (u32, u32)) -> Range {
    Range { start: Position::new(from.0, from.1), end: Position::new(to.0, to.1) }
}

pub fn problem(from: (u32, u32), to: (u32, u32), severity: DiagnosticSeverity, message: &str) -> Diagnostic {
    Diagnostic { range: range(from, to), severity: Some(severity), message: message.into(), ..Diagnostic::default() }
}

pub fn tell(lsp: &Entity<Lsp>, folder: &str, path: &str, items: Vec<Diagnostic>, cx: &mut TestAppContext) {
    let event = LspEvent::Diagnostics { folder: folder.into(), path: path.into(), version: None, items };
    lsp.update(cx, |lsp, cx| lsp.on_event(event, cx));
    cx.run_until_parked();
}

pub fn status(lsp: &Entity<Lsp>, folder: &str, state: ServerState, cx: &mut TestAppContext) {
    let server = ServerId { extension: "lsp-rust".into(), server: "rust".into() };
    let event = LspEvent::Status { folder: folder.into(), server, name: "rust-analyzer".into(), state };
    lsp.update(cx, |lsp, cx| lsp.on_event(event, cx));
    cx.run_until_parked();
}

fn wait(cx: &mut TestAppContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

#[gpui::test]
fn edits_are_sent_after_a_pause_and_before_a_question(cx: &mut TestAppContext) {
    let (lsp, fake) = install(cx);
    lsp.update(cx, |lsp, cx| lsp.open("/p", "a.rs", Rope::from("one"), cx));
    cx.run_until_parked();
    assert_eq!(fake.take(), ["open a.rs one"]);

    lsp.update(cx, |lsp, cx| lsp.change("/p", "a.rs", Rope::from("one2"), cx));
    wait(cx, CHANGE_DELAY / 2);
    lsp.update(cx, |lsp, cx| lsp.change("/p", "a.rs", Rope::from("one23"), cx));
    wait(cx, CHANGE_DELAY / 2);
    assert!(fake.take().is_empty(), "still typing");
    wait(cx, CHANGE_DELAY);
    assert_eq!(fake.take(), ["change a.rs one23"]);

    // The question doesn't wait for the pause, and comes after the text.
    let asked = lsp.update(cx, |lsp, cx| {
        lsp.change("/p", "a.rs", Rope::from("one234"), cx);
        lsp.ask("/p", "a.rs", cx, |api, folder, path| api.hover(folder, path, Position::new(0, 1)))
    });
    cx.run_until_parked();
    assert_eq!(fake.take(), ["change a.rs one234", "hover 0:1"]);
    wait(cx, CHANGE_DELAY * 2);
    assert!(fake.take().is_empty(), "nothing is sent twice");
    drop(asked);

    lsp.update(cx, |lsp, cx| {
        lsp.change("/p", "a.rs", Rope::from("two"), cx);
        lsp.saved("/p", "a.rs", cx);
    });
    cx.run_until_parked();
    assert_eq!(fake.take(), ["change a.rs two", "save a.rs"]);
    lsp.update(cx, |lsp, _| lsp.close("/p", "a.rs"));
    lsp.update(cx, |lsp, cx| lsp.change("/p", "a.rs", Rope::from("late"), cx));
    wait(cx, CHANGE_DELAY * 2);
    assert_eq!(fake.take(), ["close a.rs"]);
}

#[gpui::test]
fn a_file_closed_or_opened_again_at_once_stays_in_order(cx: &mut TestAppContext) {
    let (lsp, fake) = install(cx);
    lsp.update(cx, |lsp, cx| {
        lsp.open("/p", "a.rs", Rope::from("one"), cx);
        lsp.close("/p", "a.rs");
    });
    cx.run_until_parked();
    assert!(fake.take().is_empty(), "the servers never heard of it");
    lsp.update(cx, |lsp, cx| {
        lsp.open("/p", "a.rs", Rope::from("one"), cx);
        lsp.open("/p", "a.rs", Rope::from("two"), cx);
    });
    cx.run_until_parked();
    assert_eq!(fake.take(), ["open a.rs two"]);
}

#[gpui::test]
fn long_files_stay_without_servers(cx: &mut TestAppContext) {
    let (lsp, fake) = install(cx);
    let long = "x".repeat(MAX_BYTES + 1);
    lsp.update(cx, |lsp, cx| lsp.open("/p", "a.rs", Rope::from(long.as_str()), cx));
    cx.run_until_parked();
    assert!(fake.take().is_empty());
    lsp.read_with(cx, |lsp, _| {
        assert!(!lsp.is_open("/p", "a.rs"));
        assert_eq!(lsp.capabilities("/p", "a.rs"), Capabilities::default());
        assert_eq!(lsp.missing("/p", "a.rs"), NO_SERVER);
    });
    lsp.update(cx, |lsp, cx| lsp.open("/p", "b.rs", Rope::from("b"), cx));
    cx.run_until_parked();
    lsp.update(cx, |lsp, cx| lsp.change("/p", "b.rs", Rope::from(long.as_str()), cx));
    assert_eq!(fake.take(), ["open b.rs b", "close b.rs"]);
}

#[gpui::test]
fn changed_files_are_reported_together(cx: &mut TestAppContext) {
    let (lsp, fake) = install(cx);
    lsp.update(cx, |lsp, cx| {
        lsp.files_changed("/p", ["b.rs".to_owned()], cx);
        lsp.files_changed("/p", ["a.rs".to_owned(), "b.rs".to_owned()], cx);
    });
    wait(cx, FILES_DELAY * 2);
    assert_eq!(fake.take(), ["files a.rs b.rs"]);
}

#[gpui::test]
fn a_changed_project_file_is_noticed(cx: &mut TestAppContext) {
    let folder = crate::code::tests::TempFolder::new("lsp-markers", &[("Cargo.toml", "[package]"), ("a.rs", "")]);
    let (lsp, fake) = install(cx);
    lsp.update(cx, |lsp, cx| lsp.set_servers(vec![server("rust", ".rs", &["Cargo.toml", "*.lock"])], cx));
    lsp.update(cx, |lsp, cx| lsp.open(folder.path(), "a.rs", Rope::from(""), cx));
    cx.run_until_parked();
    fake.take();
    lsp.update(cx, |lsp, cx| lsp.disk_changed(folder.path(), cx));
    wait(cx, FILES_DELAY * 2);
    assert!(fake.take().is_empty(), "nothing changed");
    std::fs::remove_file(folder.0.join("Cargo.toml")).unwrap();
    lsp.update(cx, |lsp, cx| lsp.disk_changed(folder.path(), cx));
    cx.run_until_parked();
    wait(cx, FILES_DELAY * 2);
    assert_eq!(fake.take(), ["files Cargo.toml"]);
}

#[gpui::test]
fn the_state_of_a_document_is_that_of_its_servers(cx: &mut TestAppContext) {
    let (lsp, _) = install(cx);
    let state = |path: &str, cx: &mut TestAppContext| lsp.read_with(cx, |lsp, _| lsp.doc_state("/p", path));
    status(&lsp, "/p", ServerState::Starting, cx);
    assert_eq!(state("a.rs", cx), Some(DocState::Working("rust-analyzer: 시작하고 있어요".into())));
    assert_eq!(state("a.py", cx), None, "not its language");
    status(&lsp, "/p", ServerState::Busy("Indexing 3/9".into()), cx);
    assert_eq!(state("a.rs", cx), Some(DocState::Working("rust-analyzer: Indexing 3/9".into())));
    status(&lsp, "/p", ServerState::Failed("없어요".into()), cx);
    let failed = DocState::Failed { name: "rust-analyzer".into(), message: "없어요".into() };
    assert_eq!(state("src/A.RS", cx), Some(failed));
    status(&lsp, "/p", ServerState::Ready, cx);
    assert_eq!(state("a.rs", cx), None);

    status(&lsp, "/p", ServerState::Failed("없어요".into()), cx);
    lsp.update(cx, |lsp, cx| lsp.set_servers(Vec::new(), cx));
    assert_eq!(state("a.rs", cx), None, "its extension was removed");
}

#[gpui::test]
fn problems_are_kept_by_file(cx: &mut TestAppContext) {
    let (lsp, _) = install(cx);
    let error = problem((0, 0), (0, 1), DiagnosticSeverity::ERROR, "no");
    tell(&lsp, "/p", "a.rs", vec![error.clone(), Diagnostic { severity: None, ..error.clone() }], cx);
    lsp.read_with(cx, |lsp, _| {
        assert_eq!(counts(lsp.problems_of("/p", "a.rs").iter()), (2, 0));
        assert_eq!(lsp.problems_in("/p").count(), 1);
        assert_eq!(lsp.problems_in("/q").count(), 0);
    });
    tell(&lsp, "/p", "a.rs", Vec::new(), cx);
    lsp.read_with(cx, |lsp, _| assert_eq!(lsp.problems_in("/p").count(), 0));
}
