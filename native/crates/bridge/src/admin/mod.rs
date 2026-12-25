//! What the settings change: accounts, teams, agents, MCP servers and extensions. One file per area,
//! each with its own `impl Admin`.

use std::future::Future;

use baton_core::Core;
use tokio::runtime::Handle;

use crate::SHUTDOWN_MESSAGE;

pub mod accounts;
pub mod agents;
pub mod extensions;
pub mod mcp;
pub mod teams;

/// Commands of the settings; from [`crate::Backend::admin`]. The futures can be awaited from any
/// executor and fail once the backend has shut down.
#[derive(Clone)]
pub struct Admin {
    pub(crate) core: Core,
    pub(crate) handle: Handle,
}

impl Admin {
    /// Runs one of core's async functions on the backend's runtime. `stopped` makes the error for a
    /// backend that has shut down.
    fn run<T, E, F, Fut>(&self, stopped: fn(String) -> E, work: F) -> impl Future<Output = Result<T, E>> + Send + use<T, E, F, Fut>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(Core) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, E>> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let core = self.core.clone();
        self.handle.spawn(async move {
            let _ = tx.try_send(work(core).await);
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(stopped(SHUTDOWN_MESSAGE.into()))) }
    }

    /// Like [`Self::run`], for work that blocks (disk, processes): on the backend's blocking threads.
    fn block<T, E, F>(&self, stopped: fn(String) -> E, work: F) -> impl Future<Output = Result<T, E>> + Send + use<T, E, F>
    where
        T: Send + 'static,
        E: Send + 'static,
        F: FnOnce(&Core) -> Result<T, E> + Send + 'static,
    {
        let (tx, rx) = async_channel::bounded(1);
        let core = self.core.clone();
        self.handle.spawn_blocking(move || {
            let _ = tx.try_send(work(&core));
        });
        async move { rx.recv().await.unwrap_or_else(|_| Err(stopped(SHUTDOWN_MESSAGE.into()))) }
    }
}
