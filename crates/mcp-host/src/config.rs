//! Discovery and parsing of `.mcp.json` server configurations.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::McpError;

/// Configuration for a single stdio MCP server entry from `.mcp.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub disabled: bool,
}

#[derive(Debug, Deserialize)]
struct RawMcpFile {
    #[serde(rename = "mcpServers", default)]
    mcp_servers: BTreeMap<String, RawServerEntry>,
}

#[derive(Debug, Deserialize)]
struct RawServerEntry {
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    cwd: Option<PathBuf>,
    #[serde(default)]
    disabled: bool,
}

/// Parse a `.mcp.json` document into normalized [`McpServerConfig`] entries.
pub fn parse_mcp_json(raw: &str) -> Result<Vec<McpServerConfig>, McpError> {
    let parsed: RawMcpFile =
        serde_json::from_str(raw).map_err(|e| McpError::Config(format!("invalid .mcp.json: {e}")))?;

    let mut servers = Vec::with_capacity(parsed.mcp_servers.len());
    for (name, entry) in parsed.mcp_servers {
        let trimmed_cmd = entry.command.trim();
        if trimmed_cmd.is_empty() {
            continue;
        }
        servers.push(McpServerConfig {
            name,
            command: trimmed_cmd.to_string(),
            args: entry.args,
            env: entry.env,
            cwd: entry.cwd,
            disabled: entry.disabled,
        });
    }
    Ok(servers)
}

/// Discover `.mcp.json` configurations across user home and workspace roots.
///
/// Precedence (later overrides earlier by server name):
/// 1. `~/.godeep/mcp.json`
/// 2. `<workspace>/.godeep/mcp.json`
/// 3. `<workspace>/.mcp.json`
pub fn discover_mcp_servers(workspace_root: &Path) -> Vec<McpServerConfig> {
    let mut merged: BTreeMap<String, McpServerConfig> = BTreeMap::new();

    let mut candidates = Vec::new();
    if let Some(home) = user_home_dir() {
        candidates.push(home.join(".godeep").join("mcp.json"));
    }
    candidates.push(workspace_root.join(".godeep").join("mcp.json"));
    candidates.push(workspace_root.join(".mcp.json"));

    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        if let Ok(list) = parse_mcp_json(&raw) {
            for cfg in list {
                merged.insert(cfg.name.clone(), cfg);
            }
        }
    }

    merged.into_values().collect()
}

fn user_home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(PathBuf::from)
}
