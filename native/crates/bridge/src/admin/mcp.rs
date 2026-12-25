//! Shared MCP servers (`baton_core::mcp`).

use std::{future::Future, sync::Arc};

use baton_core::{
    mcp::{self, McpAgentOwnServer, McpAgentSupport, McpCheckResult, McpServerConfig, McpStore},
    ops,
};

use super::Admin;

impl Admin {
    pub fn mcp_list(&self) -> impl Future<Output = Result<Vec<McpServerConfig>, String>> + Send + use<> {
        self.block(|stopped| stopped, |core| Ok(core.state::<Arc<McpStore>>().list()))
    }

    /// Replaces the whole list. New conversations use it right away.
    pub fn mcp_save(&self, servers: Vec<McpServerConfig>) -> impl Future<Output = Result<(), String>> + Send + use<> {
        self.block(|stopped| stopped, move |core| core.state::<Arc<McpStore>>().save(servers))
    }

    /// Starts the server, or connects to it, and asks for its tools.
    pub fn mcp_check(&self, server: McpServerConfig) -> impl Future<Output = Result<McpCheckResult, String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { Ok(mcp::check(&server, core.version()).await) })
    }

    /// The installed agents, and whether they take http servers.
    pub fn mcp_support(&self) -> impl Future<Output = Result<Vec<McpAgentSupport>, String>> + Send + use<> {
        self.run(|stopped| stopped, |core| async move { ops::mcp_agent_support(&core).await.map_err(|e| e.message) })
    }

    /// What the agents have in their own configuration files, which are only read.
    pub fn mcp_own_servers(&self) -> impl Future<Output = Result<Vec<McpAgentOwnServer>, String>> + Send + use<> {
        self.block(|stopped| stopped, |_| Ok(mcp::own_servers()))
    }
}
