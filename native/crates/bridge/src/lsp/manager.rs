//! Multi-server LSP manager actor: server registry, lazy per-(server, root) startup,
//! document lifecycle & ordered sync, capability-based request routing, diagnostic
//! merging, pull diagnostics, crash restart with backoff, idle shutdown, and shutdown.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use baton_core::Core;
use baton_core::lang_servers::{self, ServerSource, ServerSpec, ServerStatus};
use lsp_types::{
    CompletionContext, CompletionItem, CompletionList, CompletionParams, CompletionResponse, CompletionTriggerKind,
    Diagnostic, DocumentChangeOperation, DocumentChanges, DocumentDiagnosticParams, DocumentDiagnosticReport,
    DocumentDiagnosticReportKind, DocumentDiagnosticReportResult, DocumentFormattingParams, DocumentSymbolParams,
    DocumentSymbolResponse, FileChangeType, FileEvent, FormattingOptions, GotoDefinitionParams,
    GotoDefinitionResponse, Hover, HoverParams, OneOf, PartialResultParams, Position, PrepareRenameResponse,
    ReferenceContext, ReferenceParams, RenameParams, SignatureHelp, SignatureHelpContext, SignatureHelpParams,
    SignatureHelpTriggerKind, SymbolTag, TextDocumentContentChangeEvent, TextDocumentIdentifier,
    TextDocumentPositionParams, TextEdit, Uri, WorkDoneProgressParams, WorkspaceEdit, WorkspaceSymbolParams,
    WorkspaceSymbolResponse,
};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::client::{ClientEvent, LspClient, PendingRequest, SaveMode, SyncKind, format_closed_error};
use super::text::{
    LineIndex, PositionEncoding, TextCache, compute_incremental_change, convert_completion_item_from_wire,
    convert_completion_item_to_wire, convert_completion_list_from_wire, convert_diagnostic_from_wire,
    convert_hover_from_wire, convert_prepare_rename_from_wire, convert_signature_help_from_wire,
    convert_text_edits_from_wire,
};
use super::transport::{Incoming, Transport};
use super::uri::{join_relative, path_to_uri, to_relative_path, uri_to_path};
use super::{
    Capabilities, DocumentSymbol, FileEdits, Location, LspEvent, PrepareRename, ServerId, ServerState,
    TriggerCharacters, WorkspaceSymbol,
};

pub(crate) type SpawnFuture =
    Pin<Box<dyn Future<Output = Result<(Arc<Transport>, mpsc::UnboundedReceiver<Incoming>), SpawnError>> + Send>>;

#[derive(Debug)]
pub(crate) enum SpawnError {
    /// Missing binary / launch configuration error: fail immediately without retrying.
    Launch(String),
    /// Process or transport failure: eligible for crash backoff restarts.
    Process(String),
}

pub(crate) trait Spawner: Send + Sync + 'static {
    fn spawn(&self, server: ServerId, root: PathBuf, spec: ServerSpec) -> SpawnFuture;
}

pub(crate) struct CoreSpawner {
    core: Core,
}

impl CoreSpawner {
    pub fn new(core: Core) -> Self {
        Self { core }
    }
}

impl Spawner for CoreSpawner {
    fn spawn(&self, server: ServerId, root: PathBuf, _spec: ServerSpec) -> SpawnFuture {
        let core = self.core.clone();
        Box::pin(async move {
            let launch = lang_servers::launch(&core, server.extension, server.server, &root)
                .await
                .map_err(|e| SpawnError::Launch(e.message))?;
            Transport::spawn_process(&launch, &root)
                .map_err(|e| SpawnError::Process(format!("언어 서버를 실행하지 못했어요: {e}")))
        })
    }
}

/// Configurable durations and limits (injectable for deterministic tests).
#[derive(Debug, Clone)]
pub(crate) struct LspConfig {
    pub init_timeout: Duration,
    pub request_timeout: Duration,
    pub slow_request_timeout: Duration,
    pub shutdown_timeout: Duration,
    pub idle_timeout: Duration,
    pub crash_window: Duration,
    pub max_restarts: usize,
    pub restart_backoffs: [Duration; 3],
}

impl Default for LspConfig {
    fn default() -> Self {
        Self {
            init_timeout: Duration::from_secs(30),
            request_timeout: Duration::from_secs(10),
            slow_request_timeout: Duration::from_secs(30),
            shutdown_timeout: Duration::from_secs(2),
            idle_timeout: Duration::from_secs(5 * 60),
            crash_window: Duration::from_secs(5 * 60),
            max_restarts: 3,
            restart_backoffs: [
                Duration::from_millis(500),
                Duration::from_secs(1),
                Duration::from_secs(2),
            ],
        }
    }
}

#[derive(Debug, Clone)]
struct UsableServer {
    id: ServerId,
    spec: ServerSpec,
    source: ServerSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct InstanceKey {
    server: ServerId,
    root: PathBuf,
}

/// Read-only snapshot shared with [`super::LspBackend`] for non-blocking synchronous queries.
#[derive(Debug, Default)]
pub(crate) struct Snapshot {
    servers: Vec<UsableServer>,
    /// Capabilities and triggers for every currently `Ready` instance.
    ready: HashMap<InstanceKey, ReadyMeta>,
}

#[derive(Debug, Clone)]
struct ReadyMeta {
    folder: String,
    caps: Capabilities,
    triggers: TriggerCharacters,
}

impl Snapshot {
    pub fn capabilities(&self, folder: &str, path: &str) -> Capabilities {
        let mut out = Capabilities::default();
        let folder_path = Path::new(folder);
        let abs_path = join_relative(folder_path, path);

        for srv in &self.servers {
            if match_language(&srv.spec, path).is_none() {
                continue;
            }
            if let Some(meta) = self.find_ready_for(&srv.id, folder, &abs_path) {
                out.merge_from(&meta.caps);
            }
        }
        // Workspace symbols can be provided by any ready server in this folder.
        if !out.workspace_symbols
            && self
                .ready
                .values()
                .any(|m| m.folder == folder && m.caps.workspace_symbols)
        {
            out.workspace_symbols = true;
        }
        out
    }

    pub fn trigger_characters(&self, folder: &str, path: &str) -> TriggerCharacters {
        let mut out = TriggerCharacters::default();
        let folder_path = Path::new(folder);
        let abs_path = join_relative(folder_path, path);

        for srv in &self.servers {
            if match_language(&srv.spec, path).is_none() {
                continue;
            }
            if let Some(meta) = self.find_ready_for(&srv.id, folder, &abs_path) {
                out.merge_from(&meta.triggers);
            }
        }
        out
    }

    fn find_ready_for(&self, server: &ServerId, folder: &str, abs_path: &Path) -> Option<&ReadyMeta> {
        // Choose the deepest ready root matching `(server, folder)` that is an ancestor of `abs_path`.
        let mut best: Option<(usize, &ReadyMeta)> = None;
        for (key, meta) in &self.ready {
            if key.server == *server && meta.folder == folder && abs_path.starts_with(&key.root) {
                let depth = key.root.components().count();
                if best.is_none_or(|(d, _)| depth > d) {
                    best = Some((depth, meta));
                }
            }
        }
        best.map(|(_, m)| m)
    }
}

/// Problems of one document with the version they are for, by server.
type ServerDiagnostics = BTreeMap<InstanceKey, (Option<i32>, Vec<Diagnostic>)>;

#[allow(clippy::large_enum_variant)] // Short-lived messages.
pub(crate) enum ManagerCmd {
    SetServers(Vec<ServerStatus>),
    Open {
        folder: String,
        path: String,
        text: Arc<str>,
    },
    Change {
        folder: String,
        path: String,
        text: Arc<str>,
    },
    Save {
        folder: String,
        path: String,
    },
    Close {
        folder: String,
        path: String,
    },
    FilesChanged {
        folder: String,
        paths: Vec<String>,
    },
    Restart {
        folder: String,
    },
    Request(RequestCmd),
    Shutdown {
        done: oneshot::Sender<()>,
    },
}

pub(crate) struct RequestCmd {
    pub folder: String,
    pub path: Option<String>,
    pub kind: RequestKind,
    pub cancel_rx: oneshot::Receiver<()>,
}

#[allow(clippy::large_enum_variant)] // Short-lived messages.
pub(crate) enum RequestKind {
    Completion {
        pos: Position,
        trigger: Option<char>,
        reply: async_channel::Sender<Result<Option<CompletionList>, String>>,
    },
    ResolveCompletion {
        item: CompletionItem,
        reply: async_channel::Sender<Result<Option<CompletionItem>, String>>,
    },
    Hover {
        pos: Position,
        reply: async_channel::Sender<Result<Option<Hover>, String>>,
    },
    Definition {
        pos: Position,
        reply: async_channel::Sender<Result<Option<Vec<Location>>, String>>,
    },
    References {
        pos: Position,
        include_declaration: bool,
        reply: async_channel::Sender<Result<Option<Vec<Location>>, String>>,
    },
    DocumentSymbols {
        reply: async_channel::Sender<Result<Option<Vec<DocumentSymbol>>, String>>,
    },
    WorkspaceSymbols {
        query: String,
        reply: async_channel::Sender<Result<Option<Vec<WorkspaceSymbol>>, String>>,
    },
    SignatureHelp {
        pos: Position,
        trigger: Option<char>,
        reply: async_channel::Sender<Result<Option<SignatureHelp>, String>>,
    },
    PrepareRename {
        pos: Position,
        reply: async_channel::Sender<Result<Option<PrepareRename>, String>>,
    },
    Rename {
        pos: Position,
        new_name: String,
        reply: async_channel::Sender<Result<Option<Vec<FileEdits>>, String>>,
    },
    Formatting {
        tab_size: u32,
        insert_spaces: bool,
        reply: async_channel::Sender<Result<Option<Vec<TextEdit>>, String>>,
    },
}

impl RequestKind {
    fn required_capability(&self) -> RequiredCap {
        match self {
            Self::Completion { .. } => RequiredCap::Completion,
            Self::ResolveCompletion { .. } => RequiredCap::CompletionResolve,
            Self::Hover { .. } => RequiredCap::Hover,
            Self::Definition { .. } => RequiredCap::Definition,
            Self::References { .. } => RequiredCap::References,
            Self::DocumentSymbols { .. } => RequiredCap::DocumentSymbols,
            Self::WorkspaceSymbols { .. } => RequiredCap::WorkspaceSymbols,
            Self::SignatureHelp { .. } => RequiredCap::SignatureHelp,
            Self::PrepareRename { .. } => RequiredCap::PrepareRename,
            Self::Rename { .. } => RequiredCap::Rename,
            Self::Formatting { .. } => RequiredCap::Formatting,
        }
    }

    fn send_none(self) {
        match self {
            Self::Completion { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::ResolveCompletion { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::Hover { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::Definition { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::References { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::DocumentSymbols { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::WorkspaceSymbols { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::SignatureHelp { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::PrepareRename { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::Rename { reply, .. } => { let _ = reply.try_send(Ok(None)); }
            Self::Formatting { reply, .. } => { let _ = reply.try_send(Ok(None)); }
        }
    }

    fn send_err(self, err: String) {
        match self {
            Self::Completion { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::ResolveCompletion { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::Hover { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::Definition { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::References { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::DocumentSymbols { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::WorkspaceSymbols { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::SignatureHelp { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::PrepareRename { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::Rename { reply, .. } => { let _ = reply.try_send(Err(err)); }
            Self::Formatting { reply, .. } => { let _ = reply.try_send(Err(err)); }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum RequiredCap {
    Completion,
    CompletionResolve,
    Hover,
    Definition,
    References,
    DocumentSymbols,
    WorkspaceSymbols,
    SignatureHelp,
    PrepareRename,
    Rename,
    Formatting,
}

impl RequiredCap {
    fn satisfied_by(self, caps: &Capabilities) -> bool {
        match self {
            Self::Completion => caps.completion,
            Self::CompletionResolve => caps.completion_resolve,
            Self::Hover => caps.hover,
            Self::Definition => caps.definition,
            Self::References => caps.references,
            Self::DocumentSymbols => caps.document_symbols,
            Self::WorkspaceSymbols => caps.workspace_symbols,
            Self::SignatureHelp => caps.signature_help,
            Self::PrepareRename => caps.prepare_rename,
            Self::Rename => caps.rename,
            Self::Formatting => caps.formatting,
        }
    }
}

enum InternalEvent {
    InitFinished {
        key: InstanceKey,
        epoch: u64,
        result: Result<Arc<LspClient>, InitFailure>,
    },
    Client {
        key: InstanceKey,
        epoch: u64,
        event: ClientEvent,
    },
    DiagnosticsConverted {
        key: InstanceKey,
        epoch: u64,
        seq: u64,
        folder: String,
        path: String,
        version: Option<i32>,
        items: Vec<Diagnostic>,
    },
    PullDiagnosticsResult {
        key: InstanceKey,
        epoch: u64,
        uri: Uri,
        report: DocumentDiagnosticReport,
    },
    IdleTimeout {
        key: InstanceKey,
        epoch: u64,
    },
    RestartBackoff {
        key: InstanceKey,
        epoch: u64,
    },
    WatchedFilesResolved {
        folder: String,
        entries: Vec<(PathBuf, bool)>,
    },
}

enum InitFailure {
    Launch(String),
    Crash(String),
}

struct OpenDoc {
    folder: String,
    path: String,
    abs_path: PathBuf,
    uri: Uri,
    text: Arc<str>,
    version: i32,
}

enum InstancePhase {
    Starting,
    Ready(Arc<LspClient>),
    WaitingRestart,
    Failed,
}

struct Instance {
    folder: String,
    spec: ServerSpec,
    epoch: u64,
    phase: InstancePhase,
    /// Open documents last sent to THIS live client process: `uri -> (version, text)`.
    sent_docs: HashMap<Uri, (i32, Arc<str>)>,
    /// Crash timestamps within `config.crash_window`.
    crash_times: VecDeque<Instant>,
    idle_timer: Option<tokio::task::JoinHandle<()>>,
    restart_timer: Option<tokio::task::JoinHandle<()>>,
    /// True once the server pushes `publishDiagnostics`, disabling redundant pulls.
    pushed_diagnostics: bool,
    /// Previous `resultId` per URI for pull diagnostics.
    pull_result_ids: HashMap<Uri, String>,
    /// In-flight pull task per URI (aborted when a newer edit arrives).
    pull_tasks: HashMap<Uri, tokio::task::JoinHandle<()>>,
    /// Monotonic diagnostic conversion sequence per rel_path so async disk reads never reorder.
    diag_seq: HashMap<String, u64>,
    /// Last emitted progress message (for Busy status).
    busy_message: Option<String>,
}

impl Instance {
    fn abort_timers_and_pulls(&mut self) {
        if let Some(h) = self.idle_timer.take() {
            h.abort();
        }
        if let Some(h) = self.restart_timer.take() {
            h.abort();
        }
        for (_, h) in self.pull_tasks.drain() {
            h.abort();
        }
    }

    fn client(&self) -> Option<&Arc<LspClient>> {
        match &self.phase {
            InstancePhase::Ready(c) => Some(c),
            _ => None,
        }
    }

    fn is_starting(&self) -> bool {
        matches!(self.phase, InstancePhase::Starting | InstancePhase::WaitingRestart)
    }
}

/// Spawns the LSP manager actor on `handle` and returns the command sender, snapshot, and event receiver.
pub(crate) fn spawn_manager(
    handle: &tokio::runtime::Handle,
    spawner: Arc<dyn Spawner>,
    config: LspConfig,
) -> (mpsc::UnboundedSender<ManagerCmd>, Arc<RwLock<Snapshot>>, async_channel::Receiver<LspEvent>) {
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (event_tx, event_rx) = async_channel::unbounded();
    let snapshot = Arc::new(RwLock::new(Snapshot::default()));
    let actor_snapshot = snapshot.clone();

    handle.spawn(async move {
        let mut actor = LspActor::new(spawner, config, actor_snapshot, event_tx);
        actor.run(cmd_rx).await;
    });

    (cmd_tx, snapshot, event_rx)
}

struct LspActor {
    spawner: Arc<dyn Spawner>,
    config: LspConfig,
    snapshot: Arc<RwLock<Snapshot>>,
    event_tx: async_channel::Sender<LspEvent>,
    internal_tx: mpsc::UnboundedSender<InternalEvent>,
    internal_rx: mpsc::UnboundedReceiver<InternalEvent>,

    servers: Vec<UsableServer>,
    open_docs: HashMap<(String, String), OpenDoc>,
    instances: HashMap<InstanceKey, Instance>,
    /// Merged diagnostics storage: `(folder, rel_path) -> BTreeMap<InstanceKey, (version, items)>`.
    diagnostics: HashMap<(String, String), ServerDiagnostics>,
    /// Requests queued while a higher-priority matching server is still starting.
    queued_requests: Vec<RequestCmd>,
    next_epoch: u64,
}

impl LspActor {
    fn new(
        spawner: Arc<dyn Spawner>,
        config: LspConfig,
        snapshot: Arc<RwLock<Snapshot>>,
        event_tx: async_channel::Sender<LspEvent>,
    ) -> Self {
        let (internal_tx, internal_rx) = mpsc::unbounded_channel();
        Self {
            spawner,
            config,
            snapshot,
            event_tx,
            internal_tx,
            internal_rx,
            servers: Vec::new(),
            open_docs: HashMap::new(),
            instances: HashMap::new(),
            diagnostics: HashMap::new(),
            queued_requests: Vec::new(),
            next_epoch: 1,
        }
    }

    async fn run(&mut self, mut cmd_rx: mpsc::UnboundedReceiver<ManagerCmd>) {
        loop {
            tokio::select! {
                // Prioritize incoming commands in strict FIFO order relative to each other.
                cmd = cmd_rx.recv() => {
                    match cmd {
                        Some(ManagerCmd::Shutdown { done }) => {
                            self.handle_shutdown().await;
                            let _ = done.send(());
                            break;
                        }
                        Some(cmd) => self.handle_cmd(cmd),
                        None => {
                            self.handle_shutdown().await;
                            break;
                        }
                    }
                }
                internal = self.internal_rx.recv() => {
                    if let Some(ev) = internal {
                        self.handle_internal(ev);
                    }
                }
            }
        }
    }

    fn handle_cmd(&mut self, cmd: ManagerCmd) {
        match cmd {
            ManagerCmd::SetServers(statuses) => self.on_set_servers(statuses),
            ManagerCmd::Open { folder, path, text } => self.on_open(folder, path, text),
            ManagerCmd::Change { folder, path, text } => self.on_change(folder, path, text),
            ManagerCmd::Save { folder, path } => self.on_save(folder, path),
            ManagerCmd::Close { folder, path } => self.on_close(folder, path),
            ManagerCmd::FilesChanged { folder, paths } => self.on_files_changed(folder, paths),
            ManagerCmd::Restart { folder } => self.on_restart(folder),
            ManagerCmd::Request(req) => self.on_request(req),
            ManagerCmd::Shutdown { .. } => {}
        }
    }

    fn handle_internal(&mut self, ev: InternalEvent) {
        match ev {
            InternalEvent::InitFinished { key, epoch, result } => self.on_init_finished(key, epoch, result),
            InternalEvent::Client { key, epoch, event } => self.on_client_event(key, epoch, event),
            InternalEvent::DiagnosticsConverted {
                key,
                epoch,
                seq,
                folder,
                path,
                version,
                items,
            } => self.on_diagnostics_converted(key, epoch, seq, folder, path, version, items),
            InternalEvent::PullDiagnosticsResult { key, epoch, uri, report } => {
                self.on_pull_diagnostics_result(key, epoch, uri, report);
            }
            InternalEvent::IdleTimeout { key, epoch } => self.on_idle_timeout(key, epoch),
            InternalEvent::RestartBackoff { key, epoch } => self.on_restart_backoff(key, epoch),
            InternalEvent::WatchedFilesResolved { folder, entries } => {
                self.on_watched_files_resolved(&folder, entries);
            }
        }
    }

    fn bump_epoch(&mut self) -> u64 {
        let g = self.next_epoch;
        self.next_epoch += 1;
        g
    }

    fn emit_status(&self, folder: &str, key: &InstanceKey, name: &str, state: ServerState) {
        let _ = self.event_tx.try_send(LspEvent::Status {
            folder: folder.to_owned(),
            server: key.server.clone(),
            name: name.to_owned(),
            state,
        });
    }

    fn refresh_snapshot(&self) {
        let mut snap = self.snapshot.write().unwrap_or_else(|e| e.into_inner());
        snap.servers = self.servers.clone();
        snap.ready.clear();
        for (key, inst) in &self.instances {
            if let InstancePhase::Ready(client) = &inst.phase {
                snap.ready.insert(
                    key.clone(),
                    ReadyMeta {
                        folder: inst.folder.clone(),
                        caps: client.capability_flags(),
                        triggers: client.trigger_characters(),
                    },
                );
            }
        }
    }

    fn on_set_servers(&mut self, statuses: Vec<ServerStatus>) {
        let new_usable: Vec<UsableServer> = statuses
            .into_iter()
            .filter(|s| s.enabled && !matches!(s.source, ServerSource::Missing))
            .map(|s| UsableServer {
                id: ServerId { extension: s.extension, server: s.spec.id.clone() },
                spec: s.spec,
                source: s.source,
            })
            .collect();

        let old_by_id: HashMap<ServerId, UsableServer> =
            self.servers.iter().cloned().map(|s| (s.id.clone(), s)).collect();
        let new_by_id: HashMap<ServerId, UsableServer> =
            new_usable.iter().cloned().map(|s| (s.id.clone(), s)).collect();

        // Stop instances whose server disappeared or whose spec/source changed.
        let to_stop: Vec<InstanceKey> = self
            .instances
            .keys()
            .filter(|key| match (old_by_id.get(&key.server), new_by_id.get(&key.server)) {
                (_, None) => true,
                (Some(old), Some(new)) => old.spec != new.spec || old.source != new.source,
                (None, Some(_)) => true,
            })
            .cloned()
            .collect();

        for key in to_stop {
            self.stop_instance(&key, true);
        }

        self.servers = new_usable;
        self.refresh_snapshot();

        // Start newly available or changed servers for already-open documents.
        let doc_keys: Vec<(String, String)> = self.open_docs.keys().cloned().collect();
        for (folder, path) in doc_keys {
            self.attach_open_doc_to_servers(&folder, &path);
        }

        self.flush_queued_requests();
    }

    fn on_open(&mut self, folder: String, path: String, text: Arc<str>) {
        let abs_path = join_relative(Path::new(&folder), &path);
        let Ok(uri) = path_to_uri(&abs_path) else {
            return;
        };

        // If already open, treat as a content update instead of sending duplicate `didOpen`.
        let doc_key = (folder.clone(), path.clone());
        if self.open_docs.contains_key(&doc_key) {
            self.on_change(folder, path, text);
            return;
        }

        self.open_docs.insert(
            doc_key,
            OpenDoc {
                folder: folder.clone(),
                path: path.clone(),
                abs_path,
                uri,
                text,
                version: 1,
            },
        );
        self.attach_open_doc_to_servers(&folder, &path);
    }

    fn attach_open_doc_to_servers(&mut self, folder: &str, path: &str) {
        let Some(doc) = self.open_docs.get(&(folder.to_owned(), path.to_owned())) else {
            return;
        };
        let abs_path = doc.abs_path.clone();
        let uri = doc.uri.clone();
        let text = doc.text.clone();
        let version = doc.version;

        let matches = self.matching_servers_for(folder, path, &abs_path);
        for (srv, lang_id, root) in matches {
            let key = InstanceKey { server: srv.id.clone(), root: root.clone() };
            if !self.instances.contains_key(&key) {
                self.start_instance(key.clone(), folder.to_owned(), srv.spec.clone(), VecDeque::new());
            } else if let Some(inst) = self.instances.get_mut(&key) {
                // Cancel any pending idle shutdown timer now that a document is open.
                if let Some(h) = inst.idle_timer.take() {
                    h.abort();
                }
                if let InstancePhase::Ready(client) = &inst.phase
                    && !inst.sent_docs.contains_key(&uri)
                {
                    let client = client.clone();
                    let _ = client.did_open(uri.clone(), lang_id, version, text.to_string());
                    inst.sent_docs.insert(uri.clone(), (version, text.clone()));
                    self.maybe_pull_diagnostics(&key, &uri);
                }
            }
        }
    }

    fn on_change(&mut self, folder: String, path: String, text: Arc<str>) {
        let doc_key = (folder.clone(), path.clone());
        let Some(doc) = self.open_docs.get_mut(&doc_key) else {
            self.on_open(folder, path, text);
            return;
        };
        if doc.text == text {
            return;
        }
        doc.version += 1;
        doc.text = text.clone();
        let version = doc.version;
        let uri = doc.uri.clone();
        let abs_path = doc.abs_path.clone();

        let matches = self.matching_servers_for(&folder, &path, &abs_path);
        for (srv, lang_id, root) in matches {
            let key = InstanceKey { server: srv.id, root };
            let mut should_pull = false;
            if let Some(inst) = self.instances.get_mut(&key)
                && let InstancePhase::Ready(client) = &inst.phase
            {
                let client = client.clone();
                if let Some((_, old_text)) = inst.sent_docs.get(&uri).cloned() {
                    match client.sync_kind() {
                        SyncKind::None => {}
                        SyncKind::Incremental => {
                            if let Some(change) =
                                compute_incremental_change(&old_text, &text, client.encoding())
                            {
                                let _ = client.did_change(uri.clone(), version, vec![change]);
                            }
                        }
                        SyncKind::Full => {
                            let _ = client.did_change(
                                uri.clone(),
                                version,
                                vec![TextDocumentContentChangeEvent {
                                    range: None,
                                    range_length: None,
                                    text: text.to_string(),
                                }],
                            );
                        }
                    }
                    inst.sent_docs.insert(uri.clone(), (version, text.clone()));
                    should_pull = true;
                } else {
                    let _ = client.did_open(uri.clone(), lang_id, version, text.to_string());
                    inst.sent_docs.insert(uri.clone(), (version, text.clone()));
                    should_pull = true;
                }
            }
            if should_pull {
                self.maybe_pull_diagnostics(&key, &uri);
            }
        }
    }

    fn on_save(&mut self, folder: String, path: String) {
        let doc_key = (folder.clone(), path.clone());
        let Some(doc) = self.open_docs.get(&doc_key) else {
            return;
        };
        let uri = doc.uri.clone();
        let text = doc.text.clone();
        let abs_path = doc.abs_path.clone();

        let matches = self.matching_servers_for(&folder, &path, &abs_path);
        for (srv, _, root) in matches {
            let key = InstanceKey { server: srv.id, root };
            let mut should_pull = false;
            if let Some(inst) = self.instances.get(&key)
                && let InstancePhase::Ready(client) = &inst.phase
                && inst.sent_docs.contains_key(&uri)
            {
                match client.save_mode() {
                    SaveMode::None => {}
                    SaveMode::WithoutText => {
                        let _ = client.did_save(uri.clone(), None);
                    }
                    SaveMode::WithText => {
                        let _ = client.did_save(uri.clone(), Some(text.to_string()));
                    }
                }
                should_pull = true;
            }
            if should_pull {
                self.maybe_pull_diagnostics(&key, &uri);
            }
        }
    }

    fn on_close(&mut self, folder: String, path: String) {
        let doc_key = (folder.clone(), path.clone());
        let Some(doc) = self.open_docs.remove(&doc_key) else {
            return;
        };
        let uri = doc.uri;
        let abs_path = doc.abs_path;

        let matches = self.matching_servers_for(&folder, &path, &abs_path);
        for (srv, _, root) in matches {
            let key = InstanceKey { server: srv.id, root };
            let mut clear_pull_diag = false;
            if let Some(inst) = self.instances.get_mut(&key) {
                if let Some(h) = inst.pull_tasks.remove(&uri) {
                    h.abort();
                }
                inst.pull_result_ids.remove(&uri);
                if let InstancePhase::Ready(client) = &inst.phase {
                    let is_pull_only = client.diagnostic_pull_id().is_some() && !inst.pushed_diagnostics;
                    if inst.sent_docs.remove(&uri).is_some() {
                        let _ = client.did_close(uri.clone());
                    }
                    clear_pull_diag = is_pull_only;
                }
            }
            if clear_pull_diag {
                self.update_merged_diagnostics(&key, &folder, &path, None, Vec::new());
            }
            self.maybe_schedule_idle(&key);
        }
    }

    fn maybe_schedule_idle(&mut self, key: &InstanceKey) {
        if self.has_open_docs_for(key) {
            return;
        }
        let Some(inst) = self.instances.get_mut(key) else {
            return;
        };
        if inst.idle_timer.is_some() {
            return;
        }
        if matches!(inst.phase, InstancePhase::Failed) {
            return;
        }
        let timeout = self.config.idle_timeout;
        let tx = self.internal_tx.clone();
        let k = key.clone();
        let epoch = inst.epoch;
        inst.idle_timer = Some(tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            let _ = tx.send(InternalEvent::IdleTimeout { key: k, epoch });
        }));
    }

    fn on_idle_timeout(&mut self, key: InstanceKey, epoch: u64) {
        let Some(inst) = self.instances.get(&key) else {
            return;
        };
        if inst.epoch != epoch || self.has_open_docs_for(&key) {
            return;
        }
        self.stop_instance(&key, true);
    }

    fn on_files_changed(&mut self, folder: String, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let has_watcher = self.instances.values().any(|inst| {
            inst.folder == folder
                && inst.client().is_some_and(|c| c.has_file_watchers())
        });
        if !has_watcher {
            return;
        }

        let tx = self.internal_tx.clone();
        let folder_clone = folder.clone();
        tokio::task::spawn_blocking(move || {
            let base = Path::new(&folder_clone);
            let entries: Vec<(PathBuf, bool)> = paths
                .into_iter()
                .map(|p| {
                    let abs = if Path::new(&p).is_absolute() {
                        PathBuf::from(p)
                    } else {
                        join_relative(base, &p)
                    };
                    let exists = abs.exists();
                    (abs, exists)
                })
                .collect();
            let _ = tx.send(InternalEvent::WatchedFilesResolved { folder: folder_clone, entries });
        });
    }

    fn on_watched_files_resolved(&mut self, folder: &str, entries: Vec<(PathBuf, bool)>) {
        for inst in self.instances.values() {
            if inst.folder != folder {
                continue;
            }
            let Some(client) = inst.client() else {
                continue;
            };
            if !client.has_file_watchers() {
                continue;
            }
            let mut events = Vec::new();
            for (abs, exists) in &entries {
                let is_deleted = !exists;
                if client.matches_watched_file(abs, is_deleted)
                    && let Ok(uri) = path_to_uri(abs)
                {
                    let typ = if *exists { FileChangeType::CHANGED } else { FileChangeType::DELETED };
                    events.push(FileEvent { uri, typ });
                }
            }
            if !events.is_empty() {
                let _ = client.did_change_watched_files(events);
            }
        }
    }

    fn on_restart(&mut self, folder: String) {
        let keys: Vec<InstanceKey> = self
            .instances
            .iter()
            .filter(|(_, inst)| inst.folder == folder)
            .map(|(k, _)| k.clone())
            .collect();
        for key in keys {
            self.stop_instance(&key, true);
        }

        let docs: Vec<(String, String)> = self
            .open_docs
            .keys()
            .filter(|(f, _)| f == &folder)
            .cloned()
            .collect();
        for (f, p) in docs {
            self.attach_open_doc_to_servers(&f, &p);
        }
    }

    fn start_instance(
        &mut self,
        key: InstanceKey,
        folder: String,
        spec: ServerSpec,
        crash_times: VecDeque<Instant>,
    ) {
        let epoch = self.bump_epoch();
        let name = spec.name.clone();
        let settings = spec.settings.clone();
        let init_options = spec.initialization_options.clone();
        let snippets = spec.snippets;

        self.instances.insert(
            key.clone(),
            Instance {
                folder: folder.clone(),
                spec: spec.clone(),
                epoch,
                phase: InstancePhase::Starting,
                sent_docs: HashMap::new(),
                crash_times,
                idle_timer: None,
                restart_timer: None,
                pushed_diagnostics: false,
                pull_result_ids: HashMap::new(),
                pull_tasks: HashMap::new(),
                diag_seq: HashMap::new(),
                busy_message: None,
            },
        );
        self.refresh_snapshot();
        self.emit_status(&folder, &key, &name, ServerState::Starting);

        let spawner = self.spawner.clone();
        let internal_tx = self.internal_tx.clone();
        let init_timeout = self.config.init_timeout;
        let spawn_key = key.clone();
        tokio::spawn(async move {
            let spawned = spawner.spawn(spawn_key.server.clone(), spawn_key.root.clone(), spec).await;
            let (transport, incoming) = match spawned {
                Ok(pair) => pair,
                Err(SpawnError::Launch(msg)) => {
                    let _ = internal_tx.send(InternalEvent::InitFinished {
                        key: spawn_key,
                        epoch,
                        result: Err(InitFailure::Launch(msg)),
                    });
                    return;
                }
                Err(SpawnError::Process(msg)) => {
                    let _ = internal_tx.send(InternalEvent::InitFinished {
                        key: spawn_key,
                        epoch,
                        result: Err(InitFailure::Crash(msg)),
                    });
                    return;
                }
            };

            let (client_ev_tx, mut client_ev_rx) = mpsc::unbounded_channel();
            let fwd_tx = internal_tx.clone();
            let fwd_key = spawn_key.clone();
            tokio::spawn(async move {
                while let Some(ev) = client_ev_rx.recv().await {
                    let _ = fwd_tx.send(InternalEvent::Client {
                        key: fwd_key.clone(),
                        epoch,
                        event: ev,
                    });
                }
            });

            let result = LspClient::initialize(
                transport,
                incoming,
                spawn_key.root.clone(),
                settings,
                init_options,
                snippets,
                client_ev_tx,
                init_timeout,
            )
            .await
            .map_err(InitFailure::Crash);

            let _ = internal_tx.send(InternalEvent::InitFinished {
                key: spawn_key,
                epoch,
                result,
            });
        });
    }

    fn on_init_finished(&mut self, key: InstanceKey, epoch: u64, result: Result<Arc<LspClient>, InitFailure>) {
        let Some(inst) = self.instances.get_mut(&key) else {
            // Instance was already stopped/removed before init finished: kill the orphan!
            if let Ok(client) = result {
                let budget = self.config.shutdown_timeout;
                tokio::spawn(async move { client.shutdown(budget).await });
            }
            return;
        };
        if inst.epoch != epoch {
            if let Ok(client) = result {
                let budget = self.config.shutdown_timeout;
                tokio::spawn(async move { client.shutdown(budget).await });
            }
            return;
        }

        match result {
            Ok(client) => {
                let folder = inst.folder.clone();
                let name = inst.spec.name.clone();
                let spec = inst.spec.clone();
                inst.phase = InstancePhase::Ready(client.clone());

                // Open every currently open document matching this `(server, root)` BEFORE
                // emitting `Ready` or flushing queued requests!
                let docs_to_open: Vec<(Uri, String, i32, Arc<str>)> = self
                    .open_docs
                    .values()
                    .filter(|d| d.folder == folder)
                    .filter_map(|d| {
                        let lang = match_language(&spec, &d.path)?;
                        let root = resolve_root(Path::new(&d.folder), &d.abs_path, &spec.root_markers);
                        if root == key.root {
                            Some((d.uri.clone(), lang, d.version, d.text.clone()))
                        } else {
                            None
                        }
                    })
                    .collect();

                let mut opened_uris = Vec::with_capacity(docs_to_open.len());
                if let Some(inst) = self.instances.get_mut(&key) {
                    for (uri, lang_id, version, text) in docs_to_open {
                        let _ = client.did_open(uri.clone(), lang_id, version, text.to_string());
                        inst.sent_docs.insert(uri.clone(), (version, text));
                        opened_uris.push(uri);
                    }
                }

                self.refresh_snapshot();
                let state = self
                    .instances
                    .get(&key)
                    .and_then(|i| i.busy_message.clone())
                    .map(ServerState::Busy)
                    .unwrap_or(ServerState::Ready);
                self.emit_status(&folder, &key, &name, state);

                for uri in opened_uris {
                    self.maybe_pull_diagnostics(&key, &uri);
                }

                self.maybe_schedule_idle(&key);
                self.flush_queued_requests();
            }
            Err(InitFailure::Launch(msg)) => {
                let folder = inst.folder.clone();
                let name = inst.spec.name.clone();
                inst.abort_timers_and_pulls();
                inst.phase = InstancePhase::Failed;
                self.refresh_snapshot();
                self.emit_status(&folder, &key, &name, ServerState::Failed(msg));
                self.flush_queued_requests();
            }
            Err(InitFailure::Crash(msg)) => {
                self.handle_crash(key, epoch, msg);
            }
        }
    }

    fn on_client_event(&mut self, key: InstanceKey, epoch: u64, event: ClientEvent) {
        let Some(inst) = self.instances.get_mut(&key) else {
            return;
        };
        if inst.epoch != epoch {
            return;
        }
        match event {
            ClientEvent::PublishDiagnostics { uri, version, diagnostics } => {
                inst.pushed_diagnostics = true;
                let folder = inst.folder.clone();
                let encoding = inst.client().map(|c| c.encoding()).unwrap_or(PositionEncoding::Utf16);
                self.process_diagnostics(key, epoch, folder, uri, version, diagnostics, encoding);
            }
            ClientEvent::Progress(msg) => {
                inst.busy_message = msg.clone();
                if matches!(inst.phase, InstancePhase::Ready(_)) {
                    let folder = inst.folder.clone();
                    let name = inst.spec.name.clone();
                    let state = match msg {
                        Some(m) => ServerState::Busy(m),
                        None => ServerState::Ready,
                    };
                    self.emit_status(&folder, &key, &name, state);
                }
            }
            ClientEvent::Closed { reason, stderr } => {
                // Only treat as crash once past init (during init, `InitFinished` handles it).
                if matches!(inst.phase, InstancePhase::Ready(_)) {
                    let msg = format_closed_error(reason.as_deref(), &stderr);
                    self.handle_crash(key, epoch, msg);
                }
            }
        }
    }

    fn handle_crash(&mut self, key: InstanceKey, epoch: u64, detail: String) {
        let Some(inst) = self.instances.get_mut(&key) else {
            return;
        };
        if inst.epoch != epoch {
            return;
        }
        inst.abort_timers_and_pulls();
        inst.sent_docs.clear();
        inst.pull_result_ids.clear();
        inst.busy_message = None;
        let folder = inst.folder.clone();
        let name = inst.spec.name.clone();

        self.clear_instance_diagnostics(&key);

        if !self.has_open_docs_for(&key) {
            self.instances.remove(&key);
            self.refresh_snapshot();
            self.emit_status(&folder, &key, &name, ServerState::Stopped);
            self.flush_queued_requests();
            return;
        }

        let now = Instant::now();
        let window = self.config.crash_window;
        let max_restarts = self.config.max_restarts;
        let backoffs = self.config.restart_backoffs;

        let Some(inst) = self.instances.get_mut(&key) else {
            return;
        };
        while let Some(&front) = inst.crash_times.front() {
            if now.saturating_duration_since(front) >= window {
                inst.crash_times.pop_front();
            } else {
                break;
            }
        }
        inst.crash_times.push_back(now);

        if inst.crash_times.len() <= max_restarts {
            let attempt = inst.crash_times.len() - 1;
            let delay = backoffs[attempt.min(backoffs.len() - 1)];
            let next_epoch = self.bump_epoch();
            let inst = self.instances.get_mut(&key).unwrap();
            inst.epoch = next_epoch;
            inst.phase = InstancePhase::WaitingRestart;
            let tx = self.internal_tx.clone();
            let k = key.clone();
            inst.restart_timer = Some(tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                let _ = tx.send(InternalEvent::RestartBackoff { key: k, epoch: next_epoch });
            }));
            self.refresh_snapshot();
            self.emit_status(&folder, &key, &name, ServerState::Starting);
        } else {
            let msg = format!("언어 서버가 반복해서 종료되어 중단했어요.\n{detail}");
            inst.phase = InstancePhase::Failed;
            self.refresh_snapshot();
            self.emit_status(&folder, &key, &name, ServerState::Failed(msg));
            self.flush_queued_requests();
        }
    }

    fn on_restart_backoff(&mut self, key: InstanceKey, epoch: u64) {
        let Some(inst) = self.instances.get(&key) else {
            return;
        };
        if inst.epoch != epoch {
            return;
        }
        if !self.has_open_docs_for(&key) {
            let folder = inst.folder.clone();
            let name = inst.spec.name.clone();
            self.instances.remove(&key);
            self.refresh_snapshot();
            self.emit_status(&folder, &key, &name, ServerState::Stopped);
            return;
        }
        let folder = inst.folder.clone();
        let spec = inst.spec.clone();
        let crash_times = inst.crash_times.clone();
        self.start_instance(key, folder, spec, crash_times);
    }

    fn process_diagnostics(
        &mut self,
        key: InstanceKey,
        epoch: u64,
        folder: String,
        uri: Uri,
        version: Option<i32>,
        mut diagnostics: Vec<Diagnostic>,
        encoding: PositionEncoding,
    ) {
        let Some(abs_path) = uri_to_path(&uri) else {
            return;
        };
        let Some(rel_path) = to_relative_path(Path::new(&folder), &abs_path) else {
            return;
        };

        let Some(inst) = self.instances.get_mut(&key) else {
            return;
        };
        let seq = {
            let entry = inst.diag_seq.entry(rel_path.clone()).or_insert(0);
            *entry += 1;
            *entry
        };

        // Fast path: UTF-32 or empty list needs no conversion or disk reads.
        if encoding == PositionEncoding::Utf32 || diagnostics.is_empty() {
            self.update_merged_diagnostics(&key, &folder, &rel_path, version, diagnostics);
            return;
        }

        // Convert off the actor loop so unopened disk reads never stall the actor or UI.
        let open_texts = self.snapshot_open_texts(&key);
        let tx = self.internal_tx.clone();
        tokio::task::spawn_blocking(move || {
            let mut cache = TextCache::new(open_texts);
            for diag in &mut diagnostics {
                convert_diagnostic_from_wire(diag, &uri, encoding, &mut cache);
            }
            let _ = tx.send(InternalEvent::DiagnosticsConverted {
                key,
                epoch,
                seq,
                folder,
                path: rel_path,
                version,
                items: diagnostics,
            });
        });
    }

    fn on_diagnostics_converted(
        &mut self,
        key: InstanceKey,
        epoch: u64,
        seq: u64,
        folder: String,
        path: String,
        version: Option<i32>,
        items: Vec<Diagnostic>,
    ) {
        let Some(inst) = self.instances.get(&key) else {
            return;
        };
        if inst.epoch != epoch {
            return;
        }
        if inst.diag_seq.get(&path).copied().unwrap_or(0) > seq {
            // A newer diagnostics batch has already superseded this one.
            return;
        }
        self.update_merged_diagnostics(&key, &folder, &path, version, items);
    }

    fn update_merged_diagnostics(
        &mut self,
        key: &InstanceKey,
        folder: &str,
        path: &str,
        version: Option<i32>,
        items: Vec<Diagnostic>,
    ) {
        let doc_key = (folder.to_owned(), path.to_owned());
        let entry = self.diagnostics.entry(doc_key.clone()).or_default();
        if items.is_empty() {
            entry.remove(key);
        } else {
            entry.insert(key.clone(), (version, items));
        }

        let mut merged = Vec::new();
        let mut out_version = version;
        for (v, list) in entry.values() {
            if out_version.is_none() {
                out_version = *v;
            }
            merged.extend(list.iter().cloned());
        }
        if entry.is_empty() {
            self.diagnostics.remove(&doc_key);
        }

        let _ = self.event_tx.try_send(LspEvent::Diagnostics {
            folder: folder.to_owned(),
            path: path.to_owned(),
            version: out_version,
            items: merged,
        });
    }

    fn clear_instance_diagnostics(&mut self, key: &InstanceKey) {
        let affected: Vec<(String, String)> = self
            .diagnostics
            .iter()
            .filter(|(_, by_srv)| by_srv.contains_key(key))
            .map(|(doc_key, _)| doc_key.clone())
            .collect();
        for (folder, path) in affected {
            self.update_merged_diagnostics(key, &folder, &path, None, Vec::new());
        }
    }

    fn maybe_pull_diagnostics(&mut self, key: &InstanceKey, uri: &Uri) {
        let Some(inst) = self.instances.get_mut(key) else {
            return;
        };
        if inst.pushed_diagnostics {
            return;
        }
        let Some(client) = inst.client().cloned() else {
            return;
        };
        let Some(identifier) = client.diagnostic_pull_id() else {
            return;
        };

        // Cancel any in-flight pull for this document.
        if let Some(prev) = inst.pull_tasks.remove(uri) {
            prev.abort();
        }
        let previous_result_id = inst.pull_result_ids.get(uri).cloned();
        let params = DocumentDiagnosticParams {
            text_document: TextDocumentIdentifier { uri: uri.clone() },
            identifier,
            previous_result_id,
            work_done_progress_params: WorkDoneProgressParams::default(),
            partial_result_params: PartialResultParams::default(),
        };
        let Ok(params_val) = serde_json::to_value(params) else {
            return;
        };
        let Ok(pending) = client.start_request("textDocument/diagnostic", params_val) else {
            return;
        };

        let tx = self.internal_tx.clone();
        let k = key.clone();
        let epoch = inst.epoch;
        let uri_clone = uri.clone();
        let timeout = self.config.request_timeout;
        let handle = tokio::spawn(async move {
            let (_cancel_tx, cancel_rx) = oneshot::channel();
            let Ok(raw) = pending.wait(timeout, cancel_rx).await else {
                return;
            };
            if let Ok(DocumentDiagnosticReportResult::Report(report)) =
                serde_json::from_value::<DocumentDiagnosticReportResult>(raw)
            {
                let _ = tx.send(InternalEvent::PullDiagnosticsResult {
                    key: k,
                    epoch,
                    uri: uri_clone,
                    report,
                });
            }
        });
        inst.pull_tasks.insert(uri.clone(), handle);
    }

    fn on_pull_diagnostics_result(
        &mut self,
        key: InstanceKey,
        epoch: u64,
        uri: Uri,
        report: DocumentDiagnosticReport,
    ) {
        let Some(inst) = self.instances.get_mut(&key) else {
            return;
        };
        if inst.epoch != epoch || inst.pushed_diagnostics {
            return;
        }
        let folder = inst.folder.clone();
        let encoding = inst.client().map(|c| c.encoding()).unwrap_or(PositionEncoding::Utf16);
        let version = inst.sent_docs.get(&uri).map(|(v, _)| *v);

        match report {
            DocumentDiagnosticReport::Full(full) => {
                if let Some(id) = full.full_document_diagnostic_report.result_id {
                    inst.pull_result_ids.insert(uri.clone(), id);
                }
                let related = full.related_documents.unwrap_or_default();
                self.process_diagnostics(
                    key.clone(),
                    epoch,
                    folder.clone(),
                    uri,
                    version,
                    full.full_document_diagnostic_report.items,
                    encoding,
                );
                for (rel_uri, kind) in related {
                    if let DocumentDiagnosticReportKind::Full(rel_full) = kind {
                        self.process_diagnostics(
                            key.clone(),
                            epoch,
                            folder.clone(),
                            rel_uri,
                            None,
                            rel_full.items,
                            encoding,
                        );
                    }
                }
            }
            DocumentDiagnosticReport::Unchanged(unchanged) => {
                inst.pull_result_ids
                    .insert(uri, unchanged.unchanged_document_diagnostic_report.result_id);
                if let Some(related) = unchanged.related_documents {
                    for (rel_uri, kind) in related {
                        if let DocumentDiagnosticReportKind::Full(rel_full) = kind {
                            self.process_diagnostics(
                                key.clone(),
                                epoch,
                                folder.clone(),
                                rel_uri,
                                None,
                                rel_full.items,
                                encoding,
                            );
                        }
                    }
                }
            }
        }
    }

    fn on_request(&mut self, mut req: RequestCmd) {
        // Already dropped before dispatch?
        if req.cancel_rx.try_recv().is_ok() {
            return;
        }

        if let RequestKind::WorkspaceSymbols { query, reply } = req.kind {
            self.dispatch_workspace_symbols(req.folder, query, reply, req.cancel_rx);
            return;
        }

        let Some(path) = req.path.clone() else {
            req.kind.send_none();
            return;
        };

        let abs_path = join_relative(Path::new(&req.folder), &path);
        let matches = self.matching_servers_for(&req.folder, &path, &abs_path);
        if matches.is_empty() {
            req.kind.send_none();
            return;
        }

        let cap = req.kind.required_capability();
        // Walk matching servers in priority order:
        // - If a higher-priority server is still Starting, queue the request until init finishes.
        // - Otherwise pick the first Ready server advertising the required capability.
        let mut chosen: Option<(InstanceKey, Arc<LspClient>)> = None;
        for (srv, _, root) in matches {
            let key = InstanceKey { server: srv.id, root };
            let Some(inst) = self.instances.get(&key) else {
                continue;
            };
            if inst.is_starting() {
                self.queued_requests.push(req);
                return;
            }
            if let InstancePhase::Ready(client) = &inst.phase
                && cap.satisfied_by(&client.capability_flags())
            {
                chosen = Some((key, client.clone()));
                break;
            }
        }

        let Some((key, client)) = chosen else {
            req.kind.send_none();
            return;
        };

        self.dispatch_document_request(key, client, req.folder, path, abs_path, req.kind, req.cancel_rx);
    }

    fn flush_queued_requests(&mut self) {
        let queued = std::mem::take(&mut self.queued_requests);
        for req in queued {
            self.on_request(req);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_document_request(
        &self,
        key: InstanceKey,
        client: Arc<LspClient>,
        folder: String,
        path: String,
        abs_path: PathBuf,
        kind: RequestKind,
        cancel_rx: oneshot::Receiver<()>,
    ) {
        let uri = match path_to_uri(&abs_path) {
            Ok(u) => u,
            Err(err) => {
                kind.send_err(err);
                return;
            }
        };

        let encoding = client.encoding();
        let doc_text = self.doc_text_for(&key, &folder, &path, &uri);
        let wire_pos = |pos: Position| -> Position {
            if encoding == PositionEncoding::Utf32 {
                return pos;
            }
            match &doc_text {
                Some(text) => LineIndex::new(text).char_to_wire(pos, encoding),
                None => pos,
            }
        };

        let timeout = match &kind {
            RequestKind::Formatting { .. } | RequestKind::Rename { .. } => self.config.slow_request_timeout,
            _ => self.config.request_timeout,
        };
        let open_texts = self.snapshot_open_texts(&key);

        match kind {
            RequestKind::Completion { pos, trigger, reply } => {
                let context = Some(match trigger {
                    Some(c) => CompletionContext {
                        trigger_kind: CompletionTriggerKind::TRIGGER_CHARACTER,
                        trigger_character: Some(c.to_string()),
                    },
                    None => CompletionContext {
                        trigger_kind: CompletionTriggerKind::INVOKED,
                        trigger_character: None,
                    },
                });
                let params = CompletionParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                    context,
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/completion",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let resp: CompletionResponse = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        let mut list = match resp {
                            CompletionResponse::Array(items) => {
                                CompletionList { is_incomplete: false, items }
                            }
                            CompletionResponse::List(l) => l,
                        };
                        if encoding != PositionEncoding::Utf32
                            && let Some(text) = doc_text.as_deref()
                        {
                            let idx = LineIndex::new(text);
                            convert_completion_list_from_wire(&mut list, encoding, &idx);
                        }
                        Ok(Some(list))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::ResolveCompletion { mut item, reply } => {
                if encoding != PositionEncoding::Utf32
                    && let Some(text) = doc_text.as_deref()
                {
                    let idx = LineIndex::new(text);
                    convert_completion_item_to_wire(&mut item, encoding, &idx);
                }
                let pending = match start_json_request(
                    &client,
                    "completionItem/resolve",
                    serde_json::to_value(item),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let mut resolved: CompletionItem = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        if encoding != PositionEncoding::Utf32
                            && let Some(text) = doc_text.as_deref()
                        {
                            let idx = LineIndex::new(text);
                            convert_completion_item_from_wire(&mut resolved, encoding, &idx);
                        }
                        Ok(Some(resolved))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::Hover { pos, reply } => {
                let params = HoverParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                let pending =
                    match start_json_request(&client, "textDocument/hover", serde_json::to_value(params)) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = reply.try_send(Err(e));
                            return;
                        }
                    };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let mut hover: Hover = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        if encoding != PositionEncoding::Utf32
                            && let Some(text) = doc_text.as_deref()
                        {
                            let idx = LineIndex::new(text);
                            convert_hover_from_wire(&mut hover, encoding, &idx);
                        }
                        Ok(Some(hover))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::Definition { pos, reply } => {
                let params = GotoDefinitionParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/definition",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = match await_json_value(pending, timeout, cancel_rx).await {
                        Ok(Some(val)) => match serde_json::from_value::<GotoDefinitionResponse>(val) {
                            Ok(resp) => tokio::task::spawn_blocking(move || {
                                let mut cache = TextCache::new(open_texts);
                                Ok(Some(normalize_definition(resp, Path::new(&folder), encoding, &mut cache)))
                            })
                            .await
                            .unwrap_or_else(|_| Err("결과 변환 작업이 중단됐어요.".into())),
                            Err(e) => Err(format!("언어 서버 응답을 해석하지 못했어요: {e}")),
                        },
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    };
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::References { pos, include_declaration, reply } => {
                let params = ReferenceParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                    context: ReferenceContext { include_declaration },
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/references",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = match await_json_value(pending, timeout, cancel_rx).await {
                        Ok(Some(val)) => match serde_json::from_value::<Vec<lsp_types::Location>>(val) {
                            Ok(locs) => tokio::task::spawn_blocking(move || {
                                let mut cache = TextCache::new(open_texts);
                                Ok(Some(normalize_locations(locs, Path::new(&folder), encoding, &mut cache)))
                            })
                            .await
                            .unwrap_or_else(|_| Err("결과 변환 작업이 중단됐어요.".into())),
                            Err(e) => Err(format!("언어 서버 응답을 해석하지 못했어요: {e}")),
                        },
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    };
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::DocumentSymbols { reply } => {
                let params = DocumentSymbolParams {
                    text_document: TextDocumentIdentifier { uri: uri.clone() },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/documentSymbol",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = match await_json_value(pending, timeout, cancel_rx).await {
                        Ok(Some(val)) => match serde_json::from_value::<DocumentSymbolResponse>(val) {
                            Ok(resp) => tokio::task::spawn_blocking(move || {
                                let mut cache = TextCache::new(open_texts);
                                Ok(Some(normalize_document_symbols(resp, &uri, encoding, &mut cache)))
                            })
                            .await
                            .unwrap_or_else(|_| Err("결과 변환 작업이 중단됐어요.".into())),
                            Err(e) => Err(format!("언어 서버 응답을 해석하지 못했어요: {e}")),
                        },
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    };
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::SignatureHelp { pos, trigger, reply } => {
                let context = Some(match trigger {
                    Some(c) => SignatureHelpContext {
                        trigger_kind: SignatureHelpTriggerKind::TRIGGER_CHARACTER,
                        trigger_character: Some(c.to_string()),
                        is_retrigger: false,
                        active_signature_help: None,
                    },
                    None => SignatureHelpContext {
                        trigger_kind: SignatureHelpTriggerKind::INVOKED,
                        trigger_character: None,
                        is_retrigger: false,
                        active_signature_help: None,
                    },
                });
                let params = SignatureHelpParams {
                    text_document_position_params: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    context,
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/signatureHelp",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let mut help: SignatureHelp = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        convert_signature_help_from_wire(&mut help, encoding);
                        Ok(Some(help))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::PrepareRename { pos, reply } => {
                let params = TextDocumentPositionParams {
                    text_document: TextDocumentIdentifier { uri },
                    position: wire_pos(pos),
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/prepareRename",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let mut resp: PrepareRenameResponse = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        if encoding != PositionEncoding::Utf32
                            && let Some(text) = doc_text.as_deref()
                        {
                            let idx = LineIndex::new(text);
                            convert_prepare_rename_from_wire(&mut resp, encoding, &idx);
                        }
                        let out = match resp {
                            PrepareRenameResponse::Range(range) => {
                                PrepareRename::Range { range, placeholder: None }
                            }
                            PrepareRenameResponse::RangeWithPlaceholder { range, placeholder } => {
                                PrepareRename::Range { range, placeholder: Some(placeholder) }
                            }
                            PrepareRenameResponse::DefaultBehavior { .. } => {
                                PrepareRename::DefaultBehavior
                            }
                        };
                        Ok(Some(out))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::Rename { pos, new_name, reply } => {
                let params = RenameParams {
                    text_document_position: TextDocumentPositionParams {
                        text_document: TextDocumentIdentifier { uri },
                        position: wire_pos(pos),
                    },
                    new_name,
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                let pending =
                    match start_json_request(&client, "textDocument/rename", serde_json::to_value(params)) {
                        Ok(p) => p,
                        Err(e) => {
                            let _ = reply.try_send(Err(e));
                            return;
                        }
                    };
                tokio::spawn(async move {
                    let res = match await_json_value(pending, timeout, cancel_rx).await {
                        Ok(Some(val)) => match serde_json::from_value::<WorkspaceEdit>(val) {
                            Ok(edit) => tokio::task::spawn_blocking(move || {
                                let mut cache = TextCache::new(open_texts);
                                normalize_workspace_edit(edit, Path::new(&folder), encoding, &mut cache)
                                    .map(Some)
                            })
                            .await
                            .unwrap_or_else(|_| Err("결과 변환 작업이 중단됐어요.".into())),
                            Err(e) => Err(format!("언어 서버 응답을 해석하지 못했어요: {e}")),
                        },
                        Ok(None) => Ok(None),
                        Err(e) => Err(e),
                    };
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::Formatting { tab_size, insert_spaces, reply } => {
                let params = DocumentFormattingParams {
                    text_document: TextDocumentIdentifier { uri },
                    options: FormattingOptions {
                        tab_size,
                        insert_spaces,
                        ..Default::default()
                    },
                    work_done_progress_params: WorkDoneProgressParams::default(),
                };
                let pending = match start_json_request(
                    &client,
                    "textDocument/formatting",
                    serde_json::to_value(params),
                ) {
                    Ok(p) => p,
                    Err(e) => {
                        let _ = reply.try_send(Err(e));
                        return;
                    }
                };
                tokio::spawn(async move {
                    let res = await_json_value(pending, timeout, cancel_rx).await.and_then(|opt| {
                        let Some(val) = opt else { return Ok(None) };
                        let mut edits: Vec<TextEdit> = serde_json::from_value(val)
                            .map_err(|e| format!("언어 서버 응답을 해석하지 못했어요: {e}"))?;
                        if encoding != PositionEncoding::Utf32
                            && let Some(text) = doc_text.as_deref()
                        {
                            let idx = LineIndex::new(text);
                            convert_text_edits_from_wire(&mut edits, encoding, &idx);
                        }
                        Ok(Some(edits))
                    });
                    let _ = reply.try_send(res);
                });
            }
            RequestKind::WorkspaceSymbols { .. } => unreachable!(),
        }
    }

    fn dispatch_workspace_symbols(
        &self,
        folder: String,
        query: String,
        reply: async_channel::Sender<Result<Option<Vec<WorkspaceSymbol>>, String>>,
        cancel_rx: oneshot::Receiver<()>,
    ) {
        let mut targets = Vec::new();
        for (key, inst) in &self.instances {
            if inst.folder == folder
                && let InstancePhase::Ready(client) = &inst.phase
                && client.capability_flags().workspace_symbols
            {
                let params = WorkspaceSymbolParams {
                    query: query.clone(),
                    work_done_progress_params: WorkDoneProgressParams::default(),
                    partial_result_params: PartialResultParams::default(),
                };
                if let Ok(pending) =
                    start_json_request(client, "workspace/symbol", serde_json::to_value(params))
                {
                    targets.push((pending, client.encoding(), self.snapshot_open_texts(key)));
                }
            }
        }
        if targets.is_empty() {
            let _ = reply.try_send(Ok(None));
            return;
        }

        let timeout = self.config.request_timeout;
        tokio::spawn(async move {
            let mut cancel_txs = Vec::with_capacity(targets.len());
            let mut tasks = Vec::with_capacity(targets.len());
            for (pending, encoding, open_texts) in targets {
                let (c_tx, c_rx) = oneshot::channel();
                cancel_txs.push(c_tx);
                let folder_clone = folder.clone();
                tasks.push(tokio::spawn(async move {
                    match await_json_value(pending, timeout, c_rx).await {
                        Ok(Some(val)) => match serde_json::from_value::<WorkspaceSymbolResponse>(val) {
                            Ok(resp) => tokio::task::spawn_blocking(move || {
                                let mut cache = TextCache::new(open_texts);
                                Ok(normalize_workspace_symbols(
                                    resp,
                                    Path::new(&folder_clone),
                                    encoding,
                                    &mut cache,
                                ))
                            })
                            .await
                            .unwrap_or_else(|_| Err("결과 변환 작업이 중단됐어요.".into())),
                            Err(e) => Err(format!("언어 서버 응답을 해석하지 못했어요: {e}")),
                        },
                        Ok(None) => Ok(Vec::new()),
                        Err(e) => Err(e),
                    }
                }));
            }

            // Fan out cancellation to every server if caller drops the future.
            let cancel_watcher = tokio::spawn(async move {
                let _ = cancel_rx.await;
                for tx in cancel_txs {
                    let _ = tx.send(());
                }
            });

            let mut combined = Vec::new();
            let mut first_err: Option<String> = None;
            let mut any_ok = false;
            for task in tasks {
                match task.await {
                    Ok(Ok(items)) => {
                        any_ok = true;
                        combined.extend(items);
                    }
                    Ok(Err(e)) => {
                        if first_err.is_none() {
                            first_err = Some(e);
                        }
                    }
                    Err(_) => {}
                }
            }
            cancel_watcher.abort();

            let result = if any_ok {
                Ok(Some(combined))
            } else {
                Err(first_err.unwrap_or_else(|| "심볼 검색에 실패했어요.".into()))
            };
            let _ = reply.try_send(result);
        });
    }

    fn stop_instance(&mut self, key: &InstanceKey, emit_stopped: bool) {
        let Some(mut inst) = self.instances.remove(key) else {
            return;
        };
        inst.abort_timers_and_pulls();
        self.clear_instance_diagnostics(key);
        self.refresh_snapshot();
        if emit_stopped {
            self.emit_status(&inst.folder, key, &inst.spec.name, ServerState::Stopped);
        }
        if let InstancePhase::Ready(client) = inst.phase {
            let budget = self.config.shutdown_timeout;
            tokio::spawn(async move {
                client.shutdown(budget).await;
            });
        }
    }

    async fn handle_shutdown(&mut self) {
        // Fail any queued startup requests cleanly.
        for req in self.queued_requests.drain(..) {
            req.kind.send_err("백엔드가 종료됐어요.".into());
        }

        let mut clients = Vec::new();
        for (_, mut inst) in self.instances.drain() {
            inst.abort_timers_and_pulls();
            if let InstancePhase::Ready(client) = inst.phase {
                clients.push(client);
            }
        }
        self.refresh_snapshot();

        // Shut down all running servers in parallel within `shutdown_timeout`.
        let budget = self.config.shutdown_timeout;
        let mut handles = Vec::with_capacity(clients.len());
        for client in clients {
            handles.push(tokio::spawn(async move {
                client.shutdown(budget).await;
            }));
        }
        let _ = tokio::time::timeout(budget + Duration::from_millis(200), async move {
            for h in handles {
                let _ = h.await;
            }
        })
        .await;

        self.event_tx.close();
    }

    fn matching_servers_for(
        &self,
        folder: &str,
        path: &str,
        abs_path: &Path,
    ) -> Vec<(UsableServer, String, PathBuf)> {
        let folder_path = Path::new(folder);
        let mut out = Vec::new();
        for srv in &self.servers {
            if let Some(lang_id) = match_language(&srv.spec, path) {
                let root = resolve_root(folder_path, abs_path, &srv.spec.root_markers);
                out.push((srv.clone(), lang_id, root));
            }
        }
        out
    }

    fn has_open_docs_for(&self, key: &InstanceKey) -> bool {
        let Some(inst) = self.instances.get(key) else {
            return false;
        };
        let folder = &inst.folder;
        let spec = &inst.spec;
        self.open_docs.values().any(|doc| {
            doc.folder == *folder
                && match_language(spec, &doc.path).is_some()
                && resolve_root(Path::new(&doc.folder), &doc.abs_path, &spec.root_markers) == key.root
        })
    }

    fn doc_text_for(&self, key: &InstanceKey, folder: &str, path: &str, uri: &Uri) -> Option<Arc<str>> {
        if let Some(inst) = self.instances.get(key)
            && let Some((_, text)) = inst.sent_docs.get(uri)
        {
            return Some(text.clone());
        }
        self.open_docs
            .get(&(folder.to_owned(), path.to_owned()))
            .map(|d| d.text.clone())
    }

    fn snapshot_open_texts(&self, key: &InstanceKey) -> HashMap<Uri, Arc<str>> {
        let mut map = HashMap::new();
        for doc in self.open_docs.values() {
            map.insert(doc.uri.clone(), doc.text.clone());
        }
        if let Some(inst) = self.instances.get(key) {
            // Prefer the exact text version last sent to this server.
            for (uri, (_, text)) in &inst.sent_docs {
                map.insert(uri.clone(), text.clone());
            }
        }
        map
    }
}

fn start_json_request(
    client: &LspClient,
    method: &str,
    serialized: serde_json::Result<Value>,
) -> Result<PendingRequest, String> {
    let val = serialized.map_err(|e| format!("요청을 직렬화하지 못했어요: {e}"))?;
    client.start_request(method, val)
}

async fn await_json_value(
    pending: PendingRequest,
    timeout: Duration,
    cancel_rx: oneshot::Receiver<()>,
) -> Result<Option<Value>, String> {
    let val = pending.wait(timeout, cancel_rx).await?;
    if val.is_null() {
        return Ok(None);
    }
    Ok(Some(val))
}

/// Matches a workspace-relative `/` path against a server's `languages` list.
/// Returns the matching LSP `languageId`.
pub(crate) fn match_language(spec: &ServerSpec, rel_path: &str) -> Option<String> {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let ext = Path::new(file_name)
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_ascii_lowercase()));

    for lang in &spec.languages {
        for name in &lang.filenames {
            if cfg!(windows) {
                if file_name.eq_ignore_ascii_case(name) {
                    return Some(lang.id.clone());
                }
            } else if file_name == name {
                return Some(lang.id.clone());
            }
        }
        if let Some(file_ext) = &ext {
            for candidate in &lang.extensions {
                let normalized = if candidate.starts_with('.') {
                    candidate.to_ascii_lowercase()
                } else {
                    format!(".{}", candidate.to_ascii_lowercase())
                };
                if *file_ext == normalized {
                    return Some(lang.id.clone());
                }
            }
        }
    }
    None
}

/// Resolves the project root for a file inside `folder` using `root_markers`:
/// - For `Cargo.toml`, prefers the topmost `Cargo.toml` inside `folder` containing `[workspace]`.
/// - For Java multi-module projects (`settings.gradle`, `settings.gradle.kts`, `pom.xml`), prefers
///   the outermost marker inside `folder`.
/// - Otherwise picks the nearest ancestor directory (not above `folder`) containing any marker.
/// - Fallback: `folder`.
pub(crate) fn resolve_root(folder: &Path, abs_file: &Path, root_markers: &[String]) -> PathBuf {
    if root_markers.is_empty() {
        return folder.to_path_buf();
    }

    // Collect ancestors from file's parent up to `folder` (inclusive).
    let mut ancestors = Vec::new();
    let mut cur = abs_file.parent();
    while let Some(dir) = cur {
        if !dir.starts_with(folder) {
            break;
        }
        ancestors.push(dir.to_path_buf());
        if dir == folder {
            break;
        }
        cur = dir.parent();
    }
    if ancestors.is_empty() {
        return folder.to_path_buf();
    }

    // Special case: Cargo.toml workspace — prefer the topmost ancestor inside `folder`
    // whose Cargo.toml contains a `[workspace]` section.
    if root_markers.iter().any(|m| m == "Cargo.toml") {
        for dir in ancestors.iter().rev() {
            let cargo_toml = dir.join("Cargo.toml");
            if cargo_toml.is_file() && cargo_has_workspace(&cargo_toml) {
                return dir.clone();
            }
        }
    }

    // Special case: Maven/Gradle multi-module projects — prefer the outermost
    // `settings.gradle`, `settings.gradle.kts`, or `pom.xml` inside `folder`.
    const OUTERMOST_MARKERS: &[&str] = &["settings.gradle", "settings.gradle.kts", "pom.xml"];
    let outermost: Vec<&str> = OUTERMOST_MARKERS
        .iter()
        .copied()
        .filter(|m| root_markers.iter().any(|rm| rm == m))
        .collect();
    if !outermost.is_empty() {
        for dir in ancestors.iter().rev() {
            if outermost.iter().any(|m| dir.join(m).is_file()) {
                return dir.clone();
            }
        }
    }

    // General rule: nearest ancestor containing any marker.
    for dir in &ancestors {
        for marker in root_markers {
            if dir.join(marker).exists() {
                return dir.clone();
            }
        }
    }

    folder.to_path_buf()
}

fn cargo_has_workspace(path: &Path) -> bool {
    let Ok(content) = std::fs::read_to_string(path) else {
        return false;
    };
    content.lines().any(|line| {
        let trimmed = line.trim();
        trimmed == "[workspace]" || trimmed.starts_with("[workspace.")
    })
}

fn normalize_definition(
    resp: GotoDefinitionResponse,
    folder: &Path,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> Vec<Location> {
    match resp {
        GotoDefinitionResponse::Scalar(loc) => normalize_locations(vec![loc], folder, enc, cache),
        GotoDefinitionResponse::Array(locs) => normalize_locations(locs, folder, enc, cache),
        GotoDefinitionResponse::Link(links) => links
            .into_iter()
            .filter_map(|link| {
                let path = uri_to_path(&link.target_uri)?;
                let range = cache.range_wire_to_char(&link.target_uri, link.target_selection_range, enc);
                let relative_path = to_relative_path(folder, &path);
                Some(Location { path, relative_path, range })
            })
            .collect(),
    }
}

fn normalize_locations(
    locs: Vec<lsp_types::Location>,
    folder: &Path,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> Vec<Location> {
    locs.into_iter()
        .filter_map(|loc| {
            let path = uri_to_path(&loc.uri)?;
            let range = cache.range_wire_to_char(&loc.uri, loc.range, enc);
            let relative_path = to_relative_path(folder, &path);
            Some(Location { path, relative_path, range })
        })
        .collect()
}

fn normalize_document_symbols(
    resp: DocumentSymbolResponse,
    uri: &Uri,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> Vec<DocumentSymbol> {
    match resp {
        DocumentSymbolResponse::Nested(syms) => syms
            .into_iter()
            .map(|s| convert_doc_sym(s, uri, enc, cache))
            .collect(),
        DocumentSymbolResponse::Flat(infos) => infos
            .into_iter()
            .map(|info| {
                #[allow(deprecated)]
                let deprecated = info.deprecated.unwrap_or(false)
                    || info
                        .tags
                        .as_ref()
                        .is_some_and(|t| t.contains(&SymbolTag::DEPRECATED));
                let range = cache.range_wire_to_char(&info.location.uri, info.location.range, enc);
                DocumentSymbol {
                    name: info.name,
                    detail: info.container_name,
                    kind: info.kind,
                    deprecated,
                    range,
                    selection_range: range,
                    children: Vec::new(),
                }
            })
            .collect(),
    }
}

fn convert_doc_sym(
    sym: lsp_types::DocumentSymbol,
    uri: &Uri,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> DocumentSymbol {
    #[allow(deprecated)]
    let deprecated = sym.deprecated.unwrap_or(false)
        || sym
            .tags
            .as_ref()
            .is_some_and(|t| t.contains(&SymbolTag::DEPRECATED));
    let range = cache.range_wire_to_char(uri, sym.range, enc);
    let selection_range = cache.range_wire_to_char(uri, sym.selection_range, enc);
    let children = sym
        .children
        .unwrap_or_default()
        .into_iter()
        .map(|c| convert_doc_sym(c, uri, enc, cache))
        .collect();
    DocumentSymbol {
        name: sym.name,
        detail: sym.detail,
        kind: sym.kind,
        deprecated,
        range,
        selection_range,
        children,
    }
}

fn normalize_workspace_symbols(
    resp: WorkspaceSymbolResponse,
    folder: &Path,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> Vec<WorkspaceSymbol> {
    match resp {
        WorkspaceSymbolResponse::Flat(infos) => infos
            .into_iter()
            .filter_map(|info| {
                let path = uri_to_path(&info.location.uri)?;
                let relative_path = to_relative_path(folder, &path);
                let range = cache.range_wire_to_char(&info.location.uri, info.location.range, enc);
                #[allow(deprecated)]
                let deprecated = info.deprecated.unwrap_or(false)
                    || info
                        .tags
                        .as_ref()
                        .is_some_and(|t| t.contains(&SymbolTag::DEPRECATED));
                Some(WorkspaceSymbol {
                    name: info.name,
                    container_name: info.container_name,
                    kind: info.kind,
                    deprecated,
                    path,
                    relative_path,
                    range: Some(range),
                })
            })
            .collect(),
        WorkspaceSymbolResponse::Nested(syms) => syms
            .into_iter()
            .filter_map(|sym| {
                let deprecated = sym
                    .tags
                    .as_ref()
                    .is_some_and(|t| t.contains(&SymbolTag::DEPRECATED));
                let (uri, range) = match sym.location {
                    OneOf::Left(loc) => {
                        let r = cache.range_wire_to_char(&loc.uri, loc.range, enc);
                        (loc.uri, Some(r))
                    }
                    OneOf::Right(wloc) => (wloc.uri, None),
                };
                let path = uri_to_path(&uri)?;
                let relative_path = to_relative_path(folder, &path);
                Some(WorkspaceSymbol {
                    name: sym.name,
                    container_name: sym.container_name,
                    kind: sym.kind,
                    deprecated,
                    path,
                    relative_path,
                    range,
                })
            })
            .collect(),
    }
}

/// Normalises an LSP `WorkspaceEdit` (`documentChanges` or `changes`) into per-file char-column edits.
/// Refuses create/rename/delete resource operations with a clear Korean error.
pub(crate) fn normalize_workspace_edit(
    edit: WorkspaceEdit,
    folder: &Path,
    enc: PositionEncoding,
    cache: &mut TextCache,
) -> Result<Vec<FileEdits>, String> {
    const RESOURCE_OP_ERR: &str = "파일을 만들거나 이름을 바꾸거나 지우는 변경은 아직 지원하지 않아요.";

    let mut by_uri: BTreeMap<Uri, Vec<TextEdit>> = BTreeMap::new();

    if let Some(doc_changes) = edit.document_changes {
        match doc_changes {
            DocumentChanges::Edits(edits) => {
                for tde in edits {
                    let list = by_uri.entry(tde.text_document.uri).or_default();
                    for e in tde.edits {
                        list.push(extract_text_edit(e));
                    }
                }
            }
            DocumentChanges::Operations(ops) => {
                for op in ops {
                    match op {
                        DocumentChangeOperation::Op(_) => return Err(RESOURCE_OP_ERR.into()),
                        DocumentChangeOperation::Edit(tde) => {
                            let list = by_uri.entry(tde.text_document.uri).or_default();
                            for e in tde.edits {
                                list.push(extract_text_edit(e));
                            }
                        }
                    }
                }
            }
        }
    } else if let Some(changes) = edit.changes {
        for (uri, edits) in changes {
            by_uri.entry(uri).or_default().extend(edits);
        }
    }

    let mut out = Vec::with_capacity(by_uri.len());
    for (uri, mut edits) in by_uri {
        let path = uri_to_path(&uri)
            .ok_or_else(|| format!("파일 경로로 바꿀 수 없는 URI예요: {}", uri.as_str()))?;
        for te in &mut edits {
            te.range = cache.range_wire_to_char(&uri, te.range, enc);
        }
        let relative_path = to_relative_path(folder, &path);
        out.push(FileEdits { path, relative_path, edits });
    }
    Ok(out)
}

fn extract_text_edit(edit: OneOf<TextEdit, lsp_types::AnnotatedTextEdit>) -> TextEdit {
    match edit {
        OneOf::Left(te) => te,
        OneOf::Right(ate) => ate.text_edit,
    }
}
