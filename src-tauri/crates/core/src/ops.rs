//! User actions that span several modules (or check their input first). Front
//! ends call these; the Tauri commands are thin wrappers around them.

use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};

use crate::context::Core;
use crate::hub::{AgentInfo, Hub, HubError, Launch};
use crate::orchestra::{InboxItem, Orchestra};
use crate::profiles::{self, Profile, Profiles, DEFAULT_PROFILE};
use crate::teams::{self, Team, Teams};
use crate::terminal::TermCommand;
use crate::{agents, guide, login, mcp, shell_env, worktree};

/// Read PATH again (an agent may have just been installed) and list agents.
pub async fn refresh_agents(core: &Core) -> Result<Vec<AgentInfo>, HubError> {
    let hub = core.state::<Hub>();
    let _ = tokio::task::spawn_blocking(shell_env::refresh_path).await;
    Ok(hub.list().await)
}

/// Run the agent's official install command in a terminal, where the user
/// sees what runs.
pub fn install_agent(core: &Core, agent_id: &str) -> Result<(), HubError> {
    let hub = core.state::<Hub>();
    let def = hub.def(agent_id)?;
    let command = def
        .install
        .as_ref()
        .and_then(|i| i.command())
        .ok_or_else(|| plain_error("이 에이전트는 자동 설치 명령이 없어요. 설치 안내 페이지를 참고해 주세요."))?;
    login::open_in_terminal(command).map_err(plain_error)
}

pub async fn mcp_agent_support(core: &Core) -> Result<Vec<mcp::McpAgentSupport>, HubError> {
    let hub = core.state::<Hub>();
    let mut out = Vec::new();
    for info in hub.list().await.into_iter().filter(|a| a.installed) {
        let http = hub.mcp_http_support(&info.id).await;
        out.push(mcp::McpAgentSupport { agent_id: info.id, agent_name: info.name, http });
    }
    Ok(out)
}

pub async fn mcp_agent_own_servers() -> Vec<mcp::McpAgentOwnServer> {
    tokio::task::spawn_blocking(mcp::own_servers).await.unwrap_or_default()
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCliInfo {
    path: Option<String>,
    version: Option<String>,
    using_system: bool,
    /// The saved setting (may be on while no CLI was found).
    use_system_cli: bool,
}

/// Which Claude Code CLI an agent runs: the user's installed one, or the copy
/// bundled with the adapter. Only `claude` can use the installed one.
pub async fn agent_cli_info(core: &Core, agent_id: &str) -> Result<AgentCliInfo, HubError> {
    let use_system = core.state::<Hub>().def(agent_id)?.use_system_cli && agent_id == "claude";
    let found = if agent_id == "claude" {
        shell_env::path().and_then(|p| agents::find_system_claude(&p))
    } else {
        None
    };
    let Some(path) = found else {
        return Ok(AgentCliInfo { path: None, version: None, using_system: false, use_system_cli: use_system });
    };
    let exe = path.clone();
    let version = tokio::task::spawn_blocking(move || cli_version(&exe)).await.unwrap_or(None);
    Ok(AgentCliInfo { path: Some(path.display().to_string()), version, using_system: use_system, use_system_cli: use_system })
}

/// `<exe> --version`, first line, with a 5 s timeout.
fn cli_version(exe: &Path) -> Option<String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    let mut cmd = Command::new(exe);
    cmd.arg("--version").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    shell_env::clean_command(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => break,
            Ok(Some(_)) | Err(_) => return None,
            Ok(None) if std::time::Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(30)),
        }
    }
    let text = reader.join().ok()?;
    let line = text.lines().next()?.trim();
    // "2.1.352 (Claude Code)" → "2.1.352"
    let version = line.split_whitespace().next()?;
    (!version.is_empty()).then(|| version.to_string())
}

/// Save the "use the installed Claude Code" choice; applies after a restart.
pub async fn set_agent_use_system_cli(core: &Core, agent_id: String, enabled: bool) -> Result<(), String> {
    let dir = core.config_dir().to_path_buf();
    tokio::task::spawn_blocking(move || agents::set_use_system_cli(&dir, &agent_id, enabled))
        .await
        .map_err(|e| e.to_string())?
}

/// `[package, version]` of the agent's pinned adapter, or null.
pub async fn adapter_info(core: &Core, agent_id: String) -> Result<Option<(String, String)>, String> {
    let dir = core.config_dir().to_path_buf();
    tokio::task::spawn_blocking(move || agents::adapter_info(&dir, &agent_id)).await.map_err(|e| e.to_string())
}

/// Pin the adapter package to `version` in agents.json; applies after a restart.
pub async fn adapter_update(core: &Core, agent_id: String, version: String) -> Result<(), String> {
    let dir = core.config_dir().to_path_buf();
    tokio::task::spawn_blocking(move || agents::adapter_update(&dir, &agent_id, &version))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn new_session(core: &Core, agent_id: &str, cwd: &str, launch: Option<Launch>) -> Result<Value, HubError> {
    core.state::<Hub>()
        .new_session(agent_id, cwd, &launch.unwrap_or_default(), json!([]), &Default::default(), Value::Null)
        .await
}

/// Reattach a session the agent persisted earlier (after an app restart).
pub async fn resume_session(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    cwd: &str,
    launch: Option<Launch>,
) -> Result<Value, HubError> {
    core.state::<Hub>()
        .resume_session(agent_id, session_id, cwd, &launch.unwrap_or_default(), json!([]), Value::Null)
        .await
}

pub async fn send_prompt(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    text: &str,
    attachments: Option<Vec<String>>,
) -> Result<Value, HubError> {
    let hub = core.state::<Hub>();
    let orchestra = core.state::<Orchestra>();
    let attachments = attachments.unwrap_or_default();
    // First message of a lead: check the project guide (git work, off the async runtime).
    let note = match orchestra.take_guide_check(agent_id, session_id, text) {
        Some(cwd) => tokio::task::spawn_blocking(move || guide::guide_note(&guide::status(&cwd)))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let text = orchestra.lead_prompt(agent_id, session_id, text, &attachments, note.as_deref());
    hub.prompt(agent_id, session_id, &text, &attachments).await
}

pub async fn cancel_prompt(core: &Core, agent_id: &str, session_id: &str) -> Result<(), HubError> {
    // Stopping a lead also stops the tasks it handed out.
    core.state::<Orchestra>().cancel_lead_tasks(agent_id, session_id).await;
    core.state::<Hub>().cancel(agent_id, session_id).await
}

/// Agent mode: a lead session wired to Baton's MCP server and the given team.
pub async fn new_lead_session(
    core: &Core,
    agent_id: &str,
    cwd: &str,
    launch: Option<Launch>,
    team_id: &str,
) -> Result<Value, HubError> {
    let hub = core.state::<Hub>();
    let orchestra = core.state::<Orchestra>();
    let (token, mcp) = orchestra.register_lead(agent_id, cwd, team_id, None);
    let config = hub.def(agent_id)?.lead_config.clone();
    let meta = Orchestra::lead_meta(agent_id);
    match hub.new_session(agent_id, cwd, &launch.unwrap_or_default(), mcp, &config, meta).await {
        Ok(session) => {
            if let Some(id) = session.get("sessionId").and_then(Value::as_str) {
                orchestra.bind_lead(&token, id);
            }
            Ok(session)
        }
        Err(e) => {
            orchestra.forget_lead(&token);
            Err(e)
        }
    }
}

pub async fn resume_lead_session(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    cwd: &str,
    launch: Option<Launch>,
    team_id: &str,
) -> Result<Value, HubError> {
    let hub = core.state::<Hub>();
    let orchestra = core.state::<Orchestra>();
    let (token, mcp) = orchestra.register_lead(agent_id, cwd, team_id, Some(session_id.to_string()));
    let meta = Orchestra::lead_meta(agent_id);
    let res = hub.resume_session(agent_id, session_id, cwd, &launch.unwrap_or_default(), mcp, meta).await;
    if res.is_err() {
        orchestra.forget_lead(&token);
    }
    res
}

/// Saved sessions of every agent (and account) for a folder, for importing.
pub async fn list_agent_sessions(core: &Core, cwd: &str) -> Result<Vec<Value>, HubError> {
    let hub = core.state::<Hub>();
    let profiles = core.state::<Arc<Profiles>>();
    let mut out = Vec::new();
    let agents: Vec<_> = hub.list().await.into_iter().map(|a| (a.id, a.multi_account)).collect();
    for (agent_id, multi) in agents {
        let mut accounts = vec![DEFAULT_PROFILE.to_string()];
        if multi {
            accounts.extend(profiles.list().into_iter().filter(|p| p.agent_id == agent_id).map(|p| p.id));
        }
        for profile_id in accounts {
            let launch = Launch::from([(profiles::PROFILE_KEY.to_string(), profile_id.clone())]);
            // One agent failing (not installed, logged out) shouldn't hide the others.
            match hub.list_sessions(&agent_id, cwd, &launch).await {
                Ok(sessions) => out.extend(sessions.into_iter().map(|mut s| {
                    s["agentId"] = json!(agent_id);
                    s["profileId"] = json!(profile_id);
                    s
                })),
                Err(e) => eprintln!("session/list {agent_id}/{profile_id}: {}", e.message),
            }
        }
    }
    Ok(out)
}

/// Bring a saved session into the app, as a chat or (with `team_id`) as a lead.
pub async fn import_session(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    cwd: &str,
    launch: Option<Launch>,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    let hub = core.state::<Hub>();
    let orchestra = core.state::<Orchestra>();
    let (token, mcp, meta) = match &team_id {
        Some(team) => {
            let (token, mcp) = orchestra.register_lead(agent_id, cwd, team, Some(session_id.to_string()));
            (Some(token), mcp, Orchestra::lead_meta(agent_id))
        }
        None => (None, json!([]), Value::Null),
    };
    let res = hub.load_session(agent_id, session_id, cwd, &launch.unwrap_or_default(), mcp, meta).await;
    if let (Err(_), Some(token)) = (&res, &token) {
        orchestra.forget_lead(token);
    }
    res
}

/// Switch a running conversation between chat (`team_id` = null) and agent mode.
pub async fn switch_mode(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    cwd: &str,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    let hub = core.state::<Hub>();
    let orchestra = core.state::<Orchestra>();
    orchestra.forget_session(agent_id, session_id);
    match team_id {
        Some(team) => {
            let (token, mcp) = orchestra.register_lead(agent_id, cwd, &team, Some(session_id.to_string()));
            let res = hub.reattach(agent_id, session_id, mcp, Orchestra::lead_meta(agent_id)).await;
            if res.is_err() {
                orchestra.forget_lead(&token);
            }
            res
        }
        None => hub.reattach(agent_id, session_id, json!([]), Value::Null).await,
    }
}

/// Merge a finished worktree task into the workspace (the user's buttons):
/// everything, or only `files`, keeping the worktree for the rest.
pub async fn merge_task(core: &Core, task_id: &str, files: Option<Vec<String>>) -> Result<Value, HubError> {
    core.state::<Orchestra>().merge(task_id, files).await.map_err(plain_error)
}

/// A worktree task's unmerged files, as `{ result, files: [{ status, path }] }`;
/// `result` is a commit whose diff against its parent shows the task's changes.
pub async fn task_changes(core: &Core, task_id: &str) -> Result<Value, HubError> {
    core.state::<Orchestra>().task_changes(task_id).await.map_err(plain_error)
}

/// Throw away a worktree task's changes.
pub async fn discard_task(core: &Core, task_id: &str) -> Result<Value, HubError> {
    core.state::<Orchestra>().discard(task_id).await.map_err(plain_error)
}

/// Leftover patches saved when worktrees were cleaned up.
pub async fn list_unmerged(workspace: String) -> Result<Vec<worktree::UnmergedPatch>, String> {
    tokio::task::spawn_blocking(move || worktree::list_unmerged(Path::new(&workspace)))
        .await
        .map_err(|e| e.to_string())
}

/// Apply a leftover patch to the working tree; it is deleted only if it applied cleanly.
pub async fn apply_unmerged(workspace: String, file: String) -> Result<worktree::ApplyOutcome, String> {
    tokio::task::spawn_blocking(move || worktree::apply_unmerged(Path::new(&workspace), &file))
        .await
        .map_err(|e| e.to_string())?
}

pub async fn delete_unmerged(workspace: String, file: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || worktree::delete_unmerged(Path::new(&workspace), &file))
        .await
        .map_err(|e| e.to_string())?
}

/// Delete the agent's own copy of a conversation (when the agent supports it).
pub async fn delete_agent_session(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    cwd: &str,
    launch: Option<Launch>,
) -> Result<bool, HubError> {
    core.state::<Hub>().delete_agent_session(agent_id, session_id, cwd, &launch.unwrap_or_default()).await
}

/// An entry of "최근 폴더 열기", as the front end lists it.
#[derive(serde::Deserialize)]
pub struct RecentFolder {
    pub path: String,
    pub label: String,
    /// False while the folder can't be found.
    pub enabled: bool,
}

/// Which of these folders no longer exist (deleted, renamed, drive unplugged).
pub fn missing_paths(paths: Vec<String>) -> Vec<String> {
    paths.into_iter().filter(|p| !Path::new(p).is_dir()).collect()
}

pub fn inbox_push(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    id: String,
    text: String,
    attachments: Option<Vec<String>>,
) {
    core.state::<Orchestra>().inbox_push(
        agent_id,
        session_id,
        InboxItem { id, text, attachments: attachments.unwrap_or_default() },
    );
}

pub fn save_team(core: &Core, team: Team) -> Result<Team, HubError> {
    core.state::<Teams>().save_team(team).map_err(plain_error)
}

pub fn delete_team(core: &Core, id: &str) -> Result<(), HubError> {
    core.state::<Teams>().delete(id).map_err(plain_error)
}

/// Write the chosen teams (built-in ones included) to a `.baton-team.json` file.
pub async fn teams_export(core: &Core, team_ids: Vec<String>, path: String) -> Result<(), HubError> {
    let picked: Vec<Team> = core.state::<Teams>().all().into_iter().filter(|t| team_ids.contains(&t.id)).collect();
    if picked.is_empty() {
        return Err(plain_error("내보낼 팀을 골라 주세요."));
    }
    let bytes = teams::team_file_bytes(&picked, &teams::iso_now()).map_err(plain_error)?;
    tokio::task::spawn_blocking(move || teams::write_team_file(Path::new(&path), &bytes))
        .await
        .map_err(|e| plain_error(format!("작업 실행에 실패했어요: {e}")))?
        .map_err(plain_error)
}

/// Read and validate a team file for the import preview (nothing is saved here).
pub async fn teams_import_read(path: String) -> Result<Vec<Team>, HubError> {
    tokio::task::spawn_blocking(move || teams::read_team_file(Path::new(&path)))
        .await
        .map_err(|e| plain_error(format!("작업 실행에 실패했어요: {e}")))?
        .map_err(plain_error)
}

pub async fn set_config_option(
    core: &Core,
    agent_id: &str,
    session_id: &str,
    config_id: String,
    value: Value,
) -> Result<Value, HubError> {
    let params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
    core.state::<Hub>().call_session(agent_id, session_id, "session/set_config_option", params).await
}

pub async fn set_mode(core: &Core, agent_id: &str, session_id: &str, mode_id: String) -> Result<Value, HubError> {
    let params = json!({ "sessionId": session_id, "modeId": mode_id });
    core.state::<Hub>().call_session(agent_id, session_id, "session/set_mode", params).await
}

fn plain_error(message: impl Into<String>) -> HubError {
    HubError { message: message.into(), auth_required: false, auth_methods: Value::Null }
}

/// Env that points a login at a profile's own home folder (empty for default).
fn profile_env(hub: &Hub, agent_id: &str, profile_id: Option<&str>) -> Result<Vec<(String, String)>, HubError> {
    let def = hub.def(agent_id)?;
    let Some((var, home)) = hub.profile_env(def, profile_id.unwrap_or(DEFAULT_PROFILE)) else {
        return Ok(Vec::new());
    };
    std::fs::create_dir_all(&home).map_err(|e| plain_error(e.to_string()))?;
    Ok(vec![(var, home.display().to_string())])
}

/// The command that logs an agent in, for the given profile: with `extra_args`, one of its ACP
/// `terminal` auth methods (appended to the agent command), else its own `loginArgs`.
pub fn login_command(
    core: &Core,
    agent_id: &str,
    extra_args: Option<&[String]>,
    profile_id: Option<&str>,
) -> Result<TermCommand, HubError> {
    let hub = core.state::<Hub>();
    let def = hub.def(agent_id)?;
    let args = match extra_args {
        Some(extra) => def.args.iter().chain(extra).cloned().collect(),
        None if def.login_args.is_empty() => {
            return Err(plain_error("이 에이전트는 로그인 명령이 설정돼 있지 않아요"));
        }
        None => def.login_args.clone(),
    };
    Ok(TermCommand { program: def.command.clone(), args, env: profile_env(&hub, agent_id, profile_id)? })
}

fn login_in_system_terminal(c: TermCommand) -> Result<(), HubError> {
    login::open_in_terminal(&login::command_line(&c.program, &c.args, &c.env)).map_err(plain_error)
}

/// Run one of the agent's ACP `terminal` auth methods in a system terminal, for the given profile.
pub fn open_login_terminal(
    core: &Core,
    agent_id: &str,
    extra_args: Vec<String>,
    profile_id: Option<String>,
) -> Result<(), HubError> {
    login_in_system_terminal(login_command(core, agent_id, Some(&extra_args), profile_id.as_deref())?)
}

/// Run the agent's own login command (`loginArgs`) for a profile, in a system terminal.
pub fn login_profile(core: &Core, agent_id: &str, profile_id: &str) -> Result<(), HubError> {
    login_in_system_terminal(login_command(core, agent_id, None, Some(profile_id))?)
}

pub fn create_profile(core: &Core, agent_id: &str, name: &str) -> Result<Profile, HubError> {
    if core.state::<Hub>().def(agent_id)?.profile_env.is_none() {
        return Err(plain_error("이 에이전트는 여러 계정을 지원하지 않아요"));
    }
    if name.trim().is_empty() {
        return Err(plain_error("계정 이름을 입력해 주세요"));
    }
    core.state::<Arc<Profiles>>().create(agent_id, name).map_err(plain_error)
}

pub fn rename_profile(core: &Core, id: &str, name: &str) -> Result<(), HubError> {
    if name.trim().is_empty() {
        return Err(plain_error("계정 이름을 입력해 주세요"));
    }
    core.state::<Arc<Profiles>>().rename(id, name).map_err(plain_error)
}

/// Stop the profile's agent processes, then delete it with its login folder.
pub async fn delete_profile(core: &Core, agent_id: &str, id: &str) -> Result<(), HubError> {
    core.state::<Hub>().stop_profile(agent_id, id).await;
    core.state::<Arc<Profiles>>().delete(id).map(|_| ()).map_err(plain_error)
}
