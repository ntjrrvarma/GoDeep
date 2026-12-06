//! Future-proof stub for Model Context Protocol (`.mcp.json`) tool hosting
//! and sandboxed WASM plugin execution.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDescriptor {
    pub server: String,
    pub name: String,
    pub description: String,
}

/// Host interface for discovering and invoking MCP / WASM tools.
pub trait McpHost {
    fn list_tools(&self) -> Vec<ToolDescriptor>;
    fn invoke(&self, tool_name: &str, payload_json: &str) -> Result<String, String>;
}
