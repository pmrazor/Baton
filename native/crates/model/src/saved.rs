//! Lenient serialization and deserialization matching `fromSaved` / `toSaved` in `src/App.tsx`.
//!
//! Uses explicit JSON `Map`/`Value` conversion rather than `#[serde(tag = ...)]` combined with
//! `#[serde(flatten)]` so unknown fields and unknown item kinds survive round-trips intact.

use crate::team::{Lead, TaskInfo, TaskParent};
use crate::types::{
    AgentCommand, Attachment, ChatItem, ConfigOption, ContentBlock, Launch, NoticeLink,
    NoticeTone, PlanEntry, Session, SessionModes, SessionUsage, ToolCallContent, ToolLocation,
    TurnStats, now_ms, value_as_u64,
};
use serde::de::{self, Deserializer};
use serde::ser::{Error as SerError, Serializer};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Live-process fields stripped by `toSaved` in `src/App.tsx`; never written to disk.
const LIVE_SESSION_KEYS: &[&str] = &[
    "busy",
    "attached",
    "draft",
    "attachError",
    "archived",
    "limited",
    "queued",
];

const KNOWN_SESSION_KEYS: &[&str] = &[
    "key",
    "agentId",
    "sessionId",
    "cwd",
    "title",
    "items",
    "configOptions",
    "modes",
    "createdAt",
    "updatedAt",
    "launch",
    "commands",
    "usage",
    "lastTurn",
    "lead",
    "tasks",
    "parent",
    "handedTo",
    "handedFrom",
];

fn str_or_empty(v: Option<Value>) -> String {
    match v {
        Some(Value::String(s)) => s,
        _ => String::new(),
    }
}

fn opt_str(v: Option<Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

fn opt_non_empty_str(map: &mut Map<String, Value>, key: &str) -> Option<String> {
    match map.remove(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s),
        _ => None,
    }
}

fn insert_extra(
    out: &mut Map<String, Value>,
    extra: &Map<String, Value>,
    skip: &[&str],
) {
    for (k, v) in extra {
        if !skip.contains(&k.as_str()) {
            out.insert(k.clone(), v.clone());
        }
    }
}

fn parse_attachments(v: Option<Value>) -> Vec<Attachment> {
    let Some(Value::Array(arr)) = v else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| serde_json::from_value::<Attachment>(item).ok())
        .collect()
}

fn parse_locations(v: Option<Value>) -> Vec<ToolLocation> {
    let Some(Value::Array(arr)) = v else {
        return Vec::new();
    };
    arr.into_iter()
        .filter_map(|item| serde_json::from_value::<ToolLocation>(item).ok())
        .collect()
}

fn parse_tool_contents(v: Option<Value>) -> Vec<ToolCallContent> {
    let Some(Value::Array(arr)) = v else {
        return Vec::new();
    };
    arr.into_iter()
        .map(ToolCallContent::from_saved_value)
        .collect()
}

fn parse_plan_entries(v: Option<Value>) -> Vec<PlanEntry> {
    let Some(Value::Array(arr)) = v else {
        return Vec::new();
    };
    arr.into_iter()
        .map(|entry| {
            let Value::Object(mut m) = entry else {
                return PlanEntry::default();
            };
            let content = str_or_empty(m.remove("content"));
            let priority = opt_str(m.remove("priority"));
            let status = str_or_empty(m.remove("status"));
            PlanEntry {
                content,
                priority,
                status,
                extra: m,
            }
        })
        .collect()
}

impl ToolCallContent {
    pub(crate) fn from_saved_value(val: Value) -> Self {
        let Value::Object(mut map) = val else {
            return Self::Unknown(val);
        };
        let kind = map.get("type").and_then(Value::as_str);
        match kind {
            Some("content") => {
                map.remove("type");
                let content = match map.remove("content") {
                    Some(v @ Value::Object(_)) => serde_json::from_value::<ContentBlock>(v).ok(),
                    Some(Value::Null) | None => None,
                    Some(other) => {
                        map.insert("content".to_owned(), other);
                        None
                    }
                };
                Self::Content {
                    content,
                    extra: map,
                }
            }
            Some("diff") => {
                map.remove("type");
                let path = str_or_empty(map.remove("path"));
                let old_text = opt_str(map.remove("oldText"));
                let new_text = str_or_empty(map.remove("newText"));
                Self::Diff {
                    path,
                    old_text,
                    new_text,
                    extra: map,
                }
            }
            Some("terminal") => {
                map.remove("type");
                let terminal_id = str_or_empty(map.remove("terminalId"));
                Self::Terminal {
                    terminal_id,
                    extra: map,
                }
            }
            _ => Self::Unknown(Value::Object(map)),
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut map = Map::new();
        match self {
            Self::Content { content, extra } => {
                map.insert("type".to_owned(), Value::String("content".to_owned()));
                if let Some(block) = content
                    && let Ok(v) = serde_json::to_value(block)
                {
                    map.insert("content".to_owned(), v);
                }
                insert_extra(&mut map, extra, &["type", "content"]);
                Value::Object(map)
            }
            Self::Diff {
                path,
                old_text,
                new_text,
                extra,
            } => {
                map.insert("type".to_owned(), Value::String("diff".to_owned()));
                map.insert("path".to_owned(), Value::String(path.clone()));
                map.insert(
                    "oldText".to_owned(),
                    old_text
                        .as_ref()
                        .map_or(Value::Null, |s| Value::String(s.clone())),
                );
                map.insert("newText".to_owned(), Value::String(new_text.clone()));
                insert_extra(&mut map, extra, &["type", "path", "oldText", "newText"]);
                Value::Object(map)
            }
            Self::Terminal { terminal_id, extra } => {
                map.insert("type".to_owned(), Value::String("terminal".to_owned()));
                map.insert("terminalId".to_owned(), Value::String(terminal_id.clone()));
                insert_extra(&mut map, extra, &["type", "terminalId"]);
                Value::Object(map)
            }
            Self::Unknown(v) => v.clone(),
        }
    }
}

impl Serialize for ToolCallContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ToolCallContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Self::from_saved_value(value))
    }
}

impl ChatItem {
    /// Parse a single transcript item leniently; unknown kinds and non-objects become [`ChatItem::Unknown`].
    pub(crate) fn from_saved_value(val: Value) -> Self {
        let Value::Object(mut map) = val else {
            return Self::Unknown(val);
        };
        let Some(kind) = map.get("kind").and_then(Value::as_str) else {
            return Self::Unknown(Value::Object(map));
        };
        match kind {
            "user" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let text = str_or_empty(map.remove("text"));
                let started_at = map.remove("startedAt").as_ref().and_then(value_as_u64);
                let duration_ms = map.remove("durationMs").as_ref().and_then(value_as_u64);
                let attachments = parse_attachments(map.remove("attachments"));
                let tag = opt_str(map.remove("tag"));
                Self::User {
                    id,
                    text,
                    started_at,
                    duration_ms,
                    attachments,
                    tag,
                    extra: map,
                }
            }
            "brief" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let text = str_or_empty(map.remove("text"));
                let label = str_or_empty(map.remove("label"));
                let started_at = map.remove("startedAt").as_ref().and_then(value_as_u64);
                let duration_ms = map.remove("durationMs").as_ref().and_then(value_as_u64);
                let attachments = parse_attachments(map.remove("attachments"));
                Self::Brief {
                    id,
                    text,
                    label,
                    started_at,
                    duration_ms,
                    attachments,
                    extra: map,
                }
            }
            "assistant" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let text = str_or_empty(map.remove("text"));
                Self::Assistant {
                    id,
                    text,
                    extra: map,
                }
            }
            "thought" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let text = str_or_empty(map.remove("text"));
                Self::Thought {
                    id,
                    text,
                    extra: map,
                }
            }
            "tool" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let tool_call_id = str_or_empty(map.remove("toolCallId"));
                let title = str_or_empty(map.remove("title"));
                let tool_kind = str_or_empty(map.remove("toolKind"));
                let status = str_or_empty(map.remove("status"));
                let content = parse_tool_contents(map.remove("content"));
                let locations = parse_locations(map.remove("locations"));
                let raw_input = map.remove("rawInput");
                Self::Tool {
                    id,
                    tool_call_id,
                    title,
                    tool_kind,
                    status,
                    content,
                    locations,
                    raw_input,
                    extra: map,
                }
            }
            "plan" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let entries = parse_plan_entries(map.remove("entries"));
                Self::Plan {
                    id,
                    entries,
                    extra: map,
                }
            }
            "notice" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let text = str_or_empty(map.remove("text"));
                let tone = match map.remove("tone").as_ref().and_then(Value::as_str) {
                    Some("error") => NoticeTone::Error,
                    _ => NoticeTone::Info,
                };
                let link = match map.remove("link") {
                    Some(v @ Value::Object(_)) => match serde_json::from_value::<NoticeLink>(v.clone()) {
                        Ok(l) => Some(l),
                        Err(_) => {
                            map.insert("link".to_owned(), v);
                            None
                        }
                    },
                    Some(Value::Null) | None => None,
                    Some(other) => {
                        map.insert("link".to_owned(), other);
                        None
                    }
                };
                Self::Notice {
                    id,
                    text,
                    tone,
                    link,
                    extra: map,
                }
            }
            "compaction" => {
                map.remove("kind");
                let id = str_or_empty(map.remove("id"));
                let compaction_id = str_or_empty(map.remove("compactionId"));
                let status = str_or_empty(map.remove("status"));
                let summary = str_or_empty(map.remove("summary"));
                let error = opt_str(map.remove("error"));
                Self::Compaction {
                    id,
                    compaction_id,
                    status,
                    summary,
                    error,
                    extra: map,
                }
            }
            _ => Self::Unknown(Value::Object(map)),
        }
    }

    pub(crate) fn to_value(&self) -> Value {
        let mut map = Map::new();
        match self {
            Self::User {
                id,
                text,
                started_at,
                duration_ms,
                attachments,
                tag,
                extra,
            } => {
                map.insert("kind".to_owned(), Value::String("user".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                if let Some(ts) = started_at {
                    map.insert("startedAt".to_owned(), Value::from(*ts));
                }
                if let Some(ms) = duration_ms {
                    map.insert("durationMs".to_owned(), Value::from(*ms));
                }
                if !attachments.is_empty()
                    && let Ok(v) = serde_json::to_value(attachments)
                {
                    map.insert("attachments".to_owned(), v);
                }
                if let Some(t) = tag {
                    map.insert("tag".to_owned(), Value::String(t.clone()));
                }
                insert_extra(
                    &mut map,
                    extra,
                    &[
                        "kind",
                        "id",
                        "text",
                        "startedAt",
                        "durationMs",
                        "attachments",
                        "tag",
                    ],
                );
                Value::Object(map)
            }
            Self::Brief {
                id,
                text,
                label,
                started_at,
                duration_ms,
                attachments,
                extra,
            } => {
                map.insert("kind".to_owned(), Value::String("brief".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                map.insert("label".to_owned(), Value::String(label.clone()));
                if let Some(ts) = started_at {
                    map.insert("startedAt".to_owned(), Value::from(*ts));
                }
                if let Some(ms) = duration_ms {
                    map.insert("durationMs".to_owned(), Value::from(*ms));
                }
                if !attachments.is_empty()
                    && let Ok(v) = serde_json::to_value(attachments)
                {
                    map.insert("attachments".to_owned(), v);
                }
                insert_extra(
                    &mut map,
                    extra,
                    &[
                        "kind",
                        "id",
                        "text",
                        "label",
                        "startedAt",
                        "durationMs",
                        "attachments",
                    ],
                );
                Value::Object(map)
            }
            Self::Assistant { id, text, extra } => {
                map.insert("kind".to_owned(), Value::String("assistant".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                insert_extra(&mut map, extra, &["kind", "id", "text"]);
                Value::Object(map)
            }
            Self::Thought { id, text, extra } => {
                map.insert("kind".to_owned(), Value::String("thought".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                insert_extra(&mut map, extra, &["kind", "id", "text"]);
                Value::Object(map)
            }
            Self::Tool {
                id,
                tool_call_id,
                title,
                tool_kind,
                status,
                content,
                locations,
                raw_input,
                extra,
            } => {
                map.insert("kind".to_owned(), Value::String("tool".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("toolCallId".to_owned(), Value::String(tool_call_id.clone()));
                map.insert("title".to_owned(), Value::String(title.clone()));
                map.insert("toolKind".to_owned(), Value::String(tool_kind.clone()));
                map.insert("status".to_owned(), Value::String(status.clone()));
                map.insert(
                    "content".to_owned(),
                    Value::Array(content.iter().map(ToolCallContent::to_value).collect()),
                );
                map.insert(
                    "locations".to_owned(),
                    serde_json::to_value(locations).unwrap_or_else(|_| Value::Array(Vec::new())),
                );
                if let Some(raw) = raw_input {
                    map.insert("rawInput".to_owned(), raw.clone());
                }
                insert_extra(
                    &mut map,
                    extra,
                    &[
                        "kind",
                        "id",
                        "toolCallId",
                        "title",
                        "toolKind",
                        "status",
                        "content",
                        "locations",
                        "rawInput",
                    ],
                );
                Value::Object(map)
            }
            Self::Plan { id, entries, extra } => {
                map.insert("kind".to_owned(), Value::String("plan".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert(
                    "entries".to_owned(),
                    serde_json::to_value(entries).unwrap_or_else(|_| Value::Array(Vec::new())),
                );
                insert_extra(&mut map, extra, &["kind", "id", "entries"]);
                Value::Object(map)
            }
            Self::Notice {
                id,
                text,
                tone,
                link,
                extra,
            } => {
                map.insert("kind".to_owned(), Value::String("notice".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert("text".to_owned(), Value::String(text.clone()));
                let tone_str = match tone {
                    NoticeTone::Info => "info",
                    NoticeTone::Error => "error",
                };
                map.insert("tone".to_owned(), Value::String(tone_str.to_owned()));
                if let Some(l) = link
                    && let Ok(v) = serde_json::to_value(l)
                {
                    map.insert("link".to_owned(), v);
                }
                insert_extra(&mut map, extra, &["kind", "id", "text", "tone", "link"]);
                Value::Object(map)
            }
            Self::Compaction {
                id,
                compaction_id,
                status,
                summary,
                error,
                extra,
            } => {
                map.insert("kind".to_owned(), Value::String("compaction".to_owned()));
                map.insert("id".to_owned(), Value::String(id.clone()));
                map.insert(
                    "compactionId".to_owned(),
                    Value::String(compaction_id.clone()),
                );
                map.insert("status".to_owned(), Value::String(status.clone()));
                map.insert("summary".to_owned(), Value::String(summary.clone()));
                if let Some(err) = error {
                    map.insert("error".to_owned(), Value::String(err.clone()));
                }
                insert_extra(
                    &mut map,
                    extra,
                    &["kind", "id", "compactionId", "status", "summary", "error"],
                );
                Value::Object(map)
            }
            Self::Unknown(v) => v.clone(),
        }
    }
}

impl Serialize for ChatItem {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ChatItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(Self::from_saved_value(value))
    }
}

impl Session {
    /// Load a saved session from JSON text (`<workspace>/.baton/sessions/*.json`).
    pub fn from_saved_str(json: &str) -> serde_json::Result<Self> {
        serde_json::from_str(json)
    }

    /// Load a saved session from a JSON value, returning `None` if required fields are missing.
    pub fn from_saved_value(value: Value) -> Option<Self> {
        Self::from_saved_value_with_now(value, now_ms()).ok()
    }

    pub(crate) fn from_saved_value_with_now(value: Value, now: u64) -> Result<Self, String> {
        let Value::Object(mut map) = value else {
            return Err("saved session must be a JSON object".to_owned());
        };
        let key = opt_non_empty_str(&mut map, "key")
            .ok_or_else(|| "saved session missing non-empty key".to_owned())?;
        let agent_id = opt_non_empty_str(&mut map, "agentId")
            .ok_or_else(|| "saved session missing non-empty agentId".to_owned())?;
        let session_id = opt_non_empty_str(&mut map, "sessionId")
            .ok_or_else(|| "saved session missing non-empty sessionId".to_owned())?;
        let cwd = opt_non_empty_str(&mut map, "cwd")
            .ok_or_else(|| "saved session missing non-empty cwd".to_owned())?;

        for live in LIVE_SESSION_KEYS {
            map.remove(*live);
        }

        let title = match map.remove("title") {
            Some(Value::String(s)) => s,
            _ => "대화".to_owned(),
        };
        let items = match map.remove("items") {
            Some(Value::Array(arr)) => arr.into_iter().map(ChatItem::from_saved_value).collect(),
            _ => Vec::new(),
        };
        let config_options = match map.remove("configOptions") {
            Some(Value::Array(arr)) => arr
                .into_iter()
                .filter_map(|v| serde_json::from_value::<ConfigOption>(v).ok())
                .collect(),
            _ => Vec::new(),
        };
        let modes = match map.remove("modes") {
            Some(v @ Value::Object(_)) => serde_json::from_value::<SessionModes>(v).ok(),
            _ => None,
        };
        let raw_created = map.remove("createdAt").as_ref().and_then(value_as_u64);
        let raw_updated = map.remove("updatedAt").as_ref().and_then(value_as_u64);
        let created_at = raw_created.unwrap_or(now);
        let updated_at = raw_updated.or(raw_created).unwrap_or(now);
        let launch = match map.remove("launch") {
            Some(Value::Object(obj)) => obj
                .into_iter()
                .filter_map(|(k, v)| match v {
                    Value::String(s) => Some((k, s)),
                    _ => None,
                })
                .collect::<Launch>(),
            _ => Launch::new(),
        };
        let commands = match map.remove("commands") {
            Some(Value::Array(arr)) => Some(
                arr.into_iter()
                    .filter_map(|v| serde_json::from_value::<AgentCommand>(v).ok())
                    .collect(),
            ),
            _ => None,
        };
        let usage = match map.remove("usage") {
            Some(v @ Value::Object(_)) => serde_json::from_value::<SessionUsage>(v).ok(),
            _ => None,
        };
        let last_turn = match map.remove("lastTurn") {
            Some(v @ Value::Object(_)) => serde_json::from_value::<TurnStats>(v).ok(),
            _ => None,
        };

        let lead = map.remove("lead").and_then(|v| serde_json::from_value::<Lead>(v).ok());
        let tasks = match map.remove("tasks") {
            Some(Value::Array(arr)) => arr
                .into_iter()
                .filter_map(|v| serde_json::from_value::<TaskInfo>(v).ok())
                .map(TaskInfo::restored)
                .collect(),
            _ => Vec::new(),
        };
        let parent = map.remove("parent").and_then(|v| serde_json::from_value::<TaskParent>(v).ok());
        let handed_to = opt_non_empty_str(&mut map, "handedTo");
        let handed_from = opt_non_empty_str(&mut map, "handedFrom");

        Ok(Self {
            key,
            agent_id,
            session_id,
            cwd,
            title,
            items,
            busy: false,
            config_options,
            modes,
            created_at,
            updated_at,
            draft: false,
            attached: false,
            launch,
            attach_error: None,
            archived: false,
            commands,
            limited: None,
            usage,
            last_turn,
            queued: Vec::new(),
            lead,
            tasks,
            parent,
            handed_to,
            handed_from,
            extra: map,
        })
    }

    /// Serialize this session into a JSON value compatible with the React app (live fields stripped).
    pub fn to_saved_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("key".to_owned(), Value::String(self.key.clone()));
        map.insert("agentId".to_owned(), Value::String(self.agent_id.clone()));
        map.insert(
            "sessionId".to_owned(),
            Value::String(self.session_id.clone()),
        );
        map.insert("cwd".to_owned(), Value::String(self.cwd.clone()));
        map.insert("title".to_owned(), Value::String(self.title.clone()));
        map.insert(
            "items".to_owned(),
            Value::Array(self.items.iter().map(ChatItem::to_value).collect()),
        );
        map.insert(
            "configOptions".to_owned(),
            serde_json::to_value(&self.config_options).unwrap_or_else(|_| Value::Array(Vec::new())),
        );
        map.insert(
            "modes".to_owned(),
            match &self.modes {
                Some(m) => serde_json::to_value(m).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
        map.insert("createdAt".to_owned(), Value::from(self.created_at));
        map.insert("updatedAt".to_owned(), Value::from(self.updated_at));
        map.insert(
            "launch".to_owned(),
            serde_json::to_value(&self.launch).unwrap_or_else(|_| Value::Object(Map::new())),
        );
        if let Some(cmds) = &self.commands {
            map.insert(
                "commands".to_owned(),
                serde_json::to_value(cmds).unwrap_or_else(|_| Value::Array(Vec::new())),
            );
        }
        map.insert(
            "usage".to_owned(),
            match &self.usage {
                Some(u) => serde_json::to_value(u).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );
        map.insert(
            "lastTurn".to_owned(),
            match &self.last_turn {
                Some(t) => serde_json::to_value(t).unwrap_or(Value::Null),
                None => Value::Null,
            },
        );

        let mut team = |name: &str, value: Option<serde_json::Result<Value>>| {
            if let Some(Ok(value)) = value {
                map.insert(name.to_owned(), value);
            }
        };
        team("lead", self.lead.as_ref().map(serde_json::to_value));
        team("tasks", (self.lead.is_some() || !self.tasks.is_empty()).then(|| serde_json::to_value(&self.tasks)));
        team("parent", self.parent.as_ref().map(serde_json::to_value));
        team("handedTo", self.handed_to.as_ref().map(serde_json::to_value));
        team("handedFrom", self.handed_from.as_ref().map(serde_json::to_value));

        for (k, v) in &self.extra {
            if !KNOWN_SESSION_KEYS.contains(&k.as_str())
                && !LIVE_SESSION_KEYS.contains(&k.as_str())
            {
                map.insert(k.clone(), v.clone());
            }
        }
        Value::Object(map)
    }

    /// Serialize this session into a JSON string without live-process fields.
    pub fn to_saved_string(&self) -> serde_json::Result<String> {
        serde_json::to_string(self)
    }
}

impl Serialize for Session {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let value = self.to_saved_value();
        value.serialize(serializer).map_err(S::Error::custom)
    }
}

impl<'de> Deserialize<'de> for Session {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::from_saved_value_with_now(value, now_ms()).map_err(de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trips_unknown_session_fields_item_fields_and_unknown_kind() {
        let input: Value = serde_json::from_str(
            r#"{
            "key": "claude:s1",
            "agentId": "claude",
            "sessionId": "s1",
            "cwd": "/work",
            "title": "예시",
            "createdAt": 1000,
            "updatedAt": 2000,
            "launch": { "profile": "p1" },
            "lead": { "teamId": "auto" },
            "parent": { "key": "codex:lead", "taskId": "t1" },
            "handedTo": "codex:next",
            "handedFrom": "dsh:prev",
            "tasks": [{ "id": "t1", "status": "done", "custom": true }],
            "futureSessionField": { "nested": [1, 2, 3] },
            "busy": true,
            "attached": true,
            "draft": true,
            "attachError": "err",
            "archived": true,
            "limited": { "resetsAt": 9999, "dismissed": true },
            "queued": [{ "id": "q1", "text": "hi", "attachments": [] }],
            "items": [
                {
                    "kind": "user",
                    "id": "1",
                    "text": "안녕",
                    "startedAt": 1000,
                    "durationMs": 500,
                    "tag": "작업 중에 전달됨",
                    "extraUser": 42
                },
                {
                    "kind": "tool",
                    "id": "2",
                    "toolCallId": "tc1",
                    "title": "Edit a.rs",
                    "toolKind": "edit",
                    "status": "completed",
                    "content": [
                        { "type": "content", "content": { "type": "text", "text": "ok", "meta": 1 }, "extraC": true },
                        { "type": "diff", "path": "a.rs", "oldText": null, "newText": "new" },
                        { "type": "terminal", "terminalId": "term-1" },
                        { "type": "future_content", "payload": "keep-me" }
                    ],
                    "locations": [{ "path": "a.rs", "line": 10 }],
                    "rawInput": { "cmd": "ls" },
                    "rawOutput": [1, { "x": 2 }],
                    "_meta": { "source": "mcp" }
                },
                {
                    "kind": "future_widget",
                    "id": "3",
                    "data": { "foo": "bar" }
                },
                {
                    "kind": "notice",
                    "id": "4",
                    "text": "끊겼어요",
                    "tone": "error",
                    "link": { "key": "claude:s2", "label": "열기" }
                }
            ]
        }"#,
        )
        .unwrap();

        let session = Session::from_saved_str(&input.to_string()).unwrap();
        // Live-process fields are reset on load and not retained in extra.
        assert!(!session.busy);
        assert!(!session.attached);
        assert!(!session.draft);
        assert_eq!(session.attach_error, None);
        assert!(!session.archived);
        assert_eq!(session.limited, None);
        assert!(session.queued.is_empty());

        let saved_json = session.to_saved_string().unwrap();
        let saved: Value = serde_json::from_str(&saved_json).unwrap();

        for live in LIVE_SESSION_KEYS {
            assert!(
                saved.get(*live).is_none(),
                "live field {live} must not be serialized"
            );
        }

        // Agent mode and unknown session fields survive unchanged.
        assert_eq!(saved["lead"], input["lead"]);
        assert_eq!(saved["parent"], input["parent"]);
        assert_eq!(saved["handedTo"], input["handedTo"]);
        assert_eq!(saved["handedFrom"], input["handedFrom"]);
        assert_eq!(saved["tasks"][0]["status"], "done");
        assert_eq!(saved["tasks"][0]["custom"], true);
        assert_eq!(saved["futureSessionField"], input["futureSessionField"]);

        // Unknown item fields and unknown item kinds survive unchanged.
        assert_eq!(saved["items"][0]["extraUser"], 42);
        assert_eq!(saved["items"][0]["tag"], "작업 중에 전달됨");
        assert_eq!(saved["items"][1]["rawOutput"], json!([1, { "x": 2 }]));
        assert_eq!(saved["items"][1]["_meta"], json!({ "source": "mcp" }));
        assert_eq!(saved["items"][1]["content"][0]["extraC"], true);
        assert_eq!(saved["items"][1]["content"][0]["content"]["meta"], 1);
        assert_eq!(saved["items"][1]["content"][1]["oldText"], Value::Null);
        assert_eq!(saved["items"][1]["content"][2]["terminalId"], "term-1");
        assert_eq!(
            saved["items"][1]["content"][3],
            json!({ "type": "future_content", "payload": "keep-me" })
        );
        assert_eq!(saved["items"][2], input["items"][2]);
        assert_eq!(saved["items"][3]["tone"], "error");
        assert_eq!(saved["items"][3]["link"], input["items"][3]["link"]);
        assert_eq!(saved["usage"], Value::Null);
        assert_eq!(saved["lastTurn"], Value::Null);
        assert_eq!(saved["modes"], Value::Null);
    }

    #[test]
    fn lenient_defaults_and_required_fields() {
        let minimal = json!({
            "key": "claude:min",
            "agentId": "claude",
            "sessionId": "min",
            "cwd": "/work",
            "createdAt": 12345
        });
        let s = Session::from_saved_value(minimal).unwrap();
        assert_eq!(s.title, "대화");
        assert!(s.items.is_empty());
        assert!(s.config_options.is_empty());
        assert_eq!(s.modes, None);
        assert_eq!(s.usage, None);
        assert_eq!(s.last_turn, None);
        assert_eq!(s.created_at, 12345);
        assert_eq!(s.updated_at, 12345);
        assert!(s.launch.is_empty());
        assert!(!s.busy);
        assert!(!s.draft);
        assert!(!s.attached);

        assert!(Session::from_saved_value(json!({})).is_none());
        assert!(
            Session::from_saved_value(json!({
                "key": "",
                "agentId": "claude",
                "sessionId": "s",
                "cwd": "/work"
            }))
            .is_none()
        );
        assert!(
            Session::from_saved_value(json!({
                "key": "claude:s",
                "agentId": "claude",
                "sessionId": "s"
            }))
            .is_none()
        );
        assert!(Session::from_saved_str("not json").is_err());
    }

    #[test]
    fn never_writes_live_fields_even_when_set_in_memory() {
        let mut s = Session::from_saved_value(json!({
            "key": "claude:live",
            "agentId": "claude",
            "sessionId": "live",
            "cwd": "/work"
        }))
        .unwrap();
        s.busy = true;
        s.attached = true;
        s.draft = true;
        s.attach_error = Some("failed".to_owned());
        s.archived = true;
        s.limited = Some(crate::types::SessionLimit {
            resets_at: Some(123),
            dismissed: false,
        });
        s.queued.push(crate::types::QueuedMessage {
            id: "q1".to_owned(),
            text: "wait".to_owned(),
            attachments: Vec::new(),
        });

        let saved = s.to_saved_value();
        for live in LIVE_SESSION_KEYS {
            assert!(saved.get(*live).is_none(), "{live} leaked into saved JSON");
        }
    }
}
