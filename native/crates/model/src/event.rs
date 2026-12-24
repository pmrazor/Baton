//! Parsing of backend events emitted by `baton-core` into typed [`BackendEvent`] values.
//! Mirrors `subscribe` in `src/api.ts` for single-chat events.

use crate::team::{InboxItem, TaskInfo, TaskSession};
use crate::types::{
    session_key, AgentStatus, AuthStatus, ElicitationCloseReason, ElicitationRequest, PermissionRequest, QuotaEntry,
};
use crate::usage::quotas_from_usage_report;
use serde::Deserialize;
use serde_json::Value;

/// One `acp-update` event.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentUpdate {
    pub agent_id: String,
    pub profile_id: String,
    pub session_id: String,
    pub update: Value,
}

/// Typed single-chat events parsed from `(event_name, payload)` pairs.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendEvent {
    AcpUpdate(AgentUpdate),
    Permission(PermissionRequest),
    Elicitation(ElicitationRequest),
    ElicitationClosed {
        key: String,
        reason: ElicitationCloseReason,
    },
    AgentStatus {
        agent_id: String,
        status: AgentStatus,
        message: Option<String>,
    },
    AgentLog {
        agent_id: String,
        line: String,
    },
    AgentAuth {
        agent_id: String,
        profile_id: String,
        auth_status: Option<AuthStatus>,
    },
    AccountUsage {
        agent_id: String,
        profile_id: String,
        quotas: Vec<QuotaEntry>,
    },
    TaskUpdate(Box<TaskInfo>),
    TaskSession(Box<TaskSession>),
    TaskBrief {
        task: Box<TaskInfo>,
        text: String,
        attachments: Vec<String>,
    },
    /// Queued messages the lead got in the middle of its turn.
    InboxDelivered {
        key: String,
        items: Vec<InboxItem>,
    },
}

#[derive(Deserialize)]
struct TaskBriefPayload {
    task: Box<TaskInfo>,
    text: String,
    #[serde(default)]
    attachments: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxPayload {
    agent_id: String,
    session_id: String,
    items: Vec<InboxItem>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ElicitationClosedPayload {
    key: String,
    reason: ElicitationCloseReason,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentStatusPayload {
    agent_id: String,
    status: AgentStatus,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentLogPayload {
    agent_id: String,
    line: String,
}

fn take_string(map: &mut serde_json::Map<String, Value>, key: &str) -> Option<String> {
    match map.remove(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

impl BackendEvent {
    /// Parse a backend event by name and JSON payload.
    ///
    /// Other events (terminals)  and malformed payloads return `None`
    /// and never panic.
    pub fn parse(name: &str, payload: Value) -> Option<Self> {
        match name {
            "acp-update" => {
                let Value::Object(mut map) = payload else {
                    return None;
                };
                let agent_id = take_string(&mut map, "agentId")?;
                let profile_id = take_string(&mut map, "profileId")?;
                let session_id = take_string(&mut map, "sessionId")?;
                let update = map.remove("update")?;
                if !update.is_object() {
                    return None;
                }
                Some(Self::AcpUpdate(AgentUpdate {
                    agent_id,
                    profile_id,
                    session_id,
                    update,
                }))
            }
            "acp-permission" => {
                serde_json::from_value::<PermissionRequest>(payload)
                    .ok()
                    .map(Self::Permission)
            }
            "acp-elicitation" => {
                serde_json::from_value::<ElicitationRequest>(payload)
                    .ok()
                    .map(Self::Elicitation)
            }
            "acp-elicitation-closed" => {
                let p: ElicitationClosedPayload = serde_json::from_value(payload).ok()?;
                Some(Self::ElicitationClosed {
                    key: p.key,
                    reason: p.reason,
                })
            }
            "agent-status" => {
                let p: AgentStatusPayload = serde_json::from_value(payload).ok()?;
                Some(Self::AgentStatus {
                    agent_id: p.agent_id,
                    status: p.status,
                    message: p.message,
                })
            }
            "task-update" => {
                let task: Box<TaskInfo> = serde_json::from_value(payload).ok()?;
                (!task.id.is_empty()).then_some(Self::TaskUpdate(task))
            }
            "task-session" => serde_json::from_value(payload).ok().map(Self::TaskSession),
            "task-brief" => {
                let p: TaskBriefPayload = serde_json::from_value(payload).ok()?;
                let attachments = p.attachments.unwrap_or_default();
                Some(Self::TaskBrief { task: p.task, text: p.text, attachments })
            }
            "inbox-delivered" => {
                let p: InboxPayload = serde_json::from_value(payload).ok()?;
                Some(Self::InboxDelivered { key: session_key(&p.agent_id, &p.session_id), items: p.items })
            }
            "agent-log" => {
                let p: AgentLogPayload = serde_json::from_value(payload).ok()?;
                Some(Self::AgentLog {
                    agent_id: p.agent_id,
                    line: p.line,
                })
            }
            "agent-auth" => {
                let Value::Object(mut map) = payload else {
                    return None;
                };
                let agent_id = take_string(&mut map, "agentId")?;
                let profile_id = take_string(&mut map, "profileId")?;
                let raw_status = map.remove("authStatus")?;
                let auth_status = if raw_status.is_null() {
                    None
                } else {
                    Some(serde_json::from_value::<AuthStatus>(raw_status).ok()?)
                };
                Some(Self::AgentAuth {
                    agent_id,
                    profile_id,
                    auth_status,
                })
            }
            "account-usage" => {
                let Value::Object(mut map) = payload else {
                    return None;
                };
                let agent_id = take_string(&mut map, "agentId")?;
                let profile_id = take_string(&mut map, "profileId")?;
                let usage = map.remove("usage")?;
                if !usage.is_object() {
                    return None;
                }
                let quotas = quotas_from_usage_report(&usage);
                Some(Self::AccountUsage {
                    agent_id,
                    profile_id,
                    quotas,
                })
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_all_supported_events() {
        let upd = BackendEvent::parse(
            "acp-update",
            json!({
                "agentId": "claude",
                "profileId": "default",
                "sessionId": "s1",
                "update": { "sessionUpdate": "agent_message_chunk", "content": { "type": "text", "text": "hi" } }
            }),
        );
        assert!(matches!(upd, Some(BackendEvent::AcpUpdate(_))));

        let perm = BackendEvent::parse(
            "acp-permission",
            json!({
                "key": "p1",
                "agentId": "claude",
                "sessionId": "s1",
                "toolCall": { "title": "Read a.rs" },
                "options": [{ "optionId": "allow", "name": "Allow", "kind": "allow_once" }]
            }),
        );
        assert!(matches!(perm, Some(BackendEvent::Permission(_))));

        let elicit = BackendEvent::parse(
            "acp-elicitation",
            json!({
                "key": "e1",
                "agentId": "codex",
                "sessionId": "s1",
                "toolCallId": null,
                "message": "Pick one",
                "requestedSchema": { "properties": { "q": { "type": "string" } } },
                "meta": { "codex": { "delivery": "async" } }
            }),
        );
        assert!(matches!(elicit, Some(BackendEvent::Elicitation(_))));

        let closed = BackendEvent::parse(
            "acp-elicitation-closed",
            json!({ "key": "e1", "reason": "withdrawn" }),
        );
        assert_eq!(
            closed,
            Some(BackendEvent::ElicitationClosed {
                key: "e1".to_owned(),
                reason: ElicitationCloseReason::Withdrawn
            })
        );

        let status = BackendEvent::parse(
            "agent-status",
            json!({ "agentId": "claude", "status": "ready", "message": null }),
        );
        assert_eq!(
            status,
            Some(BackendEvent::AgentStatus {
                agent_id: "claude".to_owned(),
                status: AgentStatus::Ready,
                message: None
            })
        );

        let log = BackendEvent::parse(
            "agent-log",
            json!({ "agentId": "claude", "line": "started" }),
        );
        assert_eq!(
            log,
            Some(BackendEvent::AgentLog {
                agent_id: "claude".to_owned(),
                line: "started".to_owned()
            })
        );

        let auth_none = BackendEvent::parse(
            "agent-auth",
            json!({ "agentId": "claude", "profileId": "p1", "authStatus": null }),
        );
        assert_eq!(
            auth_none,
            Some(BackendEvent::AgentAuth {
                agent_id: "claude".to_owned(),
                profile_id: "p1".to_owned(),
                auth_status: None
            })
        );

        let usage = BackendEvent::parse(
            "account-usage",
            json!({
                "agentId": "codex",
                "profileId": "default",
                "usage": {
                    "groups": [{
                        "name": "codex",
                        "buckets": [{ "id": "b", "window": "5h", "remaining_fraction": 0.5 }]
                    }]
                }
            }),
        );
        match usage {
            Some(BackendEvent::AccountUsage { quotas, .. }) => assert_eq!(quotas.len(), 1),
            other => panic!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn rejects_unknown_and_malformed_events_without_panicking() {
        for name in [
            "task-update",
            "task-session",
            "task-brief",
            "inbox-delivered",
            "terminal-output",
            "terminal-exit",
            "unknown",
            "",
        ] {
            assert_eq!(BackendEvent::parse(name, json!({})), None);
        }

        let bad_payloads = [
            Value::Null,
            json!(42),
            json!("str"),
            json!([]),
            json!({}),
            json!({ "agentId": 1, "profileId": "p", "sessionId": "s", "update": {} }),
            json!({ "agentId": "a", "profileId": "p", "sessionId": "s", "update": "not-obj" }),
            json!({ "agentId": "a", "profileId": "p" }),
            json!({ "key": "e1", "reason": "bogus" }),
            json!({ "agentId": "a", "status": "bogus" }),
            json!({ "agentId": "a", "profileId": "p", "usage": [] }),
            json!({ "agentId": "a", "profileId": "p", "authStatus": { "bad": true } }),
        ];
        for name in [
            "acp-update",
            "acp-permission",
            "acp-elicitation",
            "acp-elicitation-closed",
            "agent-status",
            "agent-log",
            "agent-auth",
            "account-usage",
        ] {
            for payload in &bad_payloads {
                assert_eq!(
                    BackendEvent::parse(name, payload.clone()),
                    None,
                    "event {name} should reject payload {payload}"
                );
            }
        }
    }
}
