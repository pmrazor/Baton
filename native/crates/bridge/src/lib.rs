//! Bridge between [`baton_core`] and a non-tokio UI front end (such as GPUI).
//!
//! Call [`baton_core::shell_env::inherit_login_shell_path`] in `main` while the
//! process is still single-threaded, then call [`Backend::start`]. It owns a
//! multi-thread tokio runtime, disables legacy Agent Hub migration, isolates
//! chat history under `.baton/native-sessions`, forwards backend events into an
//! unbounded [`Receiver`], and exposes runtime-independent async command
//! methods whose futures can be awaited on any executor.

use std::ffi::OsString;
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use baton_core::hub::Hub;
use baton_core::profiles::Profiles;
use baton_core::terminal::Terminals;
use baton_core::{EventSink, history, import, ops};
use serde_json::Value;
use tokio::sync::RwLock;

pub mod admin;
mod ext;
mod ext_storage;
pub mod lsp;
mod team;
mod terminals;
mod updater;
mod watch;
mod work;

pub use admin::Admin;
pub use admin::agents::{AdapterCheck, AgentCliInfo, MigrateCandidate, MigrateOrphan, MigrateScan, MigrateSummary};
pub use ext::{ExtBackend, ExtEvent, ExtReceiver};
pub use lsp::{LspBackend, LspEvent, LspReceiver};
pub use terminals::{LoginRequest, RunRequest, TermEvent, TermKind, TerminalBackend};
pub use updater::{Channel, Download, Downloading, InstallKind, Release, Updater};
pub use watch::{FolderWatch, WatchReceiver, WatchTrigger};
pub use work::Work;

pub use baton_core::edit_history::{EditEntry, EditKind, LoadedHistory};
pub use baton_core::files::{FileContent, FsEntry, FsError};
pub use baton_core::git::{Branch, Commit, CommitFile, GitStatus, StatusFile};
pub use baton_core::gitblame::BlameHunk;
pub use baton_core::gitdiff::GitDiffTexts;
pub use baton_core::guide::GuideStatus;
pub use baton_core::import::{FolderPreview, Imported, Preview, Source};
pub use baton_core::orchestra::InboxItem;
pub use baton_core::profiles::Profile;
pub use baton_core::search::{
    FileMatches, LineMatch, ReplacePreviewCount, ReplaceRequest, ReplaceResult, ReplacedFile, SearchMatcher,
    SearchOptions, SearchResult, SingleMatchTarget, UndoEntry, UndoResult,
};
pub use baton_core::teams::Team;
pub use baton_core::worktree::{ApplyOutcome, UnmergedPatch};
pub use baton_core::hub::{AgentInfo, HubError, InstallInfo, Launch};
pub use baton_core::{Core, Dirs, Options};

/// OS config/data folder identifier for the shipping desktop app (read-only import source).
pub const DESKTOP_IDENTIFIER: &str = "app.baton.desktop";
/// History subfolder under `<workspace>/.baton/` used by the shipping desktop app.
pub const DESKTOP_SESSIONS_DIR: &str = "sessions";
/// OS config/data folder identifier for the native app (separate from the shipping app).
pub const NATIVE_IDENTIFIER: &str = "app.baton.native";
/// History subfolder under `<workspace>/.baton/` used by the native app.
pub const NATIVE_SESSIONS_DIR: &str = "native-sessions";
/// Environment variable overriding config (`<dir>/config`) and data (`<dir>/data`).
pub const HOME_ENV: &str = "BATON_NATIVE_HOME";

/// One backend event: `(event_name, json_payload)`.
pub type Event = (String, Value);

const STOP_AGENTS_TIMEOUT: Duration = Duration::from_secs(2);
const RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// Each holds up to about 64 KB of output.
const MAX_TERMINAL_EVENTS: usize = 16;
const SHUTDOWN_MESSAGE: &str = "백엔드가 종료됐어요.";

struct ChannelSink {
    events: async_channel::Sender<Event>,
    terminals: async_channel::Sender<TermEvent>,
}

impl EventSink for ChannelSink {
    fn emit(&self, event: &str, mut payload: Value) {
        if let Some(event) = TermEvent::parse(event, &mut payload) {
            // Comes from the terminal's own thread, which may wait: that slows down a program that
            // writes faster than the window draws. Closed on shutdown.
            let _ = self.terminals.send_blocking(event);
            return;
        }
        // Unbounded channel: never blocks and preserves emission order.
        let _ = self.events.try_send((event.to_owned(), payload));
    }
}

/// Event stream delivered by [`Backend`]; awaitable on any async executor.
#[derive(Clone)]
pub struct Receiver {
    rx: async_channel::Receiver<Event>,
}

impl Receiver {
    /// Wait for the next event, or `None` once the backend shuts down and the queue is empty.
    pub async fn recv(&self) -> Option<Event> {
        self.rx.recv().await.ok()
    }

    /// Take the next queued event without blocking.
    pub fn try_recv(&self) -> Option<Event> {
        self.rx.try_recv().ok()
    }

    /// Drain every event currently queued in FIFO order without blocking.
    pub fn drain(&self) -> Vec<Event> {
        let mut out = Vec::new();
        while let Ok(event) = self.rx.try_recv() {
            out.push(event);
        }
        out
    }

    /// Wait for at least one event, then drain anything else already queued.
    pub async fn recv_batch(&self) -> Option<Vec<Event>> {
        let first = self.recv().await?;
        let mut batch = vec![first];
        batch.extend(self.drain());
        Some(batch)
    }
}

/// Owns the tokio runtime hosting [`baton_core`] and exposes async commands.
pub struct Backend {
    core: Core,
    handle: tokio::runtime::Handle,
    event_tx: async_channel::Sender<Event>,
    terminal_events: async_channel::Receiver<TermEvent>,
    lsp: LspBackend,
    lsp_events: LspReceiver,
    ext: ExtBackend,
    ext_events: ExtReceiver,
    runtime: Mutex<Option<tokio::runtime::Runtime>>,
    /// Read-held by every transcript save and deletion, so `flush_sessions` can wait for them.
    disk: Arc<RwLock<()>>,
}

/// One transcript to write: `(workspace, key, data)`.
pub type SessionSave = (String, String, Value);

impl Backend {
    /// Default config/data directories for `app.baton.native`.
    ///
    /// When `BATON_NATIVE_HOME` is set and non-empty, returns `<dir>/config` and
    /// `<dir>/data`; otherwise uses the OS config and data directories joined
    /// with [`NATIVE_IDENTIFIER`].
    pub fn default_dirs() -> io::Result<Dirs> {
        default_dirs_from(std::env::var_os(HOME_ENV))
    }

    /// Start the backend on a new multi-thread tokio runtime.
    ///
    /// Call [`baton_core::shell_env::inherit_login_shell_path`] first in `main`,
    /// while the process is still single-threaded.
    pub fn start(dirs: Dirs, version: &str) -> io::Result<(Backend, Receiver)> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("baton-backend")
            .build()?;
        let handle = runtime.handle().clone();
        let (event_tx, rx) = async_channel::unbounded();
        let (terminals, terminal_events) = async_channel::bounded(MAX_TERMINAL_EVENTS);
        let options = Options {
            migrate_legacy: false,
            sessions_dir: NATIVE_SESSIONS_DIR,
        };
        let core = match baton_core::start(
            dirs,
            version,
            Arc::new(ChannelSink { events: event_tx.clone(), terminals }),
            handle.clone(),
            options,
        ) {
            Ok(core) => core,
            Err(err) => {
                shutdown_runtime(runtime);
                return Err(err);
            }
        };
        let (lsp, lsp_events) = LspBackend::start(core.clone(), &handle);
        let (ext, ext_events) = ExtBackend::start_manager(core.clone(), &handle);
        Ok((
            Backend {
                core,
                handle,
                event_tx,
                terminal_events,
                lsp,
                lsp_events,
                ext,
                ext_events,
                runtime: Mutex::new(Some(runtime)),
                disk: Arc::default(),
            },
            Receiver { rx },
        ))
    }

    /// Borrow the underlying [`Core`] context.
    pub fn core(&self) -> &Core {
        &self.core
    }

    /// The terminals' commands and events.
    pub fn terminals(&self) -> TerminalBackend {
        TerminalBackend {
            core: self.core.clone(),
            handle: self.handle.clone(),
            events: self.terminal_events.clone(),
            #[cfg(test)]
            test_shell: None,
        }
    }

    /// Language Server Protocol client and its separate event stream.
    pub fn lsp(&self) -> (LspBackend, LspReceiver) {
        (self.lsp.clone(), self.lsp_events.clone())
    }

    /// Extensions with code and what they ask for.
    pub fn extensions(&self) -> (ExtBackend, ExtReceiver) {
        (self.ext.clone(), self.ext_events.clone())
    }

    /// Files, search and Git.
    pub fn work(&self) -> Work {
        Work::new(self.handle.clone())
    }

    /// What the settings change.
    pub fn admin(&self) -> Admin {
        Admin { core: self.core.clone(), handle: self.handle.clone() }
    }

    /// List configured agents without refreshing `PATH`.
    pub fn list_agents(&self) -> impl Future<Output = Result<Vec<AgentInfo>, HubError>> + Send + 'static {
        self.spawn_hub(|core| async move { Ok(core.state::<Hub>().list().await) })
    }

    /// Re-read `PATH` and list configured agents.
    pub fn refresh_agents(&self) -> impl Future<Output = Result<Vec<AgentInfo>, HubError>> + Send + 'static {
        self.spawn_hub(|core| async move { ops::refresh_agents(&core).await })
    }

    /// Create a new agent session.
    pub fn new_session(
        &self,
        agent_id: impl Into<String>,
        cwd: impl Into<String>,
        launch: Option<Launch>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let cwd = cwd.into();
        self.spawn_hub(move |core| async move { ops::new_session(&core, &agent_id, &cwd, launch).await })
    }

    /// Reattach a previously persisted agent session.
    pub fn resume_session(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
        cwd: impl Into<String>,
        launch: Option<Launch>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        let cwd = cwd.into();
        self.spawn_hub(move |core| async move {
            ops::resume_session(&core, &agent_id, &session_id, &cwd, launch).await
        })
    }

    /// Send a prompt with optional file attachment paths.
    pub fn send_prompt(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
        text: impl Into<String>,
        attachments: Vec<String>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        let text = text.into();
        self.spawn_hub(move |core| async move {
            let attachments = (!attachments.is_empty()).then_some(attachments);
            ops::send_prompt(&core, &agent_id, &session_id, &text, attachments).await
        })
    }

    /// Cancel an active prompt (and any lead tasks it started).
    pub fn cancel_prompt(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
    ) -> impl Future<Output = Result<(), HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        self.spawn_hub(move |core| async move { ops::cancel_prompt(&core, &agent_id, &session_id).await })
    }

    /// Update an ACP session config option.
    pub fn set_config_option(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
        config_id: impl Into<String>,
        value: Value,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        let config_id = config_id.into();
        self.spawn_hub(move |core| async move {
            ops::set_config_option(&core, &agent_id, &session_id, config_id, value).await
        })
    }

    /// Switch an ACP session's mode.
    pub fn set_mode(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
        mode_id: impl Into<String>,
    ) -> impl Future<Output = Result<Value, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        let mode_id = mode_id.into();
        self.spawn_hub(move |core| async move { ops::set_mode(&core, &agent_id, &session_id, mode_id).await })
    }

    /// Answer a pending permission request (`None` cancels it).
    pub fn respond_permission(
        &self,
        key: impl Into<String>,
        option_id: Option<String>,
    ) -> impl Future<Output = Result<(), HubError>> + Send + 'static {
        let key = key.into();
        self.spawn_hub(move |core| async move { core.state::<Hub>().respond_permission(&key, option_id) })
    }

    /// Answer a pending form elicitation request.
    pub fn respond_elicitation(
        &self,
        key: impl Into<String>,
        action: impl Into<String>,
        content: Option<Value>,
    ) -> impl Future<Output = Result<(), HubError>> + Send + 'static {
        let key = key.into();
        let action = action.into();
        self.spawn_hub(move |core| async move {
            core.state::<Hub>().respond_elicitation(&key, &action, content)
        })
    }

    /// Save a transcript under `<workspace>/.baton/native-sessions/`.
    pub fn save_session(
        &self,
        workspace: impl Into<String>,
        key: impl Into<String>,
        data: Value,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let workspace = workspace.into();
        let key = key.into();
        let writing = self.disk.clone().try_read_owned();
        self.spawn_str(move |core| async move {
            let _writing = writing;
            history::save_session(&core, workspace, key, data).await
        })
    }

    /// Load transcripts from `<workspace>/.baton/native-sessions/`.
    pub fn load_sessions(
        &self,
        workspaces: Vec<String>,
    ) -> impl Future<Output = Result<Vec<Value>, String>> + Send + 'static {
        self.spawn_str(move |core| async move { history::load_sessions(&core, workspaces).await })
    }

    /// Accounts besides each agent's own login.
    pub fn list_profiles(&self) -> Vec<Profile> {
        self.core.state::<Arc<Profiles>>().list()
    }

    /// Whether the shipping desktop app was used on this computer.
    pub fn has_desktop_source(&self) -> impl Future<Output = Result<bool, String>> + Send + 'static {
        self.spawn_str(|_| async { Ok(desktop_source().is_some()) })
    }

    /// Preview what can be imported (read-only) from the shipping desktop app.
    pub fn import_preview(
        &self,
        known: Vec<String>,
    ) -> impl Future<Output = Result<Preview, String>> + Send + 'static {
        self.import_preview_from(desktop_source(), known)
    }

    fn import_preview_from(
        &self,
        source: Option<Source>,
        known: Vec<String>,
    ) -> impl Future<Output = Result<Preview, String>> + Send + 'static {
        self.spawn_str(move |core| async move {
            let Some(source) = source else {
                return Ok(Preview::default());
            };
            import::import_preview(&core, source, known).await
        })
    }

    /// How many chats of this folder were never imported from the shipping desktop app (read-only).
    pub fn import_count_new(&self, folder: String) -> impl Future<Output = Result<usize, String>> + Send + 'static {
        self.import_count_new_from(desktop_source(), folder)
    }

    fn import_count_new_from(
        &self,
        source: Option<Source>,
        folder: String,
    ) -> impl Future<Output = Result<usize, String>> + Send + 'static {
        self.spawn_str(move |core| async move {
            let Some(source) = source else { return Ok(0) };
            import::import_count_new(&core, source, folder).await
        })
    }

    /// Import chats, accounts, and teams from the shipping desktop app (read-only source).
    pub fn import_apply(
        &self,
        folders: Vec<String>,
        open: Vec<String>,
    ) -> impl Future<Output = Result<Imported, String>> + Send + 'static {
        self.import_apply_from(desktop_source(), folders, open)
    }

    fn import_apply_from(
        &self,
        source: Option<Source>,
        folders: Vec<String>,
        open: Vec<String>,
    ) -> impl Future<Output = Result<Imported, String>> + Send + 'static {
        let writing = self.disk.clone().try_read_owned();
        self.spawn_str(move |core| async move {
            let _writing = writing;
            let Some(source) = source else {
                return Ok(Imported::default());
            };
            import::import_apply(&core, source, folders, open).await
        })
    }

    /// Delete a transcript from `<workspace>/.baton/native-sessions/`.
    pub fn delete_session(
        &self,
        workspace: impl Into<String>,
        key: impl Into<String>,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        let workspace = workspace.into();
        let key = key.into();
        let writing = self.disk.clone().try_read_owned();
        self.spawn_str(move |core| async move {
            let _writing = writing;
            history::delete_session(&core, workspace, key).await
        })
    }

    /// Before quitting: waits for the saves and deletions already started, then saves and deletes
    /// these, blocking the caller for at most `timeout`. Nothing is deleted when a save failed.
    /// False when something failed or time ran out.
    pub fn flush_sessions(
        &self,
        saves: Vec<SessionSave>,
        deletes: Vec<(String, String)>,
        timeout: Duration,
    ) -> bool {
        let (tx, rx) = std::sync::mpsc::channel();
        let (core, disk) = (self.core.clone(), self.disk.clone());
        self.handle.spawn(async move {
            let _all_done = disk.write_owned().await;
            let mut ok = true;
            for (workspace, key, data) in saves {
                ok &= history::save_session(&core, workspace, key, data).await.is_ok();
            }
            for (workspace, key) in deletes.into_iter().filter(|_| ok).collect::<Vec<_>>() {
                ok &= history::delete_session(&core, workspace, key).await.is_ok();
            }
            let _ = tx.send(ok);
        });
        rx.recv_timeout(timeout).unwrap_or(false)
    }

    /// Delete the agent's own record of a session, when the agent supports it.
    pub fn delete_agent_session(
        &self,
        agent_id: impl Into<String>,
        session_id: impl Into<String>,
        cwd: impl Into<String>,
        launch: Option<Launch>,
    ) -> impl Future<Output = Result<bool, HubError>> + Send + 'static {
        let agent_id = agent_id.into();
        let session_id = session_id.into();
        let cwd = cwd.into();
        self.spawn_hub(move |core| async move {
            ops::delete_agent_session(&core, &agent_id, &session_id, &cwd, launch).await
        })
    }

    /// Stop terminals and agent child processes, then shut down the tokio runtime.
    ///
    /// Safe to call more than once and safe to call (or drop) from inside an
    /// async runtime; waits are bounded.
    pub fn shutdown(&self) {
        let Some(rt) = self.runtime.lock().unwrap_or_else(|e| e.into_inner()).take() else {
            return;
        };
        let rt_id = rt.handle().id();
        self.core.state::<Terminals>().kill_all();
        let core = self.core.clone();
        let event_tx = self.event_tx.clone();
        let terminal_events = self.terminal_events.clone();
        let lsp = self.lsp.clone();
        let ext = self.ext.clone();
        let finish = move || {
            rt.block_on(async {
                let hub = core.state::<Hub>();
                let _ = tokio::join!(
                    tokio::time::timeout(STOP_AGENTS_TIMEOUT, hub.stop_all()),
                    lsp.shutdown(),
                    ext.shutdown(),
                );
            });
            rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT);
            event_tx.close();
            terminal_events.close();
        };
        run_shutdown(rt_id, finish);
    }

    fn spawn_hub<T, F, Fut>(&self, work: F) -> impl Future<Output = Result<T, HubError>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(Core) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, HubError>> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let core = self.core.clone();
        self.handle.spawn(async move {
            let _ = tx.try_send(work(core).await);
        });
        async move {
            rx.recv().await.unwrap_or_else(|_| {
                Err(HubError {
                    message: SHUTDOWN_MESSAGE.into(),
                    auth_required: false,
                    auth_methods: Value::Null,
                })
            })
        }
    }

    fn spawn_str<T, F, Fut>(&self, work: F) -> impl Future<Output = Result<T, String>> + Send + 'static
    where
        T: Send + 'static,
        F: FnOnce(Core) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, String>> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let core = self.core.clone();
        self.handle.spawn(async move {
            let _ = tx.try_send(work(core).await);
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(SHUTDOWN_MESSAGE.into())) }
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn default_dirs_from(home_override: Option<OsString>) -> io::Result<Dirs> {
    if let Some(home) = home_override.filter(|s| !s.is_empty()) {
        let root = PathBuf::from(home);
        return Ok(Dirs {
            config: root.join("config"),
            data: root.join("data"),
        });
    }
    let config = dirs::config_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "설정 폴더를 찾을 수 없어요."))?
        .join(NATIVE_IDENTIFIER);
    let data = dirs::data_dir()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "데이터 폴더를 찾을 수 없어요."))?
        .join(NATIVE_IDENTIFIER);
    Ok(Dirs { config, data })
}

/// Read-only import source for the shipping desktop app, or `None` when neither folder exists.
///
/// When `BATON_NATIVE_HOME` is set and non-empty, points at `<dir>/desktop/{config,data}` and
/// `<dir>/desktop/home` so tests and demos never touch the user's real app or agent folders.
pub fn desktop_source() -> Option<Source> {
    desktop_source_from(std::env::var_os(HOME_ENV))
}

fn desktop_source_from(home_override: Option<OsString>) -> Option<Source> {
    let (config, data, agent_home) = match home_override.filter(|s| !s.is_empty()) {
        Some(home) => {
            let root = PathBuf::from(home).join("desktop");
            (root.join("config"), root.join("data"), Some(root.join("home")))
        }
        None => (
            dirs::config_dir()?.join(DESKTOP_IDENTIFIER),
            dirs::data_dir()?.join(DESKTOP_IDENTIFIER),
            None,
        ),
    };
    if !config.is_dir() && !data.is_dir() {
        return None;
    }
    Some(Source {
        config,
        data,
        sessions_dir: DESKTOP_SESSIONS_DIR,
        agent_home,
    })
}

fn shutdown_runtime(rt: tokio::runtime::Runtime) {
    let rt_id = rt.handle().id();
    run_shutdown(rt_id, move || rt.shutdown_timeout(RUNTIME_SHUTDOWN_TIMEOUT));
}

fn run_shutdown(rt_id: tokio::runtime::Id, finish: impl FnOnce() + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Err(_) => finish(),
        Ok(current) => {
            let same_runtime = current.id() == rt_id;
            let handle = std::thread::Builder::new().name("baton-shutdown".into()).spawn(finish);
            if !same_runtime
                && let Ok(handle) = handle
            {
                let _ = handle.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;

    use serde_json::json;

    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("baton-bridge-{name}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }

        fn dirs(&self) -> Dirs {
            Dirs {
                config: self.0.join("config"),
                data: self.0.join("data"),
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn events_arrive_in_order_across_threads() {
        let tmp = TempDir::new("events-order");
        let (backend, rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();

        for i in 0..20_u64 {
            let core = backend.core().clone();
            thread::spawn(move || {
                core.emit("seq", json!({ "n": i })).unwrap();
            })
            .join()
            .unwrap();
        }

        let got: Vec<u64> = futures_executor::block_on(async {
            let mut out = Vec::new();
            for _ in 0..20 {
                let (name, payload) = rx.recv().await.unwrap();
                assert_eq!(name, "seq");
                out.push(payload["n"].as_u64().unwrap());
            }
            out
        });
        assert_eq!(got, (0..20).collect::<Vec<_>>());
    }

    #[test]
    fn drain_and_recv_batch_return_all_queued() {
        let tmp = TempDir::new("drain-batch");
        let (backend, rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();

        for i in 0..5_u64 {
            backend.core().emit("item", json!(i)).unwrap();
        }
        let drained = rx.drain();
        assert_eq!(drained.len(), 5);
        for (idx, (name, payload)) in drained.into_iter().enumerate() {
            assert_eq!(name, "item");
            assert_eq!(payload, json!(idx as u64));
        }
        assert!(rx.drain().is_empty());

        for i in 5..9_u64 {
            backend.core().emit("item", json!(i)).unwrap();
        }
        let batch = futures_executor::block_on(rx.recv_batch()).unwrap();
        let nums: Vec<u64> = batch.into_iter().map(|(_, p)| p.as_u64().unwrap()).collect();
        assert_eq!(nums, vec![5, 6, 7, 8]);
    }

    #[test]
    fn command_error_comes_back() {
        let tmp = TempDir::new("cmd-err");
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();

        let err = futures_executor::block_on(backend.new_session("unknown-agent", ws.display().to_string(), None))
            .unwrap_err();
        assert!(!err.message.is_empty());
        assert!(err.message.contains("unknown-agent"));

        let perm_err =
            futures_executor::block_on(backend.respond_permission("no-such-key", None)).unwrap_err();
        assert!(!perm_err.message.is_empty());
    }

    #[test]
    fn dropping_command_future_does_not_cancel() {
        let tmp = TempDir::new("drop-fut");
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let ws_str = ws.display().to_string();

        let fut = backend.save_session(
            ws_str.clone(),
            "claude:kept",
            json!({ "key": "claude:kept", "ok": true }),
        );
        drop(fut);

        let expected = ws.join(".baton").join(NATIVE_SESSIONS_DIR).join("claude_kept.json");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !expected.is_file() {
            assert!(std::time::Instant::now() < deadline, "dropped save_session never wrote file");
            thread::sleep(Duration::from_millis(20));
        }

        let loaded = futures_executor::block_on(backend.load_sessions(vec![ws_str])).unwrap();
        assert_eq!(loaded, vec![json!({ "key": "claude:kept", "ok": true })]);
    }

    #[test]
    fn history_isolated_to_native_sessions_without_legacy() {
        let tmp = TempDir::new("history-iso");
        let dirs = tmp.dirs();
        let legacy_dir = dirs.data.join("sessions");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let ws = tmp.path().join("ws");
        let desktop_dir = ws.join(".baton").join("sessions");
        std::fs::create_dir_all(&desktop_dir).unwrap();
        let ws_str = ws.display().to_string();

        let legacy_file = legacy_dir.join("claude_legacy.json");
        std::fs::write(&legacy_file, serde_json::to_vec(&json!({ "key": "claude:legacy", "cwd": ws_str })).unwrap())
            .unwrap();
        let desktop_file = desktop_dir.join("claude_k1.json");
        std::fs::write(&desktop_file, serde_json::to_vec(&json!({ "key": "claude:k1", "origin": "desktop" })).unwrap())
            .unwrap();

        let (backend, _rx) = Backend::start(dirs, "0.1.0").unwrap();
        let loaded_empty = futures_executor::block_on(backend.load_sessions(vec![ws_str.clone()])).unwrap();
        assert!(loaded_empty.is_empty());
        assert!(legacy_file.is_file());

        futures_executor::block_on(backend.save_session(
            ws_str.clone(),
            "claude:k1",
            json!({ "key": "claude:k1", "origin": "native" }),
        ))
        .unwrap();
        let loaded = futures_executor::block_on(backend.load_sessions(vec![ws_str.clone()])).unwrap();
        assert_eq!(loaded, vec![json!({ "key": "claude:k1", "origin": "native" })]);

        futures_executor::block_on(backend.delete_session(ws_str, "claude:k1")).unwrap();
        assert!(legacy_file.is_file());
        let desktop_val: Value = serde_json::from_slice(&std::fs::read(&desktop_file).unwrap()).unwrap();
        assert_eq!(desktop_val["origin"], "desktop");
    }

    #[test]
    fn flush_runs_after_the_saves_already_started() {
        let tmp = TempDir::new("flush");
        let workspace = tmp.path().join("ws");
        std::fs::create_dir_all(&workspace).unwrap();
        let ws = workspace.to_string_lossy().into_owned();
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        let save = |key: &str, n: i32| {
            backend.save_session(ws.clone(), key.to_owned(), json!({ "key": key, "n": n }))
        };
        for n in 0..20 {
            drop(save("a:1", n));
        }
        drop(save("a:2", 0));
        let saves = vec![(ws.clone(), "a:1".to_owned(), json!({ "key": "a:1", "n": 99 }))];
        let deletes = vec![(ws.clone(), "a:2".to_owned())];
        assert!(backend.flush_sessions(saves, deletes, Duration::from_secs(5)));
        let loaded = futures_executor::block_on(backend.load_sessions(vec![ws])).unwrap();
        assert_eq!(loaded, vec![json!({ "key": "a:1", "n": 99 })]);
    }

    #[test]
    fn shutdown_twice_and_drop_inside_tokio_runtime() {
        let tmp = TempDir::new("shutdown");
        let (backend, rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        backend.shutdown();
        backend.shutdown();
        assert!(futures_executor::block_on(rx.recv()).is_none());
        let err = match futures_executor::block_on(backend.list_agents()) {
            Err(err) => err,
            Ok(_) => panic!("expected shutdown error"),
        };
        assert_eq!(err.message, SHUTDOWN_MESSAGE);
        drop(backend);

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let tmp2 = TempDir::new("shutdown-in-tokio");
        let (backend2, _rx2) = Backend::start(tmp2.dirs(), "0.1.0").unwrap();
        rt.block_on(async move {
            drop(backend2);
        });
    }

    #[test]
    fn default_dirs_uses_native_id_and_env_override() {
        let dirs = default_dirs_from(None).unwrap();
        assert_eq!(dirs.config.file_name().and_then(|s| s.to_str()), Some(NATIVE_IDENTIFIER));
        assert_eq!(dirs.data.file_name().and_then(|s| s.to_str()), Some(NATIVE_IDENTIFIER));
        assert_ne!(dirs.config.file_name().and_then(|s| s.to_str()), Some("app.baton.desktop"));

        let custom = default_dirs_from(Some(OsString::from("/tmp/custom-home"))).unwrap();
        assert_eq!(custom.config, PathBuf::from("/tmp/custom-home/config"));
        assert_eq!(custom.data, PathBuf::from("/tmp/custom-home/data"));

        let empty = default_dirs_from(Some(OsString::new())).unwrap();
        assert_eq!(empty.config.file_name().and_then(|s| s.to_str()), Some(NATIVE_IDENTIFIER));
    }

    #[test]
    fn desktop_source_respects_override_and_missing_dirs() {
        let tmp = TempDir::new("desktop-source");
        let override_home = Some(tmp.path().as_os_str().to_os_string());
        assert!(desktop_source_from(override_home.clone()).is_none());

        let desktop_data = tmp.path().join("desktop/data");
        std::fs::create_dir_all(&desktop_data).unwrap();
        let src = desktop_source_from(override_home).unwrap();
        assert_eq!(src.config, tmp.path().join("desktop/config"));
        assert_eq!(src.data, desktop_data);
        assert_eq!(src.sessions_dir, DESKTOP_SESSIONS_DIR);
        assert_eq!(src.agent_home, Some(tmp.path().join("desktop/home")));
    }

    #[test]
    fn import_preview_and_apply_copy_from_desktop_source() {
        let tmp = TempDir::new("import-e2e");
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();

        let empty_preview = futures_executor::block_on(backend.import_preview_from(None, Vec::new())).unwrap();
        assert_eq!(empty_preview, Preview::default());
        let empty_apply =
            futures_executor::block_on(backend.import_apply_from(None, Vec::new(), Vec::new())).unwrap();
        assert_eq!(empty_apply, Imported::default());

        let desktop = tmp.path().join("desktop");
        let (d_config, d_data, d_home) = (desktop.join("config"), desktop.join("data"), desktop.join("home"));
        let p_home = d_data.join("profiles/claude/p1");
        std::fs::create_dir_all(&d_config).unwrap();
        std::fs::create_dir_all(&p_home).unwrap();
        std::fs::create_dir_all(&d_home).unwrap();

        let ws = tmp.path().join("ws");
        let ws_sessions = ws.join(".baton/sessions");
        std::fs::create_dir_all(&ws_sessions).unwrap();
        let ws_str = ws.to_string_lossy().into_owned();
        let chat_bytes = serde_json::to_vec(&json!({
            "key": "claude:s1",
            "updatedAt": 123,
            "cwd": ws_str
        }))
        .unwrap();
        let chat_file = ws_sessions.join("claude_s1.json");
        std::fs::write(&chat_file, &chat_bytes).unwrap();
        std::fs::write(
            d_home.join(".claude.json"),
            serde_json::to_vec(&json!({ "projects": { ws_str.clone(): {} } })).unwrap(),
        )
        .unwrap();
        std::fs::write(
            d_config.join("profiles.json"),
            serde_json::to_vec(&json!([{ "id": "p1", "agentId": "claude", "name": "Work" }])).unwrap(),
        )
        .unwrap();
        std::fs::write(
            d_config.join("teams.json"),
            serde_json::to_vec(&json!([{
                "id": "team1",
                "name": "Imported",
                "members": [{ "id": "m1", "name": "M1", "agentId": "claude" }]
            }]))
            .unwrap(),
        )
        .unwrap();

        let src = desktop_source_from(Some(tmp.path().as_os_str().to_os_string())).unwrap();
        let preview = futures_executor::block_on(backend.import_preview_from(Some(src.clone()), Vec::new())).unwrap();
        assert_eq!(preview.folders, vec![FolderPreview { path: ws_str.clone(), new: 1, updated: 0, diverged: 0 }]);
        assert_eq!((preview.accounts, preview.teams), (1, 1));
        let count = |source| futures_executor::block_on(backend.import_count_new_from(source, ws_str.clone())).unwrap();
        assert_eq!((count(None), count(Some(src.clone()))), (0, 1));

        let applied = futures_executor::block_on(backend.import_apply_from(Some(src), vec![ws_str.clone()], Vec::new()))
            .unwrap();
        assert!(applied.failed.is_empty(), "{:?}", applied.failed);
        assert_eq!(applied.changed_keys, vec!["claude:s1"]);
        assert_eq!((applied.accounts, applied.teams), (1, 1));

        let loaded = futures_executor::block_on(backend.load_sessions(vec![ws_str.clone()])).unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0]["key"], "claude:s1");
        assert_eq!(loaded[0]["importedAt"], 123);
        assert_eq!(
            backend.core().state::<Arc<baton_core::profiles::Profiles>>().home("claude", "p1"),
            Some(p_home)
        );
        assert_eq!(backend.list_profiles().iter().map(|p| p.name.as_str()).collect::<Vec<_>>(), ["Work"]);
        assert!(backend.list_teams().iter().any(|t| t.id == "team1"));
        assert_eq!(std::fs::read(&chat_file).unwrap(), chat_bytes);
    }
}
