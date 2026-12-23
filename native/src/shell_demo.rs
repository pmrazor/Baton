//! `--demo [empty | no-agent | auth | connecting]`: the window with sample data and no backend, to look at the
//! frame. Nothing is read or saved. The tests use the same sample data.

use baton_model::{
    Action, AgentInfo, AppState, AuthPrompt, PermissionOption, PermissionRequest, Session,
};
use serde_json::{Value, json};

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
        items: Vec::new(),
        busy: false,
        config_options: Vec::new(),
        modes: None,
        created_at: updated_at,
        updated_at,
        draft: false,
        attached: true,
        launch: Default::default(),
        attach_error: None,
        archived: false,
        commands: None,
        limited: None,
        usage: None,
        last_turn: None,
        queued: Vec::new(),
        extra: Default::default(),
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
    let make = |agent: &str, id: &str, cwd: &str, title: &str, at: u64, extra: Value| Session {
        agent_id: agent.into(),
        title: title.into(),
        extra: extra.as_object().cloned().unwrap_or_default(),
        ..session(&format!("{agent}:{id}"), cwd, at)
    };
    let task = |id: &str, status: &str, merge: &str| {
        json!({ "id": id, "status": status, "isolated": true, "mergeState": merge, "changes": ["src/a.rs"] })
    };
    let child = |id: &str| json!({ "parent": { "key": "claude:1", "taskId": id } });
    let baton = "/예시/baton";
    let lead = json!({
        "lead": {},
        "tasks": [task("t1", "running", "none"), task("t2", "done", "pending"), task("t3", "done", "merged")],
    });
    state.sessions = vec![
        make("claude", "1", baton, "GPUI 화면으로 옮기기", 90, lead),
        make("codex", "t1", "/tmp/w1", "제목 표시줄 만들기", 80, child("t1")),
        make("antigravity", "t2", "/tmp/w2", "색 토큰 옮기기", 70, child("t2")),
        make("claude", "t3", "/tmp/w3", "글꼴 확인", 60, child("t3")),
        make("codex", "2", baton, "검색이 느린 이유 찾기", 85, Value::Null),
        make("antigravity", "3", baton, "릴리스 노트 초안을 짧고 읽기 쉽게 다듬기", 75, Value::Null),
        make("claude", "4", baton, "의존성 정리", 65, Value::Null),
        make("claude", "5", "/예시/website", "첫 화면 문구", 50, Value::Null),
    ];
    let long: Vec<_> = (0..14).map(|i| make("codex", &format!("old{i}"), baton, &format!("지난 대화 {i}"), 40 - i, Value::Null)).collect();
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

pub fn store(variant: Option<&str>) -> Store {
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
    let mut store = Store::offline(state);
    store.connecting = connecting;
    store
}
