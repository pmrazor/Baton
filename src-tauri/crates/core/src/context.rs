//! [`Core`]: what the backend needs from the app hosting it (where events go,
//! where its files live, the runtime to spawn on) and the state it shares.
//! Front ends get one from [`crate::start`].

use std::any::{type_name, Any, TypeId};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};

use serde::Serialize;
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::task::JoinHandle;

/// Where the backend's events (`acp-update`, `task-update`, …) are delivered.
/// Called from any thread; it must not block.
pub trait EventSink: Send + Sync {
    fn emit(&self, event: &str, payload: Value);
}

/// The app's own folders.
#[derive(Debug, Clone)]
pub struct Dirs {
    /// Settings: `agents.json`, teams, profiles, MCP servers.
    pub config: PathBuf,
    /// Data: account homes, worktrees, extensions, backups.
    pub data: PathBuf,
}

/// Behaviour switches passed to [`crate::start`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Copy old "Agent Hub" data on start and move `<data>/sessions` into
    /// workspaces when loading history.
    pub migrate_legacy: bool,
    /// Subfolder under `<workspace>/.baton/` where chat transcripts live.
    pub sessions_dir: &'static str,
}

impl Default for Options {
    fn default() -> Self {
        Self { migrate_legacy: true, sessions_dir: "sessions" }
    }
}

/// Cheap to clone; every clone is the same context.
///
/// The crate's `async` functions use tokio directly, so drive them on this
/// runtime ([`Core::spawn`]) rather than on another executor.
#[derive(Clone)]
pub struct Core {
    inner: Arc<Inner>,
}

struct Inner {
    dirs: Dirs,
    version: String,
    sink: Arc<dyn EventSink>,
    handle: Handle,
    options: Options,
    state: RwLock<HashMap<TypeId, Arc<dyn Any + Send + Sync>>>,
}

impl Core {
    /// A context with no state yet. `version` is the hosting app's.
    pub fn new(
        dirs: Dirs,
        version: impl Into<String>,
        sink: Arc<dyn EventSink>,
        handle: Handle,
        options: Options,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                dirs,
                version: version.into(),
                sink,
                handle,
                options,
                state: Default::default(),
            }),
        }
    }

    pub fn config_dir(&self) -> &Path {
        &self.inner.dirs.config
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.dirs.data
    }

    /// The hosting app's version.
    pub fn version(&self) -> &str {
        &self.inner.version
    }

    /// Behaviour switches the backend was started with.
    pub fn options(&self) -> Options {
        self.inner.options
    }

    /// Send an event to the front end. Fails only if `payload` can't be JSON.
    pub fn emit(&self, event: &str, payload: impl Serialize) -> serde_json::Result<()> {
        self.inner.sink.emit(event, serde_json::to_value(payload)?);
        Ok(())
    }

    /// Share `value` with everyone holding this context. One per type: a
    /// second one is dropped and `false` returned.
    pub fn manage<T: Send + Sync + 'static>(&self, value: T) -> bool {
        match self.inner.state.write().unwrap().entry(TypeId::of::<T>()) {
            Entry::Occupied(_) => false,
            Entry::Vacant(slot) => {
                slot.insert(Arc::new(value));
                true
            }
        }
    }

    pub fn try_state<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let value = self.inner.state.read().unwrap().get(&TypeId::of::<T>()).cloned()?;
        value.downcast::<T>().ok()
    }

    /// Panics if no `T` was managed.
    pub fn state<T: Send + Sync + 'static>(&self) -> Arc<T> {
        self.try_state()
            .unwrap_or_else(|| panic!("Core::state: no {} was managed", type_name::<T>()))
    }

    /// Spawn on the app's runtime; safe to call from any thread.
    pub fn spawn<F>(&self, future: F) -> JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.handle.spawn(future)
    }

    /// Run blocking work on the app's runtime; safe to call from any thread.
    pub fn spawn_blocking<F, R>(&self, f: F) -> JoinHandle<R>
    where
        F: FnOnce() -> R + Send + 'static,
        R: Send + 'static,
    {
        self.inner.handle.spawn_blocking(f)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;
    use serde_json::json;

    /// Keeps what was emitted.
    #[derive(Default)]
    pub(crate) struct Recorder(pub(crate) Mutex<Vec<(String, Value)>>);

    impl EventSink for Recorder {
        fn emit(&self, event: &str, payload: Value) {
            self.0.lock().unwrap().push((event.to_string(), payload));
        }
    }

    fn core(sink: Arc<Recorder>, handle: Handle) -> Core {
        let dirs = Dirs { config: "config".into(), data: "data".into() };
        Core::new(dirs, "1.2.3", sink, handle, Options::default())
    }

    fn runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread().build().unwrap()
    }

    #[test]
    fn state_is_shared_by_clones_and_kept_once() {
        let rt = runtime();
        let core = core(Default::default(), rt.handle().clone());
        let clone = core.clone();
        assert!(core.try_state::<u32>().is_none());
        assert!(core.manage(7_u32));
        assert!(!clone.manage(8_u32), "the first value stays");
        assert_eq!(*clone.state::<u32>(), 7);
        assert!(clone.try_state::<String>().is_none());
    }

    #[test]
    #[should_panic(expected = "no alloc::string::String was managed")]
    fn missing_state_names_the_type() {
        let rt = runtime();
        core(Default::default(), rt.handle().clone()).state::<String>();
    }

    #[test]
    fn events_reach_the_sink_as_json() {
        #[derive(Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Payload {
            agent_id: &'static str,
        }
        let rt = runtime();
        let sink = Arc::new(Recorder::default());
        core(sink.clone(), rt.handle().clone()).emit("agent-status", Payload { agent_id: "claude" }).unwrap();
        let events = sink.0.lock().unwrap();
        assert_eq!(*events, vec![("agent-status".to_string(), json!({ "agentId": "claude" }))]);
    }

    #[test]
    fn spawns_from_a_thread_outside_the_runtime() {
        let rt = runtime();
        let core = core(Default::default(), rt.handle().clone());
        let (task, blocking) = std::thread::spawn(move || {
            assert!(Handle::try_current().is_err());
            // The spawned future is inside the runtime: bare tokio works there.
            let task = core.spawn(async { tokio::spawn(async { 1 }).await.unwrap() });
            (task, core.spawn_blocking(|| 2))
        })
        .join()
        .unwrap();
        assert_eq!(rt.block_on(async { (task.await.unwrap(), blocking.await.unwrap()) }), (1, 2));
    }
}
