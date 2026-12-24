//! `--demo [empty | no-agent | auth | connecting]`: the window with sample data and no backend, to look at the
//! frame. Nothing is read or saved. The tests use the same sample data. `--demo file=<fixture.json>` shows saved
//! conversations instead: `{ workspace, sessions, events: [{ event, payload }] }`.

use std::time::{SystemTime, UNIX_EPOCH};

use baton_model::{
    AUTO_TEAM, Action, AgentInfo, AppState, AuthPrompt, BackendEvent, ChatItem, Lead, MergeState, PermissionOption,
    PermissionRequest, Session, TaskInfo, TaskParent, TaskStatus, TaskUsage,
};
use serde_json::{Map, Value, json};

use crate::store::Store;

pub fn agent(id: &str, name: &str, installed: bool) -> AgentInfo {
    let info = json!({ "id": id, "name": name, "installed": installed });
    serde_json::from_value(info).expect("the sample agent is valid")
}

/// A conversation in `cwd`; the key's agent part is only a prefix.
pub fn session(key: &str, cwd: &str, updated_at: u64) -> Session {
    Session {
        key: key.into(),
        agent_id: "claude".into(),
        session_id: key.split_once(':').map_or(key, |(_, id)| id).into(),
        cwd: cwd.into(),
        title: format!("대화 {key}"),
        created_at: updated_at,
        updated_at,
        attached: true,
        ..Session::default()
    }
}

#[cfg(test)]
pub fn chunk(session: &Session, text: &str) -> Action {
    Action::Update(baton_model::AgentUpdate {
        agent_id: session.agent_id.clone(),
        profile_id: "default".into(),
        session_id: session.session_id.clone(),
        update: json!({ "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": text } }),
    })
}

pub fn permission(session: &Session) -> PermissionRequest {
    PermissionRequest {
        key: format!("permission-{}", session.key),
        agent_id: session.agent_id.clone(),
        session_id: session.session_id.clone(),
        tool_call: serde_json::from_value(json!({ "title": "cargo test", "kind": "execute" })).ok(),
        options: vec![PermissionOption { option_id: "ok".into(), name: "허용".into(), kind: "allow_once".into() }],
    }
}

/// Two folders, a few agents, a lead with tasks, a busy and a waiting conversation.
pub fn sample() -> AppState {
    let mut state = AppState::new();
    state.apply(Action::Agents {
        agents: vec![
            agent("claude", "Claude Code", true),
            agent("codex", "Codex", true),
            agent("antigravity", "Antigravity", true),
            agent("dsh", "DeepSeek", false),
        ],
    });
    for path in ["/예시/website", "/예시/baton"] {
        state.apply(Action::WorkspaceAdd { path: path.into() });
    }
    let make = |agent: &str, id: &str, cwd: &str, title: &str, at: u64| Session {
        agent_id: agent.into(),
        title: title.into(),
        ..session(&format!("{agent}:{id}"), cwd, at)
    };
    let task = |id: &str, title: &str, status: TaskStatus, merge: MergeState| TaskInfo {
        id: id.into(),
        lead_agent_id: "claude".into(),
        lead_session_id: "1".into(),
        title: title.into(),
        member_name: "Codex 구현".into(),
        agent_id: "codex".into(),
        session_id: Some(id.into()),
        status,
        writes: true,
        isolated: true,
        merge_state: Some(merge),
        changes: vec!["M src/a.rs".into()],
        turn_id: Some("lead-1".into()),
        ..TaskInfo::default()
    };
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    // Started `ago` seconds ago and, unless it still runs, ran for `took`.
    let timed = |task: TaskInfo, ago: u64, took: Option<u64>| TaskInfo {
        started_at: Some(now - ago * 1000),
        ended_at: took.map(|took| now - (ago - took) * 1000),
        ..task
    };
    let usage = TaskUsage { input_tokens: 12_400, output_tokens: 3_100, cached_read_tokens: 86_000, ..TaskUsage::default() };
    let items = vec![
        ChatItem::User {
            id: "lead-1".into(),
            text: "화면을 GPUI로 옮겨 주세요".into(),
            started_at: Some(now - 200_000),
            duration_ms: None,
            attachments: vec![],
            tag: None,
            extra: Map::new(),
        },
        ChatItem::Assistant { id: "lead-2".into(), text: "일을 나눠서 맡겼어요.".into(), extra: Map::new() },
    ];
    let baton = "/예시/baton";
    let lead = Session {
        lead: Some(Lead { team_id: AUTO_TEAM.into() }),
        items,
        tasks: vec![
            timed(task("t1", "제목 표시줄 만들기", TaskStatus::Running, MergeState::None), 95, None),
            TaskInfo {
                changes: vec!["M src/theme.rs".into(), "A src/tokens.rs".into()],
                usage: Some(usage),
                ..timed(task("t2", "색 토큰 옮기기", TaskStatus::Done, MergeState::Pending), 180, Some(74))
            },
            timed(task("t3", "글꼴 확인", TaskStatus::Done, MergeState::Merged), 180, Some(31)),
        ],
        ..make("claude", "1", baton, "GPUI 화면으로 옮기기", 90)
    };
    let child = |agent: &str, id: &str, cwd: &str, title: &str, at: u64| Session {
        parent: Some(TaskParent { key: "claude:1".into(), task_id: id.into() }),
        ..make(agent, id, cwd, title, at)
    };
    state.sessions = vec![
        lead,
        child("codex", "t1", "/tmp/w1", "제목 표시줄 만들기", 80),
        child("antigravity", "t2", "/tmp/w2", "색 토큰 옮기기", 70),
        child("claude", "t3", "/tmp/w3", "글꼴 확인", 60),
        make("codex", "2", baton, "검색이 느린 이유 찾기", 85),
        make("antigravity", "3", baton, "릴리스 노트 초안을 짧고 읽기 쉽게 다듬기", 75),
        make("claude", "4", baton, "의존성 정리", 65),
        make("claude", "5", "/예시/website", "첫 화면 문구", 50),
    ];
    let long: Vec<_> = (0..14).map(|i| make("codex", &format!("old{i}"), baton, &format!("지난 대화 {i}"), 40 - i)).collect();
    state.sessions.extend(long);
    for key in ["claude:1", "codex:t1", "codex:2"] {
        state.apply(Action::Busy { key: key.into(), busy: true });
    }
    for key in ["antigravity:3", "claude:5"] {
        let request = permission(state.session(key).expect("a sample conversation"));
        state.apply(Action::PermissionAdd { request });
    }
    state.apply(Action::Activate { key: Some("codex:2".into()) });
    state
}

/// The conversations of a file, with what is normally not saved (`busy`, `queued`), and events of the backend.
fn from_file(path: &str) -> AppState {
    let text = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let mut file: Value = serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path}: {error}"));
    let mut state = AppState::new();
    let agents = vec![agent("claude", "Claude Code", true), agent("codex", "Codex", true)];
    state.apply(Action::Agents { agents });
    state.apply(Action::WorkspaceAdd { path: file["workspace"].as_str().unwrap_or("/").into() });
    for value in file["sessions"].as_array_mut().into_iter().flatten() {
        let (busy, queued) = (value["busy"] == true, value["queued"].take());
        let draft = value["draft"] == true;
        let archived = value["archived"] == true;
        let attach_error = value["attachError"].as_str().map(str::to_owned);
        let attached = attach_error.is_none() && !archived;
        let Some(session) = Session::from_saved_value(value.take()) else { continue };
        let key = session.key.clone();
        let queued = serde_json::from_value(queued).unwrap_or_default();
        state.sessions.push(Session { attached, draft, archived, attach_error, queued, ..session });
        state.apply(Action::Busy { key: key.clone(), busy });
        state.apply(Action::Activate { key: Some(key) });
    }
    for value in file["events"].as_array_mut().into_iter().flatten() {
        let name = value["event"].as_str().unwrap_or_default().to_owned();
        match BackendEvent::parse(&name, value["payload"].take()) {
            Some(event) => drop(state.apply_event(event)),
            None => eprintln!("{path}: {name} can't be read"),
        }
    }
    state
}

pub fn store(variant: Option<&str>) -> Store {
    if let Some(path) = variant.and_then(|variant| variant.strip_prefix("file=")) {
        return Store::offline(from_file(path));
    }
    let mut state = sample();
    let mut connecting = None;
    match variant {
        Some("empty") => {
            state.workspaces.clear();
            state.workspace = None;
            state.active_key = None;
            state.sessions.clear();
        }
        Some("no-agent") => state.agents.iter_mut().for_each(|agent| agent.installed = false),
        Some("auth") => {
            let prompt = AuthPrompt {
                agent_id: "codex".into(),
                profile_id: "default".into(),
                message: "로그인이 필요합니다.".into(),
                methods: vec![],
            };
            state.apply(Action::AuthPrompt { prompt: Some(prompt) });
        }
        Some("connecting") => connecting = Some("claude".to_owned()),
        _ => {}
    }
    if variant.is_none() {
        more_tasks(&mut state);
    }
    let mut store = Store::offline(state);
    store.connecting = connecting;
    store
}

/// Further states of a task card, for looking at only: the tests count on the sample's three tasks.
fn more_tasks(state: &mut AppState) {
    let Some(lead) = state.sessions.iter_mut().find(|s| s.key == "claude:1") else { return };
    let Some(first) = lead.tasks.first().cloned() else { return };
    let task = |id: &str, title: &str, status| TaskInfo {
        id: id.into(),
        title: title.into(),
        session_id: None,
        status,
        changes: vec![],
        merge_state: None,
        ..first.clone()
    };
    let asking = TaskInfo { session_id: Some("t4".into()), ..task("t4", "접근성 점검", TaskStatus::Running) };
    let waiting = TaskInfo { started_at: None, ..task("t5", "문서 갱신", TaskStatus::WaitingLock) };
    let conflict = TaskInfo {
        ended_at: first.started_at,
        changes: vec!["M src/b.rs".into()],
        merged: vec!["src/c.rs".into()],
        conflicts: vec!["src/b.rs".into()],
        merge_state: Some(MergeState::Conflict),
        ..task("t6", "설정 화면 정리", TaskStatus::Done)
    };
    let chat = Session {
        parent: Some(TaskParent { key: lead.key.clone(), task_id: asking.id.clone() }),
        ..session("codex:t4", "/tmp/w4", 55)
    };
    lead.tasks.extend([asking, waiting, conflict]);
    let request = permission(&chat);
    let request = PermissionRequest { agent_id: "codex".into(), ..request };
    state.sessions.push(Session { agent_id: "codex".into(), title: "접근성 점검".into(), ..chat });
    state.apply(Action::PermissionAdd { request });
}
