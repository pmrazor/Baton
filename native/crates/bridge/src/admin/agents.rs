//! Installed agents, their adapters and moved folders (`baton_core::agents`, `migrate`).

use std::future::Future;

use baton_core::{
    agents,
    hub::{AgentInfo, Hub},
    migrate, ops,
};

pub use baton_core::agents::AdapterCheck;
pub use baton_core::migrate::{
    Candidate as MigrateCandidate, Orphan as MigrateOrphan, ScanResult as MigrateScan, Summary as MigrateSummary,
};

use super::Admin;

/// Which Claude Code executable runs: the user's installed CLI or the adapter's bundled copy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentCliInfo {
    pub path: Option<String>,
    pub version: Option<String>,
    pub using_system: bool,
    pub use_system_cli: bool,
}

fn parse_cli_info(info: ops::AgentCliInfo) -> Result<AgentCliInfo, String> {
    let value = serde_json::to_value(info).map_err(|e| format!("CLI 정보를 읽지 못했어요: {e}"))?;
    let opt_str = |key: &str| value.get(key).and_then(|v| v.as_str()).map(str::to_owned);
    let bool_of = |key: &str| value.get(key).and_then(|v| v.as_bool()).unwrap_or(false);
    Ok(AgentCliInfo {
        path: opt_str("path"),
        version: opt_str("version"),
        using_system: bool_of("usingSystem"),
        use_system_cli: bool_of("useSystemCli"),
    })
}

impl Admin {
    pub fn refresh_agents(&self) -> impl Future<Output = Result<Vec<AgentInfo>, String>> + Send + 'static {
        self.run(|e| e, |core| async move { ops::refresh_agents(&core).await.map_err(|e| e.message) })
    }

    pub fn install_agent(
        &self,
        agent_id: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.block(|e| e, move |core| ops::install_agent(core, &agent_id).map_err(|e| e.message))
    }

    pub fn stop_agent(
        &self,
        agent_id: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.run(|e| e, move |core| async move {
            core.state::<Hub>().stop(&agent_id).await;
            Ok(())
        })
    }

    pub fn agents_config_path(&self) -> String {
        agents::config_path(self.core.config_dir()).display().to_string()
    }

    pub fn agent_cli_info(
        &self,
        agent_id: String,
    ) -> impl Future<Output = Result<AgentCliInfo, String>> + Send + 'static {
        self.run(|e| e, move |core| async move {
            let info = ops::agent_cli_info(&core, &agent_id).await.map_err(|e| e.message)?;
            parse_cli_info(info)
        })
    }

    pub fn set_agent_use_system_cli(
        &self,
        agent_id: String,
        enabled: bool,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.run(|e| e, move |core| async move {
            ops::set_agent_use_system_cli(&core, agent_id, enabled).await
        })
    }

    pub fn adapter_info(
        &self,
        agent_id: String,
    ) -> impl Future<Output = Result<Option<(String, String)>, String>> + Send + 'static {
        self.run(|e| e, move |core| async move { ops::adapter_info(&core, agent_id).await })
    }

    pub fn adapter_check(
        &self,
        agent_id: String,
    ) -> impl Future<Output = Result<AdapterCheck, String>> + Send + 'static {
        self.run(|e| e, move |core| async move { agents::adapter_check(core.config_dir(), &agent_id).await })
    }

    pub fn adapter_update(
        &self,
        agent_id: String,
        version: String,
    ) -> impl Future<Output = Result<(), String>> + Send + 'static {
        self.run(|e| e, move |core| async move { ops::adapter_update(&core, agent_id, version).await })
    }

    pub fn migrate_orphans(&self) -> impl Future<Output = Result<Vec<MigrateOrphan>, String>> + Send + 'static {
        self.run(|e| e, |core| async move { migrate::migrate_orphans(&core).await.map_err(|e| e.message) })
    }

    pub fn migrate_scan(
        &self,
        workspace: String,
    ) -> impl Future<Output = Result<MigrateScan, String>> + Send + 'static {
        self.run(|e| e, move |core| async move { migrate::migrate_scan(&core, workspace).await.map_err(|e| e.message) })
    }

    pub fn migrate_apply(
        &self,
        old_path: String,
        new_path: String,
        workspace: Option<String>,
    ) -> impl Future<Output = Result<MigrateSummary, String>> + Send + 'static {
        self.run(|e| e, move |core| async move {
            migrate::migrate_apply(&core, old_path, new_path, workspace).await.map_err(|e| e.message)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use crate::{Backend, Dirs};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let id = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("baton-admin-agents-{name}-{}-{id}", std::process::id()));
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

    #[test]
    fn config_path_adapter_and_system_cli() {
        let tmp = TempDir::new("config");
        let (backend, _rx) = Backend::start(tmp.dirs(), "0.1.0").unwrap();
        let admin = backend.admin();

        let path = admin.agents_config_path();
        assert!(path.ends_with("agents.json"));

        let pin = futures_executor::block_on(admin.adapter_info("claude".into())).unwrap();
        let (pkg, _old) = pin.expect("claude has a pinned adapter");
        futures_executor::block_on(admin.adapter_update("claude".into(), "9.9.9".into())).unwrap();
        let updated = futures_executor::block_on(admin.adapter_info("claude".into())).unwrap();
        assert_eq!(updated, Some((pkg, "9.9.9".into())));

        futures_executor::block_on(admin.set_agent_use_system_cli("claude".into(), false)).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        let defs: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let claude = defs.as_array().unwrap().iter().find(|d| d["id"] == "claude").unwrap();
        assert_eq!(claude["useSystemCli"], false);
    }
}
