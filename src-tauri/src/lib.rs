pub mod acp;
pub mod agents;
mod atomic;
mod attachments;
mod extensions;
mod external_links;
mod files;
mod git;
mod gitblame;
mod gitdiff;
mod guide;
mod history;
mod hub;
mod legacy;
mod login;
mod mcp;
mod migrate;
mod orchestra;
mod profiles;
mod search;
mod shell_env;
mod teams;
mod terminal;
pub mod usage;
mod worktree;

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use serde_json::{json, Value};
use tauri::{Manager, State};

use hub::{AgentInfo, Hub, HubError, Launch};
use orchestra::Orchestra;
use profiles::{Profile, Profiles, DEFAULT_PROFILE};
use teams::{Team, Teams};
use terminal::Terminals;

#[tauri::command]
async fn list_agents(hub: State<'_, Hub>) -> Result<Vec<AgentInfo>, HubError> {
    Ok(hub.list().await)
}

/// How this copy of Baton was installed, so the UI knows whether the updater
/// can replace it: "appimage" (Linux AppImage, self-updating), "package"
/// (deb/rpm/pacman install, updated by the system package manager) or
/// "bundle" (macOS/Windows installers).
#[tauri::command]
fn app_install_kind() -> &'static str {
    install_kind(cfg!(target_os = "linux"), std::env::var_os("APPIMAGE").is_some())
}

fn install_kind(linux: bool, appimage: bool) -> &'static str {
    match (linux, appimage) {
        (false, _) => "bundle",
        (true, true) => "appimage",
        (true, false) => "package",
    }
}

/// Read PATH again (an agent may have just been installed) and list agents.
#[tauri::command]
async fn refresh_agents(hub: State<'_, Hub>) -> Result<Vec<AgentInfo>, HubError> {
    let _ = tokio::task::spawn_blocking(shell_env::refresh_path).await;
    Ok(hub.list().await)
}

/// Run the agent's official install command in a terminal, where the user
/// sees what runs.
#[tauri::command]
fn install_agent(hub: State<'_, Hub>, agent_id: String) -> Result<(), HubError> {
    let def = hub.def(&agent_id)?;
    let command = def
        .install
        .as_ref()
        .and_then(|i| i.command())
        .ok_or_else(|| plain_error("이 에이전트는 자동 설치 명령이 없어요. 설치 안내 페이지를 참고해 주세요."))?;
    login::open_in_terminal(command).map_err(plain_error)
}

#[tauri::command]
fn mcp_list(mcp: State<'_, Arc<mcp::McpStore>>) -> Vec<mcp::McpServerConfig> {
    mcp.list()
}

#[tauri::command]
fn mcp_save(mcp: State<'_, Arc<mcp::McpStore>>, servers: Vec<mcp::McpServerConfig>) -> Result<(), String> {
    mcp.save(servers)
}

#[tauri::command]
async fn mcp_check(server: mcp::McpServerConfig) -> mcp::McpCheckResult {
    mcp::check(&server).await
}

#[tauri::command]
async fn mcp_agent_support(hub: State<'_, Hub>) -> Result<Vec<mcp::McpAgentSupport>, HubError> {
    let mut out = Vec::new();
    for info in hub.list().await.into_iter().filter(|a| a.installed) {
        let http = hub.mcp_http_support(&info.id).await;
        out.push(mcp::McpAgentSupport { agent_id: info.id, agent_name: info.name, http });
    }
    Ok(out)
}

#[tauri::command]
async fn mcp_agent_own_servers() -> Vec<mcp::McpAgentOwnServer> {
    tokio::task::spawn_blocking(mcp::own_servers).await.unwrap_or_default()
}

#[tauri::command]
fn agents_config_path(app: tauri::AppHandle) -> Result<String, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    Ok(agents::config_path(&dir).display().to_string())
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct AgentCliInfo {
    path: Option<String>,
    version: Option<String>,
    using_system: bool,
    /// The saved setting (may be on while no CLI was found).
    use_system_cli: bool,
}

/// Which Claude Code CLI an agent runs: the user's installed one, or the copy
/// bundled with the adapter. Only `claude` can use the installed one.
#[tauri::command]
async fn agent_cli_info(hub: State<'_, Hub>, agent_id: String) -> Result<AgentCliInfo, HubError> {
    let use_system = hub.def(&agent_id)?.use_system_cli && agent_id == "claude";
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
#[tauri::command]
async fn set_agent_use_system_cli(app: tauri::AppHandle, agent_id: String, enabled: bool) -> Result<(), String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || agents::set_use_system_cli(&dir, &agent_id, enabled))
        .await
        .map_err(|e| e.to_string())?
}

/// `[package, version]` of the agent's pinned adapter, or null.
#[tauri::command]
async fn adapter_info(app: tauri::AppHandle, agent_id: String) -> Result<Option<(String, String)>, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || agents::adapter_info(&dir, &agent_id)).await.map_err(|e| e.to_string())
}

/// Newest adapter package version on npm (None when offline).
#[tauri::command]
async fn adapter_check(app: tauri::AppHandle, agent_id: String) -> Result<agents::AdapterCheck, String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    agents::adapter_check(&dir, &agent_id).await
}

/// Pin the adapter package to `version` in agents.json; applies after a restart.
#[tauri::command]
async fn adapter_update(app: tauri::AppHandle, agent_id: String, version: String) -> Result<(), String> {
    let dir = app.path().app_config_dir().map_err(|e| e.to_string())?;
    tokio::task::spawn_blocking(move || agents::adapter_update(&dir, &agent_id, &version))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn new_session(
    hub: State<'_, Hub>,
    agent_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<Value, HubError> {
    hub.new_session(&agent_id, &cwd, &launch.unwrap_or_default(), json!([]), &Default::default(), Value::Null)
        .await
}

/// Reattach a session the agent persisted earlier (after an app restart).
#[tauri::command]
async fn resume_session(
    hub: State<'_, Hub>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<Value, HubError> {
    hub.resume_session(&agent_id, &session_id, &cwd, &launch.unwrap_or_default(), json!([]), Value::Null)
        .await
}

#[tauri::command]
async fn send_prompt(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    text: String,
    attachments: Option<Vec<String>>,
) -> Result<Value, HubError> {
    let attachments = attachments.unwrap_or_default();
    // First message of a lead: check the project guide (git work, off the async runtime).
    let note = match orchestra.take_guide_check(&agent_id, &session_id, &text) {
        Some(cwd) => tokio::task::spawn_blocking(move || guide::guide_note(&guide::status(&cwd)))
            .await
            .ok()
            .flatten(),
        None => None,
    };
    let text = orchestra.lead_prompt(&agent_id, &session_id, &text, &attachments, note.as_deref());
    hub.prompt(&agent_id, &session_id, &text, &attachments).await
}

/// Move a stalled running task to another team member (the lead's team).
#[tauri::command]
async fn reassign_task(orchestra: State<'_, Orchestra>, task_id: String, member_id: Option<String>) -> Result<(), String> {
    orchestra.reassign_task(&task_id, member_id).await
}

#[tauri::command]
async fn cancel_prompt(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
) -> Result<(), HubError> {
    // Stopping a lead also stops the tasks it handed out.
    orchestra.cancel_lead_tasks(&agent_id, &session_id).await;
    hub.cancel(&agent_id, &session_id).await
}

/// Agent mode: a lead session wired to Baton's MCP server and the given team.
#[tauri::command]
async fn new_lead_session(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: String,
) -> Result<Value, HubError> {
    let (token, mcp) = orchestra.register_lead(&agent_id, &cwd, &team_id, None);
    let config = hub.def(&agent_id)?.lead_config.clone();
    let meta = Orchestra::lead_meta(&agent_id);
    match hub.new_session(&agent_id, &cwd, &launch.unwrap_or_default(), mcp, &config, meta).await {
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

#[tauri::command]
async fn resume_lead_session(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: String,
) -> Result<Value, HubError> {
    let (token, mcp) = orchestra.register_lead(&agent_id, &cwd, &team_id, Some(session_id.clone()));
    let meta = Orchestra::lead_meta(&agent_id);
    let res = hub.resume_session(&agent_id, &session_id, &cwd, &launch.unwrap_or_default(), mcp, meta).await;
    if res.is_err() {
        orchestra.forget_lead(&token);
    }
    res
}

/// Saved sessions of every agent (and account) for a folder, for importing.
#[tauri::command]
async fn list_agent_sessions(
    hub: State<'_, Hub>,
    profiles: State<'_, Arc<Profiles>>,
    cwd: String,
) -> Result<Vec<Value>, HubError> {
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
            match hub.list_sessions(&agent_id, &cwd, &launch).await {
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
#[tauri::command]
async fn import_session(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    let (token, mcp, meta) = match &team_id {
        Some(team) => {
            let (token, mcp) = orchestra.register_lead(&agent_id, &cwd, team, Some(session_id.clone()));
            (Some(token), mcp, Orchestra::lead_meta(&agent_id))
        }
        None => (None, json!([]), Value::Null),
    };
    let res = hub.load_session(&agent_id, &session_id, &cwd, &launch.unwrap_or_default(), mcp, meta).await;
    if let (Err(_), Some(token)) = (&res, &token) {
        orchestra.forget_lead(token);
    }
    res
}

/// Switch a running conversation between chat (`team_id` = null) and agent mode.
#[tauri::command]
async fn switch_mode(
    hub: State<'_, Hub>,
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    cwd: String,
    team_id: Option<String>,
) -> Result<Value, HubError> {
    orchestra.forget_session(&agent_id, &session_id);
    match team_id {
        Some(team) => {
            let (token, mcp) = orchestra.register_lead(&agent_id, &cwd, &team, Some(session_id.clone()));
            let res = hub.reattach(&agent_id, &session_id, mcp, Orchestra::lead_meta(&agent_id)).await;
            if res.is_err() {
                orchestra.forget_lead(&token);
            }
            res
        }
        None => hub.reattach(&agent_id, &session_id, json!([]), Value::Null).await,
    }
}

/// Merge a finished worktree task into the workspace (the user's buttons):
/// everything, or only `files`, keeping the worktree for the rest.
#[tauri::command]
async fn merge_task(
    orchestra: State<'_, Orchestra>,
    task_id: String,
    files: Option<Vec<String>>,
) -> Result<Value, HubError> {
    orchestra.merge(&task_id, files).await.map_err(plain_error)
}

/// A worktree task's unmerged files, as `{ result, files: [{ status, path }] }`;
/// `result` is a commit whose diff against its parent shows the task's changes.
#[tauri::command]
async fn task_changes(orchestra: State<'_, Orchestra>, task_id: String) -> Result<Value, HubError> {
    orchestra.task_changes(&task_id).await.map_err(plain_error)
}

/// Throw away a worktree task's changes.
#[tauri::command]
async fn discard_task(orchestra: State<'_, Orchestra>, task_id: String) -> Result<Value, HubError> {
    orchestra.discard(&task_id).await.map_err(plain_error)
}

/// Leftover patches saved when worktrees were cleaned up.
#[tauri::command]
async fn list_unmerged(workspace: String) -> Result<Vec<worktree::UnmergedPatch>, String> {
    tokio::task::spawn_blocking(move || worktree::list_unmerged(Path::new(&workspace)))
        .await
        .map_err(|e| e.to_string())
}

/// Apply a leftover patch to the working tree; it is deleted only if it applied cleanly.
#[tauri::command]
async fn apply_unmerged(workspace: String, file: String) -> Result<worktree::ApplyOutcome, String> {
    tokio::task::spawn_blocking(move || worktree::apply_unmerged(Path::new(&workspace), &file))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn delete_unmerged(workspace: String, file: String) -> Result<(), String> {
    tokio::task::spawn_blocking(move || worktree::delete_unmerged(Path::new(&workspace), &file))
        .await
        .map_err(|e| e.to_string())?
}

/// Delete the agent's own copy of a conversation (when the agent supports it).
#[tauri::command]
async fn delete_agent_session(
    hub: State<'_, Hub>,
    agent_id: String,
    session_id: String,
    cwd: String,
    launch: Option<Launch>,
) -> Result<bool, HubError> {
    hub.delete_agent_session(&agent_id, &session_id, &cwd, &launch.unwrap_or_default()).await
}

/// Which of these folders no longer exist (deleted, renamed, drive unplugged).
#[tauri::command]
fn missing_paths(paths: Vec<String>) -> Vec<String> {
    paths.into_iter().filter(|p| !std::path::Path::new(p).is_dir()).collect()
}

/// Change the team of a running lead conversation.
#[tauri::command]
fn set_lead_team(orchestra: State<'_, Orchestra>, agent_id: String, session_id: String, team_id: String) {
    orchestra.set_team(&agent_id, &session_id, &team_id);
}

/// Reassign every task of one lead session to its replacement lead.
#[tauri::command]
fn handoff_lead(
    orchestra: State<'_, Orchestra>,
    from_agent_id: String,
    from_session_id: String,
    to_agent_id: String,
    to_session_id: String,
) {
    orchestra.handoff_lead(&from_agent_id, &from_session_id, &to_agent_id, &to_session_id);
}

/// The user wrote in a task's own chat; the lead sees it with the task's result.
#[tauri::command]
fn task_note(orchestra: State<'_, Orchestra>, task_id: String, text: String) {
    orchestra.add_note(&task_id, &text);
}

#[tauri::command]
fn inbox_push(
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    id: String,
    text: String,
    attachments: Option<Vec<String>>,
) {
    orchestra.inbox_push(
        &agent_id,
        &session_id,
        orchestra::InboxItem {
            id,
            text,
            attachments: attachments.unwrap_or_default(),
        },
    );
}

#[tauri::command]
fn inbox_remove(
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
    id: String,
) -> bool {
    orchestra.inbox_remove(&agent_id, &session_id, &id)
}

#[tauri::command]
fn inbox_take(
    orchestra: State<'_, Orchestra>,
    agent_id: String,
    session_id: String,
) -> Vec<orchestra::InboxItem> {
    orchestra.inbox_take(&agent_id, &session_id)
}

/// Each agent's last reported config options (models, modes, effort).
#[tauri::command]
fn agent_options(hub: State<'_, Hub>) -> HashMap<String, Value> {
    hub.agent_options()
}

#[tauri::command]
fn list_teams(teams: State<'_, Teams>) -> Vec<Team> {
    teams.all()
}

#[tauri::command]
fn save_team(teams: State<'_, Teams>, team: Team) -> Result<Team, HubError> {
    teams.save_team(team).map_err(plain_error)
}

#[tauri::command]
fn delete_team(teams: State<'_, Teams>, id: String) -> Result<(), HubError> {
    teams.delete(&id).map_err(plain_error)
}

/// Write the chosen teams (built-in ones included) to a `.baton-team.json` file.
#[tauri::command]
async fn teams_export(teams: State<'_, Teams>, team_ids: Vec<String>, path: String) -> Result<(), HubError> {
    let picked: Vec<Team> = teams.all().into_iter().filter(|t| team_ids.contains(&t.id)).collect();
    if picked.is_empty() {
        return Err(plain_error("내보낼 팀을 골라 주세요."));
    }
    let bytes = teams::team_file_bytes(&picked, &teams::iso_now()).map_err(plain_error)?;
    tokio::task::spawn_blocking(move || teams::write_team_file(std::path::Path::new(&path), &bytes))
        .await
        .map_err(|e| plain_error(format!("작업 실행에 실패했어요: {e}")))?
        .map_err(plain_error)
}

/// Read and validate a team file for the import preview (nothing is saved here).
#[tauri::command]
async fn teams_import_read(path: String) -> Result<Vec<Team>, HubError> {
    tokio::task::spawn_blocking(move || teams::read_team_file(std::path::Path::new(&path)))
        .await
        .map_err(|e| plain_error(format!("작업 실행에 실패했어요: {e}")))?
        .map_err(plain_error)
}

#[tauri::command]
fn respond_permission(hub: State<'_, Hub>, key: String, option_id: Option<String>) -> Result<(), HubError> {
    hub.respond_permission(&key, option_id)
}

#[tauri::command]
fn respond_elicitation(
    hub: State<'_, Hub>,
    key: String,
    action: String,
    content: Option<serde_json::Value>,
) -> Result<(), HubError> {
    hub.respond_elicitation(&key, &action, content)
}

#[tauri::command]
async fn set_config_option(
    hub: State<'_, Hub>,
    agent_id: String,
    session_id: String,
    config_id: String,
    value: Value,
) -> Result<Value, HubError> {
    let params = json!({ "sessionId": session_id, "configId": config_id, "value": value });
    hub.call_session(&agent_id, &session_id, "session/set_config_option", params).await
}

#[tauri::command]
async fn set_mode(hub: State<'_, Hub>, agent_id: String, session_id: String, mode_id: String) -> Result<Value, HubError> {
    let params = json!({ "sessionId": session_id, "modeId": mode_id });
    hub.call_session(&agent_id, &session_id, "session/set_mode", params).await
}

#[tauri::command]
async fn stop_agent(hub: State<'_, Hub>, agent_id: String) -> Result<(), HubError> {
    hub.stop(&agent_id).await;
    Ok(())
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

/// Run one of the agent's ACP `terminal` auth methods (its `args` appended to
/// the agent command) in a system terminal, for the given profile.
#[tauri::command]
fn open_login_terminal(
    hub: State<'_, Hub>,
    agent_id: String,
    extra_args: Vec<String>,
    profile_id: Option<String>,
) -> Result<(), HubError> {
    let def = hub.def(&agent_id)?;
    let args: Vec<String> = def.args.iter().chain(&extra_args).cloned().collect();
    let env = profile_env(&hub, &agent_id, profile_id.as_deref())?;
    login::open_in_terminal(&login::command_line(&def.command, &args, &env)).map_err(plain_error)
}

/// Run the agent's own login command (`loginArgs`) for a profile.
#[tauri::command]
fn login_profile(hub: State<'_, Hub>, agent_id: String, profile_id: String) -> Result<(), HubError> {
    let def = hub.def(&agent_id)?;
    if def.login_args.is_empty() {
        return Err(plain_error("이 에이전트는 로그인 명령이 설정돼 있지 않아요"));
    }
    let env = profile_env(&hub, &agent_id, Some(&profile_id))?;
    login::open_in_terminal(&login::command_line(&def.command, &def.login_args, &env)).map_err(plain_error)
}

#[tauri::command]
fn list_profiles(profiles: State<'_, Arc<Profiles>>) -> Vec<Profile> {
    profiles.list()
}

#[tauri::command]
fn create_profile(
    hub: State<'_, Hub>,
    profiles: State<'_, Arc<Profiles>>,
    agent_id: String,
    name: String,
) -> Result<Profile, HubError> {
    if hub.def(&agent_id)?.profile_env.is_none() {
        return Err(plain_error("이 에이전트는 여러 계정을 지원하지 않아요"));
    }
    if name.trim().is_empty() {
        return Err(plain_error("계정 이름을 입력해 주세요"));
    }
    profiles.create(&agent_id, &name).map_err(plain_error)
}

#[tauri::command]
fn rename_profile(profiles: State<'_, Arc<Profiles>>, id: String, name: String) -> Result<(), HubError> {
    if name.trim().is_empty() {
        return Err(plain_error("계정 이름을 입력해 주세요"));
    }
    profiles.rename(&id, &name).map_err(plain_error)
}

/// Stop the profile's agent processes, then delete it with its login folder.
#[tauri::command]
async fn delete_profile(
    hub: State<'_, Hub>,
    profiles: State<'_, Arc<Profiles>>,
    agent_id: String,
    id: String,
) -> Result<(), HubError> {
    hub.stop_profile(&agent_id, &id).await;
    profiles.delete(&id).map(|_| ()).map_err(plain_error)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    shell_env::inherit_login_shell_path();

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_process::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            legacy::migrate(app.handle());
            let dir = app.path().app_config_dir()?;
            let defs = agents::load_or_init(&dir).unwrap_or_else(|e| {
                eprintln!("agents.json 로드 실패, 기본값 사용: {e}");
                agents::default_agents()
            });
            let profiles = Arc::new(Profiles::load(&dir, &app.path().app_data_dir()?));
            let options_file = dir.join("agent-options.json");
            let mcp = Arc::new(mcp::McpStore::load(&dir));
            app.manage(Hub::new(app.handle().clone(), defs, profiles.clone(), mcp.clone(), options_file));
            app.manage(mcp);
            app.manage(profiles);
            app.manage(Teams::load(&dir));
            app.manage(Orchestra::start(app.handle().clone())?);
            app.manage(Terminals::default());
            // Dev aid: BATON_DEBUG_LEAD=<workspace> registers a lead with no
            // chat behind it and prints its MCP endpoint, for testing tools by hand.
            if let Ok(cwd) = std::env::var("BATON_DEBUG_LEAD") {
                let orchestra = app.state::<Orchestra>();
                let (token, mcp) = orchestra.register_lead("claude", &cwd, teams::AUTO_TEAM, Some("debug-lead".into()));
                eprintln!("BATON_DEBUG_LEAD token={token} mcp={mcp}");
            }
            // Last: the page may invoke commands as soon as the window exists.
            external_links::create_main_window(app.handle())?;
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            guide::guide_status,
            migrate::migrate_scan,
            migrate::migrate_orphans,
            migrate::migrate_apply,
            guide::set_guide_mode,
            list_agents,
            app_install_kind,
            agents_config_path,
            agent_cli_info,
            set_agent_use_system_cli,
            adapter_info,
            adapter_check,
            adapter_update,
            mcp_list,
            mcp_save,
            mcp_check,
            mcp_agent_support,
            mcp_agent_own_servers,
            mcp::mcp_parse_toml,
            new_session,
            resume_session,
            new_lead_session,
            resume_lead_session,
            task_note,
            inbox_push,
            inbox_remove,
            inbox_take,
            set_lead_team,
            handoff_lead,
            list_agent_sessions,
            import_session,
            switch_mode,
            merge_task,
            task_changes,
            missing_paths,
            delete_agent_session,
            discard_task,
            list_unmerged,
            apply_unmerged,
            delete_unmerged,
            agent_options,
            list_teams,
            save_team,
            delete_team,
            teams_export,
            teams_import_read,
            send_prompt,
            cancel_prompt,
            reassign_task,
            respond_permission,
            respond_elicitation,
            set_config_option,
            set_mode,
            stop_agent,
            open_login_terminal,
            refresh_agents,
            attachments::save_attachment,
            attachments::allow_previews,
            attachments::open_attachment,
            install_agent,
            login_profile,
            list_profiles,
            create_profile,
            rename_profile,
            delete_profile,
            history::save_session,
            history::load_sessions,
            history::delete_session,
            terminal::terminal_open,
            terminal::terminal_write,
            terminal::terminal_resize,
            terminal::terminal_close,
            terminal::terminal_list,
            files::fs_list,
            extensions::ext_fetch_registry,
            extensions::ext_install,
            extensions::ext_uninstall,
            extensions::ext_set_enabled,
            extensions::ext_list_installed,
            extensions::ext_read_file,
            files::fs_read,
            files::fs_write,
            files::fs_stat,
            files::fs_create_file,
            files::fs_create_dir,
            files::fs_rename,
            files::fs_copy,
            files::fs_trash,
            search::search_text,
            search::list_files,
            git::git_status,
            git::git_stage,
            git::git_unstage,
            git::git_discard,
            git::git_commit,
            git::git_branches,
            git::git_checkout,
            git::git_fetch,
            git::git_pull,
            git::git_push,
            git::git_init,
            git::git_log,
            git::git_commit_files,
            git::git_diff_commit_texts,
            git::git_branch_at,
            git::git_refs_stamp,
            gitdiff::git_diff_texts,
            gitblame::git_blame,
        ])
        .build(tauri::generate_context!())
        .expect("error while running Baton")
        .run(|app, event| {
            // Shells in the terminal tab end with the app.
            if let tauri::RunEvent::Exit = event {
                app.state::<Terminals>().kill_all();
            }
        });
}

#[cfg(test)]
mod tests {
    use super::install_kind;

    #[test]
    fn install_kind_by_platform() {
        assert_eq!(install_kind(false, false), "bundle");
        assert_eq!(install_kind(false, true), "bundle");
        assert_eq!(install_kind(true, true), "appimage");
        assert_eq!(install_kind(true, false), "package");
    }
}
