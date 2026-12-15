//! Async stdio MCP client and workspace-scoped [`McpRegistry`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{oneshot, Mutex};

use crate::config::{discover_mcp_servers, McpServerConfig};
use crate::protocol::{
    build_notification, build_request, encode_json_line, format_tool_call_result,
    parse_qualified_tool_name, parse_tools_list_result, ToolDescriptor, MCP_PROTOCOL_VERSION,
};
use crate::McpError;

const HANDSHAKE_TIMEOUT_SECS: u64 = 12;
const TOOL_CALL_TIMEOUT_SECS: u64 = 30;

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, McpError>>>>>;

/// Connection state of a single configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpServerState {
    Configured,
    Connected { tool_count: usize },
    Disabled,
    Failed(String),
}

/// Snapshot of a single MCP server's status for UI and CLI reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerStatus {
    pub name: String,
    pub command: String,
    pub state: McpServerState,
}

/// Point-in-time snapshot of all discovered MCP servers and tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpStatusSnapshot {
    pub servers: Vec<McpServerStatus>,
    pub tools: Vec<ToolDescriptor>,
}

/// Async JSON-RPC 2.0 client speaking MCP over any stdio-compatible byte stream.
pub struct McpClient {
    server_name: String,
    writer: Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
    pending: PendingMap,
    next_id: AtomicU64,
    _child: Option<Mutex<Child>>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("server_name", &self.server_name)
            .finish()
    }
}

impl McpClient {
    /// Spawn a configured MCP server process and perform the `initialize` handshake.
    pub async fn spawn_and_initialize(
        config: &McpServerConfig,
        workspace_root: &Path,
    ) -> Result<Self, McpError> {
        let mut cmd = Command::new(&config.command);
        cmd.args(&config.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        if let Some(cwd) = &config.cwd {
            cmd.current_dir(cwd);
        } else {
            cmd.current_dir(workspace_root);
        }

        for (k, v) in &config.env {
            cmd.env(k, v);
        }

        let mut child = match cmd.spawn() {
            Ok(child) => child,
            #[cfg(windows)]
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // On Windows, tools like `npx`, `npm`, and `uvx` are `.cmd`/`.bat` shims
                // that `CreateProcess` cannot spawn directly without `cmd.exe /C`.
                let mut fallback = Command::new("cmd.exe");
                fallback
                    .arg("/C")
                    .arg(&config.command)
                    .args(&config.args)
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true)
                    .creation_flags(0x0800_0000);
                if let Some(cwd) = &config.cwd {
                    fallback.current_dir(cwd);
                } else {
                    fallback.current_dir(workspace_root);
                }
                for (k, v) in &config.env {
                    fallback.env(k, v);
                }
                fallback.spawn().map_err(|e2| {
                    McpError::Spawn(format!(
                        "failed to spawn `{}` ({}): {e2}",
                        config.name, config.command
                    ))
                })?
            }
            Err(e) => {
                return Err(McpError::Spawn(format!(
                    "failed to spawn `{}` ({}): {e}",
                    config.name, config.command
                )));
            }
        };

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| McpError::Spawn(format!("missing stdin for `{}`", config.name)))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| McpError::Spawn(format!("missing stdout for `{}`", config.name)))?;

        let client = Self::from_streams(config.name.clone(), stdout, stdin, Some(child));
        client.initialize().await?;
        Ok(client)
    }

    /// Construct a client over arbitrary async reader/writer streams (used in unit tests).
    pub fn from_streams<R, W>(
        server_name: impl Into<String>,
        reader: R,
        writer: W,
        child: Option<Child>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);

        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    let tx = pending_reader.lock().await.remove(&id);
                    if let Some(sender) = tx {
                        if let Some(err) = msg.get("error") {
                            let err_msg = err
                                .get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("JSON-RPC error")
                                .to_string();
                            let _ = sender.send(Err(McpError::Protocol(err_msg)));
                        } else {
                            let result = msg.get("result").cloned().unwrap_or(Value::Null);
                            let _ = sender.send(Ok(result));
                        }
                    }
                }
            }

            // Fail any remaining inflight requests if the stream closes.
            let mut guard = pending_reader.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(McpError::Disconnected));
            }
        });

        Self {
            server_name: server_name.into(),
            writer: Mutex::new(Box::new(writer)),
            pending,
            next_id: AtomicU64::new(1),
            _child: child.map(Mutex::new),
        }
    }

    /// Perform the MCP `initialize` + `notifications/initialized` handshake.
    pub async fn initialize(&self) -> Result<Value, McpError> {
        let params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "GoDeep",
                "version": env!("CARGO_PKG_VERSION"),
            }
        });
        let result = self
            .request("initialize", params, Duration::from_secs(HANDSHAKE_TIMEOUT_SECS))
            .await?;
        let notif = build_notification("notifications/initialized", json!({}));
        self.write_message(&notif).await?;
        Ok(result)
    }

    /// Fetch available tools via `tools/list`.
    pub async fn list_tools(&self) -> Result<Vec<ToolDescriptor>, McpError> {
        let result = self
            .request("tools/list", json!({}), Duration::from_secs(HANDSHAKE_TIMEOUT_SECS))
            .await?;
        Ok(parse_tools_list_result(&self.server_name, &result))
    }

    /// Invoke a single tool via `tools/call`.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<String, McpError> {
        let args = if arguments.is_null() {
            json!({})
        } else {
            arguments
        };
        let result = self
            .request(
                "tools/call",
                json!({
                    "name": name,
                    "arguments": args,
                }),
                Duration::from_secs(TOOL_CALL_TIMEOUT_SECS),
            )
            .await?;
        format_tool_call_result(&result)
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let req = build_request(id, method, params);
        if let Err(err) = self.write_message(&req).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(McpError::Disconnected),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(McpError::Timeout(method.to_string()))
            }
        }
    }

    async fn write_message(&self, msg: &Value) -> Result<(), McpError> {
        let line = encode_json_line(msg)?;
        let mut writer = self.writer.lock().await;
        writer
            .write_all(line.as_bytes())
            .await
            .map_err(|e| McpError::Io(e.to_string()))?;
        writer
            .flush()
            .await
            .map_err(|e| McpError::Io(e.to_string()))?;
        Ok(())
    }
}

/// Workspace-scoped manager that discovers `.mcp.json`, connects servers, and
/// routes `mcp.<server>.<tool>` calls for the GoDeep Agent.
#[derive(Debug)]
pub struct McpRegistry {
    workspace_root: PathBuf,
    configs: RwLock<Vec<McpServerConfig>>,
    clients: RwLock<HashMap<String, Arc<McpClient>>>,
    snapshot: RwLock<McpStatusSnapshot>,
}

impl McpRegistry {
    /// Discover `.mcp.json` files for `workspace_root` without spawning processes yet.
    pub fn from_workspace(workspace_root: impl Into<PathBuf>) -> Self {
        let root = workspace_root.into();
        let configs = discover_mcp_servers(&root);
        let initial_servers = configs
            .iter()
            .map(|c| McpServerStatus {
                name: c.name.clone(),
                command: c.command.clone(),
                state: if c.disabled {
                    McpServerState::Disabled
                } else {
                    McpServerState::Configured
                },
            })
            .collect();

        Self {
            workspace_root: root,
            configs: RwLock::new(configs),
            clients: RwLock::new(HashMap::new()),
            snapshot: RwLock::new(McpStatusSnapshot {
                servers: initial_servers,
                tools: Vec::new(),
            }),
        }
    }

    /// Terminate all active MCP server child processes and clear cached tools.
    pub fn shutdown_all(&self) {
        if let Ok(mut clients) = self.clients.write() {
            clients.clear();
        }
        if let Ok(mut snap) = self.snapshot.write() {
            snap.tools.clear();
            for s in &mut snap.servers {
                if matches!(s.state, McpServerState::Connected { .. }) {
                    s.state = McpServerState::Configured;
                }
            }
        }
    }

    /// Create an empty registry with pre-registered in-memory clients (useful for tests).
    pub fn with_clients(
        workspace_root: impl Into<PathBuf>,
        clients: HashMap<String, Arc<McpClient>>,
        tools: Vec<ToolDescriptor>,
    ) -> Self {
        let servers = clients
            .keys()
            .map(|name| {
                let count = tools.iter().filter(|t| t.server == *name).count();
                McpServerStatus {
                    name: name.clone(),
                    command: "<in-memory>".to_string(),
                    state: McpServerState::Connected { tool_count: count },
                }
            })
            .collect();

        Self {
            workspace_root: workspace_root.into(),
            configs: RwLock::new(Vec::new()),
            clients: RwLock::new(clients),
            snapshot: RwLock::new(McpStatusSnapshot { servers, tools }),
        }
    }

    /// Re-scan `.mcp.json` files and reconnect all enabled servers.
    pub async fn reload_and_connect(&self) -> McpStatusSnapshot {
        let fresh_configs = discover_mcp_servers(&self.workspace_root);
        if let Ok(mut guard) = self.configs.write() {
            *guard = fresh_configs;
        }
        self.connect_all().await
    }

    /// Connect all enabled configured MCP servers and cache their tool lists.
    pub async fn connect_all(&self) -> McpStatusSnapshot {
        let configs = self
            .configs
            .read()
            .map(|g| g.clone())
            .unwrap_or_default();

        let mut new_clients = HashMap::new();
        let mut statuses = Vec::with_capacity(configs.len());
        let mut all_tools = Vec::new();

        for cfg in configs {
            if cfg.disabled {
                statuses.push(McpServerStatus {
                    name: cfg.name,
                    command: cfg.command,
                    state: McpServerState::Disabled,
                });
                continue;
            }

            match McpClient::spawn_and_initialize(&cfg, &self.workspace_root).await {
                Ok(client) => match client.list_tools().await {
                    Ok(tools) => {
                        let count = tools.len();
                        all_tools.extend(tools);
                        new_clients.insert(cfg.name.clone(), Arc::new(client));
                        statuses.push(McpServerStatus {
                            name: cfg.name,
                            command: cfg.command,
                            state: McpServerState::Connected { tool_count: count },
                        });
                    }
                    Err(err) => {
                        statuses.push(McpServerStatus {
                            name: cfg.name,
                            command: cfg.command,
                            state: McpServerState::Failed(err.to_string()),
                        });
                    }
                },
                Err(err) => {
                    statuses.push(McpServerStatus {
                        name: cfg.name,
                        command: cfg.command,
                        state: McpServerState::Failed(err.to_string()),
                    });
                }
            }
        }

        let snap = McpStatusSnapshot {
            servers: statuses,
            tools: all_tools,
        };

        if let Ok(mut guard) = self.clients.write() {
            *guard = new_clients;
        }
        if let Ok(mut guard) = self.snapshot.write() {
            *guard = snap.clone();
        }
        snap
    }

    /// Return the most recently cached status snapshot without blocking.
    pub fn status_snapshot(&self) -> McpStatusSnapshot {
        self.snapshot
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    /// Return all currently discovered MCP tools.
    pub fn cached_tools(&self) -> Vec<ToolDescriptor> {
        self.snapshot
            .read()
            .map(|g| g.tools.clone())
            .unwrap_or_default()
    }

    /// Return how many servers were discovered in `.mcp.json`.
    pub fn configured_server_count(&self) -> usize {
        self.configs.read().map(|g| g.len()).unwrap_or(0)
    }

    /// Invoke an MCP tool by its qualified name (`mcp.<server>.<tool>`).
    pub async fn call_qualified_tool(
        &self,
        qualified_name: &str,
        arguments: Value,
    ) -> Result<String, McpError> {
        let (server, tool) = parse_qualified_tool_name(qualified_name).ok_or_else(|| {
            McpError::ToolNotFound(format!(
                "invalid MCP tool name `{qualified_name}` (expected `mcp.<server>.<tool>`)"
            ))
        })?;

        let client = self
            .clients
            .read()
            .ok()
            .and_then(|g| g.get(server).cloned())
            .ok_or_else(|| {
                McpError::ToolNotFound(format!("MCP server `{server}` is not connected"))
            })?;

        client.call_tool(tool, arguments).await
    }
}
