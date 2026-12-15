//! Model Context Protocol (`.mcp.json`) stdio tool host for GoDeep (`v0.3`).
//!
//! Discovers `.mcp.json` configurations, connects to stdio MCP servers via
//! newline-delimited JSON-RPC 2.0 (`initialize`, `tools/list`, `tools/call`),
//! and exposes discovered tools under `mcp.<server>.<tool>` for `godeep-agent-core`.

pub mod client;
pub mod config;
pub mod protocol;

use thiserror::Error;

pub use client::{McpClient, McpRegistry, McpServerState, McpServerStatus, McpStatusSnapshot};
pub use config::{discover_mcp_servers, parse_mcp_json, McpServerConfig};
pub use protocol::{
    build_notification, build_request, encode_json_line, format_tool_call_result,
    parse_qualified_tool_name, parse_tools_list_result, ToolDescriptor, MCP_PROTOCOL_VERSION,
};

/// Errors produced while loading `.mcp.json` or talking to an MCP server.
#[derive(Debug, Error)]
pub enum McpError {
    #[error("MCP config error: {0}")]
    Config(String),
    #[error("MCP spawn error: {0}")]
    Spawn(String),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("MCP I/O error: {0}")]
    Io(String),
    #[error("MCP server disconnected")]
    Disconnected,
    #[error("MCP request `{0}` timed out")]
    Timeout(String),
    #[error("MCP tool not found: {0}")]
    ToolNotFound(String),
    #[error("MCP tool returned error: {0}")]
    ToolCallFailed(String),
}

/// Synchronous host trait retained for future WASM / in-process plugin providers.
pub trait McpHost {
    fn list_tools(&self) -> Vec<ToolDescriptor>;
    fn invoke(&self, tool_name: &str, payload_json: &str) -> Result<String, String>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;
    use std::fs;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    fn temp_workspace(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("godeep_mcp_test_{tag}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_standard_mcp_json_config() {
        let raw = r#"{
            "mcpServers": {
                "filesystem": {
                    "command": "npx",
                    "args": ["-y", "@modelcontextprotocol/server-filesystem", "."],
                    "env": { "NODE_ENV": "production" }
                },
                "disabled-one": {
                    "command": "node",
                    "args": ["server.js"],
                    "disabled": true
                }
            }
        }"#;

        let servers = parse_mcp_json(raw).expect("should parse valid .mcp.json");
        assert_eq!(servers.len(), 2);
        let fs_srv = servers.iter().find(|s| s.name == "filesystem").unwrap();
        assert_eq!(fs_srv.command, "npx");
        assert_eq!(fs_srv.args.len(), 3);
        assert_eq!(fs_srv.env.get("NODE_ENV").map(String::as_str), Some("production"));
        assert!(!fs_srv.disabled);

        let dis = servers.iter().find(|s| s.name == "disabled-one").unwrap();
        assert!(dis.disabled);
    }

    #[test]
    fn rejects_invalid_mcp_json() {
        let err = parse_mcp_json("{ not valid json").unwrap_err();
        assert!(matches!(err, McpError::Config(_)));
    }

    #[test]
    fn workspace_mcp_json_overrides_godeep_subdir() {
        let dir = temp_workspace("precedence");
        fs::create_dir_all(dir.join(".godeep")).unwrap();
        fs::write(
            dir.join(".godeep").join("mcp.json"),
            r#"{"mcpServers": {"demo": {"command": "old-cmd"}, "extra": {"command": "extra-cmd"}}}"#,
        )
        .unwrap();
        fs::write(
            dir.join(".mcp.json"),
            r#"{"mcpServers": {"demo": {"command": "new-cmd", "args": ["--fast"]}}}"#,
        )
        .unwrap();

        let found = discover_mcp_servers(&dir);
        let demo = found.iter().find(|s| s.name == "demo").unwrap();
        assert_eq!(demo.command, "new-cmd");
        assert_eq!(demo.args, vec!["--fast"]);
        assert!(found.iter().any(|s| s.name == "extra"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn qualified_tool_names_roundtrip() {
        let desc = ToolDescriptor {
            server: "github".into(),
            name: "list_issues".into(),
            description: "List repository issues".into(),
            input_schema: json!({"type": "object"}),
        };
        assert_eq!(desc.qualified_name(), "mcp.github.list_issues");
        assert_eq!(
            parse_qualified_tool_name("mcp.github.list_issues"),
            Some(("github", "list_issues"))
        );
        assert_eq!(parse_qualified_tool_name("read_file"), None);
        assert_eq!(parse_qualified_tool_name("mcp.onlyserver"), None);
    }

    #[test]
    fn formats_tool_call_results_and_errors() {
        let ok_res = json!({
            "content": [
                {"type": "text", "text": "line 1"},
                {"type": "text", "text": "line 2"}
            ],
            "isError": false
        });
        assert_eq!(format_tool_call_result(&ok_res).unwrap(), "line 1\nline 2");

        let err_res = json!({
            "content": [{"type": "text", "text": "permission denied"}],
            "isError": true
        });
        let err = format_tool_call_result(&err_res).unwrap_err();
        assert!(matches!(err, McpError::ToolCallFailed(msg) if msg.contains("permission denied")));
    }

    #[tokio::test]
    async fn stdio_client_handshake_list_and_call_over_duplex() {
        let (client_read, mut server_write) = tokio::io::duplex(4096);
        let (server_read, client_write) = tokio::io::duplex(4096);

        // Mock MCP server speaking newline-delimited JSON-RPC 2.0.
        let server_task = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let req: serde_json::Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap_or_default();
                let id = req.get("id").cloned();

                if method == "notifications/initialized" {
                    continue;
                }

                let response = match method {
                    "initialize" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": MCP_PROTOCOL_VERSION,
                            "capabilities": { "tools": {} },
                            "serverInfo": { "name": "mock-mcp", "version": "1.0" }
                        }
                    }),
                    "tools/list" => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "tools": [{
                                "name": "echo_upper",
                                "description": "Uppercase input text",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": { "text": { "type": "string" } }
                                }
                            }]
                        }
                    }),
                    "tools/call" => {
                        let text = req["params"]["arguments"]["text"]
                            .as_str()
                            .unwrap_or_default()
                            .to_uppercase();
                        json!({
                            "jsonrpc": "2.0",
                            "id": id,
                            "result": {
                                "content": [{ "type": "text", "text": text }],
                                "isError": false
                            }
                        })
                    }
                    _ => json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };

                let encoded = encode_json_line(&response).unwrap();
                server_write.write_all(encoded.as_bytes()).await.unwrap();
                server_write.flush().await.unwrap();
            }
        });

        let client = Arc::new(McpClient::from_streams("mock", client_read, client_write, None));
        client.initialize().await.expect("initialize should succeed");

        let tools = client.list_tools().await.expect("tools/list should succeed");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].qualified_name(), "mcp.mock.echo_upper");

        let mut clients = HashMap::new();
        clients.insert("mock".to_string(), Arc::clone(&client));
        let registry = McpRegistry::with_clients(std::env::temp_dir(), clients, tools);

        let output = registry
            .call_qualified_tool("mcp.mock.echo_upper", json!({"text": "hello godeep"}))
            .await
            .expect("tools/call should succeed");
        assert_eq!(output, "HELLO GODEEP");

        drop(registry);
        drop(client);
        let _ = server_task.await;
    }
}
