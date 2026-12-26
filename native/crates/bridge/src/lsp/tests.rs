//! Deterministic integration tests for the LSP client and manager using in-memory
//! duplex fake servers (plus a Unix real-process test).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use baton_core::lang_servers::{ServerCommand, ServerLanguage, ServerSource, ServerSpec, ServerStatus};
use lsp_types::{
    CompletionTextEdit, DiagnosticSeverity, Position, Range, SymbolKind, TextEdit,
};
use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader, DuplexStream};
use tokio::sync::mpsc;

use super::manager::{LspConfig, SpawnError, SpawnFuture, Spawner, resolve_root};
use super::transport::{Transport, encode_frame, read_frame};
use super::uri::path_to_uri;
use super::{LspBackend, LspEvent, LspReceiver, PrepareRename, ServerId, ServerState};

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("baton-lsp-{name}-{}-{id}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn str(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Server-side end of an in-memory duplex LSP connection.
struct FakePeer {
    reader: BufReader<DuplexStream>,
    writer: DuplexStream,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
}

impl FakePeer {
    async fn recv(&mut self) -> Option<Value> {
        let bytes = read_frame(&mut self.reader).await.ok()??;
        serde_json::from_slice(&bytes).ok()
    }

    async fn send(&mut self, msg: Value) {
        let frame = encode_frame(&msg).unwrap();
        let _ = self.writer.write_all(&frame).await;
        let _ = self.writer.flush().await;
    }

    async fn reply(&mut self, id: Value, result: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result })).await;
    }

    async fn reply_error(&mut self, id: Value, code: i64, message: &str) {
        self.send(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": message }
        }))
        .await;
    }

    async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "method": method, "params": params })).await;
    }

    async fn request(&mut self, id: Value, method: &str, params: Value) {
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
    }

    fn push_stderr(&self, line: &str) {
        self.stderr_tail.lock().unwrap().push_back(line.to_owned());
    }
}

type ServerHandler = Arc<dyn Fn(ServerId, PathBuf, usize, FakePeer) + Send + Sync>;

struct FakeSpawner {
    handler: ServerHandler,
    counts: Mutex<std::collections::HashMap<ServerId, usize>>,
}

impl FakeSpawner {
    fn new(handler: impl Fn(ServerId, PathBuf, usize, FakePeer) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { handler: Arc::new(handler), counts: Mutex::new(Default::default()) })
    }
}

impl Spawner for FakeSpawner {
    fn spawn(&self, server: ServerId, root: PathBuf, _spec: ServerSpec) -> SpawnFuture {
        let count = {
            let mut map = self.counts.lock().unwrap();
            let entry = map.entry(server.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        let handler = self.handler.clone();
        Box::pin(async move {
            let (client_read, server_write) = tokio::io::duplex(64 * 1024);
            let (server_read, client_write) = tokio::io::duplex(64 * 1024);
            let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
            let peer = FakePeer {
                reader: BufReader::new(server_read),
                writer: server_write,
                stderr_tail: stderr_tail.clone(),
            };
            handler(server, root, count, peer);
            Ok(Transport::from_streams(client_read, client_write, stderr_tail, None))
        })
    }
}

fn rust_server_status(id: &str, ext: &str, enabled: bool, source: ServerSource) -> ServerStatus {
    ServerStatus {
        extension: ext.into(),
        spec: ServerSpec {
            id: id.into(),
            name: format!("Server {id}"),
            languages: vec![ServerLanguage {
                id: "rust".into(),
                extensions: vec![".rs".into()],
                filenames: vec![],
            }],
            root_markers: vec!["Cargo.toml".into()],
            command: ServerCommand { program: id.into(), args: vec![] },
            install: None,
            initialization_options: Some(json!({ "initFlag": true })),
            settings: Some(json!({
                "rust-analyzer": {
                    "check": { "command": "clippy" }
                }
            })),
            snippets: false,
        },
        enabled,
        source,
        can_install: false,
        blocked: None,
        size: None,
    }
}

fn installed_source(version: &str) -> ServerSource {
    ServerSource::Installed { version: version.into(), outdated: false }
}

fn fast_config() -> LspConfig {
    LspConfig {
        init_timeout: Duration::from_secs(5),
        request_timeout: Duration::from_secs(5),
        slow_request_timeout: Duration::from_secs(10),
        shutdown_timeout: Duration::from_secs(2),
        idle_timeout: Duration::from_secs(60),
        crash_window: Duration::from_secs(300),
        max_restarts: 3,
        restart_backoffs: [
            Duration::from_millis(50),
            Duration::from_millis(100),
            Duration::from_millis(200),
        ],
    }
}

async fn next_event(rx: &LspReceiver) -> LspEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("timed out waiting for LspEvent")
        .expect("LspReceiver closed unexpectedly")
}

async fn wait_for_ready(rx: &LspReceiver, server_id: &str) {
    loop {
        match next_event(rx).await {
            LspEvent::Status { server, state: ServerState::Ready, .. } if server.server == server_id => return,
            _ => {}
        }
    }
}

#[tokio::test]
async fn init_handshake_config_sections_server_requests_and_progress() {
    let dir = TempDir::new("handshake");
    let (log_tx, mut log_rx) = mpsc::unbounded_channel::<Value>();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let log_tx = log_tx.clone();
        tokio::spawn(async move {
            // 1. Expect `initialize`.
            let init = peer.recv().await.unwrap();
            assert_eq!(init["method"], "initialize");
            let caps = &init["params"]["capabilities"];
            assert_eq!(caps["textDocument"]["completion"]["completionItem"]["snippetSupport"], false);
            assert_eq!(caps["general"]["positionEncodings"], json!(["utf-32", "utf-16"]));
            assert_eq!(init["params"]["initializationOptions"], json!({ "initFlag": true }));

            // Server sends `window/workDoneProgress/create` DURING initialize to verify no deadlock.
            peer.request(json!("p1"), "window/workDoneProgress/create", json!({ "token": "idx" }))
                .await;
            let p1_resp = peer.recv().await.unwrap();
            assert_eq!(p1_resp["id"], "p1");
            assert_eq!(p1_resp["result"], Value::Null);

            peer.reply(
                init["id"].clone(),
                json!({
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "textDocumentSync": { "openClose": true, "change": 2, "save": { "includeText": true } },
                        "hoverProvider": true,
                        "completionProvider": { "triggerCharacters": [".", ":"], "resolveProvider": true },
                        "signatureHelpProvider": { "triggerCharacters": ["("], "retriggerCharacters": [","] },
                        "definitionProvider": true,
                        "referencesProvider": true,
                        "documentSymbolProvider": true,
                        "workspaceSymbolProvider": true,
                        "renameProvider": { "prepareProvider": true },
                        "documentFormattingProvider": true
                    }
                }),
            )
            .await;

            // 2. Expect `initialized` then `workspace/didChangeConfiguration`.
            let initialized = peer.recv().await.unwrap();
            assert_eq!(initialized["method"], "initialized");
            let did_cfg = peer.recv().await.unwrap();
            assert_eq!(did_cfg["method"], "workspace/didChangeConfiguration");
            assert_eq!(did_cfg["params"]["settings"]["rust-analyzer"]["check"]["command"], "clippy");

            // 3. Test server-initiated requests.
            peer.request(
                json!(101),
                "workspace/configuration",
                json!({
                    "items": [
                        { "section": "rust-analyzer.check.command" },
                        { "section": "rust-analyzer.missing" },
                        {}
                    ]
                }),
            )
            .await;
            peer.request(json!(102), "window/showMessageRequest", json!({ "type": 3, "message": "hi" }))
                .await;
            peer.request(json!(103), "workspace/applyEdit", json!({ "edit": {} })).await;
            peer.request(json!(104), "workspace/workspaceFolders", Value::Null).await;
            peer.request(
                json!(105),
                "client/registerCapability",
                json!({
                    "registrations": [{
                        "id": "watch-rs",
                        "method": "workspace/didChangeWatchedFiles",
                        "registerOptions": {
                            "watchers": [{ "globPattern": "**/*.rs" }]
                        }
                    }]
                }),
            )
            .await;
            peer.request(json!(106), "custom/unknownMethod", json!({})).await;

            // Emit $/progress Begin -> Report -> End.
            peer.notify("$/progress", json!({
                "token": "idx",
                "value": { "kind": "begin", "title": "Indexing", "message": "1/2" }
            }))
            .await;
            peer.notify("$/progress", json!({
                "token": "idx",
                "value": { "kind": "end" }
            }))
            .await;

            while let Some(msg) = peer.recv().await {
                if msg.get("method").and_then(Value::as_str) == Some("shutdown") {
                    peer.reply(msg["id"].clone(), Value::Null).await;
                    break;
                }
                let _ = log_tx.send(msg);
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);

    // Before opening a doc, no server is ready: hover returns Ok(None) (not an error!).
    assert_eq!(lsp.hover(dir.str(), "src/main.rs", Position::new(0, 0)).await, Ok(None));

    lsp.open(dir.str(), "src/main.rs", "fn main() {}\n");

    // Expect Starting -> Ready -> Busy -> Ready.
    let mut saw_busy = false;
    let mut ready_count = 0;
    while ready_count < 2 {
        if let LspEvent::Status { state, .. } = next_event(&events).await {
            match state {
                ServerState::Ready => ready_count += 1,
                ServerState::Busy(msg) => {
                    assert!(msg.contains("Indexing"), "unexpected progress: {msg}");
                    saw_busy = true;
                }
                _ => {}
            }
        }
    }
    assert!(saw_busy);

    // Sync capabilities and trigger characters reflect server capabilities immediately.
    let caps = lsp.capabilities(&dir.str(), "src/main.rs");
    assert!(caps.has_server && caps.completion && caps.hover && caps.prepare_rename && caps.formatting);
    let triggers = lsp.trigger_characters(&dir.str(), "src/main.rs");
    assert_eq!(triggers.completion, vec!['.', ':']);
    assert_eq!(triggers.signature_help, vec!['(']);
    assert_eq!(triggers.signature_retrigger, vec![',']);

    // Check responses to our server-initiated requests.
    let mut responses = std::collections::HashMap::new();
    while responses.len() < 6 {
        let msg = tokio::time::timeout(Duration::from_secs(2), log_rx.recv()).await.unwrap().unwrap();
        if let Some(id) = msg.get("id").and_then(Value::as_i64) {
            responses.insert(id, msg);
        }
    }
    assert_eq!(
        responses[&101]["result"],
        json!(["clippy", null, { "rust-analyzer": { "check": { "command": "clippy" } } }])
    );
    assert_eq!(responses[&102]["result"], Value::Null);
    assert_eq!(responses[&103]["result"], json!({ "applied": false }));
    assert!(responses[&104]["result"].as_array().unwrap().len() == 1);
    assert_eq!(responses[&105]["result"], Value::Null);
    assert_eq!(responses[&106]["error"]["code"], -32601);

    // Test files_changed forwarding (only matching `**/*.rs`, not `README.md`).
    let existing = dir.path().join("src/new.rs");
    std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
    std::fs::write(&existing, "fn hi() {}").unwrap();
    lsp.files_changed(
        dir.str(),
        vec!["src/new.rs".into(), "src/deleted.rs".into(), "README.md".into()],
    );

    let watched = loop {
        let msg = tokio::time::timeout(Duration::from_secs(2), log_rx.recv()).await.unwrap().unwrap();
        if msg["method"] == "workspace/didChangeWatchedFiles" {
            break msg;
        }
    };
    let changes = watched["params"]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 2);
    assert_eq!(changes[0]["type"], 2); // CHANGED (exists)
    assert_eq!(changes[1]["type"], 3); // DELETED (missing)

    lsp.shutdown().await;
}

#[tokio::test]
async fn ordering_didchange_before_completion_and_incremental_diff() {
    let dir = TempDir::new("ordering");
    let order = Arc::new(Mutex::new(Vec::<String>::new()));
    let order_srv = order.clone();
    let seen_changes = Arc::new(Mutex::new(Vec::<Value>::new()));
    let seen_changes_srv = seen_changes.clone();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let order = order_srv.clone();
        let seen_changes = seen_changes_srv.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "textDocumentSync": 2,
                        "completionProvider": {}
                    }
                }),
            )
            .await;

            while let Some(msg) = peer.recv().await {
                let method = msg["method"].as_str().unwrap_or("");
                match method {
                    "textDocument/didOpen" => order.lock().unwrap().push("didOpen".into()),
                    "textDocument/didChange" => {
                        order.lock().unwrap().push(format!("didChange:v{}", msg["params"]["textDocument"]["version"]));
                        seen_changes.lock().unwrap().push(msg["params"].clone());
                    }
                    "textDocument/completion" => {
                        order.lock().unwrap().push("completion".into());
                        peer.reply(
                            msg["id"].clone(),
                            json!([{ "label": "완료" }]),
                        )
                        .await;
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);

    lsp.open(dir.str(), "lib.rs", "let msg = \"한글😀끝\";\n");
    wait_for_ready(&events, "ra").await;

    // Immediately change and request completion without waiting between calls.
    lsp.change(dir.str(), "lib.rs", "let msg = \"한글🦀끝\";\n");
    let list = lsp
        .completion(dir.str(), "lib.rs", Position::new(0, 14), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(list.items[0].label, "완료");

    assert_eq!(*order.lock().unwrap(), vec!["didOpen", "didChange:v2", "completion"]);
    let changes = seen_changes.lock().unwrap().clone();
    let cc = &changes[0]["contentChanges"][0];
    // `let msg = "한글` is 13 UTF-16 code units; `😀` spans UTF-16 cols 13..15.
    assert_eq!(cc["range"]["start"], json!({ "line": 0, "character": 13 }));
    assert_eq!(cc["range"]["end"], json!({ "line": 0, "character": 15 }));
    assert_eq!(cc["text"], "🦀");

    lsp.shutdown().await;
}

#[tokio::test]
async fn utf16_conversion_both_ways_for_korean_emoji_and_unopened_crlf_file() {
    let dir = TempDir::new("utf16");
    // Unopened file on disk with CRLF and emoji.
    let disk_file = dir.path().join("other.rs");
    std::fs::write(&disk_file, "한글😀target\r\n").unwrap();
    let disk_uri = path_to_uri(&disk_file).unwrap();
    let open_uri = path_to_uri(&dir.path().join("main.rs")).unwrap();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let disk_uri = disk_uri.clone();
        let open_uri = open_uri.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "textDocumentSync": 1,
                        "hoverProvider": true,
                        "completionProvider": { "resolveProvider": true },
                        "definitionProvider": true,
                        "documentSymbolProvider": true,
                        "signatureHelpProvider": {},
                        "renameProvider": { "prepareProvider": true },
                        "documentFormattingProvider": true
                    }
                }),
            )
            .await;

            while let Some(msg) = peer.recv().await {
                let method = msg["method"].as_str().unwrap_or("");
                match method {
                    "textDocument/didOpen" => {
                        // Publish diagnostic for the UNOPENED CRLF disk file:
                        // "한글😀target\r\n": UTF-16 cols 4..10 -> char cols 3..9 ("target"),
                        // and test CRLF clamping (UTF-16 col 99 -> char col 9).
                        peer.notify(
                            "textDocument/publishDiagnostics",
                            json!({
                                "uri": disk_uri,
                                "diagnostics": [{
                                    "range": {
                                        "start": { "line": 0, "character": 4 },
                                        "end": { "line": 0, "character": 99 }
                                    },
                                    "severity": 1,
                                    "message": "디스크 파일 경고"
                                }]
                            }),
                        )
                        .await;
                    }
                    "textDocument/hover" => {
                        // Client sends char col 3 on "한글😀끝" -> wire UTF-16 col must be 4!
                        assert_eq!(msg["params"]["position"], json!({ "line": 0, "character": 4 }));
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "contents": "호버 설명",
                                "range": {
                                    "start": { "line": 0, "character": 4 },
                                    "end": { "line": 0, "character": 5 }
                                }
                            }),
                        )
                        .await;
                    }
                    "textDocument/completion" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "isIncomplete": false,
                                "items": [{
                                    "label": "끝내기",
                                    "textEdit": {
                                        "range": {
                                            "start": { "line": 0, "character": 4 },
                                            "end": { "line": 0, "character": 5 }
                                        },
                                        "newText": "끝내기"
                                    }
                                }]
                            }),
                        )
                        .await;
                    }
                    "completionItem/resolve" => {
                        // Client must convert char range 3..4 back to UTF-16 4..5 before sending!
                        assert_eq!(
                            msg["params"]["textEdit"]["range"],
                            json!({ "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } })
                        );
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "label": "끝내기",
                                "detail": "resolved detail",
                                "additionalTextEdits": [{
                                    "range": {
                                        "start": { "line": 0, "character": 4 },
                                        "end": { "line": 0, "character": 5 }
                                    },
                                    "newText": "!"
                                }]
                            }),
                        )
                        .await;
                    }
                    "textDocument/definition" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!([{
                                "targetUri": disk_uri,
                                "targetRange": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 10 } },
                                "targetSelectionRange": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 10 } }
                            }]),
                        )
                        .await;
                    }
                    "textDocument/documentSymbol" => {
                        // Test Flat SymbolInformation[] normalisation + UTF-16 conversion.
                        peer.reply(
                            msg["id"].clone(),
                            json!([{
                                "name": "끝",
                                "kind": 12,
                                "containerName": "mod",
                                "location": {
                                    "uri": open_uri,
                                    "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } }
                                }
                            }]),
                        )
                        .await;
                    }
                    "textDocument/signatureHelp" => {
                        // Label "fn 😀(a: i32)": UTF-16 offsets for "a: i32" are 6..12 -> char offsets 5..11.
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "signatures": [{
                                    "label": "fn 😀(a: i32)",
                                    "parameters": [{ "label": [6, 12] }]
                                }]
                            }),
                        )
                        .await;
                    }
                    "textDocument/prepareRename" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } },
                                "placeholder": "끝"
                            }),
                        )
                        .await;
                    }
                    "textDocument/formatting" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!([{
                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } },
                                "newText": "완료"
                            }]),
                        )
                        .await;
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);

    // "한글😀끝": char col 3 == '끝' (UTF-16 col 4).
    lsp.open(dir.str(), "main.rs", "한글😀끝\n");

    // Wait for unopened CRLF disk diagnostic.
    let diag = loop {
        if let LspEvent::Diagnostics { path, items, .. } = next_event(&events).await
            && path == "other.rs"
        {
            break items;
        }
    };
    assert_eq!(diag.len(), 1);
    assert_eq!(diag[0].range, Range::new(Position::new(0, 3), Position::new(0, 9)));

    // Hover
    let hover = lsp.hover(dir.str(), "main.rs", Position::new(0, 3)).await.unwrap().unwrap();
    assert_eq!(hover.range, Some(Range::new(Position::new(0, 3), Position::new(0, 4))));

    // Completion + resolve round-trip
    let comp = lsp.completion(dir.str(), "main.rs", Position::new(0, 3), None).await.unwrap().unwrap();
    let item = comp.items[0].clone();
    assert_eq!(
        item.text_edit,
        Some(CompletionTextEdit::Edit(TextEdit {
            range: Range::new(Position::new(0, 3), Position::new(0, 4)),
            new_text: "끝내기".into(),
        }))
    );
    let resolved = lsp.resolve_completion(dir.str(), "main.rs", item).await.unwrap().unwrap();
    assert_eq!(
        resolved.additional_text_edits.unwrap()[0].range,
        Range::new(Position::new(0, 3), Position::new(0, 4))
    );

    // Definition pointing into unopened CRLF disk file
    let defs = lsp.definition(dir.str(), "main.rs", Position::new(0, 3)).await.unwrap().unwrap();
    assert_eq!(defs.len(), 1);
    assert_eq!(defs[0].relative_path.as_deref(), Some("other.rs"));
    assert_eq!(defs[0].range, Range::new(Position::new(0, 3), Position::new(0, 9)));

    // Document symbols
    let syms = lsp.document_symbols(dir.str(), "main.rs").await.unwrap().unwrap();
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0].name, "끝");
    assert_eq!(syms[0].detail.as_deref(), Some("mod"));
    assert_eq!(syms[0].kind, SymbolKind::FUNCTION);
    assert_eq!(syms[0].range, Range::new(Position::new(0, 3), Position::new(0, 4)));

    // Signature help parameter label offsets
    let sig = lsp.signature_help(dir.str(), "main.rs", Position::new(0, 3), Some('(')).await.unwrap().unwrap();
    assert_eq!(
        sig.signatures[0].parameters.as_ref().unwrap()[0].label,
        lsp_types::ParameterLabel::LabelOffsets([5, 11])
    );

    // Prepare rename
    let prep = lsp.prepare_rename(dir.str(), "main.rs", Position::new(0, 3)).await.unwrap().unwrap();
    assert_eq!(
        prep,
        PrepareRename::Range {
            range: Range::new(Position::new(0, 3), Position::new(0, 4)),
            placeholder: Some("끝".into()),
        }
    );

    // Formatting
    let edits = lsp.formatting(dir.str(), "main.rs", 4, true).await.unwrap().unwrap();
    assert_eq!(edits[0].range, Range::new(Position::new(0, 3), Position::new(0, 4)));

    lsp.shutdown().await;
}

#[tokio::test]
async fn multiple_servers_merge_diagnostics_and_route_requests_by_capability() {
    let dir = TempDir::new("multi");
    let file_uri = path_to_uri(&dir.path().join("app.rs")).unwrap();

    let spawner = FakeSpawner::new(move |id, _root, _n, mut peer| {
        let file_uri = file_uri.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            // Server "linter" has NO hover, only diagnostics; server "lang" has hover + diagnostics.
            let caps = if id.server == "linter" {
                json!({ "positionEncoding": "utf-32", "textDocumentSync": 1 })
            } else {
                json!({ "positionEncoding": "utf-32", "textDocumentSync": 1, "hoverProvider": true })
            };
            peer.reply(init["id"].clone(), json!({ "capabilities": caps })).await;

            while let Some(msg) = peer.recv().await {
                match msg["method"].as_str().unwrap_or("") {
                    "textDocument/didOpen" => {
                        let diag_msg = if id.server == "linter" { "린트 경고" } else { "타입 오류" };
                        peer.notify(
                            "textDocument/publishDiagnostics",
                            json!({
                                "uri": file_uri,
                                "diagnostics": [{
                                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 2 } },
                                    "severity": 1,
                                    "message": diag_msg
                                }]
                            }),
                        )
                        .await;
                    }
                    "textDocument/hover" => {
                        peer.reply(msg["id"].clone(), json!({ "contents": "from lang server" })).await;
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    let linter = rust_server_status("linter", "ext-lint", true, installed_source("1.0"));
    let lang = rust_server_status("lang", "ext-lang", true, installed_source("1.0"));
    // Put `linter` first: hover must still route to `lang` because `linter` lacks hover!
    lsp.set_servers(vec![linter.clone(), lang.clone()]);
    lsp.open(dir.str(), "app.rs", "fn a() {}\n");

    // Wait until merged diagnostics contain both messages.
    let merged = loop {
        if let LspEvent::Diagnostics { items, .. } = next_event(&events).await
            && items.len() == 2
        {
            break items;
        }
    };
    let msgs: Vec<&str> = merged.iter().map(|d| d.message.as_str()).collect();
    assert!(msgs.contains(&"린트 경고"));
    assert!(msgs.contains(&"타입 오류"));

    // Hover routes to the second server (`lang`).
    let hover = lsp.hover(dir.str(), "app.rs", Position::new(0, 0)).await.unwrap().unwrap();
    assert_eq!(hover.contents, lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String("from lang server".into())));

    // Disabling `linter` via `set_servers` removes its diagnostics while keeping `lang`'s.
    lsp.set_servers(vec![lang]);
    let after = loop {
        if let LspEvent::Diagnostics { items, .. } = next_event(&events).await
            && items.len() == 1
        {
            break items;
        }
    };
    assert_eq!(after[0].message, "타입 오류");

    lsp.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn crash_restarts_three_times_then_fails_and_restart_recovers() {
    let dir = TempDir::new("crash");
    let spawns = Arc::new(AtomicUsize::new(0));
    let spawns_srv = spawns.clone();

    let spawner = FakeSpawner::new(move |_id, _root, count, mut peer| {
        spawns_srv.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({ "capabilities": { "positionEncoding": "utf-32", "textDocumentSync": 1, "hoverProvider": true } }),
            )
            .await;

            if count <= 4 {
                // First 4 runs crash right after receiving `didOpen`, leaving stderr lines.
                while let Some(msg) = peer.recv().await {
                    if msg["method"] == "textDocument/didOpen" {
                        peer.push_stderr(&format!("fatal panic #{count}"));
                        return; // dropping `peer` closes stdout -> crash!
                    }
                }
            } else {
                // 5th run (after manual `restart(folder)`) stays healthy!
                while let Some(msg) = peer.recv().await {
                    match msg["method"].as_str().unwrap_or("") {
                        "textDocument/hover" => {
                            peer.reply(msg["id"].clone(), json!({ "contents": "recovered" })).await;
                        }
                        "shutdown" => {
                            peer.reply(msg["id"].clone(), Value::Null).await;
                            break;
                        }
                        _ => {}
                    }
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "lib.rs", "fn main() {}\n");

    // Advance paused tokio time until Failed arrives (1 initial + 3 restarts = 4 total crashes).
    let failed_msg = loop {
        match tokio::time::timeout(Duration::from_millis(10), events.recv()).await {
            Ok(Some(LspEvent::Status { state: ServerState::Failed(msg), .. })) => break msg,
            Ok(Some(_)) => {}
            Ok(None) => panic!("event stream closed early"),
            Err(_) => tokio::time::advance(Duration::from_millis(100)).await,
        }
    };
    assert_eq!(spawns.load(Ordering::SeqCst), 4);
    assert!(failed_msg.contains("fatal panic #4"), "stderr missing in: {failed_msg}");

    // Manual `restart(folder)` resets crash counter and starts fresh.
    lsp.restart(dir.str());
    wait_for_ready(&events, "ra").await;
    assert_eq!(spawns.load(Ordering::SeqCst), 5);
    let hover = lsp.hover(dir.str(), "lib.rs", Position::new(0, 0)).await.unwrap().unwrap();
    assert_eq!(
        hover.contents,
        lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String("recovered".into()))
    );

    lsp.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn idle_shutdown_triggers_after_timeout_and_reopen_cancels_it() {
    let dir = TempDir::new("idle");
    let shutdown_seen = Arc::new(AtomicUsize::new(0));
    let shutdown_srv = shutdown_seen.clone();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let shutdown_srv = shutdown_srv.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({ "capabilities": { "positionEncoding": "utf-32", "textDocumentSync": 1 } }),
            )
            .await;
            while let Some(msg) = peer.recv().await {
                if msg["method"] == "shutdown" {
                    shutdown_srv.fetch_add(1, Ordering::SeqCst);
                    peer.reply(msg["id"].clone(), Value::Null).await;
                    break;
                }
            }
        });
    });

    let mut cfg = fast_config();
    cfg.idle_timeout = Duration::from_secs(300);

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, cfg);
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "a.rs", "fn a() {}\n");
    wait_for_ready(&events, "ra").await;

    // Close, advance 200s (< 300s), then reopen -> must NOT shut down!
    lsp.close(dir.str(), "a.rs");
    tokio::time::advance(Duration::from_secs(200)).await;
    tokio::task::yield_now().await;
    assert_eq!(shutdown_seen.load(Ordering::SeqCst), 0);

    lsp.open(dir.str(), "b.rs", "fn b() {}\n");
    tokio::time::advance(Duration::from_secs(200)).await;
    tokio::task::yield_now().await;
    assert_eq!(shutdown_seen.load(Ordering::SeqCst), 0);

    // Close last doc and advance full 300s -> must shut down and emit Stopped.
    lsp.close(dir.str(), "b.rs");
    let stopped = loop {
        match tokio::time::timeout(Duration::from_millis(10), events.recv()).await {
            Ok(Some(LspEvent::Status { state: ServerState::Stopped, .. })) => break true,
            Ok(Some(_)) => {}
            Ok(None) => panic!("closed early"),
            Err(_) => tokio::time::advance(Duration::from_secs(60)).await,
        }
    };
    assert!(stopped);
    assert_eq!(shutdown_seen.load(Ordering::SeqCst), 1);

    lsp.shutdown().await;
}

#[tokio::test]
async fn dropping_request_future_sends_cancel_request() {
    let dir = TempDir::new("cancel");
    let (cancel_tx, mut cancel_rx) = mpsc::unbounded_channel::<Value>();
    let (req_arrived_tx, mut req_arrived_rx) = mpsc::unbounded_channel::<i64>();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let cancel_tx = cancel_tx.clone();
        let req_arrived_tx = req_arrived_tx.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({ "capabilities": { "positionEncoding": "utf-32", "textDocumentSync": 1, "hoverProvider": true } }),
            )
            .await;
            while let Some(msg) = peer.recv().await {
                match msg["method"].as_str().unwrap_or("") {
                    "textDocument/hover" => {
                        // Hold the response open so the client drops the future.
                        let _ = req_arrived_tx.send(msg["id"].as_i64().unwrap());
                    }
                    "$/cancelRequest" => {
                        let _ = cancel_tx.send(msg["params"].clone());
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "a.rs", "fn a() {}\n");
    wait_for_ready(&events, "ra").await;

    let hover_fut = lsp.hover(dir.str(), "a.rs", Position::new(0, 0));
    let req_id = tokio::time::timeout(Duration::from_secs(2), req_arrived_rx.recv())
        .await
        .unwrap()
        .unwrap();

    drop(hover_fut);

    let cancelled = tokio::time::timeout(Duration::from_secs(2), cancel_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(cancelled, json!({ "id": req_id }));

    lsp.shutdown().await;
}

#[tokio::test]
async fn set_servers_handles_missing_disabled_updates_and_new_servers() {
    let dir = TempDir::new("set-servers");
    let spawns = Arc::new(AtomicUsize::new(0));
    let spawns_srv = spawns.clone();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        spawns_srv.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({ "capabilities": { "positionEncoding": "utf-32", "textDocumentSync": 1 } }),
            )
            .await;
            while let Some(msg) = peer.recv().await {
                if msg["method"] == "shutdown" {
                    peer.reply(msg["id"].clone(), Value::Null).await;
                    break;
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());

    // Open doc first while no usable server exists (disabled & missing are ignored).
    lsp.set_servers(vec![
        rust_server_status("ra", "ext-rust", false, installed_source("1.0")),
        rust_server_status("ra2", "ext-rust2", true, ServerSource::Missing),
    ]);
    lsp.open(dir.str(), "lib.rs", "fn main() {}\n");
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(spawns.load(Ordering::SeqCst), 0);

    // Enable server -> automatically opens the already-open doc on it!
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    wait_for_ready(&events, "ra").await;
    assert_eq!(spawns.load(Ordering::SeqCst), 1);

    // Change source version -> stops old instance and restarts for the open doc!
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("2.0"))]);
    let mut saw_stopped = false;
    let mut saw_ready = false;
    while !(saw_stopped && saw_ready) {
        if let LspEvent::Status { state, .. } = next_event(&events).await {
            match state {
                ServerState::Stopped => saw_stopped = true,
                ServerState::Ready => saw_ready = true,
                _ => {}
            }
        }
    }
    assert_eq!(spawns.load(Ordering::SeqCst), 2);

    // Removing the server stops it cleanly.
    lsp.set_servers(vec![]);
    loop {
        if let LspEvent::Status { state: ServerState::Stopped, .. } = next_event(&events).await {
            break;
        }
    }

    lsp.shutdown().await;
}

#[tokio::test]
async fn rename_normalisation_changes_document_changes_and_refuses_resource_ops() {
    let dir = TempDir::new("rename");
    let main_uri = path_to_uri(&dir.path().join("main.rs")).unwrap();
    let other_path = dir.path().join("other.rs");
    std::fs::write(&other_path, "한글😀old\n").unwrap();
    let other_uri = path_to_uri(&other_path).unwrap();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let main_uri = main_uri.clone();
        let other_uri = other_uri.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({ "capabilities": { "positionEncoding": "utf-16", "textDocumentSync": 1, "renameProvider": true } }),
            )
            .await;

            while let Some(msg) = peer.recv().await {
                match msg["method"].as_str().unwrap_or("") {
                    "textDocument/rename" => {
                        let new_name = msg["params"]["newName"].as_str().unwrap();
                        match new_name {
                            "via_changes" => {
                                peer.reply(
                                    msg["id"].clone(),
                                    json!({
                                        "changes": {
                                            main_uri.as_str(): [{
                                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 7 } },
                                                "newText": "via_changes"
                                            }],
                                            other_uri.as_str(): [{
                                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 7 } },
                                                "newText": "via_changes"
                                            }]
                                        }
                                    }),
                                )
                                .await;
                            }
                            "via_doc_changes" => {
                                peer.reply(
                                    msg["id"].clone(),
                                    json!({
                                        "documentChanges": [{
                                            "textDocument": { "uri": main_uri, "version": 1 },
                                            "edits": [{
                                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 7 } },
                                                "newText": "via_doc_changes",
                                                "annotationId": "a1"
                                            }]
                                        }]
                                    }),
                                )
                                .await;
                            }
                            "with_resource_op" => {
                                peer.reply(
                                    msg["id"].clone(),
                                    json!({
                                        "documentChanges": [{
                                            "kind": "rename",
                                            "oldUri": main_uri,
                                            "newUri": other_uri
                                        }]
                                    }),
                                )
                                .await;
                            }
                            _ => {}
                        }
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "main.rs", "한글😀old\n");
    wait_for_ready(&events, "ra").await;

    // 1. Plain `changes` map (UTF-16 4..7 -> char 3..6 for both open and unopened file).
    let edits1 = lsp
        .rename(dir.str(), "main.rs", Position::new(0, 3), "via_changes")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edits1.len(), 2);
    for fe in &edits1 {
        assert_eq!(fe.edits[0].range, Range::new(Position::new(0, 3), Position::new(0, 6)));
        assert_eq!(fe.edits[0].new_text, "via_changes");
    }

    // 2. `documentChanges` with `AnnotatedTextEdit`.
    let edits2 = lsp
        .rename(dir.str(), "main.rs", Position::new(0, 3), "via_doc_changes")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(edits2.len(), 1);
    assert_eq!(edits2[0].relative_path.as_deref(), Some("main.rs"));
    assert_eq!(edits2[0].edits[0].range, Range::new(Position::new(0, 3), Position::new(0, 6)));

    // 3. Resource operation rejected with clear Korean error.
    let err = lsp
        .rename(dir.str(), "main.rs", Position::new(0, 3), "with_resource_op")
        .await
        .unwrap_err();
    assert!(err.contains("지원하지 않아요"), "unexpected error: {err}");

    lsp.shutdown().await;
}

#[tokio::test]
async fn pull_diagnostics_populates_on_open_and_clears_on_close() {
    let dir = TempDir::new("pull-diag");

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({
                    "capabilities": {
                        "positionEncoding": "utf-32",
                        "textDocumentSync": 1,
                        "diagnosticProvider": {
                            "identifier": "my-linter",
                            "interFileDependencies": false,
                            "workspaceDiagnostics": false
                        }
                    }
                }),
            )
            .await;

            while let Some(msg) = peer.recv().await {
                match msg["method"].as_str().unwrap_or("") {
                    "textDocument/diagnostic" => {
                        assert_eq!(msg["params"]["identifier"], "my-linter");
                        peer.reply(
                            msg["id"].clone(),
                            json!({
                                "kind": "full",
                                "resultId": "r1",
                                "items": [{
                                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 2 } },
                                    "severity": 2,
                                    "message": "풀 진단 메시지"
                                }]
                            }),
                        )
                        .await;
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("pull", "ext-pull", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "lib.rs", "fn main() {}\n");

    let items = loop {
        if let LspEvent::Diagnostics { path, items, .. } = next_event(&events).await
            && path == "lib.rs"
            && !items.is_empty()
        {
            break items;
        }
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].message, "풀 진단 메시지");
    assert_eq!(items[0].severity, Some(DiagnosticSeverity::WARNING));

    lsp.close(dir.str(), "lib.rs");
    let cleared = loop {
        if let LspEvent::Diagnostics { path, items, .. } = next_event(&events).await
            && path == "lib.rs"
            && items.is_empty()
        {
            break items;
        }
    };
    assert!(cleared.is_empty());

    lsp.shutdown().await;
}

#[test]
fn root_resolution_prefers_topmost_cargo_workspace_inside_folder() {
    let dir = TempDir::new("roots");
    let ws = dir.path();
    let sub_crate = ws.join("crates/member/src");
    std::fs::create_dir_all(&sub_crate).unwrap();
    std::fs::write(ws.join("Cargo.toml"), "[workspace]\nmembers = [\"crates/member\"]\n").unwrap();
    std::fs::write(ws.join("crates/member/Cargo.toml"), "[package]\nname = \"member\"\n").unwrap();
    let file = sub_crate.join("lib.rs");
    std::fs::write(&file, "").unwrap();

    // Topmost Cargo.toml with `[workspace]` wins over nearest `crates/member/Cargo.toml`.
    assert_eq!(resolve_root(ws, &file, &["Cargo.toml".into()]), ws);

    // Non-Cargo marker picks nearest ancestor.
    std::fs::write(ws.join("package.json"), "{}").unwrap();
    std::fs::write(ws.join("crates/member/package.json"), "{}").unwrap();
    assert_eq!(resolve_root(ws, &file, &["package.json".into()]), ws.join("crates/member"));

    // Fallback when no marker exists: workspace folder itself.
    assert_eq!(resolve_root(ws, &file, &["go.mod".into()]), ws);
}

#[test]
fn root_resolution_prefers_outermost_java_project_marker_inside_folder() {
    let markers: Vec<String> = [
        "settings.gradle",
        "settings.gradle.kts",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "mvnw",
        "gradlew",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    // Multi-module Maven: outermost pom.xml wins over submodule pom.xml.
    let dir = TempDir::new("roots-maven");
    let ws = dir.path();
    let sub_src = ws.join("module-a/src/main/java");
    std::fs::create_dir_all(&sub_src).unwrap();
    std::fs::write(ws.join("pom.xml"), "<project/>").unwrap();
    std::fs::write(ws.join("module-a/pom.xml"), "<project/>").unwrap();
    let java_file = sub_src.join("App.java");
    std::fs::write(&java_file, "").unwrap();
    assert_eq!(resolve_root(ws, &java_file, &markers), ws);

    // Multi-project Gradle: outermost settings.gradle.kts wins over subproject build.gradle.kts.
    let dir = TempDir::new("roots-gradle");
    let ws = dir.path();
    let sub_src = ws.join("app/src/main/java");
    std::fs::create_dir_all(&sub_src).unwrap();
    std::fs::write(ws.join("settings.gradle.kts"), "").unwrap();
    std::fs::write(ws.join("app/build.gradle.kts"), "").unwrap();
    let java_file = sub_src.join("Main.java");
    std::fs::write(&java_file, "").unwrap();
    assert_eq!(resolve_root(ws, &java_file, &markers), ws);

    // Monorepo with nested multi-module Maven: outermost pom.xml inside workspace folder wins.
    let dir = TempDir::new("roots-monorepo");
    let ws = dir.path();
    let sub_src = ws.join("backend/service/src/main/java");
    std::fs::create_dir_all(&sub_src).unwrap();
    std::fs::write(ws.join("backend/pom.xml"), "<project/>").unwrap();
    std::fs::write(ws.join("backend/service/pom.xml"), "<project/>").unwrap();
    let java_file = sub_src.join("Svc.java");
    std::fs::write(&java_file, "").unwrap();
    assert_eq!(resolve_root(ws, &java_file, &markers), ws.join("backend"));
}

#[tokio::test]
async fn launch_missing_fails_immediately_without_retrying() {
    let dir = TempDir::new("launch-err");
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = attempts.clone();

    struct MissingSpawner(Arc<AtomicUsize>);
    impl Spawner for MissingSpawner {
        fn spawn(&self, _server: ServerId, _root: PathBuf, _spec: ServerSpec) -> SpawnFuture {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Err(SpawnError::Launch("언어 서버가 설치되어 있지 않아요.".into())) })
        }
    }

    let (lsp, events) =
        LspBackend::start_with(&tokio::runtime::Handle::current(), Arc::new(MissingSpawner(attempts_srv)), fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "lib.rs", "fn main() {}\n");

    let msg = loop {
        if let LspEvent::Status { state: ServerState::Failed(msg), .. } = next_event(&events).await {
            break msg;
        }
    };
    assert!(msg.contains("설치되어 있지 않아요"));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    lsp.shutdown().await;
}

#[tokio::test]
async fn workspace_symbols_references_and_rpc_error_reporting() {
    let dir = TempDir::new("ws-sym-err");
    let main_uri = path_to_uri(&dir.path().join("main.rs")).unwrap();

    let spawner = FakeSpawner::new(move |_id, _root, _n, mut peer| {
        let main_uri = main_uri.clone();
        tokio::spawn(async move {
            let init = peer.recv().await.unwrap();
            peer.reply(
                init["id"].clone(),
                json!({
                    "capabilities": {
                        "positionEncoding": "utf-16",
                        "textDocumentSync": 1,
                        "hoverProvider": true,
                        "referencesProvider": true,
                        "workspaceSymbolProvider": true
                    }
                }),
            )
            .await;

            while let Some(msg) = peer.recv().await {
                match msg["method"].as_str().unwrap_or("") {
                    "textDocument/references" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!([{
                                "uri": main_uri,
                                "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } }
                            }]),
                        )
                        .await;
                    }
                    "workspace/symbol" => {
                        peer.reply(
                            msg["id"].clone(),
                            json!([{
                                "name": "끝",
                                "kind": 12,
                                "location": {
                                    "uri": main_uri,
                                    "range": { "start": { "line": 0, "character": 4 }, "end": { "line": 0, "character": 5 } }
                                }
                            }]),
                        )
                        .await;
                    }
                    "textDocument/hover" => {
                        peer.reply_error(msg["id"].clone(), -32603, "internal boom").await;
                    }
                    "shutdown" => {
                        peer.reply(msg["id"].clone(), Value::Null).await;
                        break;
                    }
                    _ => {}
                }
            }
        });
    });

    let (lsp, events) = LspBackend::start_with(&tokio::runtime::Handle::current(), spawner, fast_config());
    lsp.set_servers(vec![rust_server_status("ra", "ext-rust", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "main.rs", "한글😀끝\n");
    wait_for_ready(&events, "ra").await;

    let refs = lsp
        .references(dir.str(), "main.rs", Position::new(0, 3), true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(refs.len(), 1);
    assert_eq!(refs[0].relative_path.as_deref(), Some("main.rs"));
    assert_eq!(refs[0].range, Range::new(Position::new(0, 3), Position::new(0, 4)));

    let ws_syms = lsp.workspace_symbols(dir.str(), "끝").await.unwrap().unwrap();
    assert_eq!(ws_syms.len(), 1);
    assert_eq!(ws_syms[0].name, "끝");
    assert_eq!(ws_syms[0].relative_path.as_deref(), Some("main.rs"));
    assert_eq!(ws_syms[0].range, Some(Range::new(Position::new(0, 3), Position::new(0, 4))));

    let err = lsp.hover(dir.str(), "main.rs", Position::new(0, 3)).await.unwrap_err();
    assert!(err.contains("internal boom") && err.contains("오류가 발생했어요"), "unexpected err: {err}");

    lsp.shutdown().await;
}

/// Optional real-process smoke test using `/bin/sh` + `python3` (only when `python3` is installed)
/// to verify real stdio framing, `clean_command`, process group, and clean shutdown.
#[cfg(unix)]
#[tokio::test]
async fn real_child_process_handshake_and_clean_tree_shutdown() {
    let has_python = std::process::Command::new("python3")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !has_python {
        return;
    }

    let dir = TempDir::new("real-proc");
    let child_pid_file = dir.path().join("child.pid");
    let script = dir.path().join("fake_lsp.py");
    std::fs::write(
        &script,
        format!(
            r#"import json, subprocess, sys
# Spawn a stubborn child process to verify process-group cleanup on shutdown.
p = subprocess.Popen(["sleep", "60"])
with open({pid_path:?}, "w") as f:
    f.write(str(p.pid))

def read_msg():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        if line.lower().startswith(b"content-length:"):
            length = int(line.split(b":", 1)[1].strip())
    return json.loads(sys.stdin.buffer.read(length))

def send_msg(obj):
    data = json.dumps(obj).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {{len(data)}}\r\n\r\n".encode("ascii") + data)
    sys.stdout.buffer.flush()

while True:
    msg = read_msg()
    if msg is None:
        break
    method = msg.get("method")
    if method == "initialize":
        send_msg({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"capabilities": {{"positionEncoding": "utf-32", "textDocumentSync": 1, "hoverProvider": True}}}}}})
    elif method == "textDocument/hover":
        send_msg({{"jsonrpc": "2.0", "id": msg["id"], "result": {{"contents": "real python lsp"}}}})
    elif method == "shutdown":
        # Intentionally hang instead of replying so Baton's shutdown kill-tree path is exercised!
        import time
        time.sleep(30)
"#,
            pid_path = child_pid_file.to_string_lossy()
        ),
    )
    .unwrap();

    struct PythonSpawner(PathBuf);
    impl Spawner for PythonSpawner {
        fn spawn(&self, _server: ServerId, root: PathBuf, _spec: ServerSpec) -> SpawnFuture {
            let script = self.0.clone();
            Box::pin(async move {
                let launch = baton_core::lang_servers::Launch {
                    program: PathBuf::from("python3"),
                    args: vec![script.into_os_string()],
                    env: vec![],
                };
                Transport::spawn_process(&launch, &root)
                    .map_err(|e| SpawnError::Process(format!("spawn failed: {e}")))
            })
        }
    }

    let mut cfg = fast_config();
    cfg.shutdown_timeout = Duration::from_millis(400);
    let (lsp, events) =
        LspBackend::start_with(&tokio::runtime::Handle::current(), Arc::new(PythonSpawner(script)), cfg);
    lsp.set_servers(vec![rust_server_status("py", "ext-py", true, installed_source("1.0"))]);
    lsp.open(dir.str(), "a.rs", "fn main() {}\n");
    wait_for_ready(&events, "py").await;

    let hover = lsp.hover(dir.str(), "a.rs", Position::new(0, 0)).await.unwrap().unwrap();
    assert_eq!(
        hover.contents,
        lsp_types::HoverContents::Scalar(lsp_types::MarkedString::String("real python lsp".into()))
    );

    let sub_pid = std::fs::read_to_string(&child_pid_file).unwrap().trim().to_owned();
    assert!(!sub_pid.is_empty());

    // Shutdown must kill both python and its stubborn `sleep 60` descendant!
    lsp.shutdown().await;

    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &sub_pid])
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while alive() {
        assert!(std::time::Instant::now() < deadline, "descendant pid {sub_pid} survived shutdown");
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn snippets_become_plain_text() {
    for (snippet, plain) in [
        ("plain", "plain"),
        ("add($0)", "add()"),
        ("${1:a}: ${2:b${3:c}}$0", "a: bc"),
        ("\"key\": ${1}", "\"key\": "),
        ("${1|한글,no|}!", "한글!"),
        ("\\$HOME \\} $TM_FILENAME${VAR:x}${1/a/b/}", "$HOME } x"),
        ("a { b }", "a { b }"),
        ("${1:open", "open"),
    ] {
        assert_eq!(super::text::plain_snippet(snippet), plain, "{snippet}");
    }
}
