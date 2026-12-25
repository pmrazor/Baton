//! Shared data shapes for conversations, agents, tool calls, permissions, and usage.
//! Mirrors `src/types.ts` (JSON uses camelCase).

use crate::team::{Lead, TaskInfo, TaskParent};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Default account profile id when no profile launch option is set.
pub const DEFAULT_PROFILE: &str = "default";

/// Label shown on user messages delivered mid-turn through a lead tool result.
pub const DELIVERED_TAG: &str = "작업 중에 전달됨";

/// Launch option values fixed when the agent process starts.
pub type Launch = BTreeMap<String, String>;

/// Profile id from a session's launch options (`"default"` when unset).
pub fn profile_of(launch: &Launch) -> &str {
    launch
        .get("profile")
        .map_or(DEFAULT_PROFILE, String::as_str)
}

/// Key for per-account state (usage, identity).
pub fn account_key(agent_id: &str, profile_id: &str) -> String {
    format!("{agent_id}/{profile_id}")
}

/// Key uniquely identifying a session across agents.
pub fn session_key(agent_id: &str, session_id: &str) -> String {
    format!("{agent_id}:{session_id}")
}

/// Build an [`Attachment`] from a local path, detecting images and videos by extension.
pub fn attachment_of(path: &str) -> Attachment {
    let name = path
        .split(['/', '\\'])
        .rfind(|part| !part.is_empty())
        .unwrap_or(path);
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    let image = matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    );
    let is_video = matches!(ext.as_deref(), Some("mp4" | "mov" | "m4v" | "webm"));
    Attachment {
        path: path.to_owned(),
        name: name.to_owned(),
        image,
        video: is_video.then_some(true),
    }
}

/// Agents whose executable was found on this computer.
pub fn installed_agents(agents: &[AgentInfo]) -> Vec<&AgentInfo> {
    agents.iter().filter(|a| a.installed).collect()
}

/// Current epoch time in milliseconds.
pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Leniently convert a JSON number into `u64`.
pub(crate) fn value_as_u64(v: &Value) -> Option<u64> {
    if let Some(u) = v.as_u64() {
        return Some(u);
    }
    if let Some(i) = v.as_i64() {
        return (i >= 0).then_some(i as u64);
    }
    v.as_f64()
        .filter(|f| f.is_finite() && *f >= 0.0 && *f <= u64::MAX as f64)
        .map(|f| f.round() as u64)
}

/// Deserialize a `u64` accepting JSON integers and finite non-negative floats.
pub(crate) fn de_u64_lenient<'de, D>(deserializer: D) -> Result<u64, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    value_as_u64(&value)
        .ok_or_else(|| de::Error::custom(format!("expected non-negative number, got {value}")))
}

/// Deserialize an `Option<u64>` accepting `null`, JSON integers, and finite non-negative floats.
pub(crate) fn de_opt_u64_lenient<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<Value>::deserialize(deserializer)?;
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => value_as_u64(&v)
            .map(Some)
            .ok_or_else(|| de::Error::custom(format!("expected non-negative number, got {v}"))),
    }
}

/// Information on how to install a missing agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallInfo {
    #[serde(default)]
    pub command: Option<String>,
    pub url: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub missing: Vec<String>,
}

/// One choice of a [`LaunchOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchChoice {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// A choice fixed when the agent process starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchOption {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub default: String,
    #[serde(default)]
    pub choices: Vec<LaunchChoice>,
}

/// Metadata describing a configured coding agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub login_hint: String,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub launch_options: Vec<LaunchOption>,
    #[serde(default)]
    pub multi_account: bool,
    #[serde(default)]
    pub login_note: String,
    #[serde(default)]
    pub can_login: bool,
    #[serde(default)]
    pub installed: bool,
    #[serde(default)]
    pub install: Option<InstallInfo>,
}

/// A file attached to a message (sent to the agent by path).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub path: String,
    pub name: String,
    #[serde(default)]
    pub image: bool,
    /// Shown as a thumbnail; sent to the agent as a file link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video: Option<bool>,
}

/// A named account of one agent. `"default"` is the user's existing login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    /// Home folder owned by another app (e.g. an account adopted from Baton Desktop).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
}

/// Account identity details reported by an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthAccount {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub organization: Option<String>,
}

/// Who is logged in, as reported by the agent (Claude's `_auth/status_update`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStatus {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<AuthAccount>,
}

/// Lifecycle state of an agent process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentStatus {
    Idle,
    Starting,
    Ready,
    Exited,
    Error,
}

/// Latest reported status and optional message for an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStatusEntry {
    pub status: AgentStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Authentication method advertised by an agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub method_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Vec<String>>,
}

/// Structured error returned by the backend hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubError {
    pub message: String,
    #[serde(default)]
    pub auth_required: bool,
    #[serde(default)]
    pub auth_methods: Option<Vec<AuthMethod>>,
}

impl HubError {
    /// Convert an arbitrary JSON error payload, mirroring `toHubError` in `src/api.ts`.
    pub fn from_value(v: &Value) -> Self {
        if let Some(obj) = v.as_object()
            && let Some(msg) = obj.get("message")
        {
            let message = match msg {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            let auth_required = obj
                .get("authRequired")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let auth_methods = obj
                .get("authMethods")
                .filter(|m| !m.is_null())
                .and_then(|m| serde_json::from_value::<Vec<AuthMethod>>(m.clone()).ok());
            return Self {
                message,
                auth_required,
                auth_methods,
            };
        }
        let message = match v {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        Self {
            message,
            auth_required: false,
            auth_methods: None,
        }
    }
}

/// Prompt asking the user to authenticate with an agent profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthPrompt {
    pub agent_id: String,
    pub profile_id: String,
    pub message: String,
    pub methods: Vec<AuthMethod>,
}

/// Option shown on a permission approval card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: String,
}

/// Partial tool call metadata attached to a [`PermissionRequest`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionToolCall {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolCallContent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolLocation>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_input: Option<Value>,
}

/// Request asking the user to allow or reject an agent tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRequest {
    pub key: String,
    pub agent_id: String,
    pub session_id: String,
    #[serde(default)]
    pub tool_call: Option<PermissionToolCall>,
    pub options: Vec<PermissionOption>,
}

/// JSON Schema fragment attached to an [`ElicitationRequest`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationSchema {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub schema_type: Option<String>,
    #[serde(default)]
    pub properties: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<Vec<String>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A question from an agent (ACP `elicitation/create`, form mode).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ElicitationRequest {
    pub key: String,
    pub agent_id: String,
    pub session_id: String,
    #[serde(default)]
    pub tool_call_id: Option<String>,
    pub message: String,
    pub requested_schema: ElicitationSchema,
    #[serde(default)]
    pub meta: Option<Map<String, Value>>,
    /// UI only: the agent withdrew an async question; an answer goes as a message.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub late: bool,
}

/// Reason why an elicitation (or permission prompt) is no longer waiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ElicitationCloseReason {
    Cancelled,
    Exited,
    Withdrawn,
}

/// Loose content block used inside tool call content items.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ContentBlock {
    #[serde(rename = "type", default)]
    pub block_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ContentBlock {
    /// Create a plain text content block.
    pub fn text(s: impl Into<String>) -> Self {
        Self {
            block_type: "text".to_owned(),
            text: Some(s.into()),
            extra: Map::new(),
        }
    }

    /// Return the text payload when this block has `type == "text"`.
    pub fn as_text(&self) -> Option<&str> {
        (self.block_type == "text")
            .then_some(self.text.as_deref())
            .flatten()
    }
}

/// Content attached to a tool call (serialized with `"type"` discriminator in `saved.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallContent {
    Content {
        content: Option<ContentBlock>,
        extra: Map<String, Value>,
    },
    Diff {
        path: String,
        old_text: Option<String>,
        new_text: String,
        extra: Map<String, Value>,
    },
    Terminal {
        terminal_id: String,
        extra: Map<String, Value>,
    },
    /// Unrecognized content variant preserved verbatim across save/load.
    Unknown(Value),
}

impl ToolCallContent {
    /// Create a text content entry.
    pub fn text(s: impl Into<String>) -> Self {
        Self::Content {
            content: Some(ContentBlock::text(s)),
            extra: Map::new(),
        }
    }

    /// Create a diff entry.
    pub fn diff(
        path: impl Into<String>,
        old_text: Option<String>,
        new_text: impl Into<String>,
    ) -> Self {
        Self::Diff {
            path: path.into(),
            old_text,
            new_text: new_text.into(),
            extra: Map::new(),
        }
    }

    /// Create a terminal reference entry.
    pub fn terminal(terminal_id: impl Into<String>) -> Self {
        Self::Terminal {
            terminal_id: terminal_id.into(),
            extra: Map::new(),
        }
    }

    /// Return embedded text if this is a `"content"` variant holding a text block.
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Content {
                content: Some(block),
                ..
            } => block.as_text(),
            _ => None,
        }
    }
}

/// File location referenced by a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolLocation {
    #[serde(default)]
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

/// Full tool call payload as defined by ACP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallFields {
    pub tool_call_id: String,
    pub title: String,
    pub kind: String,
    pub status: String,
    #[serde(default)]
    pub content: Vec<ToolCallContent>,
    #[serde(default)]
    pub locations: Vec<ToolLocation>,
    #[serde(default)]
    pub raw_input: Option<Value>,
}

/// Single step in a session's execution plan.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    #[serde(default)]
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(default)]
    pub status: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Visual tone for a [`ChatItem::Notice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum NoticeTone {
    #[default]
    Info,
    Error,
}

/// Optional navigation link inside a notice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoticeLink {
    pub key: String,
    pub label: String,
}

/// One entry in a conversation transcript (serialized with `"kind"` discriminator in `saved.rs`).
#[derive(Debug, Clone, PartialEq)]
pub enum ChatItem {
    User {
        id: String,
        text: String,
        started_at: Option<u64>,
        duration_ms: Option<u64>,
        attachments: Vec<Attachment>,
        tag: Option<String>,
        extra: Map<String, Value>,
    },
    /// An instruction a lead agent gave this task (agent mode). Starts a turn like a user message.
    Brief {
        id: String,
        text: String,
        label: String,
        started_at: Option<u64>,
        duration_ms: Option<u64>,
        attachments: Vec<Attachment>,
        extra: Map<String, Value>,
    },
    Assistant {
        id: String,
        text: String,
        extra: Map<String, Value>,
    },
    Thought {
        id: String,
        text: String,
        extra: Map<String, Value>,
    },
    Tool {
        id: String,
        tool_call_id: String,
        title: String,
        tool_kind: String,
        status: String,
        content: Vec<ToolCallContent>,
        locations: Vec<ToolLocation>,
        raw_input: Option<Value>,
        extra: Map<String, Value>,
    },
    Plan {
        id: String,
        entries: Vec<PlanEntry>,
        extra: Map<String, Value>,
    },
    Notice {
        id: String,
        text: String,
        tone: NoticeTone,
        link: Option<NoticeLink>,
        extra: Map<String, Value>,
    },
    /// The agent condensed earlier history to stay within its context window.
    Compaction {
        id: String,
        compaction_id: String,
        status: String,
        summary: String,
        error: Option<String>,
        extra: Map<String, Value>,
    },
    /// Unrecognized item kind preserved verbatim across save/load.
    Unknown(Value),
}

impl ChatItem {
    /// Return the item's id when known.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::User { id, .. }
            | Self::Brief { id, .. }
            | Self::Assistant { id, .. }
            | Self::Thought { id, .. }
            | Self::Tool { id, .. }
            | Self::Plan { id, .. }
            | Self::Notice { id, .. }
            | Self::Compaction { id, .. } => Some(id.as_str()),
            Self::Unknown(v) => v.get("id").and_then(Value::as_str),
        }
    }

    /// Return the item's primary text field when present.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::User { text, .. }
            | Self::Brief { text, .. }
            | Self::Assistant { text, .. }
            | Self::Thought { text, .. }
            | Self::Notice { text, .. } => Some(text.as_str()),
            _ => None,
        }
    }

    /// Return the item's JSON `"kind"` string.
    pub fn kind_name(&self) -> &str {
        match self {
            Self::User { .. } => "user",
            Self::Brief { .. } => "brief",
            Self::Assistant { .. } => "assistant",
            Self::Thought { .. } => "thought",
            Self::Tool { .. } => "tool",
            Self::Plan { .. } => "plan",
            Self::Notice { .. } => "notice",
            Self::Compaction { .. } => "compaction",
            Self::Unknown(v) => v.get("kind").and_then(Value::as_str).unwrap_or("unknown"),
        }
    }
}

/// A slash command the agent accepts (ACP `available_commands_update`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Single option inside a select [`ConfigOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOption {
    pub value: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Named group of [`SelectOption`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectOptionGroup {
    pub group: String,
    pub name: String,
    #[serde(default)]
    pub options: Vec<SelectOption>,
}

/// Either a flat option or a group of options inside a [`ConfigOption`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigOptionChoice {
    Group(SelectOptionGroup),
    Option(SelectOption),
}

/// Current value of a [`ConfigOption`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ConfigValue {
    Bool(bool),
    String(String),
    Other(Value),
}

impl Default for ConfigValue {
    fn default() -> Self {
        Self::String(String::new())
    }
}

/// Configurable option exposed by an ACP session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigOption {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(rename = "type", default)]
    pub option_type: String,
    #[serde(default)]
    pub current_value: ConfigValue,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<ConfigOptionChoice>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// One mode entry inside [`SessionModes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMode {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Current and available modes reported for a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModes {
    pub current_mode_id: String,
    #[serde(default)]
    pub available_modes: Vec<SessionMode>,
}

/// Message queued while a session is busy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
}

/// Usage-limit state attached to a live session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionLimit {
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u64_lenient"
    )]
    pub resets_at: Option<u64>,
    #[serde(default)]
    pub dismissed: bool,
}

/// Monetary cost attached to a [`SessionUsage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCost {
    pub amount: f64,
    pub currency: String,
}

/// Context-window usage reported by the agent (`usage_update`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionUsage {
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub used: u64,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub size: u64,
    /// Kept nullable on serialization to match the React app (`"cost": null`).
    #[serde(default)]
    pub cost: Option<UsageCost>,
}

/// Numbers from the last finished turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnStats {
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub duration_ms: u64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u64_lenient"
    )]
    pub input_tokens: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u64_lenient"
    )]
    pub output_tokens: Option<u64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u64_lenient"
    )]
    pub cached_read_tokens: Option<u64>,
}

/// Status of a single quota window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum QuotaStatus {
    #[default]
    Ok,
    Warning,
    Limited,
}

/// One account-level limit (e.g. a plan's 5-hour window). Agent-agnostic.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaEntry {
    pub id: String,
    pub label: String,
    pub status: QuotaStatus,
    /// Percent used, 0-100, when the agent reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub utilization: Option<f64>,
    /// Epoch ms.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_opt_u64_lenient"
    )]
    pub resets_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Latest quota entries reported for one account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountUsage {
    pub entries: BTreeMap<String, QuotaEntry>,
    #[serde(default, deserialize_with = "de_u64_lenient")]
    pub updated_at: u64,
}

/// Conversation state (serialized without live-process fields in `saved.rs`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub key: String,
    pub agent_id: String,
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub items: Vec<ChatItem>,
    pub busy: bool,
    pub config_options: Vec<ConfigOption>,
    pub modes: Option<SessionModes>,
    pub created_at: u64,
    /// Last message or reply; drives sidebar ordering.
    pub updated_at: u64,
    /// Opened via "새 대화" but no message sent yet; hidden from the sidebar.
    pub draft: bool,
    /// False for transcripts restored from disk until the agent session is resumed.
    pub attached: bool,
    /// Launch option values the session's process was started with.
    pub launch: Launch,
    /// Why reconnecting failed; set to stop automatic retries until the user asks.
    pub attach_error: Option<String>,
    /// A finished task whose worktree was cleaned up: history only, no reconnecting.
    pub archived: bool,
    /// Slash commands the agent advertised for this session.
    pub commands: Option<Vec<AgentCommand>>,
    /// Set when this session hit its usage limit; cleared when a later turn finishes.
    pub limited: Option<SessionLimit>,
    /// Context-window usage reported by the agent (`usage_update`).
    pub usage: Option<SessionUsage>,
    /// Numbers from the last finished turn.
    pub last_turn: Option<TurnStats>,
    /// Messages queued while this session is busy (mirrors backend inbox).
    pub queued: Vec<QueuedMessage>,
    /// Set on a lead (agent mode) conversation.
    pub lead: Option<Lead>,
    /// Tasks this lead handed out, newest last.
    pub tasks: Vec<TaskInfo>,
    /// Set on a task's conversation: the lead it belongs to.
    pub parent: Option<TaskParent>,
    /// Key of the lead conversation this one was handed over to.
    pub handed_to: Option<String>,
    /// Key of the lead conversation this one took over from.
    pub handed_from: Option<String>,
    /// Unknown fields of the saved file.
    pub extra: Map<String, Value>,
}

/// Set by an import in its copy of another app's conversation, in the saved file and in [`Session::extra`].
pub const IMPORTED_AT: &str = "importedAt";

impl Session {
    /// Whether another app has this conversation too, with the same agent record behind it.
    pub fn is_imported(&self) -> bool {
        self.extra.contains_key(IMPORTED_AT)
    }

    /// Whether what is in memory counts, not the file.
    pub fn in_use(&self) -> bool {
        self.attached || self.busy || self.draft
    }
}
