//! Shared MCP servers.

use std::sync::Arc;

use baton_core::hub::HubError;
use baton_core::mcp::{self, McpAgentOwnServer, McpAgentSupport, McpCheckResult, McpServerConfig, McpStore};
use baton_core::{ops, Core};
use serde_json::Value;
use tauri::{AppHandle, Manager, State};

#[tauri::command]
pub fn mcp_list(core: State<'_, Core>) -> Vec<McpServerConfig> {
    core.state::<Arc<McpStore>>().list()
}

#[tauri::command]
pub fn mcp_save(core: State<'_, Core>, servers: Vec<McpServerConfig>) -> Result<(), String> {
    core.state::<Arc<McpStore>>().save(servers)
}

// An `AppHandle`, not `State`: tauri lets an async command borrow only when it
// returns a `Result`.
#[tauri::command]
pub async fn mcp_check(app: AppHandle, server: McpServerConfig) -> McpCheckResult {
    let core = app.state::<Core>();
    mcp::check(&server, core.version()).await
}

#[tauri::command]
pub async fn mcp_agent_support(core: State<'_, Core>) -> Result<Vec<McpAgentSupport>, HubError> {
    ops::mcp_agent_support(&core).await
}

#[tauri::command]
pub async fn mcp_agent_own_servers() -> Vec<McpAgentOwnServer> {
    ops::mcp_agent_own_servers().await
}

#[tauri::command]
pub fn mcp_parse_toml(text: String) -> Result<Value, String> {
    mcp::mcp_parse_toml(text)
}
