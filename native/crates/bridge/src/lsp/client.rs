//! Single-server LSP protocol session: handshake, capabilities, server-initiated
//! requests, notifications (`publishDiagnostics`, `$/progress`), watched-file
//! registration, ordered document notifications, request timeouts/cancellation,
//! and graceful shutdown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lsp_types::{
    ClientCapabilities, CompletionClientCapabilities, CompletionItemCapability,
    CompletionItemCapabilityResolveSupport, ConfigurationParams, Diagnostic, DiagnosticClientCapabilities,
    DiagnosticServerCapabilities, DidChangeConfigurationClientCapabilities, DidChangeConfigurationParams,
    DidChangeTextDocumentParams, DidChangeWatchedFilesClientCapabilities, DidChangeWatchedFilesParams,
    DidChangeWatchedFilesRegistrationOptions, DidCloseTextDocumentParams, DidOpenTextDocumentParams,
    DidSaveTextDocumentParams, DocumentSymbolClientCapabilities, DynamicRegistrationClientCapabilities, FileEvent,
    FileSystemWatcher, GeneralClientCapabilities, GlobPattern, GotoCapability, HoverClientCapabilities,
    HoverProviderCapability, InitializeParams, InitializeResult, InitializedParams, MarkupKind, OneOf,
    ParameterInformationSettings, PositionEncodingKind, PrepareSupportDefaultBehavior, ProgressParams,
    ProgressParamsValue, ProgressToken, PublishDiagnosticsClientCapabilities, PublishDiagnosticsParams,
    RegistrationParams, RenameClientCapabilities, ServerCapabilities, SignatureHelpClientCapabilities,
    SignatureInformationSettings, TextDocumentClientCapabilities, TextDocumentContentChangeEvent,
    TextDocumentIdentifier, TextDocumentItem, TextDocumentSyncCapability, TextDocumentSyncClientCapabilities,
    TextDocumentSyncKind, TextDocumentSyncSaveOptions, UnregistrationParams, Uri, VersionedTextDocumentIdentifier,
    WatchKind, WindowClientCapabilities, WorkDoneProgress, WorkspaceClientCapabilities,
    WorkspaceEditClientCapabilities, WorkspaceFolder, WorkspaceSymbolClientCapabilities,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::text::PositionEncoding;
use super::transport::{Incoming, RpcError, Transport};
use super::uri::{path_to_uri, to_relative_path, uri_to_path};
use super::{Capabilities, TriggerCharacters};

/// Events pushed from a running [`LspClient`] to its owning manager.
#[derive(Debug)]
pub enum ClientEvent {
    PublishDiagnostics {
        uri: Uri,
        version: Option<i32>,
        diagnostics: Vec<Diagnostic>,
    },
    /// `Some(msg)` while at least one `$/progress` token is active; `None` once all finish.
    Progress(Option<String>),
    /// Transport closed (process exited or fatal framing error).
    Closed {
        reason: Option<String>,
        stderr: String,
    },
}

/// How the server expects `didChange` notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncKind {
    None,
    Full,
    Incremental,
}

/// How the server expects `didSave` notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveMode {
    None,
    WithoutText,
    WithText,
}

/// An in-flight JSON-RPC request that has already been enqueued on the wire.
pub struct PendingRequest {
    id: i64,
    transport: Arc<Transport>,
    rx: oneshot::Receiver<Result<Value, RpcError>>,
}

impl PendingRequest {
    /// Awaits the server response, cancelling with `$/cancelRequest` on timeout or `cancel_rx`.
    pub async fn wait(self, timeout: Duration, cancel_rx: oneshot::Receiver<()>) -> Result<Value, String> {
        let PendingRequest { id, transport, rx } = self;
        tokio::select! {
            biased;
            _ = cancel_rx => {
                transport.cancel_request(id);
                Err("요청이 취소됐어요.".into())
            }
            res = tokio::time::timeout(timeout, rx) => {
                match res {
                    Ok(Ok(Ok(val))) => Ok(val),
                    Ok(Ok(Err(rpc))) => Err(format_rpc_error(&rpc)),
                    Ok(Err(_)) => Err("언어 서버 연결이 끊어졌어요.".into()),
                    Err(_) => {
                        transport.cancel_request(id);
                        Err("언어 서버 응답 시간이 초과됐어요.".into())
                    }
                }
            }
        }
    }
}

/// Active state for one initialized LSP server.
pub struct LspClient {
    transport: Arc<Transport>,
    capabilities: ServerCapabilities,
    encoding: PositionEncoding,
    sync_kind: SyncKind,
    save_mode: SaveMode,
    watchers: Arc<Mutex<HashMap<String, Vec<FileSystemWatcher>>>>,
    root: PathBuf,
}

impl LspClient {
    /// Runs the `initialize` / `initialized` handshake over `transport` and starts
    /// routing incoming server requests and notifications.
    #[allow(clippy::too_many_arguments)]
    pub async fn initialize(
        transport: Arc<Transport>,
        incoming: mpsc::UnboundedReceiver<Incoming>,
        root: PathBuf,
        settings: Option<Value>,
        initialization_options: Option<Value>,
        snippets: bool,
        event_tx: mpsc::UnboundedSender<ClientEvent>,
        init_timeout: Duration,
    ) -> Result<Arc<Self>, String> {
        let root_uri = path_to_uri(&root)?;
        let root_name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| root.to_string_lossy().into_owned());
        let workspace_folder = WorkspaceFolder { uri: root_uri, name: root_name };

        let watchers: Arc<Mutex<HashMap<String, Vec<FileSystemWatcher>>>> = Arc::new(Mutex::new(HashMap::new()));

        // Start incoming loop BEFORE sending `initialize`, so server-initiated requests
        // during initialization (e.g. `window/workDoneProgress/create`, `workspace/configuration`)
        // are answered promptly and never deadlock the handshake.
        spawn_incoming_loop(
            transport.clone(),
            incoming,
            workspace_folder.clone(),
            settings.clone(),
            watchers.clone(),
            event_tx,
        );

        // Some servers, such as lua-language-server, still go by `rootUri`.
        #[allow(deprecated)]
        let params = InitializeParams {
            process_id: Some(std::process::id()),
            root_uri: Some(workspace_folder.uri.clone()),
            workspace_folders: Some(vec![workspace_folder]),
            initialization_options,
            capabilities: build_client_capabilities(snippets),
            client_info: Some(lsp_types::ClientInfo {
                name: "Baton".into(),
                version: Some(env!("CARGO_PKG_VERSION").into()),
            }),
            ..Default::default()
        };

        let params_val =
            serde_json::to_value(params).map_err(|e| format!("초기화 요청을 만들지 못했어요: {e}"))?;
        let (id, rx) = transport.send_request("initialize", params_val)?;
        let raw_result = match tokio::time::timeout(init_timeout, rx).await {
            Ok(Ok(Ok(val))) => val,
            Ok(Ok(Err(rpc))) => {
                transport.kill_tree();
                return Err(format!("언어 서버 초기화에 실패했어요: {}", rpc.message));
            }
            Ok(Err(_)) => {
                let stderr = transport.stderr_tail();
                transport.kill_tree();
                return Err(format_closed_error(None, &stderr));
            }
            Err(_) => {
                transport.cancel_request(id);
                transport.kill_tree();
                return Err("언어 서버 초기화 시간이 초과됐어요.".into());
            }
        };

        let init_result: InitializeResult = serde_json::from_value(raw_result)
            .map_err(|e| format!("언어 서버 초기화 응답을 해석하지 못했어요: {e}"))?;

        let capabilities = init_result.capabilities;
        let encoding = PositionEncoding::from_server(capabilities.position_encoding.as_ref());
        let (sync_kind, save_mode) = extract_sync_modes(capabilities.text_document_sync.as_ref());

        // Notify `initialized`.
        let init_notif =
            serde_json::to_value(InitializedParams {}).map_err(|e| format!("직렬화 오류: {e}"))?;
        transport.send_notification("initialized", init_notif)?;

        // Send initial workspace settings if configured.
        if let Some(cfg) = settings {
            let params = DidChangeConfigurationParams { settings: cfg };
            if let Ok(val) = serde_json::to_value(params) {
                let _ = transport.send_notification("workspace/didChangeConfiguration", val);
            }
        }

        Ok(Arc::new(Self {
            transport,
            capabilities,
            encoding,
            sync_kind,
            save_mode,
            watchers,
            root,
        }))
    }

    pub fn encoding(&self) -> PositionEncoding {
        self.encoding
    }

    pub fn sync_kind(&self) -> SyncKind {
        self.sync_kind
    }

    pub fn save_mode(&self) -> SaveMode {
        self.save_mode
    }

    /// Returns `Some(identifier)` if the server advertises pull diagnostics (`diagnosticProvider`).
    pub fn diagnostic_pull_id(&self) -> Option<Option<String>> {
        match self.capabilities.diagnostic_provider.as_ref()? {
            DiagnosticServerCapabilities::Options(opts) => Some(opts.identifier.clone()),
            DiagnosticServerCapabilities::RegistrationOptions(reg) => {
                Some(reg.diagnostic_options.identifier.clone())
            }
        }
    }

    pub fn capability_flags(&self) -> Capabilities {
        let caps = &self.capabilities;
        let completion = caps.completion_provider.is_some();
        let completion_resolve = caps
            .completion_provider
            .as_ref()
            .and_then(|c| c.resolve_provider)
            .unwrap_or(false);
        let hover = match &caps.hover_provider {
            Some(HoverProviderCapability::Simple(b)) => *b,
            Some(HoverProviderCapability::Options(_)) => true,
            None => false,
        };
        let definition = one_of_enabled(caps.definition_provider.as_ref());
        let references = one_of_enabled(caps.references_provider.as_ref());
        let document_symbols = one_of_enabled(caps.document_symbol_provider.as_ref());
        let workspace_symbols = one_of_enabled(caps.workspace_symbol_provider.as_ref());
        let signature_help = caps.signature_help_provider.is_some();
        let (rename, prepare_rename) = match &caps.rename_provider {
            Some(OneOf::Left(b)) => (*b, false),
            Some(OneOf::Right(opts)) => (true, opts.prepare_provider.unwrap_or(false)),
            None => (false, false),
        };
        let formatting = one_of_enabled(caps.document_formatting_provider.as_ref());

        Capabilities {
            has_server: true,
            completion,
            completion_resolve,
            hover,
            definition,
            references,
            document_symbols,
            workspace_symbols,
            signature_help,
            rename,
            prepare_rename,
            formatting,
        }
    }

    pub fn trigger_characters(&self) -> TriggerCharacters {
        let mut out = TriggerCharacters::default();
        if let Some(comp) = &self.capabilities.completion_provider
            && let Some(chars) = &comp.trigger_characters
        {
            for s in chars {
                if let Some(c) = s.chars().next()
                    && !out.completion.contains(&c)
                {
                    out.completion.push(c);
                }
            }
        }
        if let Some(sig) = &self.capabilities.signature_help_provider {
            if let Some(chars) = &sig.trigger_characters {
                for s in chars {
                    if let Some(c) = s.chars().next()
                        && !out.signature_help.contains(&c)
                    {
                        out.signature_help.push(c);
                    }
                }
            }
            if let Some(chars) = &sig.retrigger_characters {
                for s in chars {
                    if let Some(c) = s.chars().next()
                        && !out.signature_retrigger.contains(&c)
                    {
                        out.signature_retrigger.push(c);
                    }
                }
            }
        }
        out
    }

    pub fn has_file_watchers(&self) -> bool {
        let guard = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        guard.values().any(|list| !list.is_empty())
    }

    /// Checks whether any dynamically registered `didChangeWatchedFiles` watcher matches `abs_path`.
    pub fn matches_watched_file(&self, abs_path: &Path, is_deleted: bool) -> bool {
        let guard = self.watchers.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_empty() {
            return false;
        }
        let target_norm = abs_path.to_string_lossy().replace('\\', "/");
        for list in guard.values() {
            for watcher in list {
                let kind = watcher.kind.unwrap_or_else(WatchKind::all);
                let kind_ok = if is_deleted {
                    kind.contains(WatchKind::Delete)
                } else {
                    kind.contains(WatchKind::Change) || kind.contains(WatchKind::Create)
                };
                if !kind_ok {
                    continue;
                }
                if watcher_matches(&watcher.glob_pattern, &self.root, abs_path, &target_norm) {
                    return true;
                }
            }
        }
        false
    }

    pub fn did_open(&self, uri: Uri, language_id: String, version: i32, text: String) -> Result<(), String> {
        let params = DidOpenTextDocumentParams {
            text_document: TextDocumentItem { uri, language_id, version, text },
        };
        let val = serde_json::to_value(params).map_err(|e| format!("직렬화 오류: {e}"))?;
        self.transport.send_notification("textDocument/didOpen", val)
    }

    pub fn did_change(
        &self,
        uri: Uri,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Result<(), String> {
        let params = DidChangeTextDocumentParams {
            text_document: VersionedTextDocumentIdentifier { uri, version },
            content_changes: changes,
        };
        let val = serde_json::to_value(params).map_err(|e| format!("직렬화 오류: {e}"))?;
        self.transport.send_notification("textDocument/didChange", val)
    }

    pub fn did_save(&self, uri: Uri, text: Option<String>) -> Result<(), String> {
        let params = DidSaveTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
            text,
        };
        let val = serde_json::to_value(params).map_err(|e| format!("직렬화 오류: {e}"))?;
        self.transport.send_notification("textDocument/didSave", val)
    }

    pub fn did_close(&self, uri: Uri) -> Result<(), String> {
        let params = DidCloseTextDocumentParams {
            text_document: TextDocumentIdentifier { uri },
        };
        let val = serde_json::to_value(params).map_err(|e| format!("직렬화 오류: {e}"))?;
        self.transport.send_notification("textDocument/didClose", val)
    }

    pub fn did_change_watched_files(&self, changes: Vec<FileEvent>) -> Result<(), String> {
        let params = DidChangeWatchedFilesParams { changes };
        let val = serde_json::to_value(params).map_err(|e| format!("직렬화 오류: {e}"))?;
        self.transport.send_notification("workspace/didChangeWatchedFiles", val)
    }

    /// Synchronously enqueues an LSP request in wire order and returns a handle to await it.
    pub fn start_request(&self, method: &str, params: Value) -> Result<PendingRequest, String> {
        let (id, rx) = self.transport.send_request(method, params)?;
        Ok(PendingRequest { id, transport: self.transport.clone(), rx })
    }

    /// Graceful LSP shutdown (`shutdown` request → `exit` notification → kill process tree after `budget`).
    pub async fn shutdown(&self, budget: Duration) {
        let start = Instant::now();
        let req_budget = budget.min(Duration::from_millis(1200));
        if let Ok((_id, rx)) = self.transport.send_request("shutdown", Value::Null) {
            let _ = tokio::time::timeout(req_budget, rx).await;
        }
        let _ = self.transport.send_notification("exit", Value::Null);
        self.transport.close_writer();

        let remaining = budget.saturating_sub(start.elapsed());
        if tokio::time::timeout(remaining, self.transport.wait_exit()).await.is_err() {
            self.transport.kill_tree();
            let _ = tokio::time::timeout(Duration::from_millis(200), self.transport.wait_exit()).await;
        }
    }
}

fn spawn_incoming_loop(
    transport: Arc<Transport>,
    mut incoming: mpsc::UnboundedReceiver<Incoming>,
    workspace_folder: WorkspaceFolder,
    settings: Option<Value>,
    watchers: Arc<Mutex<HashMap<String, Vec<FileSystemWatcher>>>>,
    event_tx: mpsc::UnboundedSender<ClientEvent>,
) {
    tokio::spawn(async move {
        let mut active_progress: HashMap<ProgressToken, ProgressEntry> = HashMap::new();
        while let Some(msg) = incoming.recv().await {
            match msg {
                Incoming::Response { id, result } => {
                    transport.resolve(id, result);
                }
                Incoming::Request { id, method, params } => {
                    let reply = handle_server_request(
                        &method,
                        params,
                        &workspace_folder,
                        settings.as_ref(),
                        &watchers,
                    );
                    let _ = transport.send_response(id, reply);
                }
                Incoming::Notification { method, params } => {
                    handle_server_notification(&method, params, &mut active_progress, &event_tx);
                }
                Incoming::Closed { reason, stderr } => {
                    transport.fail_all_pending("언어 서버가 종료됐어요.");
                    let _ = event_tx.send(ClientEvent::Closed { reason, stderr });
                    break;
                }
            }
        }
    });
}

#[derive(Debug, Clone)]
struct ProgressEntry {
    title: String,
    message: Option<String>,
    percentage: Option<u32>,
}

impl ProgressEntry {
    fn format(&self) -> String {
        let mut text = self.title.clone();
        if let Some(msg) = &self.message
            && !msg.is_empty()
        {
            if !text.is_empty() {
                text.push_str(": ");
            }
            text.push_str(msg);
        }
        if let Some(pct) = self.percentage {
            text.push_str(&format!(" ({pct}%)"));
        }
        text
    }
}

fn handle_server_request(
    method: &str,
    params: Value,
    workspace_folder: &WorkspaceFolder,
    settings: Option<&Value>,
    watchers: &Arc<Mutex<HashMap<String, Vec<FileSystemWatcher>>>>,
) -> Result<Value, RpcError> {
    match method {
        "workspace/configuration" => {
            let parsed: ConfigurationParams = serde_json::from_value(params)
                .unwrap_or_else(|_| ConfigurationParams { items: Vec::new() });
            let answers: Vec<Value> = parsed
                .items
                .iter()
                .map(|item| lookup_config_section(settings, item.section.as_deref()))
                .collect();
            Ok(Value::Array(answers))
        }
        "client/registerCapability" => {
            if let Ok(reg_params) = serde_json::from_value::<RegistrationParams>(params) {
                let mut guard = watchers.lock().unwrap_or_else(|e| e.into_inner());
                for reg in reg_params.registrations {
                    if reg.method == "workspace/didChangeWatchedFiles"
                        && let Some(opts) = reg.register_options
                        && let Ok(parsed) = serde_json::from_value::<DidChangeWatchedFilesRegistrationOptions>(opts)
                    {
                        guard.insert(reg.id, parsed.watchers);
                    }
                }
            }
            Ok(Value::Null)
        }
        "client/unregisterCapability" => {
            if let Ok(unreg_params) = serde_json::from_value::<UnregistrationParams>(params) {
                let mut guard = watchers.lock().unwrap_or_else(|e| e.into_inner());
                for unreg in unreg_params.unregisterations {
                    if unreg.method == "workspace/didChangeWatchedFiles" {
                        guard.remove(&unreg.id);
                    }
                }
            }
            Ok(Value::Null)
        }
        "window/workDoneProgress/create" => Ok(Value::Null),
        "window/showMessageRequest" => Ok(Value::Null),
        "workspace/applyEdit" => Ok(json!({ "applied": false })),
        "workspace/workspaceFolders" => {
            Ok(serde_json::to_value(vec![workspace_folder.clone()]).unwrap_or(Value::Array(vec![])))
        }
        _ => Err(RpcError::method_not_found(method)),
    }
}

fn handle_server_notification(
    method: &str,
    params: Value,
    active_progress: &mut HashMap<ProgressToken, ProgressEntry>,
    event_tx: &mpsc::UnboundedSender<ClientEvent>,
) {
    match method {
        "textDocument/publishDiagnostics" => {
            if let Ok(p) = serde_json::from_value::<PublishDiagnosticsParams>(params) {
                let _ = event_tx.send(ClientEvent::PublishDiagnostics {
                    uri: p.uri,
                    version: p.version,
                    diagnostics: p.diagnostics,
                });
            }
        }
        "$/progress" => {
            let Ok(progress) = serde_json::from_value::<ProgressParams>(params) else {
                return;
            };
            let ProgressParamsValue::WorkDone(wd) = progress.value;
            match wd {
                WorkDoneProgress::Begin(begin) => {
                    let entry = ProgressEntry {
                        title: begin.title,
                        message: begin.message,
                        percentage: begin.percentage,
                    };
                    let display = entry.format();
                    active_progress.insert(progress.token, entry);
                    let _ = event_tx.send(ClientEvent::Progress(Some(display)));
                }
                WorkDoneProgress::Report(report) => {
                    if let Some(entry) = active_progress.get_mut(&progress.token) {
                        if report.message.is_some() {
                            entry.message = report.message;
                        }
                        if report.percentage.is_some() {
                            entry.percentage = report.percentage;
                        }
                        let display = entry.format();
                        let _ = event_tx.send(ClientEvent::Progress(Some(display)));
                    }
                }
                WorkDoneProgress::End(_) => {
                    active_progress.remove(&progress.token);
                    let next = active_progress.values().next().map(ProgressEntry::format);
                    let _ = event_tx.send(ClientEvent::Progress(next));
                }
            }
        }
        _ => {}
    }
}

/// Resolves a dotted `workspace/configuration` section against `spec.settings`.
/// Supports both nested objects (`{"rust-analyzer":{"check":{"command":"clippy"}}}`)
/// and flat dotted keys (`{"rust-analyzer.check.command":"clippy"}`). Missing → `Value::Null`.
pub fn lookup_config_section(settings: Option<&Value>, section: Option<&str>) -> Value {
    let Some(root) = settings else {
        return Value::Null;
    };
    let Some(section) = section.filter(|s| !s.is_empty()) else {
        return root.clone();
    };
    lookup_dotted(root, section).cloned().unwrap_or(Value::Null)
}

fn lookup_dotted<'a>(current: &'a Value, path: &str) -> Option<&'a Value> {
    let map = current.as_object()?;
    if let Some(direct) = map.get(path) {
        return Some(direct);
    }
    let (head, rest) = path.split_once('.')?;
    if let Some(child) = map.get(head) {
        return lookup_dotted(child, rest);
    }
    // Check if an intermediate dotted key exists (e.g. `"a.b": { "c": 1 }` queried as `"a.b.c"`).
    for (idx, _) in path.match_indices('.') {
        let prefix = &path[..idx];
        let suffix = &path[idx + 1..];
        if let Some(child) = map.get(prefix)
            && let Some(found) = lookup_dotted(child, suffix)
        {
            return Some(found);
        }
    }
    None
}

fn build_client_capabilities(snippets: bool) -> ClientCapabilities {
    ClientCapabilities {
        general: Some(GeneralClientCapabilities {
            position_encodings: Some(vec![PositionEncodingKind::UTF32, PositionEncodingKind::UTF16]),
            ..Default::default()
        }),
        text_document: Some(TextDocumentClientCapabilities {
            synchronization: Some(TextDocumentSyncClientCapabilities {
                dynamic_registration: Some(false),
                will_save: Some(false),
                will_save_wait_until: Some(false),
                did_save: Some(true),
            }),
            completion: Some(CompletionClientCapabilities {
                dynamic_registration: Some(false),
                completion_item: Some(CompletionItemCapability {
                    snippet_support: Some(snippets),
                    documentation_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                    resolve_support: Some(CompletionItemCapabilityResolveSupport {
                        properties: vec![
                            "documentation".into(),
                            "detail".into(),
                            "additionalTextEdits".into(),
                        ],
                    }),
                    insert_replace_support: Some(true),
                    deprecated_support: Some(true),
                    ..Default::default()
                }),
                context_support: Some(true),
                ..Default::default()
            }),
            hover: Some(HoverClientCapabilities {
                dynamic_registration: Some(false),
                content_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
            }),
            definition: Some(GotoCapability {
                dynamic_registration: Some(false),
                link_support: Some(true),
            }),
            references: Some(DynamicRegistrationClientCapabilities { dynamic_registration: Some(false) }),
            document_symbol: Some(DocumentSymbolClientCapabilities {
                dynamic_registration: Some(false),
                hierarchical_document_symbol_support: Some(true),
                ..Default::default()
            }),
            signature_help: Some(SignatureHelpClientCapabilities {
                dynamic_registration: Some(false),
                signature_information: Some(SignatureInformationSettings {
                    documentation_format: Some(vec![MarkupKind::Markdown, MarkupKind::PlainText]),
                    parameter_information: Some(ParameterInformationSettings {
                        label_offset_support: Some(true),
                    }),
                    active_parameter_support: Some(true),
                }),
                context_support: Some(true),
            }),
            rename: Some(RenameClientCapabilities {
                dynamic_registration: Some(false),
                prepare_support: Some(true),
                prepare_support_default_behavior: Some(PrepareSupportDefaultBehavior::IDENTIFIER),
                ..Default::default()
            }),
            formatting: Some(DynamicRegistrationClientCapabilities { dynamic_registration: Some(false) }),
            publish_diagnostics: Some(PublishDiagnosticsClientCapabilities {
                version_support: Some(true),
                related_information: Some(true),
                ..Default::default()
            }),
            diagnostic: Some(DiagnosticClientCapabilities {
                dynamic_registration: Some(false),
                related_document_support: Some(false),
            }),
            ..Default::default()
        }),
        workspace: Some(WorkspaceClientCapabilities {
            configuration: Some(true),
            workspace_folders: Some(true),
            did_change_configuration: Some(DidChangeConfigurationClientCapabilities {
                dynamic_registration: Some(false),
            }),
            did_change_watched_files: Some(DidChangeWatchedFilesClientCapabilities {
                dynamic_registration: Some(true),
                relative_pattern_support: Some(true),
            }),
            symbol: Some(WorkspaceSymbolClientCapabilities {
                dynamic_registration: Some(false),
                ..Default::default()
            }),
            workspace_edit: Some(WorkspaceEditClientCapabilities {
                document_changes: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        }),
        window: Some(WindowClientCapabilities {
            work_done_progress: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn extract_sync_modes(cap: Option<&TextDocumentSyncCapability>) -> (SyncKind, SaveMode) {
    match cap {
        None => (SyncKind::Full, SaveMode::None),
        Some(TextDocumentSyncCapability::Kind(k)) => {
            let sync = sync_kind_from_lsp(*k);
            let save = if sync == SyncKind::None { SaveMode::None } else { SaveMode::WithoutText };
            (sync, save)
        }
        Some(TextDocumentSyncCapability::Options(opts)) => {
            let sync = opts.change.map(sync_kind_from_lsp).unwrap_or(SyncKind::Full);
            let save = match &opts.save {
                None | Some(TextDocumentSyncSaveOptions::Supported(false)) => SaveMode::None,
                Some(TextDocumentSyncSaveOptions::Supported(true)) => SaveMode::WithoutText,
                Some(TextDocumentSyncSaveOptions::SaveOptions(so)) => {
                    if so.include_text.unwrap_or(false) {
                        SaveMode::WithText
                    } else {
                        SaveMode::WithoutText
                    }
                }
            };
            (sync, save)
        }
    }
}

fn sync_kind_from_lsp(kind: TextDocumentSyncKind) -> SyncKind {
    if kind == TextDocumentSyncKind::INCREMENTAL {
        SyncKind::Incremental
    } else if kind == TextDocumentSyncKind::NONE {
        SyncKind::None
    } else {
        SyncKind::Full
    }
}

fn one_of_enabled<T>(cap: Option<&OneOf<bool, T>>) -> bool {
    match cap {
        Some(OneOf::Left(b)) => *b,
        Some(OneOf::Right(_)) => true,
        None => false,
    }
}

fn format_rpc_error(err: &RpcError) -> String {
    if err.message.is_empty() {
        format!("언어 서버 오류가 발생했어요 (코드 {}).", err.code)
    } else {
        format!("언어 서버 오류가 발생했어요: {}", err.message)
    }
}

pub(crate) fn format_closed_error(reason: Option<&str>, stderr: &str) -> String {
    let mut base = match reason {
        Some(r) if !r.is_empty() => format!("언어 서버가 예기치 않게 종료됐어요: {r}"),
        _ => "언어 서버가 예기치 않게 종료됐어요.".to_owned(),
    };
    let trimmed = stderr.trim();
    if !trimmed.is_empty() {
        base.push('\n');
        base.push_str(trimmed);
    }
    base
}

fn watcher_matches(glob: &GlobPattern, server_root: &Path, abs_path: &Path, abs_norm: &str) -> bool {
    match glob {
        GlobPattern::String(pattern) => {
            if glob_matches(pattern, abs_norm) {
                return true;
            }
            if let Some(rel) = to_relative_path(server_root, abs_path) {
                return glob_matches(pattern, &rel);
            }
            false
        }
        GlobPattern::Relative(rel_pat) => {
            let base_uri = match &rel_pat.base_uri {
                OneOf::Left(wf) => &wf.uri,
                OneOf::Right(uri) => uri,
            };
            let Some(base_path) = uri_to_path(base_uri) else {
                return false;
            };
            let Some(rel) = to_relative_path(&base_path, abs_path) else {
                return false;
            };
            glob_matches(&rel_pat.pattern, &rel)
        }
    }
}

/// Simple LSP glob matcher supporting `**`, `*`, `?`, `{a,b}`, and `[abc]`.
pub(crate) fn glob_matches(pattern: &str, path: &str) -> bool {
    let pat = pattern.replace('\\', "/");
    let path = path.replace('\\', "/");
    for expanded in expand_braces(&pat) {
        if glob_match_simple(&expanded, &path) {
            return true;
        }
    }
    false
}

fn expand_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_owned()];
    };
    let Some(rel_close) = pattern[open + 1..].find('}') else {
        return vec![pattern.to_owned()];
    };
    let close = open + 1 + rel_close;
    let prefix = &pattern[..open];
    let suffix = &pattern[close + 1..];
    let mut out = Vec::new();
    for alt in pattern[open + 1..close].split(',') {
        for tail in expand_braces(suffix) {
            out.push(format!("{prefix}{alt}{tail}"));
        }
    }
    out
}

fn glob_match_simple(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    glob_dp(&p, &t)
}

fn glob_dp(p: &[char], t: &[char]) -> bool {
    let (plen, tlen) = (p.len(), t.len());
    let mut dp = vec![vec![false; tlen + 1]; plen + 1];
    dp[0][0] = true;

    let mut pi = 0;
    while pi < plen {
        if pi + 1 < plen && p[pi] == '*' && p[pi + 1] == '*' {
            // `**` or `/**/` matches zero or more characters including `/`.
            let skip_slash = pi + 2 < plen && p[pi + 2] == '/';
            let next_pi = if skip_slash { pi + 3 } else { pi + 2 };
            for ti in 0..=tlen {
                if dp[pi][ti] {
                    dp[next_pi][ti] = true;
                    // Consume any number of chars from `ti` onwards.
                    for k in ti..tlen {
                        if !skip_slash || t[k] == '/' {
                            dp[next_pi][k + 1] = true;
                        }
                        if !skip_slash {
                            dp[next_pi][k + 1] = true;
                        }
                    }
                }
            }
            pi = next_pi;
        } else if p[pi] == '*' {
            // `*` matches zero or more non-`/` characters.
            for ti in 0..=tlen {
                if dp[pi][ti] {
                    dp[pi + 1][ti] = true;
                    let mut k = ti;
                    while k < tlen && t[k] != '/' {
                        dp[pi + 1][k + 1] = true;
                        k += 1;
                    }
                }
            }
            pi += 1;
        } else if p[pi] == '?' {
            for ti in 0..tlen {
                if dp[pi][ti] && t[ti] != '/' {
                    dp[pi + 1][ti + 1] = true;
                }
            }
            pi += 1;
        } else if p[pi] == '['
            && let Some(end_off) = p[pi + 1..].iter().position(|&c| c == ']')
        {
            let class = &p[pi + 1..pi + 1 + end_off];
            let next_pi = pi + 2 + end_off;
            for ti in 0..tlen {
                if dp[pi][ti] && t[ti] != '/' && matches_char_class(class, t[ti]) {
                    dp[next_pi][ti + 1] = true;
                }
            }
            pi = next_pi;
        } else {
            for ti in 0..tlen {
                if dp[pi][ti] && p[pi] == t[ti] {
                    dp[pi + 1][ti + 1] = true;
                }
            }
            pi += 1;
        }
    }
    dp[plen][tlen]
}

fn matches_char_class(class: &[char], ch: char) -> bool {
    if class.is_empty() {
        return false;
    }
    let (negated, slice) = if class[0] == '!' || class[0] == '^' {
        (true, &class[1..])
    } else {
        (false, class)
    };
    let mut matched = false;
    let mut i = 0;
    while i < slice.len() {
        if i + 2 < slice.len() && slice[i + 1] == '-' {
            if ch >= slice[i] && ch <= slice[i + 2] {
                matched = true;
                break;
            }
            i += 3;
        } else {
            if ch == slice[i] {
                matched = true;
                break;
            }
            i += 1;
        }
    }
    if negated { !matched } else { matched }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_section_lookup_nested_flat_and_missing() {
        let settings = json!({
            "rust-analyzer": {
                "check": { "command": "clippy" },
                "cargo.features": "all"
            },
            "typescript.inlayHints": { "enabled": true }
        });
        assert_eq!(lookup_config_section(Some(&settings), None), settings);
        assert_eq!(
            lookup_config_section(Some(&settings), Some("rust-analyzer.check.command")),
            json!("clippy")
        );
        assert_eq!(
            lookup_config_section(Some(&settings), Some("rust-analyzer.cargo.features")),
            json!("all")
        );
        assert_eq!(
            lookup_config_section(Some(&settings), Some("typescript.inlayHints.enabled")),
            json!(true)
        );
        assert_eq!(
            lookup_config_section(Some(&settings), Some("rust-analyzer.missing")),
            Value::Null
        );
        assert_eq!(lookup_config_section(None, Some("a.b")), Value::Null);
    }

    #[test]
    fn glob_matcher_covers_lsp_patterns() {
        assert!(glob_matches("**/*.rs", "src/main.rs"));
        assert!(glob_matches("**/*.rs", "main.rs"));
        assert!(!glob_matches("**/*.rs", "src/main.ts"));
        assert!(glob_matches("**/*.{ts,tsx,js}", "web/app/index.tsx"));
        assert!(!glob_matches("**/*.{ts,tsx,js}", "web/app/index.css"));
        assert!(glob_matches("**/Cargo.toml", "Cargo.toml"));
        assert!(glob_matches("**/Cargo.toml", "crates/a/Cargo.toml"));
        assert!(glob_matches("src/*.rs", "src/lib.rs"));
        assert!(!glob_matches("src/*.rs", "src/nested/lib.rs"));
        assert!(glob_matches("file[0-9].txt", "file3.txt"));
        assert!(!glob_matches("file[0-9].txt", "filea.txt"));
    }
}
