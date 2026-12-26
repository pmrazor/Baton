//! Extensions with code: starts the helper process when it is needed and passes messages on.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use baton_core::{Core, extensions};
use baton_ext::manifest::Contributions;
use baton_ext::protocol::{Call, Folder, Level, MAX_LINE, ToApp, ToHost};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::SHUTDOWN_MESSAGE;
use crate::ext_storage::StorageManager;

const START_TIMEOUT: Duration = Duration::from_secs(10);
/// For a page. A command may wait for a dialog the user hasn't answered yet, so it gets longer.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(600);

const START_TIMEOUT_ERROR: &str = "확장이 시작되지 않아요.";
const CALL_TIMEOUT_ERROR: &str = "확장이 응답하지 않아요.";
const PROCESS_DIED_ERROR: &str = "확장 실행기가 종료됐어요.";
const NOT_RUNNING_ERROR: &str = "확장이 실행 중이 아니에요.";
const STOPPED_ERROR: &str = "확장이 중지됐어요.";

const ALLOWED_WINDOW_METHODS: &[&str] = &[
    "views.refresh",
    "views.open",
    "ui.toast",
    "ui.confirm",
    "ui.input",
    "editor.open",
];

const STORAGE_METHODS: &[&str] = &[
    "storage.get",
    "storage.set",
    "storage.delete",
    "storage.keys",
];

/// What an extension did, for the window.
#[derive(Clone, Debug, PartialEq)]
pub enum ExtEvent {
    Started { ext: String },
    /// Its script failed, was stopped by a limit, or the helper process ended.
    Stopped { ext: String, error: String },
    /// Something only the window can do; answer with [`ExtBackend::reply`]. `storage.*` never comes here.
    Request { id: u64, ext: String, method: String, params: Value },
    Log { ext: String, level: Level, text: String },
}

/// Commands to the helper process; cheap to clone.
#[derive(Clone)]
pub struct ExtBackend {
    core: Core,
    handle: tokio::runtime::Handle,
    cmd_tx: mpsc::UnboundedSender<Cmd>,
    /// How often each extension was stopped: one stopped while its script is still being read must not start.
    stops: Arc<Mutex<HashMap<String, u64>>>,
}

/// The events, in order; `None` once the backend has shut down.
#[derive(Clone)]
pub struct ExtReceiver {
    rx: async_channel::Receiver<ExtEvent>,
}

impl ExtReceiver {
    pub async fn recv(&self) -> Option<ExtEvent> {
        self.rx.recv().await.ok()
    }
}

impl ExtBackend {
    pub(crate) fn start_manager(core: Core, handle: &tokio::runtime::Handle) -> (Self, ExtReceiver) {
        Self::start_manager_with_launcher(core, handle, HostLauncher::CurrentExe)
    }

    #[cfg(test)]
    pub(crate) fn start_manager_with_host(
        core: Core,
        handle: &tokio::runtime::Handle,
        program: PathBuf,
        args: Vec<String>,
    ) -> (Self, ExtReceiver) {
        Self::start_manager_with_launcher(core, handle, HostLauncher::Custom { program, args })
    }

    fn start_manager_with_launcher(
        core: Core,
        handle: &tokio::runtime::Handle,
        launcher: HostLauncher,
    ) -> (Self, ExtReceiver) {
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (events_tx, events_rx) = async_channel::unbounded();
        let mgr_core = core.clone();
        handle.spawn(run_manager(mgr_core, launcher, cmd_rx, events_tx));
        (
            Self { core, handle: handle.clone(), cmd_tx, stops: Arc::default() },
            ExtReceiver { rx: events_rx },
        )
    }

    /// Reads the script `main` of the installed extension and runs it; restarts one that runs.
    /// `folder`: the open folder's path, of which the script only gets the name.
    pub fn start(&self, ext: String, main: String, folder: Option<String>) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let core = self.core.clone();
        let cmd_tx = self.cmd_tx.clone();
        let stops = self.stops.clone();
        let stop_count = move |ext: &str| stops.lock().unwrap_or_else(|e| e.into_inner()).get(ext).copied();
        let before = stop_count(&ext);
        let (tx, rx) = async_channel::bounded(1);
        self.handle.spawn(async move {
            let outcome = async {
                let script = load_verified_script(&core, &ext, &main).await?;
                if stop_count(&ext) != before {
                    return Err(STOPPED_ERROR.to_owned());
                }
                let (reply_tx, reply_rx) = oneshot::channel();
                cmd_tx
                    .send(Cmd::Start { ext, script, folder, reply: reply_tx })
                    .map_err(|_| SHUTDOWN_MESSAGE.to_owned())?;
                reply_rx.await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.to_owned()))
            }
            .await;
            let _ = tx.try_send(outcome);
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.to_owned())) }
    }

    pub fn stop(&self, ext: &str) {
        *self.stops.lock().unwrap_or_else(|e| e.into_inner()).entry(ext.to_owned()).or_default() += 1;
        let _ = self.cmd_tx.send(Cmd::Stop { ext: ext.to_owned() });
    }

    /// Tells every running extension that another folder is open.
    pub fn set_folder(&self, folder: Option<String>) {
        let _ = self.cmd_tx.send(Cmd::SetFolder { folder });
    }

    /// Asks a running extension; fails when it takes too long or stops meanwhile.
    pub fn call(&self, ext: &str, call: Call) -> impl Future<Output = Result<Value, String>> + Send + 'static {
        let cmd_tx = self.cmd_tx.clone();
        let ext = ext.to_owned();
        let (tx, rx) = async_channel::bounded(1);
        self.handle.spawn(async move {
            let outcome = async {
                let (reply_tx, reply_rx) = oneshot::channel();
                cmd_tx
                    .send(Cmd::Call { ext, call, reply: reply_tx })
                    .map_err(|_| SHUTDOWN_MESSAGE.to_owned())?;
                reply_rx.await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.to_owned()))
            }
            .await;
            let _ = tx.try_send(outcome);
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.to_owned())) }
    }

    pub fn reply(&self, id: u64, result: Result<Value, String>) {
        let _ = self.cmd_tx.send(Cmd::Reply { id, result });
    }

    pub(crate) async fn shutdown(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(Cmd::Shutdown { done: tx }).is_ok() {
            let _ = rx.await;
        }
    }

    #[cfg(test)]
    pub(crate) async fn kill_host_for_test(&self) {
        let (tx, rx) = oneshot::channel();
        if self.cmd_tx.send(Cmd::KillProcess { done: tx }).is_ok() {
            let _ = rx.await;
        }
    }
}

async fn load_verified_script(core: &Core, ext: &str, main: &str) -> Result<String, String> {
    let installed = extensions::ext_list_installed(core).await.map_err(|e| e.message)?;
    let Some(entry) = installed.into_iter().find(|item| item.manifest.id == ext) else {
        return Err("설치된 확장을 찾을 수 없어요.".into());
    };
    if !entry.enabled {
        return Err("비활성화된 확장은 실행할 수 없어요.".into());
    }
    let Some(contrib) = Contributions::read(&entry.manifest.contributes)? else {
        return Err("실행할 코드가 없는 확장이에요.".into());
    };
    if contrib.code.main != main {
        return Err("확장의 시작 파일이 매니페스트와 달라요.".into());
    }
    extensions::ext_read_file(core, ext.to_owned(), main.to_owned())
        .await
        .map_err(|e| e.message)
}

enum HostLauncher {
    CurrentExe,
    #[cfg(test)]
    Custom { program: PathBuf, args: Vec<String> },
}

impl HostLauncher {
    fn resolve(&self) -> io::Result<(PathBuf, Vec<String>)> {
        match self {
            HostLauncher::CurrentExe => {
                let exe = std::env::current_exe()?;
                Ok((exe, vec!["--extension-host".into()]))
            }
            #[cfg(test)]
            HostLauncher::Custom { program, args } => Ok((program.clone(), args.clone())),
        }
    }
}

enum Cmd {
    Start {
        ext: String,
        script: String,
        folder: Option<String>,
        reply: oneshot::Sender<Result<(), String>>,
    },
    Stop {
        ext: String,
    },
    SetFolder {
        folder: Option<String>,
    },
    Call {
        ext: String,
        call: Call,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    Reply {
        id: u64,
        result: Result<Value, String>,
    },
    Shutdown {
        done: oneshot::Sender<()>,
    },
    #[cfg(test)]
    KillProcess {
        done: oneshot::Sender<()>,
    },
}

enum HostMsg {
    Line { proc_epoch: u64, msg: ToApp },
    Closed { proc_epoch: u64 },
    StorageDone { proc_epoch: u64, ext: String, run_id: u64, host_id: u64, result: Result<Value, String> },
}

struct HostProcess {
    epoch: u64,
    writer_tx: mpsc::UnboundedSender<Vec<u8>>,
    child: Arc<tokio::sync::Mutex<Child>>,
}

impl HostProcess {
    fn spawn(
        launcher: &HostLauncher,
        epoch: u64,
        host_tx: mpsc::UnboundedSender<HostMsg>,
    ) -> Result<Self, String> {
        let (program, args) = launcher
            .resolve()
            .map_err(|e| format!("확장 실행기 경로를 찾지 못했어요: {e}"))?;

        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(std::env::temp_dir())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env_clear();

        // An AppImage finds its own libraries through this.
        #[cfg(target_os = "linux")]
        if let Some(path) = std::env::var_os("LD_LIBRARY_PATH") {
            cmd.env("LD_LIBRARY_PATH", path);
        }

        #[cfg(windows)]
        {
            for key in ["SystemRoot", "SYSTEMROOT", "WINDIR", "SYSTEMDRIVE"] {
                if let Some(val) = std::env::var_os(key) {
                    cmd.env(key, val);
                }
            }
            cmd.creation_flags(baton_core::acp::CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("확장 실행기를 시작하지 못했어요: {e}"))?;
        let stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let child = Arc::new(tokio::sync::Mutex::new(child));

        // Drain stderr so the helper never blocks on a full pipe.
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if !line.is_empty() {
                    eprintln!("[baton-ext-host] {line}");
                }
            }
        });

        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(bytes) = writer_rx.recv().await {
                if stdin.write_all(&bytes).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let reader_child = child.clone();
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            let mut line = Vec::new();
            loop {
                line.clear();
                match read_line_bounded(&mut reader, &mut line, MAX_LINE).await {
                    Ok(true) => {
                        if line.iter().all(|b| b.is_ascii_whitespace()) {
                            continue;
                        }
                        if let Ok(msg) = serde_json::from_slice::<ToApp>(&line) {
                            let _ = host_tx.send(HostMsg::Line { proc_epoch: epoch, msg });
                        }
                    }
                    Ok(false) | Err(_) => break,
                }
            }
            let _ = tokio::time::timeout(Duration::from_millis(200), async {
                let mut guard = reader_child.lock().await;
                let _ = guard.wait().await;
            })
            .await;
            let _ = host_tx.send(HostMsg::Closed { proc_epoch: epoch });
        });

        Ok(Self { epoch, writer_tx, child })
    }

    fn send(&self, msg: &ToHost) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(msg).map_err(|e| format!("메시지를 직렬화하지 못했어요: {e}"))?;
        if bytes.len() + 1 > MAX_LINE {
            return Err("메시지가 너무 커요.".into());
        }
        bytes.push(b'\n');
        self.writer_tx
            .send(bytes)
            .map_err(|_| PROCESS_DIED_ERROR.to_owned())
    }

    async fn kill(&self) {
        let mut child = self.child.lock().await;
        let _ = child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(500), child.wait()).await;
    }
}

/// Reads one newline-terminated line of at most `max_len` bytes (excluding `\n`).
/// Returns `Ok(false)` on clean EOF, `Err` on oversized line or I/O failure.
async fn read_line_bounded<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    max_len: usize,
) -> io::Result<bool> {
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(!buf.is_empty());
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            if buf.len() + pos > max_len {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "line exceeds MAX_LINE"));
            }
            buf.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            return Ok(true);
        }
        let take = available.len();
        if buf.len() + take > max_len {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line exceeds MAX_LINE"));
        }
        buf.extend_from_slice(available);
        reader.consume(take);
    }
}

enum ExtPhase {
    Starting { reply: oneshot::Sender<Result<(), String>>, deadline: Instant },
    Running,
}

struct ExtEntry {
    proc_epoch: u64,
    run_id: u64,
    folder: Option<String>,
    phase: ExtPhase,
}

struct PendingCall {
    ext: String,
    proc_epoch: u64,
    run_id: u64,
    reply: oneshot::Sender<Result<Value, String>>,
    deadline: Instant,
}

struct PendingAppRequest {
    host_id: u64,
    ext: String,
    proc_epoch: u64,
    run_id: u64,
}

struct Manager {
    core: Core,
    launcher: HostLauncher,
    events_tx: async_channel::Sender<ExtEvent>,
    host_tx: mpsc::UnboundedSender<HostMsg>,
    storage: Arc<StorageManager>,
    process: Option<HostProcess>,
    /// The last folder told by `set_folder`; newer than the one a start carries.
    folder: Option<Option<String>>,
    next_proc_epoch: u64,
    next_run_id: u64,
    next_call_id: u64,
    next_app_req_id: u64,
    extensions: HashMap<String, ExtEntry>,
    pending_calls: HashMap<u64, PendingCall>,
    pending_app_requests: HashMap<u64, PendingAppRequest>,
}

impl Manager {
    fn next_deadline(&self) -> Option<Instant> {
        let start_min = self.extensions.values().filter_map(|e| match &e.phase {
            ExtPhase::Starting { deadline, .. } => Some(*deadline),
            ExtPhase::Running => None,
        });
        let call_min = self.pending_calls.values().map(|c| c.deadline);
        start_min.chain(call_min).min()
    }

    fn ensure_process(&mut self) -> Result<&HostProcess, String> {
        if self.process.is_none() {
            let epoch = self.next_proc_epoch;
            self.next_proc_epoch += 1;
            let proc = HostProcess::spawn(&self.launcher, epoch, self.host_tx.clone())?;
            self.process = Some(proc);
        }
        Ok(self.process.as_ref().expect("process initialized"))
    }

    fn handle_start(
        &mut self,
        ext: String,
        script: String,
        folder: Option<String>,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        let folder = self.folder.clone().unwrap_or(folder);
        // Fail any previous instance of this extension cleanly before restarting.
        self.clear_ext_waiters(&ext, STOPPED_ERROR);

        let proc_epoch = match self.ensure_process() {
            Ok(proc) => proc.epoch,
            Err(err) => {
                let _ = reply.send(Err(err));
                return;
            }
        };

        let wire_folder = folder.as_deref().map(folder_name);
        let msg = ToHost::Start { ext: ext.clone(), script, folder: wire_folder };
        if let Err(err) = self.process.as_ref().unwrap().send(&msg) {
            self.handle_process_closed(proc_epoch);
            let _ = reply.send(Err(err));
            return;
        }

        let run_id = self.next_run_id;
        self.next_run_id += 1;
        self.extensions.insert(
            ext,
            ExtEntry {
                proc_epoch,
                run_id,
                folder,
                phase: ExtPhase::Starting { reply, deadline: Instant::now() + START_TIMEOUT },
            },
        );
    }

    fn handle_stop(&mut self, ext: &str) {
        let had = self.clear_ext_waiters(ext, STOPPED_ERROR);
        if had && let Some(proc) = &self.process {
            let _ = proc.send(&ToHost::Stop { ext: ext.to_owned() });
        }
    }

    fn handle_set_folder(&mut self, folder: Option<String>) {
        self.folder = Some(folder.clone());
        let wire_folder = folder.as_deref().map(folder_name);
        let Some(proc) = &self.process else { return };
        let proc_epoch = proc.epoch;
        for (ext, entry) in &mut self.extensions {
            entry.folder = folder.clone();
            if entry.proc_epoch == proc_epoch {
                let _ = proc.send(&ToHost::Folder { ext: ext.clone(), folder: wire_folder.clone() });
            }
        }
    }

    fn handle_call(&mut self, ext: String, call: Call, reply: oneshot::Sender<Result<Value, String>>) {
        let Some(entry) = self.extensions.get(&ext) else {
            let _ = reply.send(Err(NOT_RUNNING_ERROR.into()));
            return;
        };
        if !matches!(entry.phase, ExtPhase::Running) {
            let _ = reply.send(Err(NOT_RUNNING_ERROR.into()));
            return;
        }
        let proc_epoch = entry.proc_epoch;
        let run_id = entry.run_id;
        let Some(proc) = &self.process else {
            let _ = reply.send(Err(PROCESS_DIED_ERROR.into()));
            return;
        };
        if proc.epoch != proc_epoch {
            let _ = reply.send(Err(NOT_RUNNING_ERROR.into()));
            return;
        }
        let id = self.next_call_id;
        self.next_call_id += 1;
        let limit = match &call {
            Call::View { .. } => CALL_TIMEOUT,
            Call::Command { .. } => COMMAND_TIMEOUT,
        };
        if let Err(err) = proc.send(&ToHost::Call { id, ext: ext.clone(), call }) {
            let _ = reply.send(Err(err));
            return;
        }
        self.pending_calls.insert(
            id,
            PendingCall { ext, proc_epoch, run_id, reply, deadline: Instant::now() + limit },
        );
    }

    fn handle_app_reply(&mut self, app_req_id: u64, result: Result<Value, String>) {
        let Some(pending) = self.pending_app_requests.remove(&app_req_id) else {
            return;
        };
        let Some(proc) = &self.process else { return };
        if proc.epoch != pending.proc_epoch {
            return;
        }
        let alive = self
            .extensions
            .get(&pending.ext)
            .is_some_and(|e| e.proc_epoch == pending.proc_epoch && e.run_id == pending.run_id);
        if !alive {
            return;
        }
        let _ = proc.send(&ToHost::Reply { id: pending.host_id, result });
    }

    fn handle_host_line(&mut self, proc_epoch: u64, msg: ToApp) {
        if self.process.as_ref().map(|p| p.epoch) != Some(proc_epoch) {
            return;
        }
        match msg {
            ToApp::Started { ext } => {
                let Some(entry) = self.extensions.get_mut(&ext) else { return };
                if entry.proc_epoch != proc_epoch {
                    return;
                }
                let prev = std::mem::replace(&mut entry.phase, ExtPhase::Running);
                if let ExtPhase::Starting { reply, .. } = prev {
                    let _ = reply.send(Ok(()));
                }
                let _ = self.events_tx.try_send(ExtEvent::Started { ext });
            }
            ToApp::Stopped { ext, error } => {
                let matches_epoch = self.extensions.get(&ext).is_some_and(|e| e.proc_epoch == proc_epoch);
                if !matches_epoch {
                    return;
                }
                self.clear_ext_waiters(&ext, &error);
                let _ = self.events_tx.try_send(ExtEvent::Stopped { ext, error });
            }
            ToApp::Reply { id, result } => {
                let Some(pending) = self.pending_calls.remove(&id) else {
                    return;
                };
                if pending.proc_epoch != proc_epoch {
                    return;
                }
                let alive = self
                    .extensions
                    .get(&pending.ext)
                    .is_some_and(|e| e.proc_epoch == proc_epoch && e.run_id == pending.run_id);
                if !alive {
                    return;
                }
                let _ = pending.reply.send(result);
            }
            ToApp::Log { ext, level, text } => {
                if !self.extensions.get(&ext).is_some_and(|e| e.proc_epoch == proc_epoch) {
                    return;
                }
                let _ = self.events_tx.try_send(ExtEvent::Log { ext, level, text });
            }
            ToApp::Request { id: host_id, ext, method, params } => {
                let Some(entry) = self.extensions.get(&ext) else { return };
                if entry.proc_epoch != proc_epoch {
                    return;
                }
                let run_id = entry.run_id;
                let folder = entry.folder.clone();

                if STORAGE_METHODS.contains(&method.as_str()) {
                    let storage = self.storage.clone();
                    let data_dir = self.core.data_dir().to_path_buf();
                    let host_tx = self.host_tx.clone();
                    tokio::spawn(async move {
                        let result = storage.handle(data_dir, ext.clone(), folder, method, params).await;
                        let _ = host_tx.send(HostMsg::StorageDone { proc_epoch, ext, run_id, host_id, result });
                    });
                    return;
                }

                if ALLOWED_WINDOW_METHODS.contains(&method.as_str()) {
                    let app_req_id = self.next_app_req_id;
                    self.next_app_req_id += 1;
                    self.pending_app_requests.insert(
                        app_req_id,
                        PendingAppRequest { host_id, ext: ext.clone(), proc_epoch, run_id },
                    );
                    let _ = self.events_tx.try_send(ExtEvent::Request { id: app_req_id, ext, method, params });
                    return;
                }

                if let Some(proc) = &self.process {
                    let _ = proc.send(&ToHost::Reply {
                        id: host_id,
                        result: Err(format!("허용되지 않은 요청이에요: {method}")),
                    });
                }
            }
        }
    }

    fn handle_storage_done(
        &mut self,
        proc_epoch: u64,
        ext: String,
        run_id: u64,
        host_id: u64,
        result: Result<Value, String>,
    ) {
        let Some(proc) = &self.process else { return };
        if proc.epoch != proc_epoch {
            return;
        }
        let alive = self
            .extensions
            .get(&ext)
            .is_some_and(|e| e.proc_epoch == proc_epoch && e.run_id == run_id);
        if !alive {
            return;
        }
        let _ = proc.send(&ToHost::Reply { id: host_id, result });
    }

    fn handle_process_closed(&mut self, proc_epoch: u64) {
        if self.process.as_ref().map(|p| p.epoch) != Some(proc_epoch) {
            return;
        }
        self.process = None;
        let affected: Vec<String> = self
            .extensions
            .iter()
            .filter_map(|(ext, entry)| (entry.proc_epoch == proc_epoch).then_some(ext.clone()))
            .collect();
        for ext in affected {
            self.clear_ext_waiters(&ext, PROCESS_DIED_ERROR);
            let _ = self
                .events_tx
                .try_send(ExtEvent::Stopped { ext, error: PROCESS_DIED_ERROR.into() });
        }
        self.pending_app_requests.retain(|_, req| req.proc_epoch != proc_epoch);
    }

    fn handle_timeouts(&mut self, now: Instant) {
        let timed_out_starts: Vec<String> = self
            .extensions
            .iter()
            .filter_map(|(ext, entry)| match &entry.phase {
                ExtPhase::Starting { deadline, .. } if *deadline <= now => Some(ext.clone()),
                _ => None,
            })
            .collect();
        for ext in timed_out_starts {
            self.clear_ext_waiters(&ext, START_TIMEOUT_ERROR);
            if let Some(proc) = &self.process {
                let _ = proc.send(&ToHost::Stop { ext });
            }
        }

        let timed_out_calls: Vec<u64> = self
            .pending_calls
            .iter()
            .filter_map(|(&id, pending)| (pending.deadline <= now).then_some(id))
            .collect();
        for id in timed_out_calls {
            if let Some(pending) = self.pending_calls.remove(&id) {
                let _ = pending.reply.send(Err(CALL_TIMEOUT_ERROR.into()));
            }
        }
    }

    fn clear_ext_waiters(&mut self, ext: &str, error: &str) -> bool {
        let removed = self.extensions.remove(ext);
        if let Some(entry) = removed {
            if let ExtPhase::Starting { reply, .. } = entry.phase {
                let _ = reply.send(Err(error.to_owned()));
            }
            let call_ids: Vec<u64> = self
                .pending_calls
                .iter()
                .filter_map(|(&id, pending)| (pending.ext == ext).then_some(id))
                .collect();
            for id in call_ids {
                if let Some(pending) = self.pending_calls.remove(&id) {
                    let _ = pending.reply.send(Err(error.to_owned()));
                }
            }
            self.pending_app_requests.retain(|_, req| req.ext != ext);
            true
        } else {
            false
        }
    }

    async fn shutdown(&mut self) {
        let proc = self.process.take();
        let all_exts: Vec<String> = self.extensions.keys().cloned().collect();
        for ext in all_exts {
            self.clear_ext_waiters(&ext, SHUTDOWN_MESSAGE);
        }
        self.pending_app_requests.clear();
        if let Some(proc) = proc {
            proc.kill().await;
        }
        self.events_tx.close();
    }
}

async fn run_manager(
    core: Core,
    launcher: HostLauncher,
    mut cmd_rx: mpsc::UnboundedReceiver<Cmd>,
    events_tx: async_channel::Sender<ExtEvent>,
) {
    let (host_tx, mut host_rx) = mpsc::unbounded_channel();
    let mut mgr = Manager {
        core,
        launcher,
        events_tx,
        host_tx,
        storage: Arc::new(StorageManager::default()),
        process: None,
        folder: None,
        next_proc_epoch: 1,
        next_run_id: 1,
        next_call_id: 1,
        next_app_req_id: 1,
        extensions: HashMap::new(),
        pending_calls: HashMap::new(),
        pending_app_requests: HashMap::new(),
    };

    loop {
        let next_due = mgr.next_deadline();
        let sleep = async {
            match next_due {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    mgr.shutdown().await;
                    break;
                };
                match cmd {
                    Cmd::Start { ext, script, folder, reply } => mgr.handle_start(ext, script, folder, reply),
                    Cmd::Stop { ext } => mgr.handle_stop(&ext),
                    Cmd::SetFolder { folder } => mgr.handle_set_folder(folder),
                    Cmd::Call { ext, call, reply } => mgr.handle_call(ext, call, reply),
                    Cmd::Reply { id, result } => mgr.handle_app_reply(id, result),
                    Cmd::Shutdown { done } => {
                        mgr.shutdown().await;
                        let _ = done.send(());
                        break;
                    }
                    #[cfg(test)]
                    Cmd::KillProcess { done } => {
                        if let Some(proc) = &mgr.process {
                            proc.kill().await;
                        }
                        let _ = done.send(());
                    }
                }
            }
            host = host_rx.recv() => {
                let Some(host) = host else { continue };
                match host {
                    HostMsg::Line { proc_epoch, msg } => mgr.handle_host_line(proc_epoch, msg),
                    HostMsg::Closed { proc_epoch } => mgr.handle_process_closed(proc_epoch),
                    HostMsg::StorageDone { proc_epoch, ext, run_id, host_id, result } => {
                        mgr.handle_storage_done(proc_epoch, ext, run_id, host_id, result);
                    }
                }
            }
            () = sleep => {
                mgr.handle_timeouts(Instant::now());
            }
        }
    }
}

fn folder_name(path: &str) -> Folder {
    let name = path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path);
    Folder { name: name.to_owned() }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use baton_core::{Dirs, EventSink, Options};
    use serde_json::json;

    use super::*;

    struct NoopSink;
    impl EventSink for NoopSink {
        fn emit(&self, _event: &str, _payload: Value) {}
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("baton-bridge-ext-{name}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn dirs(&self) -> Dirs {
            Dirs { config: self.0.join("config"), data: self.0.join("data") }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn test_core(tmp: &TempDir) -> Core {
        baton_core::start(
            tmp.dirs(),
            "0.3.4",
            Arc::new(NoopSink),
            tokio::runtime::Handle::current(),
            Options { migrate_legacy: false, sessions_dir: "native-sessions" },
        )
        .unwrap()
    }

    fn make_fake_process(epoch: u64) -> (HostProcess, mpsc::UnboundedReceiver<Vec<u8>>) {
        let (writer_tx, writer_rx) = mpsc::unbounded_channel();
        // Dummy child never waited on in unit tests that drive Manager directly.
        let child = {
            #[cfg(windows)]
            let mut cmd = {
                let mut c = Command::new("cmd");
                c.args(["/C", "exit", "0"]);
                c
            };
            #[cfg(not(windows))]
            let mut cmd = Command::new("true");
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            Arc::new(tokio::sync::Mutex::new(cmd.spawn().unwrap()))
        };
        (HostProcess { epoch, writer_tx, child }, writer_rx)
    }

    fn read_sent(rx: &mut mpsc::UnboundedReceiver<Vec<u8>>) -> ToHost {
        let bytes = rx.try_recv().expect("expected outgoing ToHost line");
        serde_json::from_slice(&bytes).unwrap()
    }

    #[test]
    fn folder_name_extracts_last_component() {
        assert_eq!(folder_name("/Users/a/proj").name, "proj");
        assert_eq!(folder_name("/Users/a/proj/").name, "proj");
        assert_eq!(folder_name(r"C:\work\proj\").name, "proj");
    }

    #[tokio::test]
    async fn read_line_bounded_enforces_max_line() {
        let input = b"hello\r\nworld\n";
        let mut reader = BufReader::new(&input[..]);
        let mut buf = Vec::new();
        assert!(read_line_bounded(&mut reader, &mut buf, 16).await.unwrap());
        assert_eq!(buf, b"hello");
        buf.clear();
        assert!(read_line_bounded(&mut reader, &mut buf, 16).await.unwrap());
        assert_eq!(buf, b"world");
        buf.clear();
        assert!(!read_line_bounded(&mut reader, &mut buf, 16).await.unwrap());

        let too_long = b"0123456789abcdef\n";
        let mut reader = BufReader::new(&too_long[..]);
        buf.clear();
        assert!(read_line_bounded(&mut reader, &mut buf, 8).await.is_err());
    }

    #[tokio::test]
    async fn refuses_unknown_method_ignores_stopped_ext_and_matches_origin() {
        let tmp = TempDir::new("manager");
        let core = test_core(&tmp);
        let (events_tx, events_rx) = async_channel::unbounded();
        let (host_tx, _host_rx) = mpsc::unbounded_channel();
        let (proc, mut out_rx) = make_fake_process(1);

        let mut mgr = Manager {
            core,
            launcher: HostLauncher::Custom { program: PathBuf::from("unused"), args: vec![] },
            events_tx,
            host_tx,
            storage: Arc::new(StorageManager::default()),
            process: Some(proc),
            folder: None,
            next_proc_epoch: 2,
            next_run_id: 1,
            next_call_id: 1,
            next_app_req_id: 1,
            extensions: HashMap::new(),
            pending_calls: HashMap::new(),
            pending_app_requests: HashMap::new(),
        };

        // Start "demo" on proc epoch 1.
        let (start_tx, start_rx) = oneshot::channel();
        mgr.handle_start("demo".into(), "/*js*/".into(), Some("/tmp/p".into()), start_tx);
        assert!(matches!(read_sent(&mut out_rx), ToHost::Start { ext, .. } if ext == "demo"));

        // Messages for an extension that is NOT running are ignored completely.
        mgr.handle_host_line(1, ToApp::Log { ext: "ghost".into(), level: Level::Info, text: "hi".into() });
        mgr.handle_host_line(
            1,
            ToApp::Request { id: 99, ext: "ghost".into(), method: "ui.toast".into(), params: json!({}) },
        );
        assert!(events_rx.try_recv().is_err());
        assert!(out_rx.try_recv().is_err());

        // Mark demo Started.
        mgr.handle_host_line(1, ToApp::Started { ext: "demo".into() });
        start_rx.await.unwrap().unwrap();
        assert_eq!(events_rx.try_recv().unwrap(), ExtEvent::Started { ext: "demo".into() });

        // Unknown / disallowed method is refused immediately and never reaches ExtReceiver.
        mgr.handle_host_line(
            1,
            ToApp::Request { id: 5, ext: "demo".into(), method: "exec.shell".into(), params: json!({}) },
        );
        assert!(events_rx.try_recv().is_err());
        let reply = read_sent(&mut out_rx);
        assert!(matches!(reply, ToHost::Reply { id: 5, result: Err(ref e) } if e.contains("exec.shell")));

        // Allowed method reaches ExtReceiver, and reply is matched by id AND origin.
        mgr.handle_host_line(
            1,
            ToApp::Request { id: 6, ext: "demo".into(), method: "ui.toast".into(), params: json!({ "text": "ok" }) },
        );
        let ExtEvent::Request { id: app_req_id, ext, method, .. } = events_rx.try_recv().unwrap() else {
            panic!("expected ExtEvent::Request");
        };
        assert_eq!((ext.as_str(), method.as_str()), ("demo", "ui.toast"));

        // Wrong id is ignored.
        mgr.handle_app_reply(app_req_id + 100, Ok(json!(null)));
        assert!(out_rx.try_recv().is_err());

        // Matching id forwards to host_id 6.
        mgr.handle_app_reply(app_req_id, Ok(json!("done")));
        assert_eq!(read_sent(&mut out_rx), ToHost::Reply { id: 6, result: Ok(json!("done")) });

        // Call reply from a wrong process epoch is ignored; right epoch delivers.
        let (call_tx, mut call_rx) = oneshot::channel();
        mgr.handle_call("demo".into(), Call::Command { command: "c".into(), args: json!(null) }, call_tx);
        let ToHost::Call { id: call_id, .. } = read_sent(&mut out_rx) else { panic!("expected Call") };
        mgr.handle_host_line(999, ToApp::Reply { id: call_id, result: Ok(json!("spoofed")) });
        assert!(call_rx.try_recv().is_err());
        mgr.handle_host_line(1, ToApp::Reply { id: call_id, result: Ok(json!("real")) });
        assert_eq!(call_rx.await.unwrap(), Ok(json!("real")));

        mgr.shutdown().await;
    }

    #[tokio::test]
    async fn start_refuses_missing_disabled_and_bad_manifest_without_spawning() {
        let tmp = TempDir::new("refuse");
        let core = test_core(&tmp);
        let (ext, _rx) = ExtBackend::start_manager_with_host(
            core.clone(),
            &tokio::runtime::Handle::current(),
            PathBuf::from("/nonexistent-helper-must-not-spawn"),
            vec![],
        );

        // 1. Not installed.
        let err = ext.start("missing".into(), "main.js".into(), None).await.unwrap_err();
        assert!(err.contains("찾을 수 없어요"), "err: {err}");

        // 2. Installed but disabled.
        let ext_dir = tmp.dirs().data.join("extensions/demo");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("extension.json"),
            json!({
                "id": "demo",
                "name": "Demo",
                "version": "1.0.0",
                "contributes": { "code": { "api": 1, "main": "main.js" } }
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(ext_dir.join("main.js"), "console.log('hi');").unwrap();
        extensions::ext_set_enabled(&core, "demo".into(), false).await.unwrap();

        let err = ext.start("demo".into(), "main.js".into(), None).await.unwrap_err();
        assert!(err.contains("비활성화"), "err: {err}");

        // 3. Enabled but unsupported api version in manifest -> refused by Contributions::read.
        extensions::ext_set_enabled(&core, "demo".into(), true).await.unwrap();
        std::fs::write(
            ext_dir.join("extension.json"),
            json!({
                "id": "demo",
                "name": "Demo",
                "version": "1.0.0",
                "contributes": { "code": { "api": 99, "main": "main.js" } }
            })
            .to_string(),
        )
        .unwrap();
        let err = ext.start("demo".into(), "main.js".into(), None).await.unwrap_err();
        assert!(err.contains("새로운 Baton"), "err: {err}");

        // Exercise kill_host_for_test cleanly when no host is spawned.
        ext.kill_host_for_test().await;
        ext.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn start_and_call_timeouts_fire_cleanly() {
        let tmp = TempDir::new("timeouts");
        let core = test_core(&tmp);
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (host_tx, _host_rx) = mpsc::unbounded_channel();
        let (proc, mut out_rx) = make_fake_process(1);

        let mut mgr = Manager {
            core,
            launcher: HostLauncher::Custom { program: PathBuf::from("unused"), args: vec![] },
            events_tx,
            host_tx,
            storage: Arc::new(StorageManager::default()),
            process: Some(proc),
            folder: None,
            next_proc_epoch: 2,
            next_run_id: 1,
            next_call_id: 1,
            next_app_req_id: 1,
            extensions: HashMap::new(),
            pending_calls: HashMap::new(),
            pending_app_requests: HashMap::new(),
        };

        // Start timeout (10 s) sends Stop and fails start.
        let (start_tx, start_rx) = oneshot::channel();
        mgr.handle_start("slow".into(), "".into(), None, start_tx);
        let _ = read_sent(&mut out_rx);
        tokio::time::advance(START_TIMEOUT + Duration::from_millis(1)).await;
        mgr.handle_timeouts(Instant::now());
        assert_eq!(start_rx.await.unwrap(), Err(START_TIMEOUT_ERROR.into()));
        assert!(matches!(read_sent(&mut out_rx), ToHost::Stop { ext } if ext == "slow"));

        // Call timeout (30 s) fails with CALL_TIMEOUT_ERROR.
        let (start_tx, start_rx) = oneshot::channel();
        mgr.handle_start("ok".into(), "".into(), None, start_tx);
        let _ = read_sent(&mut out_rx);
        mgr.handle_host_line(1, ToApp::Started { ext: "ok".into() });
        start_rx.await.unwrap().unwrap();

        let (call_tx, call_rx) = oneshot::channel();
        mgr.handle_call("ok".into(), Call::Command { command: "hang".into(), args: json!(null) }, call_tx);
        let _ = read_sent(&mut out_rx);
        let (view_tx, view_rx) = oneshot::channel();
        mgr.handle_call("ok".into(), Call::View { view: "v".into(), key: String::new(), params: json!(null) }, view_tx);
        let _ = read_sent(&mut out_rx);
        tokio::time::advance(CALL_TIMEOUT + Duration::from_millis(1)).await;
        mgr.handle_timeouts(Instant::now());
        assert_eq!(view_rx.await.unwrap(), Err(CALL_TIMEOUT_ERROR.into()));
        // A command may be waiting for the user's answer to a dialog.
        assert_eq!(mgr.pending_calls.len(), 1);
        tokio::time::advance(COMMAND_TIMEOUT).await;
        mgr.handle_timeouts(Instant::now());
        assert_eq!(call_rx.await.unwrap(), Err(CALL_TIMEOUT_ERROR.into()));

        mgr.shutdown().await;
    }
}
