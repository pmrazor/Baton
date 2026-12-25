//! What the MCP tab works out without a window (`src/mcp/helpers.ts`): the form's values and errors,
//! pasted JSON or TOML, and texts. Values of variables and headers are secrets: nothing here prints them,
//! so the types that hold them have no `Debug`.

use baton_core::mcp::{
    self, McpAgentOwnServer, McpAgentSupport, McpCheckResult, McpEnvVar, McpServerConfig, McpTransport, RESERVED_NAME,
};
use serde_json::{Map, Value};

const BAD_NAME: &str = "이름은 영문, 숫자, -, _만 1~64자로 입력할 수 있어요.";
const TAKEN: &str = "이미 같은 이름의 서버가 있어요.";

/// The form's fields. Those of the other transport are kept, so that switching back and forth loses nothing.
#[derive(Clone, Default, PartialEq)]
pub struct Draft {
    pub name: String,
    pub enabled: bool,
    pub http: bool,
    pub command: String,
    /// One argument per line.
    pub args: String,
    pub env: Vec<McpEnvVar>,
    pub url: String,
    pub headers: Vec<McpEnvVar>,
}

/// What is wrong with a draft, by field.
#[derive(Debug, Default, PartialEq)]
pub struct Errors {
    pub name: Option<&'static str>,
    pub command: Option<&'static str>,
    pub url: Option<&'static str>,
    /// Of the variables or the headers, whichever the transport has.
    pub pairs: Option<&'static str>,
}

impl Errors {
    pub fn any(&self) -> bool {
        *self != Self::default()
    }
}

impl Draft {
    pub fn new() -> Self {
        Self { enabled: true, ..Self::default() }
    }

    pub fn of(server: &McpServerConfig) -> Self {
        let draft = Self { name: server.name.clone(), enabled: server.enabled, ..Self::default() };
        match server.transport.clone() {
            McpTransport::Stdio { command, args, env } => Self { command, args: args.join("\n"), env, ..draft },
            McpTransport::Http { url, headers } => Self { http: true, url, headers, ..draft },
        }
    }

    pub fn server(&self) -> McpServerConfig {
        let transport = if self.http {
            McpTransport::Http { url: self.url.trim().to_owned(), headers: clean(&self.headers) }
        } else {
            let args = self.args.lines().map(str::trim).filter(|line| !line.is_empty());
            McpTransport::Stdio {
                command: self.command.trim().to_owned(),
                args: args.map(str::to_owned).collect(),
                env: clean(&self.env),
            }
        };
        McpServerConfig { name: self.name.trim().to_owned(), enabled: self.enabled, transport }
    }

    /// `taken`: the names of the other servers.
    pub fn errors(&self, taken: &[String]) -> Errors {
        let name = match self.name.trim() {
            "" => Some("서버 이름을 입력해 주세요."),
            name if is_reserved(name) => Some("\"baton\"은 예약된 이름이라 사용할 수 없어요."),
            name if !is_name(name) => Some(BAD_NAME),
            name if contains(taken, name) => Some(TAKEN),
            _ => None,
        };
        if self.http {
            Errors { name, url: url_error(&self.url), pairs: pairs_error(&self.headers, true), command: None }
        } else {
            let command = self.command.trim().is_empty().then_some("실행할 명령을 입력해 주세요.");
            Errors { name, command, pairs: pairs_error(&self.env, false), url: None }
        }
    }
}

/// Without the rows that were left empty.
fn clean(rows: &[McpEnvVar]) -> Vec<McpEnvVar> {
    let rows = rows.iter().filter(|row| !row.name.trim().is_empty() || !row.value.is_empty());
    rows.map(|row| McpEnvVar { name: row.name.trim().to_owned(), value: row.value.clone() }).collect()
}

/// Asks core, which checks the list again when it is saved.
fn check(name: &str, transport: McpTransport) -> Result<(), String> {
    mcp::validate(&[McpServerConfig { name: name.to_owned(), enabled: true, transport }])
}

fn is_name(name: &str) -> bool {
    check(name, McpTransport::Stdio { command: "x".into(), args: Vec::new(), env: Vec::new() }).is_ok()
}

fn is_reserved(name: &str) -> bool {
    name.eq_ignore_ascii_case(RESERVED_NAME)
}

/// Core doesn't tell names apart that differ only in case.
pub fn contains(names: &[String], name: &str) -> bool {
    names.iter().any(|other| other.eq_ignore_ascii_case(name))
}

fn url_error(url: &str) -> Option<&'static str> {
    let url = url.trim();
    if url.is_empty() {
        return Some("서버 URL을 입력해 주세요.");
    }
    let error = check("url", McpTransport::Http { url: url.to_owned(), headers: Vec::new() }).err()?;
    let scheme = url.split(':').next().unwrap_or_default();
    Some(if error.contains("올바른") {
        "올바른 URL 형식이 아니에요."
    } else if scheme.eq_ignore_ascii_case("http") {
        "http:// 주소는 localhost(127.0.0.1, ::1)에서만 사용할 수 있어요. 원격 서버는 https://를 사용해 주세요."
    } else {
        "https:// 주소(또는 localhost의 http://)만 사용할 수 있어요."
    })
}

fn pairs_error(rows: &[McpEnvVar], headers: bool) -> Option<&'static str> {
    let mut seen: Vec<String> = Vec::new();
    for row in clean(rows) {
        if row.name.is_empty() {
            return Some(if headers { "헤더 이름을 입력해 주세요." } else { "환경 변수 이름을 입력해 주세요." });
        }
        let name = if headers { row.name.to_lowercase() } else { row.name };
        if seen.contains(&name) {
            return Some(if headers { "같은 이름의 헤더가 중복되어 있어요." } else { "같은 이름의 환경 변수가 중복되어 있어요." });
        }
        seen.push(name);
    }
    None
}

// ---- import ----

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Format {
    Auto,
    Json,
    Toml,
}

impl Format {
    /// JSON when the text starts with `{`, otherwise TOML, unless one was chosen.
    pub fn resolve(self, text: &str) -> Self {
        match self {
            Self::Auto if text.trim_start().starts_with('{') => Self::Json,
            Self::Auto => Self::Toml,
            chosen => chosen,
        }
    }
}

/// What a pasted text has: the servers to add, and the names of the others with the reason.
#[derive(Default)]
pub struct Import {
    pub servers: Vec<McpServerConfig>,
    pub skipped: Vec<(String, String)>,
}

pub fn import_text(text: &str, format: Format, taken: &[String]) -> Result<Import, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("가져올 JSON 또는 TOML을 입력해 주세요.".into());
    }
    let parsed = match format.resolve(text) {
        Format::Json => serde_json::from_str(text).map_err(|_| "올바른 JSON 형식이 아니에요.")?,
        _ => mcp::mcp_parse_toml(text.to_owned())?,
    };
    import(&parsed, taken)
}

/// The keys around the servers: Claude and Cursor, VS Code, Codex. They may also be left out.
const WRAPPERS: [&str; 3] = ["mcpServers", "servers", "mcp_servers"];

fn import(parsed: &Value, taken: &[String]) -> Result<Import, String> {
    let mut entries = parsed.as_object().ok_or("설정은 객체 형식이어야 해요.")?;
    if let Some((key, inner)) = WRAPPERS.iter().find_map(|key| Some((key, entries.get(*key)?))) {
        let inner = inner.as_object().ok_or_else(|| format!("\"{key}\" 값은 객체여야 해요."))?;
        // Otherwise it is a server that happens to have this name.
        if !["command", "url", "type"].iter().any(|field| inner.get(*field).is_some_and(Value::is_string)) {
            entries = inner;
        }
    }
    let mut taken = taken.to_vec();
    let mut found = Import::default();
    for (name, config) in entries {
        let trimmed = name.trim();
        match import_server(trimmed, config, &taken) {
            Ok(server) => {
                taken.push(server.name.clone());
                found.servers.push(server);
            }
            Err(reason) => found.skipped.push((if trimmed.is_empty() { name } else { trimmed }.to_owned(), reason)),
        }
    }
    Ok(found)
}

/// The field, unless it is null.
fn field<'a>(config: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    config.get(name).filter(|value| !value.is_null())
}

fn import_server(name: &str, config: &Value, taken: &[String]) -> Result<McpServerConfig, String> {
    let config = config.as_object().ok_or("서버 설정 형식이 올바르지 않아요.")?;
    if is_reserved(name) {
        return Err("\"baton\"은 예약된 이름이라 가져올 수 없어요.".into());
    }
    if !is_name(name) {
        return Err(BAD_NAME.into());
    }
    if contains(taken, name) {
        return Err(TAKEN.into());
    }
    let text = |name: &str| config.get(name).and_then(Value::as_str).map(str::trim);
    let kind = text("type").unwrap_or_default().to_lowercase();
    if kind == "sse" {
        return Err("sse 서버는 아직 지원하지 않아요.".into());
    }
    // Codex reads these from variables when it runs; Baton only has plain headers.
    if field(config, "bearer_token_env_var").is_some() {
        return Err("bearer_token_env_var는 아직 지원하지 않아요 · 헤더로 직접 넣어 주세요".into());
    }
    if field(config, "env_http_headers").is_some() {
        return Err("env_http_headers는 아직 지원하지 않아요 · 헤더 값을 직접 넣어 주세요".into());
    }
    let http = match kind.as_str() {
        "http" | "streamable-http" | "streamablehttp" => true,
        "stdio" => false,
        "" if text("command").is_some() => false,
        "" if text("url").is_some() => true,
        "" => return Err("command 또는 url 항목이 필요해요.".into()),
        other => return Err(format!("지원하지 않는 전송 방식({other})이에요.")),
    };
    let transport = if http {
        let url = text("url").unwrap_or_default();
        if let Some(error) = url_error(url) {
            return Err(error.into());
        }
        // VS Code has `headers`, Codex `http_headers`.
        let headers = field(config, "headers").or_else(|| field(config, "http_headers"));
        let headers = pairs(headers).ok_or("headers 형식이 올바르지 않아요.")?;
        if let Some(error) = pairs_error(&headers, true) {
            return Err(error.into());
        }
        McpTransport::Http { url: url.to_owned(), headers: clean(&headers) }
    } else {
        let command = text("command").filter(|command| !command.is_empty()).ok_or("실행할 명령(command)이 비어 있어요.")?;
        let args = match field(config, "args") {
            None => Some(Vec::new()),
            Some(args) => args.as_array().and_then(|args| args.iter().map(|arg| arg.as_str().map(str::to_owned)).collect()),
        };
        let args = args.ok_or("args는 문자열 배열이어야 해요.")?;
        let env = pairs(field(config, "env")).ok_or("env 형식이 올바르지 않아요.")?;
        if let Some(error) = pairs_error(&env, false) {
            return Err(error.into());
        }
        McpTransport::Stdio { command: command.to_owned(), args, env: clean(&env) }
    };
    let on = config.get("enabled").and_then(Value::as_bool);
    let off = config.get("disabled").and_then(Value::as_bool);
    let enabled = on.or(off.map(|off| !off)).unwrap_or(true);
    Ok(McpServerConfig { name: name.to_owned(), enabled, transport })
}

/// `{ "NAME": value }` or `[{ "name": …, "value": … }]`. `None` for any other shape.
fn pairs(value: Option<&Value>) -> Option<Vec<McpEnvVar>> {
    let scalar = |value: &Value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Bool(on) => Some(on.to_string()),
        Value::Number(n) => Some(match n.as_f64() {
            // "3", also for 3.0.
            Some(float) if n.is_f64() => float.to_string(),
            _ => n.to_string(),
        }),
        _ => None,
    };
    let pair = |name: &str, value: String| McpEnvVar { name: name.trim().to_owned(), value };
    match value {
        None => Some(Vec::new()),
        Some(Value::Object(map)) => {
            map.iter().filter(|(_, value)| !value.is_null()).map(|(name, value)| Some(pair(name, scalar(value)?))).collect()
        }
        Some(Value::Array(rows)) => rows
            .iter()
            .map(|row| {
                let value = row.get("value").filter(|value| !value.is_null());
                Some(pair(row.get("name")?.as_str()?, value.map_or(Some(String::new()), scalar)?))
            })
            .collect(),
        Some(_) => None,
    }
}

// ---- texts ----

pub fn type_name(server: &McpServerConfig) -> &'static str {
    match server.transport {
        McpTransport::Stdio { .. } => "stdio",
        McpTransport::Http { .. } => "http",
    }
}

/// The command line or the address.
pub fn summary(server: &McpServerConfig) -> String {
    match &server.transport {
        McpTransport::Stdio { command, args, .. } => {
            let parts = std::iter::once(command).chain(args).filter(|part| !part.is_empty());
            parts.map(String::as_str).collect::<Vec<_>>().join(" ")
        }
        McpTransport::Http { url, .. } => url.clone(),
    }
}

pub fn check_summary(result: &McpCheckResult) -> String {
    format!("연결됨 · 도구 {}개 · {}ms", result.tools.len(), result.elapsed_ms)
}

fn agent_name(id: &str, support: &[McpAgentSupport]) -> String {
    let known = support.iter().find(|agent| agent.agent_id == id && !agent.agent_name.is_empty());
    known.map(|agent| agent.agent_name.as_str()).unwrap_or(match id {
        "claude" => "Claude",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "dsh" => "DeepSeek",
        other => other,
    })
    .to_owned()
}

/// The servers one agent has in its own configuration files.
pub struct OwnGroup<'a> {
    pub agent: String,
    pub sources: Vec<&'a str>,
    pub servers: Vec<&'a McpAgentOwnServer>,
}

pub fn own_groups<'a>(own: &'a [McpAgentOwnServer], support: &[McpAgentSupport]) -> Vec<OwnGroup<'a>> {
    let mut ids: Vec<&str> = Vec::new();
    for server in own {
        if !ids.contains(&server.agent_id.as_str()) {
            ids.push(&server.agent_id);
        }
    }
    let group = |id: &str| {
        let servers: Vec<_> = own.iter().filter(|server| server.agent_id == id).collect();
        let mut sources: Vec<&str> = Vec::new();
        for server in &servers {
            if !server.source.is_empty() && !sources.contains(&server.source.as_str()) {
                sources.push(&server.source);
            }
        }
        OwnGroup { agent: agent_name(id, support), sources, servers }
    };
    ids.into_iter().map(group).collect()
}

/// Says which agents have a server of this name themselves.
pub fn conflict_warning(name: &str, own: &[McpAgentOwnServer], support: &[McpAgentSupport]) -> Option<String> {
    let mut agents: Vec<String> = Vec::new();
    for server in own.iter().filter(|server| server.name == name) {
        let agent = agent_name(&server.agent_id, support);
        if !agents.contains(&agent) {
            agents.push(agent);
        }
    }
    (!agents.is_empty()).then(|| format!("{} 설정에도 같은 이름이 있어요 · 중복으로 붙을 수 있어요", agents.join(", ")))
}

#[cfg(test)]
#[path = "mcp_edit_tests.rs"]
mod tests;
