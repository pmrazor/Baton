//! Baton's backend, shared by every front end: agent processes, agent mode,
//! worktrees, files, git, history, terminals. It knows nothing about the UI
//! toolkit (it must not depend on tauri); front ends call [`start`] and get
//! events through an [`EventSink`].

pub mod acp;
pub mod agents;
pub mod atomic;
pub mod attachments;
pub mod context;
pub mod edit_history;
pub mod extensions;
pub mod files;
pub mod git;
pub mod gitblame;
pub mod gitdiff;
pub mod guide;
pub mod history;
pub mod hub;
pub mod import;
pub mod lang_servers;
pub mod legacy;
pub mod login;
pub mod mcp;
pub mod migrate;
pub mod move_in;
pub mod ops;
pub mod orchestra;
pub mod profiles;
pub mod search;
pub mod shell_env;
pub mod teams;
pub mod terminal;
pub mod ui_settings;
pub mod usage;
pub mod worktree;

use std::sync::Arc;

pub use context::{Core, Dirs, EventSink, Options};

use hub::Hub;
use orchestra::Orchestra;
use profiles::Profiles;
use teams::Teams;
use terminal::Terminals;

/// Load the settings and start the backend. `version` is the app's, `handle`
/// the runtime everything runs on.
///
/// Call [`shell_env::inherit_login_shell_path`] first, while the process is
/// still single-threaded, and `state::<terminal::Terminals>().kill_all()` when
/// the app exits.
pub fn start(
    dirs: Dirs,
    version: &str,
    sink: Arc<dyn EventSink>,
    handle: tokio::runtime::Handle,
    options: Options,
) -> std::io::Result<Core> {
    if options.migrate_legacy {
        legacy::migrate(&dirs.config, &dirs.data);
    }
    let core = Core::new(dirs, version, sink, handle, options);
    let dir = core.config_dir();
    let defs = agents::load_or_init(dir).unwrap_or_else(|e| {
        eprintln!("agents.json 로드 실패, 기본값 사용: {e}");
        agents::default_agents()
    });
    let profiles = Arc::new(Profiles::load(dir, core.data_dir()));
    let options_file = dir.join("agent-options.json");
    let mcp = Arc::new(mcp::McpStore::load(dir));
    core.manage(Hub::new(core.clone(), defs, profiles.clone(), mcp.clone(), options_file));
    core.manage(mcp);
    core.manage(profiles);
    core.manage(Teams::load(dir));
    core.manage(Orchestra::start(core.clone())?);
    core.manage(Terminals::default());
    // Dev aid: BATON_DEBUG_LEAD=<workspace> registers a lead with no
    // chat behind it and prints its MCP endpoint, for testing tools by hand.
    if let Ok(cwd) = std::env::var("BATON_DEBUG_LEAD") {
        let orchestra = core.state::<Orchestra>();
        let (token, mcp) = orchestra.register_lead("claude", &cwd, teams::AUTO_TEAM, Some("debug-lead".into()));
        eprintln!("BATON_DEBUG_LEAD token={token} mcp={mcp}");
    }
    Ok(core)
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::context::tests::Recorder;

    /// `start` on a thread with no runtime entered, as in tauri's `setup`: the
    /// state is there and the MCP endpoint answers with the app's version.
    #[test]
    fn starts_outside_a_runtime_and_serves_mcp() {
        let root = std::env::temp_dir().join(format!("baton-start-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = Dirs { config: root.join("config"), data: root.join("data") };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let core = start(dirs, "9.8.7", Arc::<Recorder>::default(), rt.handle().clone(), Options::default()).unwrap();

        assert!(core.config_dir().join("agents.json").is_file());
        assert!(core.try_state::<Hub>().is_some());
        assert!(core.try_state::<Teams>().is_some());
        assert!(core.try_state::<Terminals>().is_some());

        let cwd = root.display().to_string();
        let (_, servers) = core.state::<Orchestra>().register_lead("claude", &cwd, teams::AUTO_TEAM, None);
        let answer: Value = rt.block_on(async {
            let response = extensions::http_client()
                .unwrap()
                .post(servers[0]["url"].as_str().unwrap())
                .header("Authorization", servers[0]["headers"][0]["value"].as_str().unwrap())
                .header("Content-Type", "application/json")
                .body(json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }).to_string())
                .send()
                .await
                .unwrap();
            serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
        });
        assert_eq!(answer["result"]["serverInfo"]["version"], "9.8.7");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_with_migrate_legacy_false_skips_agenthub_copy() {
        let root = std::env::temp_dir().join(format!("baton-start-no-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy_dir = root.join("app.agenthub.desktop");
        std::fs::create_dir_all(legacy_dir.join("sessions")).unwrap();
        std::fs::write(legacy_dir.join("agents.json"), r#"[{"id":"legacy-marker"}]"#).unwrap();
        std::fs::write(legacy_dir.join("sessions/old.json"), r#"{"key":"claude:old"}"#).unwrap();

        let app_dir = root.join("app.baton.native");
        let dirs = Dirs { config: app_dir.clone(), data: app_dir.clone() };
        let options = Options { migrate_legacy: false, sessions_dir: "native-sessions" };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let core = start(dirs, "0.1.0", Arc::<Recorder>::default(), rt.handle().clone(), options).unwrap();

        assert_eq!(core.options(), options);
        assert!(!app_dir.join("sessions").exists());
        let agents_text = std::fs::read_to_string(app_dir.join("agents.json")).unwrap();
        assert!(!agents_text.contains("legacy-marker"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn start_with_default_options_migrates_agenthub() {
        let root = std::env::temp_dir().join(format!("baton-start-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let legacy_dir = root.join("app.agenthub.desktop");
        std::fs::create_dir_all(legacy_dir.join("sessions")).unwrap();
        std::fs::write(legacy_dir.join("sessions/old.json"), r#"{"key":"claude:old"}"#).unwrap();

        let app_dir = root.join("app.baton.desktop");
        let dirs = Dirs { config: app_dir.clone(), data: app_dir.clone() };
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let core = start(dirs, "0.1.0", Arc::<Recorder>::default(), rt.handle().clone(), Options::default()).unwrap();

        assert_eq!(core.options(), Options::default());
        assert!(app_dir.join("sessions/old.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }
}
