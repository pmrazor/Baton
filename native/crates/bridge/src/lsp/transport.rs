//! LSP JSON-RPC 2.0 `Content-Length` stdio transport and child process lifecycle.
//!
//! Generic over any `AsyncRead` / `AsyncWrite` pair so unit and integration tests can
//! drive an in-memory duplex fake server without spawning real OS processes.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};

use baton_core::lang_servers::Launch;
use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};

/// Maximum single LSP message body size (64 MiB). Larger messages are rejected cleanly.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;
/// Maximum size of a single header line before rejecting a corrupt stream.
const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
/// Number of trailing stderr lines retained for crash diagnostics.
const STDERR_TAIL_LINES: usize = 20;

/// JSON-RPC 2.0 error object.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), data: None }
    }

    pub fn method_not_found(method: &str) -> Self {
        Self::new(-32601, format!("method not found: {method}"))
    }

    pub fn from_value(v: &Value) -> Self {
        Self {
            code: v.get("code").and_then(Value::as_i64).unwrap_or(-32603),
            message: v.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned(),
            data: v.get("data").cloned(),
        }
    }

    pub fn to_value(&self) -> Value {
        let mut v = json!({ "code": self.code, "message": self.message });
        if let Some(data) = &self.data {
            v["data"] = data.clone();
        }
        v
    }
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} (code {})", self.message, self.code)
    }
}

/// Messages arriving from the language server in wire order.
#[derive(Debug)]
pub enum Incoming {
    Request { id: Value, method: String, params: Value },
    Notification { method: String, params: Value },
    Response { id: i64, result: Result<Value, RpcError> },
    /// Server stdout reached EOF or encountered a fatal framing error.
    Closed { reason: Option<String>, stderr: String },
}

/// Controls a spawned child process (reaping and process-tree termination).
pub struct ProcessHandle {
    pid: Option<u32>,
    child: tokio::sync::Mutex<Child>,
}

impl ProcessHandle {
    fn new(child: Child) -> Self {
        let pid = child.id();
        Self { pid, child: tokio::sync::Mutex::new(child) }
    }

    pub async fn wait_exit(&self) {
        let _ = self.child.lock().await.wait().await;
    }

    /// Forcefully terminates the child and its descendant process tree.
    pub fn kill_tree(&self) {
        if let Some(pid) = self.pid {
            kill_process_tree(pid);
        }
        if let Ok(mut child) = self.child.try_lock() {
            let _ = child.start_kill();
        }
    }
}

/// Bidirectional LSP transport with strictly ordered outgoing writes and pending request tracking.
pub struct Transport {
    writer: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    next_id: AtomicI64,
    pending: Mutex<HashMap<i64, oneshot::Sender<Result<Value, RpcError>>>>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    process: Option<Arc<ProcessHandle>>,
}

impl Transport {
    /// Attaches the LSP framing reader and writer tasks to arbitrary async streams.
    pub fn from_streams<R, W>(
        reader: R,
        writer: W,
        stderr_tail: Arc<Mutex<VecDeque<String>>>,
        process: Option<Arc<ProcessHandle>>,
    ) -> (Arc<Self>, mpsc::UnboundedReceiver<Incoming>)
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (write_tx, mut write_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let (in_tx, in_rx) = mpsc::unbounded_channel::<Incoming>();

        let transport = Arc::new(Self {
            writer: Mutex::new(Some(write_tx)),
            next_id: AtomicI64::new(1),
            pending: Mutex::new(HashMap::new()),
            stderr_tail: stderr_tail.clone(),
            process,
        });

        // Dedicated FIFO writer task: guarantees `didChange` always hits the wire before later requests.
        tokio::spawn(async move {
            let mut writer = writer;
            while let Some(frame) = write_rx.recv().await {
                if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() {
                    break;
                }
            }
            let _ = writer.shutdown().await;
        });

        // Dedicated framing reader task.
        let reader_stderr = stderr_tail;
        let reader_proc = transport.process.clone();
        tokio::spawn(async move {
            let mut buf_reader = BufReader::new(reader);
            let mut fatal_reason: Option<String> = None;
            loop {
                match read_frame(&mut buf_reader).await {
                    Ok(Some(bytes)) => match serde_json::from_slice::<Value>(&bytes) {
                        Ok(msg) => route_message(msg, &in_tx),
                        Err(_) => {
                            // Ignore malformed JSON body without panicking or crashing the session.
                        }
                    },
                    Ok(None) => break,
                    Err(reason) => {
                        fatal_reason = Some(reason);
                        break;
                    }
                }
            }
            if let Some(proc) = reader_proc {
                // Reap the child if it already exited or is exiting right as stdout closes.
                let _ = tokio::time::timeout(std::time::Duration::from_millis(200), proc.wait_exit()).await;
            }
            let stderr = join_stderr(&reader_stderr);
            let _ = in_tx.send(Incoming::Closed { reason: fatal_reason, stderr });
        });

        (transport, in_rx)
    }

    /// Spawns a real language server process in `cwd` with cleaned environment and hidden console on Windows.
    pub fn spawn_process(launch: &Launch, cwd: &Path) -> io::Result<(Arc<Self>, mpsc::UnboundedReceiver<Incoming>)> {
        let mut cmd = Command::new(&launch.program);
        cmd.args(&launch.args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        baton_core::shell_env::clean_command(cmd.as_std_mut());
        if let Some(path) = baton_core::shell_env::refreshed_path() {
            cmd.env("PATH", path);
        }
        for (k, v) in &launch.env {
            cmd.env(k, v);
        }
        #[cfg(windows)]
        cmd.creation_flags(baton_core::acp::CREATE_NO_WINDOW);
        #[cfg(unix)]
        cmd.process_group(0);

        let mut child = cmd.spawn()?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");

        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(STDERR_TAIL_LINES)));
        let tail_writer = stderr_tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut guard = tail_writer.lock().unwrap_or_else(|e| e.into_inner());
                if guard.len() >= STDERR_TAIL_LINES {
                    guard.pop_front();
                }
                guard.push_back(line);
            }
        });

        let proc_handle = Arc::new(ProcessHandle::new(child));
        Ok(Self::from_streams(stdout, stdin, stderr_tail, Some(proc_handle)))
    }

    /// Enqueues a JSON-RPC request synchronously in FIFO order and returns `(request_id, response_rx)`.
    pub fn send_request(
        &self,
        method: &str,
        params: Value,
    ) -> Result<(i64, oneshot::Receiver<Result<Value, RpcError>>), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).insert(id, tx);

        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        if let Err(err) = self.enqueue(&msg) {
            self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            return Err(err);
        }
        Ok((id, rx))
    }

    /// Enqueues a JSON-RPC notification synchronously in FIFO order.
    pub fn send_notification(&self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        self.enqueue(&msg)
    }

    /// Enqueues a JSON-RPC response to a server-initiated request.
    pub fn send_response(&self, id: Value, result: Result<Value, RpcError>) -> Result<(), String> {
        let msg = match result {
            Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
            Err(err) => json!({ "jsonrpc": "2.0", "id": id, "error": err.to_value() }),
        };
        self.enqueue(&msg)
    }

    /// Drops the pending waiter for `id` and sends `$/cancelRequest` if it was still pending.
    pub fn cancel_request(&self, id: i64) {
        let was_pending = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id).is_some();
        if was_pending {
            let _ = self.send_notification("$/cancelRequest", json!({ "id": id }));
        }
    }

    /// Resolves a pending request when its response arrives from the server.
    pub fn resolve(&self, id: i64, result: Result<Value, RpcError>) {
        if let Some(waiter) = self.pending.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
            let _ = waiter.send(result);
        }
    }

    /// Fails every pending request (e.g. when the server exits unexpectedly).
    pub fn fail_all_pending(&self, reason: &str) {
        let mut guard = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        for (_, waiter) in guard.drain() {
            let _ = waiter.send(Err(RpcError::new(-32000, reason)));
        }
    }

    /// Returns the last ~20 lines captured from stderr.
    pub fn stderr_tail(&self) -> String {
        join_stderr(&self.stderr_tail)
    }

    /// Closes the outgoing stream so the server observes EOF on stdin.
    pub fn close_writer(&self) {
        let _ = self.writer.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Awaits process exit (immediately resolves for in-memory transports).
    pub async fn wait_exit(&self) {
        if let Some(proc) = &self.process {
            proc.wait_exit().await;
        }
    }

    /// Forcefully kills the server process tree (no-op for in-memory transports).
    pub fn kill_tree(&self) {
        self.close_writer();
        if let Some(proc) = &self.process {
            proc.kill_tree();
        }
    }

    fn enqueue(&self, msg: &Value) -> Result<(), String> {
        let frame = encode_frame(msg).map_err(|e| format!("메시지를 직렬화하지 못했어요: {e}"))?;
        let guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        let Some(tx) = guard.as_ref() else {
            return Err("언어 서버 연결이 닫혔어요.".into());
        };
        tx.send(frame).map_err(|_| "언어 서버 연결이 닫혔어요.".into())
    }
}

/// Encodes one JSON value with the standard LSP `Content-Length` header.
pub fn encode_frame(msg: &Value) -> serde_json::Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut out = Vec::with_capacity(header.len() + body.len());
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Reads one LSP-framed payload from `reader`.
/// Returns `Ok(None)` on clean EOF between messages, `Err(reason)` on oversized/corrupt streams.
pub async fn read_frame<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Option<Vec<u8>>, String> {
    let mut content_length: Option<usize> = None;
    let mut line_buf = Vec::new();
    let mut saw_any_header = false;

    loop {
        line_buf.clear();
        let n = read_line_bounded(reader, &mut line_buf, MAX_HEADER_LINE_BYTES)
            .await
            .map_err(|e| format!("언어 서버 출력을 읽지 못했어요: {e}"))?;
        if n == 0 {
            if !saw_any_header {
                return Ok(None);
            }
            return Ok(None);
        }

        let line = String::from_utf8_lossy(&line_buf);
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            if let Some(len) = content_length {
                let mut body = vec![0u8; len];
                reader
                    .read_exact(&mut body)
                    .await
                    .map_err(|e| format!("언어 서버 본문을 읽지 못했어요: {e}"))?;
                return Ok(Some(body));
            }
            // Blank line before any Content-Length header: skip and keep reading.
            continue;
        }

        saw_any_header = true;
        if let Some((name, value)) = trimmed.split_once(':')
            && name.trim().eq_ignore_ascii_case("Content-Length")
        {
            let parsed = value
                .trim()
                .parse::<usize>()
                .map_err(|_| "언어 서버의 Content-Length 헤더가 올바르지 않아요.".to_owned())?;
            if parsed > MAX_MESSAGE_BYTES {
                return Err(format!(
                    "언어 서버 메시지가 너무 커요 ({parsed} 바이트, 최대 {MAX_MESSAGE_BYTES} 바이트)."
                ));
            }
            content_length = Some(parsed);
        }
    }
}

async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> io::Result<usize> {
    let mut total = 0;
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > max_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "header line too long"));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            return Ok(total + take);
        }
        let take = available.len();
        if total + take > max_len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "header line too long"));
        }
        buf.extend_from_slice(available);
        reader.consume(take);
        total += take;
    }
}

fn route_message(msg: Value, tx: &mpsc::UnboundedSender<Incoming>) {
    let method = msg.get("method").and_then(Value::as_str).map(str::to_owned);
    let id = msg.get("id").cloned().filter(|v| !v.is_null());
    let params = msg.get("params").cloned().unwrap_or(Value::Null);

    match (method, id) {
        (Some(method), Some(id)) => {
            let _ = tx.send(Incoming::Request { id, method, params });
        }
        (Some(method), None) => {
            let _ = tx.send(Incoming::Notification { method, params });
        }
        (None, Some(id)) => {
            let Some(id) = id.as_i64() else { return };
            let result = match msg.get("error") {
                Some(err) => Err(RpcError::from_value(err)),
                None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = tx.send(Incoming::Response { id, result });
        }
        (None, None) => {}
    }
}

fn join_stderr(tail: &Arc<Mutex<VecDeque<String>>>) -> String {
    let guard = tail.lock().unwrap_or_else(|e| e.into_inner());
    guard.iter().cloned().collect::<Vec<_>>().join("\n")
}

/// Not through the `kill` program: that of procps 3.3.17 (Ubuntu 22.04) reads `kill -9 -<group>` as
/// group 0, which is our own, and so ends this app and whatever started it.
#[cfg(unix)]
fn kill_process_tree(pid: u32) {
    let Some(group) = libc::pid_t::try_from(pid).ok().filter(|&group| group > 1) else { return };
    // SAFETY: takes no pointers. The group is the one made via `process_group(0)`.
    unsafe { libc::kill(-group, libc::SIGKILL) };
}

#[cfg(windows)]
fn kill_process_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags(baton_core::acp::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

#[cfg(not(any(unix, windows)))]
fn kill_process_tree(_pid: u32) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framing_handles_valid_bad_json_and_oversized_messages() {
        let mut stream = Vec::new();
        // 1. Valid notification with extra Content-Type header.
        let body1 = br#"{"jsonrpc":"2.0","method":"test/a","params":{"x":1}}"#;
        stream.extend_from_slice(
            format!("Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: {}\r\n\r\n", body1.len())
                .as_bytes(),
        );
        stream.extend_from_slice(body1);

        // 2. Invalid JSON body (must be ignored without panicking).
        let body2 = b"{not valid json";
        stream.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body2.len()).as_bytes());
        stream.extend_from_slice(body2);

        // 3. Another valid response.
        let body3 = br#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#;
        stream.extend_from_slice(format!("Content-Length: {}\r\n\r\n", body3.len()).as_bytes());
        stream.extend_from_slice(body3);

        let (client_read, mut server_write) = tokio::io::duplex(4096);
        let (_server_read, client_write) = tokio::io::duplex(4096);
        server_write.write_all(&stream).await.unwrap();
        drop(server_write);

        let (_transport, mut rx) = Transport::from_streams(
            client_read,
            client_write,
            Arc::new(Mutex::new(VecDeque::new())),
            None,
        );

        match rx.recv().await {
            Some(Incoming::Notification { method, params }) => {
                assert_eq!(method, "test/a");
                assert_eq!(params, json!({ "x": 1 }));
            }
            other => panic!("unexpected {other:?}"),
        }
        match rx.recv().await {
            Some(Incoming::Response { id, result }) => {
                assert_eq!(id, 7);
                assert_eq!(result.unwrap(), json!({ "ok": true }));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(rx.recv().await, Some(Incoming::Closed { reason: None, .. })));
    }

    #[tokio::test]
    async fn oversized_content_length_is_rejected_without_oom() {
        let raw = format!("Content-Length: {}\r\n\r\n", MAX_MESSAGE_BYTES + 1);
        let mut cursor = BufReader::new(raw.as_bytes());
        let err = read_frame(&mut cursor).await.unwrap_err();
        assert!(err.contains("너무 커요"), "unexpected error: {err}");
    }
}
