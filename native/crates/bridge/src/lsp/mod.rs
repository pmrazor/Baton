//! Language Server Protocol (LSP) client for the native front end.
//!
//! # Public API overview
//! - Call [`crate::Backend::lsp`] to obtain `(LspBackend, LspReceiver)`.
//! - [`LspBackend`] is cheap to clone; all methods are non-blocking and async methods
//!   return `impl Future + Send + 'static` awaitable on any executor (including GPUI).
//! - **Positions and ranges everywhere in this API use 0-based lines and 0-based Unicode
//!   `char` columns** (matching `RopeExt::position_to_offset`), never UTF-16 code units.
//!   The client converts transparently to/from the encoding negotiated with each server.
//! - Request methods return `Result<Option<T>, String>`:
//!   - `Ok(None)` — no ready server supports this request for the document, or the server returned `null`.
//!   - `Ok(Some(value))` — server returned a value.
//!   - `Err(message)` — Korean polite error message (timeout, server error, unsupported edit, crash).
//! - Dropping a pending request future automatically sends `$/cancelRequest` to the server.

use std::future::Future;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use baton_core::Core;
use tokio::sync::{mpsc, oneshot};

pub use baton_core::lang_servers::{
    Archive, DownloadTarget, ServerCommand, ServerInstall, ServerLanguage, ServerSource, ServerSpec, ServerStatus,
};
pub use lsp_types as types;

mod client;
// `mutable_key_type`: a `Uri` caches its parts in cells, which play no part in its hash.
#[allow(clippy::mutable_key_type, clippy::too_many_arguments)]
mod manager;
#[allow(clippy::mutable_key_type)]
mod text;
mod transport;
mod uri;

#[cfg(test)]
mod tests;

use crate::SHUTDOWN_MESSAGE;
use manager::{CoreSpawner, LspConfig, ManagerCmd, RequestCmd, RequestKind, Snapshot, spawn_manager};

/// Identifies a language server contributed by an extension.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ServerId {
    pub extension: String,
    pub server: String,
}

/// Lifecycle and progress state of a language server instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerState {
    Starting,
    Ready,
    /// Work in progress reported via `$/progress`.
    Busy(String),
    Failed(String),
    Stopped,
}

/// Events delivered on [`LspReceiver`].
#[derive(Debug, Clone, PartialEq)]
pub enum LspEvent {
    /// Merged diagnostics across all servers covering `(folder, path)`.
    /// Also emitted for unopened files; an empty `items` clears diagnostics.
    /// All diagnostic ranges use 0-based Unicode `char` columns.
    Diagnostics {
        folder: String,
        /// Workspace-relative `/`-separated path.
        path: String,
        version: Option<i32>,
        items: Vec<types::Diagnostic>,
    },
    /// Status update for one server instance in `folder`.
    Status {
        folder: String,
        server: ServerId,
        name: String,
        state: ServerState,
    },
}

/// A source location normalised from LSP `Location` or `LocationLink`.
/// `range` uses 0-based Unicode `char` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// Absolute filesystem path.
    pub path: PathBuf,
    /// Workspace-relative `/`-separated path when `path` is inside the workspace folder.
    pub relative_path: Option<String>,
    pub range: types::Range,
}

/// A document symbol normalised from either `DocumentSymbol[]` or `SymbolInformation[]`.
/// All ranges use 0-based Unicode `char` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSymbol {
    pub name: String,
    pub detail: Option<String>,
    pub kind: types::SymbolKind,
    pub deprecated: bool,
    pub range: types::Range,
    pub selection_range: types::Range,
    pub children: Vec<DocumentSymbol>,
}

/// A workspace symbol normalised from `SymbolInformation` or `WorkspaceSymbol`.
/// `range` is `None` when a 3.17 server omits it; when present it uses 0-based `char` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceSymbol {
    pub name: String,
    pub container_name: Option<String>,
    pub kind: types::SymbolKind,
    pub deprecated: bool,
    pub path: PathBuf,
    pub relative_path: Option<String>,
    pub range: Option<types::Range>,
}

/// Result of `textDocument/prepareRename`. Ranges use 0-based Unicode `char` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrepareRename {
    Range {
        range: types::Range,
        placeholder: Option<String>,
    },
    DefaultBehavior,
}

/// Normalised edits for one file, from `WorkspaceEdit` (`changes` or `documentChanges`).
/// All `TextEdit` ranges use 0-based Unicode `char` columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEdits {
    /// Absolute filesystem path.
    pub path: PathBuf,
    /// Workspace-relative `/`-separated path when `path` is inside the workspace folder.
    pub relative_path: Option<String>,
    pub edits: Vec<types::TextEdit>,
}

/// Aggregated capabilities of ready servers covering a document (so UI can show/hide features).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub has_server: bool,
    pub completion: bool,
    pub completion_resolve: bool,
    pub hover: bool,
    pub definition: bool,
    pub references: bool,
    pub document_symbols: bool,
    pub workspace_symbols: bool,
    pub signature_help: bool,
    pub rename: bool,
    pub prepare_rename: bool,
    pub formatting: bool,
}

impl Capabilities {
    pub(crate) fn merge_from(&mut self, other: &Self) {
        self.has_server |= other.has_server;
        self.completion |= other.completion;
        self.completion_resolve |= other.completion_resolve;
        self.hover |= other.hover;
        self.definition |= other.definition;
        self.references |= other.references;
        self.document_symbols |= other.document_symbols;
        self.workspace_symbols |= other.workspace_symbols;
        self.signature_help |= other.signature_help;
        self.rename |= other.rename;
        self.prepare_rename |= other.prepare_rename;
        self.formatting |= other.formatting;
    }
}

/// Characters that automatically trigger completion or signature help for a document.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TriggerCharacters {
    pub completion: Vec<char>,
    pub signature_help: Vec<char>,
    pub signature_retrigger: Vec<char>,
}

impl TriggerCharacters {
    pub(crate) fn merge_from(&mut self, other: &Self) {
        for &c in &other.completion {
            if !self.completion.contains(&c) {
                self.completion.push(c);
            }
        }
        for &c in &other.signature_help {
            if !self.signature_help.contains(&c) {
                self.signature_help.push(c);
            }
        }
        for &c in &other.signature_retrigger {
            if !self.signature_retrigger.contains(&c) {
                self.signature_retrigger.push(c);
            }
        }
    }
}

/// Event stream for LSP diagnostics and server status; awaitable on any executor.
#[derive(Clone)]
pub struct LspReceiver {
    rx: async_channel::Receiver<LspEvent>,
}

impl LspReceiver {
    /// Waits for the next event, or `None` after shutdown once the queue drains.
    pub async fn recv(&self) -> Option<LspEvent> {
        self.rx.recv().await.ok()
    }

    /// Takes the next queued event without blocking.
    pub fn try_recv(&self) -> Option<LspEvent> {
        self.rx.try_recv().ok()
    }

    /// Drains all currently queued events in FIFO order without blocking.
    pub fn drain(&self) -> Vec<LspEvent> {
        let mut out = Vec::new();
        while let Ok(ev) = self.rx.try_recv() {
            out.push(ev);
        }
        out
    }

    /// Waits for at least one event, then drains any others already queued.
    pub async fn recv_batch(&self) -> Option<Vec<LspEvent>> {
        let first = self.recv().await?;
        let mut batch = vec![first];
        batch.extend(self.drain());
        Some(batch)
    }
}

/// Cheaply cloneable handle to the LSP client manager; from [`crate::Backend::lsp`].
#[derive(Clone)]
pub struct LspBackend {
    cmd_tx: mpsc::UnboundedSender<ManagerCmd>,
    snapshot: Arc<RwLock<Snapshot>>,
}

impl LspBackend {
    pub(crate) fn start(core: Core, handle: &tokio::runtime::Handle) -> (Self, LspReceiver) {
        Self::start_with(handle, Arc::new(CoreSpawner::new(core)), LspConfig::default())
    }

    pub(crate) fn start_with(
        handle: &tokio::runtime::Handle,
        spawner: Arc<dyn manager::Spawner>,
        config: LspConfig,
    ) -> (Self, LspReceiver) {
        let (cmd_tx, snapshot, rx) = spawn_manager(handle, spawner, config);
        (Self { cmd_tx, snapshot }, LspReceiver { rx })
    }

    /// Updates the set of servers that may be used (call at startup and after extension changes).
    /// Only `enabled` servers whose `source` is not [`ServerSource::Missing`] are used.
    /// Removed or modified servers are stopped (and restarted for open documents if still usable);
    /// newly available servers open matching open documents.
    pub fn set_servers(&self, servers: Vec<ServerStatus>) {
        let _ = self.cmd_tx.send(ManagerCmd::SetServers(servers));
    }

    /// Opens a document (`path` is workspace-relative with `/`; `text` uses `\n` line endings).
    /// Lazily starts matching servers if not already running.
    pub fn open(&self, folder: impl Into<String>, path: impl Into<String>, text: impl Into<Arc<str>>) {
        let _ = self.cmd_tx.send(ManagerCmd::Open {
            folder: folder.into(),
            path: path.into(),
            text: text.into(),
        });
    }

    /// Updates an open document's full text (`\n` line endings).
    /// Diff computation and `didChange` delivery run off the caller thread in strict order
    /// before any subsequent request on this document.
    pub fn change(&self, folder: impl Into<String>, path: impl Into<String>, text: impl Into<Arc<str>>) {
        let _ = self.cmd_tx.send(ManagerCmd::Change {
            folder: folder.into(),
            path: path.into(),
            text: text.into(),
        });
    }

    /// Notifies matching servers that a document was saved.
    pub fn save(&self, folder: impl Into<String>, path: impl Into<String>) {
        let _ = self.cmd_tx.send(ManagerCmd::Save { folder: folder.into(), path: path.into() });
    }

    /// Closes an open document. Servers with no remaining open documents shut down after 5 minutes idle.
    pub fn close(&self, folder: impl Into<String>, path: impl Into<String>) {
        let _ = self.cmd_tx.send(ManagerCmd::Close { folder: folder.into(), path: path.into() });
    }

    /// Forwards filesystem changes (workspace-relative `/` paths) to servers in `folder`
    /// that dynamically registered matching `workspace/didChangeWatchedFiles` watchers.
    pub fn files_changed(&self, folder: impl Into<String>, paths: Vec<String>) {
        let _ = self.cmd_tx.send(ManagerCmd::FilesChanged { folder: folder.into(), paths });
    }

    /// Restarts all language servers for `folder` and resets their crash backoff counters.
    pub fn restart(&self, folder: impl Into<String>) {
        let _ = self.cmd_tx.send(ManagerCmd::Restart { folder: folder.into() });
    }

    /// Returns aggregated capability flags of ready servers matching `(folder, path)`.
    /// Non-blocking synchronous read so UI can show/hide menu items during render.
    pub fn capabilities(&self, folder: &str, path: &str) -> Capabilities {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .capabilities(folder, path)
    }

    /// Returns completion and signature-help trigger characters for ready servers matching `(folder, path)`.
    /// Non-blocking synchronous read suitable for keystroke handlers.
    pub fn trigger_characters(&self, folder: &str, path: &str) -> TriggerCharacters {
        self.snapshot
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .trigger_characters(folder, path)
    }

    /// Requests completion items at `pos` (0-based line, 0-based Unicode `char` column).
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn completion(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
        trigger: Option<char>,
    ) -> impl Future<Output = Result<Option<types::CompletionList>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::Completion {
            pos,
            trigger,
            reply,
        })
    }

    /// Resolves additional fields (`documentation`, `detail`, `additionalTextEdits`) of a completion item.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn resolve_completion(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        item: types::CompletionItem,
    ) -> impl Future<Output = Result<Option<types::CompletionItem>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| {
            RequestKind::ResolveCompletion { item, reply }
        })
    }

    /// Requests hover information at `pos` (0-based `char` column).
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn hover(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
    ) -> impl Future<Output = Result<Option<types::Hover>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::Hover { pos, reply })
    }

    /// Requests definition locations at `pos` (0-based `char` column).
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn definition(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
    ) -> impl Future<Output = Result<Option<Vec<Location>>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::Definition { pos, reply })
    }

    /// Requests reference locations at `pos` (0-based `char` column).
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn references(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
        include_declaration: bool,
    ) -> impl Future<Output = Result<Option<Vec<Location>>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::References {
            pos,
            include_declaration,
            reply,
        })
    }

    /// Requests document symbols normalised from both `DocumentSymbol[]` and `SymbolInformation[]`.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn document_symbols(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
    ) -> impl Future<Output = Result<Option<Vec<DocumentSymbol>>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), |reply| RequestKind::DocumentSymbols { reply })
    }

    /// Searches workspace symbols across all ready servers in `folder` supporting `workspace/symbol`.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn workspace_symbols(
        &self,
        folder: impl Into<String>,
        query: impl Into<String>,
    ) -> impl Future<Output = Result<Option<Vec<WorkspaceSymbol>>, String>> + Send + 'static {
        let query = query.into();
        self.request(folder.into(), None, |reply| RequestKind::WorkspaceSymbols { query, reply })
    }

    /// Requests signature help at `pos` (0-based `char` column).
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn signature_help(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
        trigger: Option<char>,
    ) -> impl Future<Output = Result<Option<types::SignatureHelp>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::SignatureHelp {
            pos,
            trigger,
            reply,
        })
    }

    /// Checks whether a symbol at `pos` (0-based `char` column) can be renamed.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn prepare_rename(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
    ) -> impl Future<Output = Result<Option<PrepareRename>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::PrepareRename {
            pos,
            reply,
        })
    }

    /// Renames the symbol at `pos` (0-based `char` column) to `new_name` (30 s timeout).
    /// Normalises both `changes` and `documentChanges`; refuses create/rename/delete file operations.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn rename(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        pos: types::Position,
        new_name: impl Into<String>,
    ) -> impl Future<Output = Result<Option<Vec<FileEdits>>, String>> + Send + 'static {
        let new_name = new_name.into();
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::Rename {
            pos,
            new_name,
            reply,
        })
    }

    /// Formats the whole document (30 s timeout). Returned edits use 0-based `char` columns.
    /// Dropping the returned future sends `$/cancelRequest`.
    pub fn formatting(
        &self,
        folder: impl Into<String>,
        path: impl Into<String>,
        tab_size: u32,
        insert_spaces: bool,
    ) -> impl Future<Output = Result<Option<Vec<types::TextEdit>>, String>> + Send + 'static {
        self.request(folder.into(), Some(path.into()), move |reply| RequestKind::Formatting {
            tab_size,
            insert_spaces,
            reply,
        })
    }

    /// Gracefully shuts down every running server in parallel (bounded ~2 s).
    /// Called by [`crate::Backend::shutdown`].
    pub(crate) async fn shutdown(&self) {
        let (done_tx, done_rx) = oneshot::channel();
        if self.cmd_tx.send(ManagerCmd::Shutdown { done: done_tx }).is_ok() {
            let _ = done_rx.await;
        }
    }

    fn request<T, F>(
        &self,
        folder: String,
        path: Option<String>,
        build: F,
    ) -> impl Future<Output = Result<Option<T>, String>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(async_channel::Sender<Result<Option<T>, String>>) -> RequestKind,
    {
        let (reply_tx, reply_rx) = async_channel::bounded(1);
        let (cancel_tx, cancel_rx) = oneshot::channel();
        let kind = build(reply_tx);
        let sent = self
            .cmd_tx
            .send(ManagerCmd::Request(RequestCmd { folder, path, kind, cancel_rx }))
            .is_ok();

        let mut cancel_guard = CancelOnDrop(if sent { Some(cancel_tx) } else { None });
        async move {
            if !sent {
                return Err(SHUTDOWN_MESSAGE.into());
            }
            let res = reply_rx.recv().await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.into()));
            cancel_guard.disarm();
            res
        }
    }
}

struct CancelOnDrop(Option<oneshot::Sender<()>>);

impl CancelOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if let Some(tx) = self.0.take() {
            let _ = tx.send(());
        }
    }
}
