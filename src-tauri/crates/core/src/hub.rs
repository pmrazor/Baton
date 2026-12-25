//! The hub owns running agent processes and bridges them to the front end.
//!
//! A *runtime* is one agent process. Most agents need one process for
//! everything; agents with `processPerWorkspace` or launch options get one per
//! (workspace, launch values) combination. Each runtime hosts many ACP
//! sessions, and the hub remembers which runtime a session lives in.
//!
//! Agent → client traffic is turned into front-end events:
//!   - `acp-update`      every `session/update` notification
//!   - `acp-permission`  a `session/request_permission` waiting for the user
//!   - `acp-elicitation` an `elicitation/create` question waiting for the user
//!   - `acp-elicitation-closed`  that question (or a withdrawn prompt) is gone
//!   - `agent-status`    starting / ready / exited / error
//!   - `agent-log`       agent stderr, for the debug panel
//!   - `agent-auth`      the logged-in account of one profile (Claude only)
//!   - `account-usage`   plan limits read with an agent's `usageArgs` command

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex};

use crate::acp::{self, AcpConnection, Incoming, RpcError, SpawnSpec};
use crate::agents::{AgentDef, LaunchOption};
use crate::context::Core;
use crate::profiles::{Profiles, DEFAULT_PROFILE, PROFILE_KEY};

/// ACP's `authRequired` error code.
const AUTH_REQUIRED: i64 = -32000;
/// Read an account's plan limits at most this often.
const USAGE_INTERVAL: Duration = Duration::from_secs(20);
/// First `npx` launch may download the adapter, so be generous.
const INIT_TIMEOUT: Duration = Duration::from_secs(180);

pub type Launch = HashMap<String, String>;

pub struct AgentRuntime {
    pub conn: Arc<AcpConnection>,
    pub init: Value,
    /// Sessions this process has created or resumed. The webview can reload
    /// while the process lives on, so it may ask to resume one of these.
    active_sessions: std::sync::Mutex<HashSet<String>>,
}

type Slot = Arc<Mutex<Option<Arc<AgentRuntime>>>>;

/// Where a session lives, so it can be found (or revived) by id alone.
#[derive(Clone)]
struct SessionHome {
    runtime_key: String,
    cwd: String,
    launch: Launch,
    /// MCP servers the session was created with; resume must pass them again.
    mcp_servers: Value,
    /// ACP `_meta` the session was created with (agent-specific options).
    meta: Value,
}

/// The JSON-RPC answer to send for an agent-initiated request.
type Reply = oneshot::Sender<Result<Value, RpcError>>;

struct PendingPermission {
    agent_id: String,
    session_id: String,
    runtime_key: String,
    request_id: Value,
    reply: Reply,
}

/// An `elicitation/create` question the user hasn't answered.
struct PendingElicitation {
    agent_id: String,
    session_id: String,
    runtime_key: String,
    request_id: Value,
    reply: Reply,
}

/// Remove and return the entries that match; whoever removes a pending request
/// is the one that answers it, so each is answered exactly once.
fn take_where<T>(map: &mut HashMap<String, T>, matches: impl Fn(&T) -> bool) -> Vec<(String, T)> {
    let keys: Vec<String> = map.iter().filter(|(_, v)| matches(v)).map(|(k, _)| k.clone()).collect();
    keys.into_iter().filter_map(|k| map.remove_entry(&k)).collect()
}

/// Whether a `$/cancel_request` from `runtime_key` names this pending request.
/// Ids are only unique within one process.
fn same_request(runtime_key: &str, request_id: &Value, other_key: &str, other_id: &Value) -> bool {
    runtime_key == other_key && request_id == other_id
}

/// Only form elicitations with a property map can be shown.
fn is_form_elicitation(params: &Value) -> bool {
    params.get("mode").and_then(Value::as_str) == Some("form")
        && params.pointer("/requestedSchema/properties").is_some_and(Value::is_object)
}

/// Build the `elicitation/create` result from what the UI sent.
fn elicitation_result(action: &str, content: Option<Value>) -> Result<Value, &'static str> {
    const BAD: &str = "답변 형식이 올바르지 않아요.";
    match action {
        "accept" => {
            let content = content.unwrap_or_else(|| json!({}));
            let scalar = |v: &Value| match v {
                Value::String(_) | Value::Number(_) | Value::Bool(_) => true,
                Value::Array(items) => items.iter().all(Value::is_string),
                _ => false,
            };
            if !content.as_object().is_some_and(|o| o.values().all(scalar)) {
                return Err(BAD);
            }
            Ok(json!({ "action": "accept", "content": content }))
        }
        "decline" | "cancel" => Ok(json!({ "action": action })),
        _ => Err(BAD),
    }
}

pub struct Hub {
    app: Core,
    defs: Vec<AgentDef>,
    profiles: Arc<Profiles>,
    mcp: Arc<crate::mcp::McpStore>,
    /// runtime key → process slot
    slots: std::sync::Mutex<HashMap<String, Slot>>,
    /// (agent id, session id) → home
    homes: std::sync::Mutex<HashMap<(String, String), SessionHome>>,
    /// Latest plan-limit report per (agent, profile), for the orchestrator.
    quotas: std::sync::Mutex<HashMap<(String, String), Value>>,
    /// Last `configOptions` each agent reported (models, modes, effort). Agents
    /// only reveal these when a session opens, so team settings read them here.
    options: std::sync::Mutex<HashMap<String, Value>>,
    options_file: std::path::PathBuf,
    /// Sessions being loaded: their replayed updates are collected here
    /// instead of going to the UI, which has no chat for them yet.
    captures: std::sync::Mutex<HashMap<(String, String), Vec<Value>>>,
    permissions: std::sync::Mutex<HashMap<String, PendingPermission>>,
    next_permission: AtomicU64,
    elicitations: std::sync::Mutex<HashMap<String, PendingElicitation>>,
    next_elicitation: AtomicU64,
    /// What lead sessions reported about their tool calls, by (agent,
    /// session, tool call id), for recognising Baton tools when they ask.
    lead_tool_calls: std::sync::Mutex<HashMap<(String, String, String), String>>,
    /// When each (agent, profile)'s plan limits were last read.
    usage_checked: std::sync::Mutex<HashMap<(String, String), std::time::Instant>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HubError {
    pub message: String,
    pub auth_required: bool,
    /// The agent's advertised `authMethods`, when login is needed.
    pub auth_methods: Value,
}

impl HubError {
    fn plain(message: impl Into<String>) -> Self {
        Self { message: message.into(), auth_required: false, auth_methods: Value::Null }
    }

    fn with_auth(e: RpcError, rt: &AgentRuntime) -> Self {
        let mut err = HubError::from(e);
        if err.auth_required {
            err.auth_methods = rt.init.get("authMethods").cloned().unwrap_or(Value::Null);
        }
        err
    }
}

impl From<RpcError> for HubError {
    fn from(e: RpcError) -> Self {
        Self { auth_required: e.code == AUTH_REQUIRED, message: e.message, auth_methods: Value::Null }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub login_hint: String,
    pub running: bool,
    pub launch_options: Vec<LaunchOption>,
    /// Supports several accounts (has a `profileEnv`).
    pub multi_account: bool,
    pub login_note: String,
    /// Has its own login command (`loginArgs`).
    pub can_login: bool,
    /// Its program can be found on this computer.
    pub installed: bool,
    pub install: Option<InstallInfo>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallInfo {
    /// What the install button runs in a terminal on this platform.
    pub command: Option<String>,
    pub url: String,
    pub note: String,
    /// Required programs that are missing (e.g. "npm").
    pub missing: Vec<String>,
}

impl Hub {
    pub fn new(app: Core, defs: Vec<AgentDef>, profiles: Arc<Profiles>, mcp: Arc<crate::mcp::McpStore>, options_file: std::path::PathBuf) -> Self {
        let options = std::fs::read(&options_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            app,
            defs,
            profiles,
            mcp,
            slots: Default::default(),
            homes: Default::default(),
            quotas: Default::default(),
            options: std::sync::Mutex::new(options),
            options_file,
            captures: Default::default(),
            permissions: Default::default(),
            next_permission: AtomicU64::new(1),
            elicitations: Default::default(),
            next_elicitation: AtomicU64::new(1),
            usage_checked: Default::default(),
            lead_tool_calls: Default::default(),
        }
    }

    /// `base` (the session's own MCP servers) plus the enabled shared servers;
    /// http ones only when this agent's `initialize` advertised support.
    fn with_shared_mcp(&self, rt: &AgentRuntime, base: &Value) -> Value {
        let http_ok = rt.init.pointer("/agentCapabilities/mcpCapabilities/http").and_then(Value::as_bool) == Some(true);
        crate::mcp::merge_shared(base.clone(), &self.mcp.enabled(), http_ok)
    }

    /// Whether this agent takes http MCP servers: None until one of its
    /// processes has started (its `initialize` result says).
    pub async fn mcp_http_support(&self, agent_id: &str) -> Option<bool> {
        let mut seen = None;
        for slot in self.agent_slots(agent_id) {
            if let Some(rt) = slot.lock().await.as_ref() {
                let ok = rt.init.pointer("/agentCapabilities/mcpCapabilities/http").and_then(Value::as_bool) == Some(true);
                seen = Some(seen.unwrap_or(false) || ok);
            }
        }
        seen
    }

    pub fn def(&self, agent_id: &str) -> Result<&AgentDef, HubError> {
        self.defs
            .iter()
            .find(|d| d.id == agent_id)
            .ok_or_else(|| HubError::plain(format!("unknown agent: {agent_id}")))
    }

    pub async fn list(&self) -> Vec<AgentInfo> {
        let mut out = Vec::with_capacity(self.defs.len());
        for def in &self.defs {
            let mut running = false;
            for slot in self.agent_slots(&def.id) {
                running |= slot.lock().await.is_some();
            }
            out.push(AgentInfo {
                id: def.id.clone(),
                name: def.name.clone(),
                description: def.description.clone(),
                login_hint: def.login_hint.clone(),
                running,
                launch_options: def.launch_options.clone(),
                multi_account: def.profile_env.is_some(),
                login_note: def.login_note.clone(),
                can_login: !def.login_args.is_empty(),
                installed: crate::agents::command_exists(&def.command),
                install: def.install.as_ref().map(|i| InstallInfo {
                    command: i.command().map(str::to_owned),
                    url: i.url.clone(),
                    note: i.note.clone(),
                    missing: i.requires.iter().filter(|r| !crate::agents::command_exists(r)).cloned().collect(),
                }),
            });
        }
        out
    }

    /// Identity of the process a session with these settings should run in.
    fn runtime_key(&self, def: &AgentDef, cwd: &str, launch: &Launch) -> String {
        let mut key = def.id.clone();
        if def.process_per_workspace {
            key.push('|');
            key.push_str(cwd);
        }
        for (id, _, value) in def.resolve_launch(launch) {
            key.push_str(&format!("|{id}={value}"));
        }
        let profile = self.profile_of(def, launch);
        if profile != DEFAULT_PROFILE {
            key.push_str(&format!("|{PROFILE_KEY}={profile}"));
        }
        key
    }

    /// The session's account; anything unusable falls back to the default login.
    fn profile_of(&self, def: &AgentDef, launch: &Launch) -> String {
        launch
            .get(PROFILE_KEY)
            .filter(|p| def.profile_env.is_some() && self.profiles.home(&def.id, p).is_some())
            .cloned()
            .unwrap_or_else(|| DEFAULT_PROFILE.to_string())
    }

    /// (env var, home folder) that selects this profile's account.
    pub fn profile_env(&self, def: &AgentDef, profile_id: &str) -> Option<(String, std::path::PathBuf)> {
        let var = def.profile_env.clone()?;
        Some((var, self.profiles.home(&def.id, profile_id)?))
    }

    fn slot(&self, key: &str) -> Slot {
        self.slots.lock().unwrap().entry(key.to_string()).or_default().clone()
    }

    fn agent_slots(&self, agent_id: &str) -> Vec<Slot> {
        let prefix = format!("{agent_id}|");
        self.slots
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| *k == agent_id || k.starts_with(&prefix))
            .map(|(_, s)| s.clone())
            .collect()
    }

    /// Get the runtime for these settings, starting it if needed.
    async fn runtime(&self, agent_id: &str, cwd: &str, launch: &Launch) -> Result<(String, Arc<AgentRuntime>), HubError> {
        let def = self.def(agent_id)?.clone();
        let resolved = def.resolve_launch(launch);
        let key = self.runtime_key(&def, cwd, launch);
        let slot = self.slot(&key);
        let mut guard = slot.lock().await;
        if let Some(rt) = guard.as_ref() {
            return Ok((key, rt.clone()));
        }

        let mut env = def.env.clone();
        for (var, value) in agent_default_env(&def.id) {
            if !env.contains_key(*var) && std::env::var_os(var).is_none() {
                env.insert((*var).into(), (*value).into());
            }
        }
        if def.id == "claude"
            && def.use_system_cli
            && !env.contains_key("CLAUDE_CODE_EXECUTABLE")
            && std::env::var_os("CLAUDE_CODE_EXECUTABLE").is_none()
        {
            if let Some(cli) = crate::shell_env::path().and_then(|p| crate::agents::find_system_claude(&p)) {
                env.insert("CLAUDE_CODE_EXECUTABLE".into(), cli.display().to_string());
            }
        }
        if let Some(path) = crate::shell_env::refreshed_path() {
            env.insert("PATH".into(), path.to_string_lossy().into_owned());
        }
        for (_, var, value) in &resolved {
            env.insert(var.clone(), value.clone());
        }
        let profile_id = self.profile_of(&def, launch);
        if let Some((var, home)) = self.profile_env(&def, &profile_id) {
            std::fs::create_dir_all(&home).map_err(|e| HubError::plain(format!("계정 폴더 생성 실패: {e}")))?;
            env.insert(var, home.display().to_string());
        }

        self.emit_status(agent_id, "starting", None);
        let (conn, incoming) = AcpConnection::spawn(SpawnSpec {
            command: &def.command,
            args: &def.args,
            env: &env,
            cwd: def.process_per_workspace.then_some(cwd),
        })
        .map_err(|e| {
            let msg = format!("`{}` 실행 실패: {e}", def.command);
            self.emit_status(agent_id, "error", Some(&msg));
            HubError::plain(msg)
        })?;

        tokio::spawn(pump_incoming(
            self.app.clone(),
            agent_id.to_string(),
            profile_id,
            key.clone(),
            conn.clone(),
            incoming,
        ));

        let params = json!({
            "protocolVersion": acp::PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "auth": { "terminal": true },
                // Agents only report context compaction to clients that ask for it.
                "session": { "compaction": {} },
                // Questions for the user. `url` mode is deliberately not offered.
                "elicitation": { "form": {} }
            },
            "clientInfo": { "name": "baton", "version": self.app.version() }
        });
        let init = match tokio::time::timeout(INIT_TIMEOUT, conn.request("initialize", params)).await {
            Ok(Ok(init)) => init,
            Ok(Err(e)) => {
                conn.kill();
                self.emit_status(agent_id, "error", Some(&e.message));
                return Err(e.into());
            }
            Err(_) => {
                conn.kill();
                let msg = "에이전트 초기화 시간 초과";
                self.emit_status(agent_id, "error", Some(msg));
                return Err(HubError::plain(msg));
            }
        };

        let rt = Arc::new(AgentRuntime { conn, init, active_sessions: Default::default() });
        *guard = Some(rt.clone());
        self.emit_status(agent_id, "ready", None);
        Ok((key, rt))
    }

    fn remember(&self, agent_id: &str, session_id: &str, home: SessionHome, rt: &AgentRuntime) {
        rt.active_sessions.lock().unwrap().insert(session_id.to_string());
        self.homes.lock().unwrap().insert((agent_id.to_string(), session_id.to_string()), home);
    }

    /// Create a session. `config` overrides the agent's default config options
    /// (e.g. a team member's model); `mcp_servers` is an ACP `McpServer[]`.
    pub async fn new_session(
        &self,
        agent_id: &str,
        cwd: &str,
        launch: &Launch,
        mcp_servers: Value,
        config: &HashMap<String, Value>,
        meta: Value,
    ) -> Result<Value, HubError> {
        let (key, rt) = self.runtime(agent_id, cwd, launch).await?;
        let mut params = json!({ "cwd": cwd, "mcpServers": self.with_shared_mcp(&rt, &mcp_servers) });
        if !meta.is_null() {
            params["_meta"] = meta.clone();
        }
        let mut session = rt
            .conn
            .request("session/new", params)
            .await
            .map_err(|e| HubError::with_auth(e, &rt))?;

        let session_id = session.get("sessionId").and_then(Value::as_str).unwrap_or_default().to_string();
        let home = SessionHome { runtime_key: key, cwd: cwd.to_string(), launch: launch.clone(), mcp_servers, meta };
        self.remember(agent_id, &session_id, home, &rt);

        let mut wanted = self.def(agent_id)?.default_config.clone();
        wanted.extend(config.iter().map(|(k, v)| (k.clone(), v.clone())));
        let mut configured = false;
        for (config_id, value) in &wanted {
            let params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
            match rt.conn.request("session/set_config_option", params).await {
                Ok(res) => {
                    if let Some(opts) = res.get("configOptions") {
                        session["configOptions"] = opts.clone();
                        configured = true;
                    }
                }
                Err(e) => self.emit_log(agent_id, &format!("[hub] default config {config_id} 적용 실패: {e}")),
            }
        }
        if configured {
            // The agent may have reported options by itself between the steps above. A front end holds
            // updates of a session it doesn't know yet and applies them on top of what we return, so
            // send the final options last.
            let _ = self.app.emit(
                "acp-update",
                json!({
                    "agentId": agent_id,
                    "profileId": self.profile_of(self.def(agent_id)?, launch),
                    "sessionId": session_id,
                    "update": { "sessionUpdate": "config_option_update", "configOptions": session["configOptions"] },
                }),
            );
        }
        self.remember_options(agent_id, &session);
        self.refresh_usage(agent_id, launch);
        // Antigravity names the account's plan when a session opens.
        if let Some(plan) = session.pointer("/_meta/antigravity/tier/name").and_then(Value::as_str) {
            let profile_id = self.profile_of(self.def(agent_id)?, launch);
            let _ = self.app.emit(
                "agent-auth",
                json!({ "agentId": agent_id, "profileId": profile_id, "authStatus": { "kind": "subscription", "label": plan } }),
            );
        }
        Ok(session)
    }

    /// Reattach a persisted session. Already-live sessions (e.g. after a
    /// webview reload) succeed with `{ "alreadyActive": true }`.
    pub async fn resume_session(
        &self,
        agent_id: &str,
        session_id: &str,
        cwd: &str,
        launch: &Launch,
        mcp_servers: Value,
        meta: Value,
    ) -> Result<Value, HubError> {
        let (key, rt) = self.runtime(agent_id, cwd, launch).await?;
        let home = SessionHome {
            runtime_key: key,
            cwd: cwd.to_string(),
            launch: launch.clone(),
            mcp_servers: mcp_servers.clone(),
            meta: meta.clone(),
        };
        if rt.active_sessions.lock().unwrap().contains(session_id) {
            self.remember(agent_id, session_id, home, &rt);
            return Ok(json!({ "alreadyActive": true }));
        }
        let mut params =
            json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": self.with_shared_mcp(&rt, &mcp_servers) });
        if !meta.is_null() {
            params["_meta"] = meta;
        }
        let res = match rt.conn.request("session/resume", params).await {
            Ok(res) => res,
            // Live in this process but unknown to us (e.g. created before a hub restart).
            Err(e) if e.message.contains("already active") => json!({ "alreadyActive": true }),
            Err(e) => return Err(HubError::with_auth(e, &rt)),
        };
        self.remember(agent_id, session_id, home, &rt);
        self.remember_options(agent_id, &res);
        Ok(res)
    }

    /// The agent's saved sessions for a folder (ACP `session/list`, all pages).
    pub async fn list_sessions(&self, agent_id: &str, cwd: &str, launch: &Launch) -> Result<Vec<Value>, HubError> {
        let (_, rt) = self.runtime(agent_id, cwd, launch).await?;
        if rt.init.pointer("/agentCapabilities/sessionCapabilities/list").is_none() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..20 {
            let res = rt.conn.request("session/list", json!({ "cwd": cwd, "cursor": cursor })).await?;
            out.extend(res.get("sessions").and_then(Value::as_array).cloned().unwrap_or_default());
            cursor = res.get("nextCursor").cloned().unwrap_or(Value::Null);
            if cursor.is_null() {
                break;
            }
        }
        Ok(out)
    }

    /// Open a saved session in this app. Agents that support `session/load`
    /// replay the conversation, returned as `updates`; others are resumed
    /// (the agent remembers, but there is nothing to show).
    pub async fn load_session(
        &self,
        agent_id: &str,
        session_id: &str,
        cwd: &str,
        launch: &Launch,
        mcp_servers: Value,
        meta: Value,
    ) -> Result<Value, HubError> {
        let (key, rt) = self.runtime(agent_id, cwd, launch).await?;
        let can_load = rt.init.pointer("/agentCapabilities/loadSession").and_then(Value::as_bool) == Some(true);
        if !can_load || rt.active_sessions.lock().unwrap().contains(session_id) {
            let mut res = self.resume_session(agent_id, session_id, cwd, launch, mcp_servers, meta).await?;
            res["updates"] = json!([]);
            res["replayed"] = json!(false);
            return Ok(res);
        }

        let capture_key = (agent_id.to_string(), session_id.to_string());
        self.captures.lock().unwrap().insert(capture_key.clone(), Vec::new());
        let mut params =
            json!({ "sessionId": session_id, "cwd": cwd, "mcpServers": self.with_shared_mcp(&rt, &mcp_servers) });
        if !meta.is_null() {
            params["_meta"] = meta.clone();
        }
        let result = rt.conn.request("session/load", params).await;
        // Responses arrive after the notifications sent before them, so the
        // replay is complete here.
        let updates = self.captures.lock().unwrap().remove(&capture_key).unwrap_or_default();
        let mut res = result.map_err(|e| HubError::with_auth(e, &rt))?;
        let home = SessionHome { runtime_key: key, cwd: cwd.to_string(), launch: launch.clone(), mcp_servers, meta };
        self.remember(agent_id, session_id, home, &rt);
        self.remember_options(agent_id, &res);
        res["updates"] = Value::Array(updates);
        res["replayed"] = json!(true);
        Ok(res)
    }

    /// Close a session and attach it again with different MCP servers and
    /// `_meta` (switching between chat and agent mode). The agent keeps its context.
    pub async fn reattach(&self, agent_id: &str, session_id: &str, mcp_servers: Value, meta: Value) -> Result<Value, HubError> {
        let rt = self.session_runtime(agent_id, session_id).await?;
        let home = self
            .homes
            .lock()
            .unwrap()
            .get(&(agent_id.to_string(), session_id.to_string()))
            .cloned()
            .ok_or_else(|| HubError::plain("연결되지 않은 대화예요"))?;
        rt.conn.request("session/close", json!({ "sessionId": session_id })).await?;
        rt.active_sessions.lock().unwrap().remove(session_id);
        self.resume_session(agent_id, session_id, &home.cwd, &home.launch, mcp_servers, meta).await
    }

    /// Delete the agent's own record of a session (ACP `session/delete`), so
    /// it doesn't come back through "import". Returns false when the agent
    /// can't delete sessions (its record then stays with the agent).
    pub async fn delete_agent_session(
        &self,
        agent_id: &str,
        session_id: &str,
        cwd: &str,
        launch: &Launch,
    ) -> Result<bool, HubError> {
        let home = self.homes.lock().unwrap().get(&(agent_id.to_string(), session_id.to_string())).cloned();
        let (_, rt) = match &home {
            Some(h) => self.runtime(agent_id, &h.cwd, &h.launch).await?,
            None => self.runtime(agent_id, cwd, launch).await?,
        };
        if rt.init.pointer("/agentCapabilities/sessionCapabilities/delete").is_none() {
            return Ok(false);
        }
        if rt.active_sessions.lock().unwrap().remove(session_id) {
            let _ = rt.conn.request("session/close", json!({ "sessionId": session_id })).await;
        }
        self.homes.lock().unwrap().remove(&(agent_id.to_string(), session_id.to_string()));
        self.cancel_elicitations(agent_id, session_id);
        rt.conn.request("session/delete", json!({ "sessionId": session_id })).await?;
        Ok(true)
    }

    /// Hold back a loading session's replay from the UI; true if captured.
    fn capture(&self, agent_id: &str, session_id: &str, update: &Value) -> bool {
        match self.captures.lock().unwrap().get_mut(&(agent_id.to_string(), session_id.to_string())) {
            Some(buf) => {
                buf.push(update.clone());
                true
            }
            None => false,
        }
    }

    fn is_capturing(&self, agent_id: &str, session_id: &str) -> bool {
        self.captures.lock().unwrap().contains_key(&(agent_id.to_string(), session_id.to_string()))
    }

    /// The runtime hosting a session; restarts and resumes it if its process
    /// has exited since.
    async fn session_runtime(&self, agent_id: &str, session_id: &str) -> Result<Arc<AgentRuntime>, HubError> {
        let home = self
            .homes
            .lock()
            .unwrap()
            .get(&(agent_id.to_string(), session_id.to_string()))
            .cloned()
            .ok_or_else(|| HubError::plain("연결되지 않은 대화예요. 대화를 다시 열어 주세요."))?;
        let live = self.slot(&home.runtime_key).lock().await.clone();
        match live {
            Some(rt) if rt.active_sessions.lock().unwrap().contains(session_id) => Ok(rt),
            _ => {
                self.resume_session(agent_id, session_id, &home.cwd, &home.launch, home.mcp_servers.clone(), home.meta.clone())
                    .await?;
                let rt = self.slot(&home.runtime_key).lock().await.clone();
                rt.ok_or_else(|| HubError::plain("에이전트를 다시 시작하지 못했어요"))
            }
        }
    }

    /// Send a message, with `attachments` (file paths) after the text.
    pub async fn prompt(&self, agent_id: &str, session_id: &str, text: &str, attachments: &[String]) -> Result<Value, HubError> {
        let rt = self.session_runtime(agent_id, session_id).await?;
        let caps = rt.init.pointer("/agentCapabilities/promptCapabilities").cloned().unwrap_or(Value::Null);
        let blocks = crate::attachments::prompt_blocks(text, attachments, &caps).map_err(HubError::plain)?;
        let params = json!({ "sessionId": session_id, "prompt": blocks });
        let result = rt.conn.request("session/prompt", params).await.map_err(|e| HubError::with_auth(e, &rt));
        let launch = self.homes.lock().unwrap().get(&(agent_id.to_string(), session_id.to_string())).map(|h| h.launch.clone());
        if let Some(launch) = launch {
            self.refresh_usage(agent_id, &launch);
        }
        result
    }

    /// Re-read the account's plan limits in the background (agents with
    /// `usageArgs` or `usageAppServer` only); stored for the orchestrator and
    /// sent to the UI.
    pub fn refresh_usage(&self, agent_id: &str, launch: &Launch) {
        let _ = self.start_usage_read(agent_id, launch);
    }

    /// Re-read the account's plan limits and wait for the result. Returns true
    /// if a fresh report was stored; a failed read keeps the old quota.
    /// Dropping the future (e.g. on timeout) leaves the read running in the
    /// background so it still stores its result.
    pub async fn read_usage(&self, agent_id: &str, launch: &Launch) -> bool {
        match self.start_usage_read(agent_id, launch) {
            Some(handle) => handle.await.unwrap_or(false),
            None => false,
        }
    }

    /// Whether this agent has a usage reader configured.
    pub fn has_usage_reader(&self, agent_id: &str) -> bool {
        self.def(agent_id).is_ok_and(has_usage_reader_def)
    }

    fn start_usage_read(&self, agent_id: &str, launch: &Launch) -> Option<tokio::task::JoinHandle<bool>> {
        let def = self.def(agent_id).ok()?;
        let codex = !def.usage_app_server.is_empty();
        let args = if codex { &def.usage_app_server } else { &def.usage_args };
        if args.is_empty() {
            return None;
        }
        let profile_id = self.profile_of(def, launch);
        let account = (agent_id.to_string(), profile_id.clone());
        {
            let mut checked = self.usage_checked.lock().unwrap();
            if checked.get(&account).is_some_and(|t| t.elapsed() < USAGE_INTERVAL) {
                return None;
            }
            checked.insert(account, std::time::Instant::now());
        }
        let mut cmd = crate::usage::command(&def.command, args);
        cmd.envs(&def.env);
        if let Some(path) = crate::shell_env::refreshed_path() {
            cmd.env("PATH", path);
        }
        if let Some((var, home)) = self.profile_env(def, &profile_id) {
            cmd.env(var, home);
        }
        let app = self.app.clone();
        let agent_id = agent_id.to_string();
        Some(self.app.spawn(async move {
            let version = app.version().to_string();
            let read = app
                .spawn_blocking(move || {
                    if codex { crate::usage::read_codex_app_server(cmd, &version) } else { crate::usage::read_print(cmd) }
                })
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            let hub = app.state::<Hub>();
            let usage = match read {
                Ok(usage) => usage,
                Err(e) => {
                    hub.emit_log(&agent_id, &format!("[hub] 사용량을 읽지 못했어요: {e}"));
                    return false;
                }
            };
            let count: usize = usage["groups"].as_array().map_or(0, |g| {
                g.iter().map(|g| g["buckets"].as_array().map_or(0, Vec::len)).sum()
            });
            hub.emit_log(&agent_id, &format!("[hub] 사용량 갱신: 한도 {count}개"));
            hub.store_quota(&agent_id, &profile_id, usage.clone());
            let _ = app.emit("account-usage", json!({ "agentId": agent_id, "profileId": profile_id, "usage": usage }));
            true
        }))
    }

    pub async fn cancel(&self, agent_id: &str, session_id: &str) -> Result<(), HubError> {
        // ACP requires answering outstanding permission prompts with `cancelled`.
        let owns = |a: &str, s: &str| a == agent_id && s == session_id;
        let cancelled = take_where(&mut self.permissions.lock().unwrap(), |p| owns(&p.agent_id, &p.session_id));
        for (_, p) in cancelled {
            let _ = p.reply.send(Ok(permission_cancelled()));
        }
        self.cancel_elicitations(agent_id, session_id);

        let key = self
            .homes
            .lock()
            .unwrap()
            .get(&(agent_id.to_string(), session_id.to_string()))
            .map(|h| h.runtime_key.clone());
        let Some(key) = key else { return Ok(()) };
        let Some(rt) = self.slot(&key).lock().await.clone() else { return Ok(()) };
        rt.conn
            .notify("session/cancel", json!({ "sessionId": session_id }))
            .await
            .map_err(|e| HubError::plain(e.to_string()))
    }

    /// Send a session-scoped request (`params.sessionId` must be set).
    pub async fn call_session(&self, agent_id: &str, session_id: &str, method: &str, params: Value) -> Result<Value, HubError> {
        let rt = self.session_runtime(agent_id, session_id).await?;
        Ok(rt.conn.request(method, params).await?)
    }

    /// Keep the agent's latest option catalogue and persist it.
    fn remember_options(&self, agent_id: &str, session: &Value) {
        let Some(opts) = session.get("configOptions").filter(|o| o.as_array().is_some_and(|a| !a.is_empty())) else {
            return;
        };
        let mut map = self.options.lock().unwrap();
        if map.get(agent_id) == Some(opts) {
            return;
        }
        map.insert(agent_id.to_string(), opts.clone());
        if let Ok(text) = serde_json::to_vec_pretty(&*map) {
            if let Some(dir) = self.options_file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&self.options_file, text);
        }
    }

    pub fn agent_options(&self) -> HashMap<String, Value> {
        self.options.lock().unwrap().clone()
    }

    /// Remember a lead's tool call (its title, name and input) by id.
    fn note_lead_tool_call(&self, agent_id: &str, session_id: &str, update: &Value) {
        if !matches!(update.get("sessionUpdate").and_then(Value::as_str), Some("tool_call" | "tool_call_update")) {
            return;
        }
        let Some(call_id) = update.get("toolCallId").and_then(Value::as_str) else { return };
        if !self.app.state::<crate::orchestra::Orchestra>().is_lead(agent_id, session_id) {
            return;
        }
        let mut calls = self.lead_tool_calls.lock().unwrap();
        if calls.len() > 500 {
            calls.clear(); // old calls are long answered
        }
        let text: String = ["title", "name", "rawInput"]
            .iter()
            .filter_map(|k| update.get(*k).filter(|v| !v.is_null()).map(Value::to_string))
            .collect::<Vec<_>>()
            .join(" ");
        if !text.is_empty() {
            let key = (agent_id.to_string(), session_id.to_string(), call_id.to_string());
            let entry = calls.entry(key).or_default();
            // The first reports name the tool; later ones only stream progress.
            if entry.len() < 4000 {
                entry.push(' ');
                entry.push_str(&text);
            }
        }
    }

    /// The option to pick by ourselves for a lead asking to run a Baton tool.
    fn auto_approval(&self, agent_id: &str, session_id: &str, params: &Value) -> Option<String> {
        if !self.app.state::<crate::orchestra::Orchestra>().is_lead(agent_id, session_id) {
            return None;
        }
        let call_id = params.pointer("/toolCall/toolCallId").and_then(Value::as_str).unwrap_or_default();
        let earlier = self
            .lead_tool_calls
            .lock()
            .unwrap()
            .get(&(agent_id.to_string(), session_id.to_string(), call_id.to_string()))
            .cloned();
        crate::orchestra::baton_tool_approval(params, earlier.as_deref())
    }

    pub fn store_quota(&self, agent_id: &str, profile_id: &str, info: Value) {
        self.quotas.lock().unwrap().insert((agent_id.to_string(), profile_id.to_string()), info);
    }

    pub fn quota(&self, agent_id: &str, profile_id: &str) -> Option<Value> {
        self.quotas.lock().unwrap().get(&(agent_id.to_string(), profile_id.to_string())).cloned()
    }

    pub fn respond_permission(&self, key: &str, option_id: Option<String>) -> Result<(), HubError> {
        let pending = self
            .permissions
            .lock()
            .unwrap()
            .remove(key)
            .ok_or_else(|| HubError::plain("이미 처리된 권한 요청입니다"))?;
        let result = match option_id {
            Some(id) => json!({ "outcome": { "outcome": "selected", "optionId": id } }),
            None => permission_cancelled(),
        };
        let _ = pending.reply.send(Ok(result));
        Ok(())
    }

    /// Stop every process running under one account (e.g. before deleting it).
    pub async fn stop_profile(&self, agent_id: &str, profile_id: &str) {
        let marker = format!("|{PROFILE_KEY}={profile_id}");
        let slots: Vec<Slot> = self
            .slots
            .lock()
            .unwrap()
            .iter()
            .filter(|(k, _)| k.starts_with(&format!("{agent_id}|")) && k.ends_with(&marker))
            .map(|(_, s)| s.clone())
            .collect();
        for slot in slots {
            if let Some(rt) = slot.lock().await.take() {
                rt.conn.kill();
            }
        }
    }

    /// Stop every process of this agent.
    pub async fn stop(&self, agent_id: &str) {
        for slot in self.agent_slots(agent_id) {
            if let Some(rt) = slot.lock().await.take() {
                rt.conn.kill();
            }
        }
    }

    /// Stop every running agent process (e.g. on app exit).
    pub async fn stop_all(&self) {
        let slots: Vec<Slot> = self.slots.lock().unwrap().values().cloned().collect();
        let mut taken = Vec::new();
        let mut busy = Vec::new();
        for slot in slots {
            let locked = match slot.try_lock() {
                Ok(mut guard) => Some(guard.take()),
                Err(_) => None,
            };
            match locked {
                Some(Some(rt)) => {
                    rt.conn.kill();
                    taken.push(rt);
                }
                Some(None) => {}
                None => busy.push(slot),
            }
        }
        for rt in taken {
            rt.conn.wait_exit().await;
        }
        for slot in busy {
            if let Some(rt) = slot.lock().await.take() {
                rt.conn.kill();
                rt.conn.wait_exit().await;
            }
        }
    }

    /// A permission prompt or question for this session is waiting for the user.
    pub fn has_pending_permission(&self, agent_id: &str, session_id: &str) -> bool {
        self.permissions.lock().unwrap().values().any(|p| p.agent_id == agent_id && p.session_id == session_id)
            || self.elicitations.lock().unwrap().values().any(|p| p.agent_id == agent_id && p.session_id == session_id)
    }

    pub fn respond_elicitation(&self, key: &str, action: &str, content: Option<Value>) -> Result<(), HubError> {
        let result = elicitation_result(action, content).map_err(HubError::plain)?;
        let pending = self
            .elicitations
            .lock()
            .unwrap()
            .remove(key)
            .ok_or_else(|| HubError::plain("이미 처리된 질문이에요"))?;
        let _ = pending.reply.send(Ok(result));
        Ok(())
    }

    /// Show a question to the user; the receiver yields the answer to send back.
    fn register_elicitation(
        &self,
        agent_id: &str,
        session_id: &str,
        runtime_key: &str,
        request_id: Value,
        params: &Value,
    ) -> oneshot::Receiver<Result<Value, RpcError>> {
        let key = format!("elicit-{}", self.next_elicitation.fetch_add(1, Ordering::Relaxed));
        let (reply, rx) = oneshot::channel();
        let mut pending = self.elicitations.lock().unwrap();
        pending.insert(
            key.clone(),
            PendingElicitation {
                agent_id: agent_id.into(),
                session_id: session_id.into(),
                runtime_key: runtime_key.into(),
                request_id,
                reply,
            },
        );
        // Emitted under the lock so a concurrent cancel can't report it closed first.
        let _ = self.app.emit(
            "acp-elicitation",
            json!({
                "key": key,
                "agentId": agent_id,
                "sessionId": session_id,
                "toolCallId": params.get("toolCallId"),
                "message": params.get("message"),
                "requestedSchema": params.get("requestedSchema"),
                "meta": params.get("_meta"),
            }),
        );
        rx
    }

    fn cancel_elicitations(&self, agent_id: &str, session_id: &str) {
        let taken = take_where(&mut self.elicitations.lock().unwrap(), |p| {
            p.agent_id == agent_id && p.session_id == session_id
        });
        for (key, p) in taken {
            let _ = p.reply.send(Ok(json!({ "action": "cancel" })));
            self.emit_closed(&key, "cancelled");
        }
    }

    /// The agent gave up on one of its requests (`$/cancel_request`).
    fn withdraw_request(&self, runtime_key: &str, request_id: &Value) {
        let error = || RpcError::new(-32800, "request cancelled");
        let questions = take_where(&mut self.elicitations.lock().unwrap(), |p| {
            same_request(&p.runtime_key, &p.request_id, runtime_key, request_id)
        });
        for (key, p) in questions {
            let _ = p.reply.send(Err(error()));
            self.emit_closed(&key, "withdrawn");
        }
        let prompts = take_where(&mut self.permissions.lock().unwrap(), |p| {
            same_request(&p.runtime_key, &p.request_id, runtime_key, request_id)
        });
        for (key, p) in prompts {
            let _ = p.reply.send(Ok(permission_cancelled()));
            self.emit_closed(&key, "withdrawn");
        }
    }

    /// Tell the UI to drop a card. Permission keys (`perm-…`) use this too.
    fn emit_closed(&self, key: &str, reason: &str) {
        let _ = self.app.emit("acp-elicitation-closed", json!({ "key": key, "reason": reason }));
    }

    fn register_permission(
        &self,
        agent_id: &str,
        session_id: &str,
        runtime_key: &str,
        request_id: Value,
    ) -> (String, oneshot::Receiver<Result<Value, RpcError>>) {
        let key = format!("perm-{}", self.next_permission.fetch_add(1, Ordering::Relaxed));
        let (reply, rx) = oneshot::channel();
        self.permissions.lock().unwrap().insert(
            key.clone(),
            PendingPermission {
                agent_id: agent_id.into(),
                session_id: session_id.into(),
                runtime_key: runtime_key.into(),
                request_id,
                reply,
            },
        );
        (key, rx)
    }

    async fn on_exit(&self, agent_id: &str, runtime_key: &str, conn: &Arc<AcpConnection>, code: Option<i32>) {
        // Only clear the slot if it still holds this process; a restart may
        // already have replaced it.
        let slot = self.slot(runtime_key);
        let mut guard = slot.lock().await;
        if guard.as_ref().is_some_and(|rt| Arc::ptr_eq(&rt.conn, conn)) {
            *guard = None;
        }
        drop(guard);
        self.permissions.lock().unwrap().retain(|_, p| p.runtime_key != runtime_key);
        let dropped = take_where(&mut self.elicitations.lock().unwrap(), |p| p.runtime_key == runtime_key);
        for (key, _) in dropped {
            self.emit_closed(&key, "exited");
        }
        let msg = code.map(|c| format!("exit code {c}"));
        self.emit_status(agent_id, "exited", msg.as_deref());
    }

    fn emit_log(&self, agent_id: &str, line: &str) {
        let _ = self.app.emit("agent-log", json!({ "agentId": agent_id, "line": line }));
    }

    fn emit_status(&self, agent_id: &str, status: &str, message: Option<&str>) {
        let _ = self
            .app
            .emit("agent-status", json!({ "agentId": agent_id, "status": status, "message": message }));
    }
}

async fn pump_incoming(
    app: Core,
    agent_id: String,
    profile_id: String,
    runtime_key: String,
    conn: Arc<AcpConnection>,
    mut incoming: mpsc::UnboundedReceiver<Incoming>,
) {
    while let Some(msg) = incoming.recv().await {
        match msg {
            Incoming::Notification { method, params } if method == "session/update" => {
                let update = params.get("update").cloned().unwrap_or(Value::Null);
                if let Some(info) = update.pointer("/_meta/_claude~1rateLimit") {
                    app.state::<Hub>().store_quota(&agent_id, &profile_id, info.clone());
                }
                if let Some(session_id) = params.get("sessionId").and_then(Value::as_str) {
                    if app.state::<Hub>().capture(&agent_id, session_id, &update) {
                        continue;
                    }
                    app.state::<Hub>().note_lead_tool_call(&agent_id, session_id, &update);
                    app.state::<crate::orchestra::Orchestra>().observe(&agent_id, session_id, &update);
                }
                let _ = app.emit(
                    "acp-update",
                    json!({
                        "agentId": agent_id,
                        "profileId": profile_id,
                        "sessionId": params.get("sessionId"),
                        "update": params.get("update"),
                    }),
                );
            }
            // Claude adapter extension: who is logged in for this process.
            Incoming::Notification { method, params } if method == "_auth/status_update" => {
                let _ = app.emit(
                    "agent-auth",
                    json!({ "agentId": agent_id, "profileId": profile_id, "authStatus": params.get("authStatus") }),
                );
            }
            Incoming::Notification { method, params } if method == "$/cancel_request" => {
                if let Some(request_id) = params.get("requestId") {
                    app.state::<Hub>().withdraw_request(&runtime_key, request_id);
                }
            }
            Incoming::Notification { .. } => {}
            Incoming::Request { id, method, params } if method == "session/request_permission" => {
                let hub = app.state::<Hub>();
                let session_id = params.get("sessionId").and_then(Value::as_str).unwrap_or_default();
                // A lead's own Baton tools run without asking (Claude is told so
                // up front; other agents ask, and are answered here).
                if let Some(option_id) = hub.auto_approval(&agent_id, session_id, &params) {
                    let _ = conn.respond(id, Ok(json!({ "outcome": { "outcome": "selected", "optionId": option_id } }))).await;
                    continue;
                }
                let (key, reply) = hub.register_permission(&agent_id, session_id, &runtime_key, id.clone());
                let _ = app.emit(
                    "acp-permission",
                    json!({
                        "key": key,
                        "agentId": agent_id,
                        "sessionId": session_id,
                        "toolCall": params.get("toolCall"),
                        "options": params.get("options"),
                    }),
                );
                let conn = conn.clone();
                tokio::spawn(async move {
                    let result = reply.await.unwrap_or_else(|_| Ok(permission_cancelled()));
                    let _ = conn.respond(id, result).await;
                });
            }
            Incoming::Request { id, method, params } if method == "elicitation/create" => {
                if !is_form_elicitation(&params) {
                    let error = RpcError::new(-32602, "only form elicitations with requestedSchema.properties are supported");
                    let _ = conn.respond(id, Err(error)).await;
                    continue;
                }
                let hub = app.state::<Hub>();
                // Without a session, or while one is loading, no chat could show the card.
                let session_id = params.get("sessionId").and_then(Value::as_str).filter(|s| !hub.is_capturing(&agent_id, s));
                let Some(session_id) = session_id else {
                    let _ = conn.respond(id, Ok(json!({ "action": "cancel" }))).await;
                    continue;
                };
                let reply = hub.register_elicitation(&agent_id, session_id, &runtime_key, id.clone(), &params);
                let conn = conn.clone();
                tokio::spawn(async move {
                    let result = reply.await.unwrap_or_else(|_| Ok(json!({ "action": "cancel" })));
                    let _ = conn.respond(id, result).await;
                });
            }
            Incoming::Request { id, method, .. } => {
                let _ = conn.respond(id, Err(RpcError::method_not_found(&method))).await;
            }
            Incoming::Response { id, result } => conn.resolve(id, result).await,
            Incoming::Stderr(line) => {
                let _ = app.emit("agent-log", json!({ "agentId": agent_id, "line": line }));
            }
            Incoming::Exited(code) => {
                conn.fail_pending().await;
                app.state::<Hub>().on_exit(&agent_id, &runtime_key, &conn, code).await;
                break;
            }
        }
    }
}

/// Environment Baton gives an agent unless the user set the variable. Claude
/// Code fails an MCP tool call after 60 s and moves one that runs past 2 min to
/// the background; Baton's `wait` blocks longer than that on purpose.
fn agent_default_env(agent_id: &str) -> &'static [(&'static str, &'static str)] {
    match agent_id {
        "claude" => &[("MCP_TOOL_TIMEOUT", "330000"), ("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0")],
        _ => &[],
    }
}

fn has_usage_reader_def(def: &AgentDef) -> bool {
    !def.usage_app_server.is_empty() || !def.usage_args.is_empty()
}

fn permission_cancelled() -> Value {
    json!({ "outcome": { "outcome": "cancelled" } })
}

#[cfg(test)]
mod tests {
    use super::{
        agent_default_env, elicitation_result, has_usage_reader_def, is_form_elicitation, same_request, take_where,
        Hub, Launch,
    };
    use crate::agents::AgentDef;
    use crate::context::{tests::Recorder, Core, Dirs, Options};
    use crate::mcp::McpStore;
    use crate::profiles::{Profiles, DEFAULT_PROFILE};
    use serde_json::json;
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn only_form_elicitations_with_properties() {
        let schema = json!({ "type": "object", "properties": {} });
        assert!(is_form_elicitation(&json!({ "mode": "form", "requestedSchema": schema })));
        assert!(!is_form_elicitation(&json!({ "mode": "url", "requestedSchema": schema })));
        assert!(!is_form_elicitation(&json!({ "mode": "form" })));
        assert!(!is_form_elicitation(&json!({ "mode": "form", "requestedSchema": { "properties": [] } })));
    }

    #[test]
    fn elicitation_answers_are_validated() {
        let content = json!({ "a": "x", "b": 1, "c": true, "d": ["y"] });
        assert_eq!(
            elicitation_result("accept", Some(content.clone())).unwrap(),
            json!({ "action": "accept", "content": content })
        );
        assert_eq!(elicitation_result("accept", None).unwrap(), json!({ "action": "accept", "content": {} }));
        assert_eq!(elicitation_result("decline", Some(json!({ "a": 1 }))).unwrap(), json!({ "action": "decline" }));
        assert_eq!(elicitation_result("cancel", None).unwrap(), json!({ "action": "cancel" }));
        assert!(elicitation_result("accept", Some(json!({ "a": null }))).is_err());
        assert!(elicitation_result("accept", Some(json!({ "a": [1] }))).is_err());
        assert!(elicitation_result("accept", Some(json!("x"))).is_err());
        assert!(elicitation_result("maybe", None).is_err());
    }

    #[test]
    fn withdrawn_requests_match_process_and_id() {
        assert!(same_request("codex", &json!(3), "codex", &json!(3)));
        assert!(same_request("codex", &json!("a"), "codex", &json!("a")));
        assert!(!same_request("codex", &json!(3), "claude", &json!(3)));
        assert!(!same_request("codex", &json!(3), "codex", &json!("3")));
    }

    #[test]
    fn taken_requests_are_gone() {
        let mut map = HashMap::from([("a".to_string(), 1), ("b".to_string(), 2)]);
        assert_eq!(take_where(&mut map, |v| *v == 1), vec![("a".to_string(), 1)]);
        assert!(take_where(&mut map, |v| *v == 1).is_empty());
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn claude_gets_long_mcp_timeouts() {
        let claude = agent_default_env("claude");
        assert!(claude.contains(&("MCP_TOOL_TIMEOUT", "330000")));
        assert!(claude.contains(&("CLAUDE_CODE_MCP_AUTO_BACKGROUND_MS", "0")));
        assert!(agent_default_env("codex").is_empty());
    }

    fn test_def(id: &str, usage_args: &[&str], usage_app_server: &[&str]) -> AgentDef {
        serde_json::from_value(json!({
            "id": id,
            "name": id,
            "command": "nonexistent-baton-test-agent",
            "usageArgs": usage_args,
            "usageAppServer": usage_app_server,
        }))
        .unwrap()
    }

    fn test_hub(name: &str, defs: Vec<AgentDef>) -> (tokio::runtime::Runtime, std::path::PathBuf, Hub) {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let dir = std::env::temp_dir().join(format!("baton-hub-{name}-{}", std::process::id()));
        let dirs = Dirs { config: dir.clone(), data: dir.clone() };
        let core = Core::new(dirs, "0.0.0", Arc::new(Recorder::default()), rt.handle().clone(), Options::default());
        let profiles = Arc::new(Profiles::load(&dir, &dir));
        let mcp = Arc::new(McpStore::load(&dir));
        let hub = Hub::new(core, defs, profiles, mcp, dir.join("options.json"));
        (rt, dir, hub)
    }

    #[test]
    fn has_usage_reader_checks_usage_args_and_app_server() {
        let none = test_def("claude", &[], &[]);
        let print = test_def("antigravity", &["-p", "/usage"], &[]);
        let app_server = test_def("codex", &[], &["app-server"]);
        assert!(!has_usage_reader_def(&none));
        assert!(has_usage_reader_def(&print));
        assert!(has_usage_reader_def(&app_server));

        let (_rt, dir, hub) = test_hub("reader", vec![none, print, app_server]);
        assert!(!hub.has_usage_reader("claude"));
        assert!(hub.has_usage_reader("antigravity"));
        assert!(hub.has_usage_reader("codex"));
        assert!(!hub.has_usage_reader("unknown"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_usage_skips_agents_without_reader_and_respects_throttle() {
        let defs = vec![test_def("claude", &[], &[]), test_def("antigravity", &["-p", "/usage"], &[])];
        let (rt, dir, hub) = test_hub("throttle", defs);
        let old_claude = json!({ "status": "rejected" });
        let old_agy = json!({ "groups": [] });
        hub.store_quota("claude", DEFAULT_PROFILE, old_claude.clone());
        hub.store_quota("antigravity", DEFAULT_PROFILE, old_agy.clone());
        hub.usage_checked.lock().unwrap().insert(("antigravity".into(), DEFAULT_PROFILE.into()), Instant::now());

        assert!(!rt.block_on(hub.read_usage("claude", &Launch::new())));
        assert_eq!(hub.quota("claude", DEFAULT_PROFILE), Some(old_claude));
        assert!(!rt.block_on(hub.read_usage("antigravity", &Launch::new())));
        assert_eq!(hub.quota("antigravity", DEFAULT_PROFILE), Some(old_agy));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
