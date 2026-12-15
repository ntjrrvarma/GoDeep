//! Newline-delimited JSON-RPC 2.0 helpers for the Model Context Protocol (stdio).

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::McpError;

/// MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Descriptor for a single tool exposed by an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub server: String,
    pub name: String,
    pub description: String,
    #[serde(default)]
    pub input_schema: Value,
}

impl ToolDescriptor {
    /// Namespaced tool identifier used in the agent ReAct loop (`mcp.<server>.<name>`).
    pub fn qualified_name(&self) -> String {
        format!("mcp.{}.{}", self.server, self.name)
    }
}

/// Parse a qualified MCP tool name (`mcp.<server>.<tool>`) into `(server, tool)`.
pub fn parse_qualified_tool_name(qualified: &str) -> Option<(&str, &str)> {
    let rest = qualified.strip_prefix("mcp.")?;
    let (server, tool) = rest.split_once('.')?;
    if server.is_empty() || tool.is_empty() {
        return None;
    }
    Some((server, tool))
}

/// Build a JSON-RPC 2.0 request object.
pub fn build_request(id: u64, method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    })
}

/// Build a JSON-RPC 2.0 notification object (no `id`).
pub fn build_notification(method: &str, params: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": params,
    })
}

/// Encode a JSON-RPC message as a single newline-delimited frame for MCP stdio.
pub fn encode_json_line(message: &Value) -> Result<String, McpError> {
    let mut line = serde_json::to_string(message)
        .map_err(|e| McpError::Protocol(format!("serialize JSON-RPC failed: {e}")))?;
    line.push('\n');
    Ok(line)
}

/// Parse an MCP `tools/list` result payload into [`ToolDescriptor`] items.
pub fn parse_tools_list_result(server: &str, result: &Value) -> Vec<ToolDescriptor> {
    let Some(tools) = result.get("tools").and_then(Value::as_array) else {
        return Vec::new();
    };
    tools
        .iter()
        .filter_map(|item| {
            let name = item.get("name")?.as_str()?.trim();
            if name.is_empty() {
                return None;
            }
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let input_schema = item
                .get("inputSchema")
                .cloned()
                .unwrap_or_else(|| json!({ "type": "object" }));
            Some(ToolDescriptor {
                server: server.to_string(),
                name: name.to_string(),
                description,
                input_schema,
            })
        })
        .collect()
}

/// Render an MCP `tools/call` result payload into a plain-text observation for the agent.
pub fn format_tool_call_result(result: &Value) -> Result<String, McpError> {
    let is_error = result
        .get("isError")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut parts = Vec::new();
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        for item in content {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                parts.push(text.to_string());
            } else if let Some(uri) = item.get("resource").and_then(|r| r.get("uri")).and_then(Value::as_str) {
                parts.push(format!("[resource: {uri}]"));
            } else {
                parts.push(item.to_string());
            }
        }
    }

    let rendered = if parts.is_empty() {
        result.to_string()
    } else {
        parts.join("\n")
    };

    if is_error {
        Err(McpError::ToolCallFailed(rendered))
    } else {
        Ok(rendered)
    }
}
