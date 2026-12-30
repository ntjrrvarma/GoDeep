//! Multi-turn ReAct agent loop with sandboxed workspace tools, inbuilt Karpathy
//! discipline + skill-loader prompt injection, Goal-Driven `run_check` verification,
//! live token streaming, and 1-click unified diff proposals.

use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use godeep_editor_core::{compute_unified_diff, FileDiff};
use godeep_index_core::{CodebaseIndexer, WorkspaceIndex};
use godeep_llm_router::{ChatRequest, LlmError, LlmRouter, Message};
use godeep_mcp_host::{McpRegistry, ToolDescriptor};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::checkpoint::CheckpointStore;
use crate::public_apis::{probe_public_api, PublicApisCatalog};
use crate::skill_loader::WorkspaceContext;

const CHECK_CMD_TIMEOUT_SECS: u64 = 45;

/// Errors emitted during an autonomous agent turn.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error("LLM error: {0}")]
    Llm(#[from] LlmError),
    #[error("path `{0}` escapes workspace root")]
    PathTraversal(String),
    #[error("tool error: {0}")]
    Tool(String),
}

/// Active editor file/selection context attached to an agent or inline edit turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveFileContext {
    pub path: String,
    pub selected_text: Option<String>,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
}

/// A parsed tool invocation emitted by the LLM inside a ```tool``` fence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCall {
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

/// Unified diff paired with the exact proposed file content for 1-click Apply/Reject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposedEdit {
    pub diff: FileDiff,
    pub proposed_content: String,
    pub applied: bool,
}

/// Live streaming event emitted during a ReAct agent turn (consumed by Portal SSE & CLI).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Status { message: String },
    Token { delta: String },
    ToolCall { call: ToolCall },
    ToolObservation { tool: String, output: String },
    ProposedEdit { edit: ProposedEdit },
    FinalAnswer { content: String },
    Error { message: String },
}

/// Trace of a single ReAct step (thought -> tool call -> observation).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentStep {
    pub response: String,
    pub tool_call: Option<ToolCall>,
    pub observation: Option<String>,
}

/// Final result returned after an agent turn finishes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentTurnResult {
    pub final_answer: String,
    pub steps: Vec<AgentStep>,
    pub proposed_diffs: Vec<FileDiff>,
    pub proposed_edits: Vec<ProposedEdit>,
}

/// Configuration for an agent execution turn.
#[derive(Debug, Clone)]
pub struct AgentRunConfig {
    pub model: String,
    pub max_steps: usize,
    pub auto_apply_edits: bool,
    pub allow_check_commands: bool,
    pub enable_public_apis_tools: bool,
    pub temperature: Option<f32>,
    pub active_context: Option<ActiveFileContext>,
    pub pinned_files: Vec<String>,
    pub mcp_registry: Option<Arc<McpRegistry>>,
}

impl AgentRunConfig {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            max_steps: 6,
            auto_apply_edits: false,
            allow_check_commands: false,
            enable_public_apis_tools: false,
            temperature: Some(0.2),
            active_context: None,
            pinned_files: Vec::new(),
            mcp_registry: None,
        }
    }
}

/// Async text-completion backend trait (implemented for [`LlmRouter`] and test mocks).
pub trait ChatBackend: Send + Sync {
    fn complete(
        &self,
        request: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + '_>>;

    /// Stream tokens to `tx` when available; defaults to emitting the full response at once.
    fn complete_streaming<'a>(
        &'a self,
        request: ChatRequest,
        tx: Option<mpsc::UnboundedSender<AgentEvent>>,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let full = self.complete(request).await?;
            if let Some(sender) = tx.filter(|_| !full.is_empty()) {
                let _ = sender.send(AgentEvent::Token {
                    delta: full.clone(),
                });
            }
            Ok(full)
        })
    }
}

impl ChatBackend for LlmRouter {
    fn complete(
        &self,
        request: ChatRequest,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + '_>> {
        self.complete_streaming(request, None)
    }

    fn complete_streaming<'a>(
        &'a self,
        request: ChatRequest,
        tx: Option<mpsc::UnboundedSender<AgentEvent>>,
    ) -> Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let mut stream = self.stream_chat(request).await?;
            let mut full = String::new();
            while let Some(item) = stream.next().await {
                let chunk = item?;
                if !chunk.delta.is_empty() {
                    if let Some(sender) = &tx {
                        let _ = sender.send(AgentEvent::Token {
                            delta: chunk.delta.clone(),
                        });
                    }
                    full.push_str(&chunk.delta);
                }
            }
            Ok(full)
        })
    }
}

/// Safely resolves a relative path inside `root`, rejecting `..` or absolute escapes.
pub fn resolve_safe_path(root: &Path, rel: &str) -> Result<PathBuf, AgentError> {
    let candidate = Path::new(rel);
    if candidate.is_absolute() {
        return Err(AgentError::PathTraversal(rel.to_string()));
    }
    let mut clean = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AgentError::PathTraversal(rel.to_string()));
            }
        }
    }
    Ok(root.join(clean))
}

/// Validate whether a command is permitted for the Goal-Driven `run_check` tool.
/// Blocks shell chaining/redirection operators and restricts to safe build/test commands.
pub fn is_allowed_check_command(command: &str) -> bool {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains(['&', '|', ';', '`', '$', '>', '<', '\n', '\r']) {
        return false;
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "cargo test",
        "cargo check",
        "cargo clippy",
        "cargo build",
        "npm test",
        "npm run lint",
        "npm run build",
        "npm run test",
        "pnpm test",
        "pnpm run",
        "pytest",
        "python -m pytest",
        "go test",
        "go vet",
        "git status",
        "git diff",
    ];
    ALLOWED_PREFIXES
        .iter()
        .any(|prefix| trimmed == *prefix || trimmed.starts_with(&format!("{prefix} ")))
}

fn is_known_tool_name(name: &str) -> bool {
    matches!(
        name,
        "list_files"
            | "read_file"
            | "search_code"
            | "find_symbols"
            | "propose_edit"
            | "run_check"
            | "search_public_apis"
            | "probe_api"
    ) || name.starts_with("mcp.")
}

/// Extract the first fenced ```tool ... ``` JSON call from an LLM response.
/// Falls back to ```json ... ``` or bare ``` ... ``` blocks when local models
/// (e.g. Ollama Qwen/Llama) emit a valid known tool JSON payload without the
/// `tool` fence label.
pub fn parse_tool_call(text: &str) -> Option<ToolCall> {
    if let Some(call) = parse_fenced_tool_call(text, "```tool", false) {
        return Some(call);
    }
    if let Some(call) = parse_fenced_tool_call(text, "```json", true) {
        return Some(call);
    }
    parse_fenced_tool_call(text, "```", true)
}

fn parse_fenced_tool_call(
    text: &str,
    start_marker: &str,
    require_known_tool: bool,
) -> Option<ToolCall> {
    let mut cursor = text;
    while let Some(start) = cursor.find(start_marker) {
        let after_marker = &cursor[start + start_marker.len()..];
        let Some(newline_idx) = after_marker.find('\n') else {
            break;
        };
        let rest = &after_marker[newline_idx + 1..];
        let Some(end) = rest.find("```") else {
            break;
        };
        let json_str = rest[..end].trim();
        if let Ok(call) = serde_json::from_str::<ToolCall>(json_str) {
            if !require_known_tool || is_known_tool_name(&call.name) {
                return Some(call);
            }
        }
        cursor = &rest[end + 3..];
    }
    None
}

/// Execute a single synchronous workspace tool call against `root` and `index`.
pub fn execute_tool(
    root: &Path,
    index: &WorkspaceIndex,
    call: &ToolCall,
    auto_apply_edits: bool,
) -> Result<(String, Option<ProposedEdit>), AgentError> {
    match call.name.as_str() {
        "list_files" => {
            let limit = call
                .args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(100) as usize;
            let files: Vec<String> = index
                .list_files()
                .into_iter()
                .take(limit)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .collect();
            Ok((files.join("\n"), None))
        }

        "read_file" => {
            let rel = call
                .args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::Tool("read_file requires `path`".into()))?;
            let path = resolve_safe_path(root, rel)?;
            let content = fs::read_to_string(&path)
                .map_err(|e| AgentError::Tool(format!("failed to read {rel}: {e}")))?;
            Ok((content, None))
        }

        "search_code" => {
            let query = call
                .args
                .get("query")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::Tool("search_code requires `query`".into()))?;
            let limit = call
                .args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(20) as usize;
            let hits = index
                .search_lexical(query, limit)
                .map_err(|e| AgentError::Tool(e.to_string()))?;
            if hits.is_empty() {
                return Ok(("No matches found.".into(), None));
            }
            let rendered: Vec<String> = hits
                .into_iter()
                .map(|h| format!("{}:{}: {}", h.path.display(), h.line, h.preview))
                .collect();
            Ok((rendered.join("\n"), None))
        }

        "find_symbols" => {
            let query = call
                .args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let limit = call
                .args
                .get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(25) as usize;
            let syms = index.find_symbols(query, limit);
            if syms.is_empty() {
                return Ok(("No symbols found.".into(), None));
            }
            let rendered: Vec<String> = syms
                .into_iter()
                .map(|s| {
                    format!(
                        "{}:{} [{:?}] {}",
                        s.path.display(),
                        s.start_line,
                        s.kind,
                        s.symbol_name
                    )
                })
                .collect();
            Ok((rendered.join("\n"), None))
        }

        "propose_edit" => {
            let rel = call
                .args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::Tool("propose_edit requires `path`".into()))?;
            let new_content = call
                .args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| AgentError::Tool("propose_edit requires `content`".into()))?;
            let full_path = resolve_safe_path(root, rel)?;
            let old_content = fs::read_to_string(&full_path).unwrap_or_default();
            let diff = compute_unified_diff(rel, &old_content, new_content);

            if auto_apply_edits {
                let checkpoints = CheckpointStore::new(root);
                let _ = checkpoints.capture_before_write(rel, format!("Agent auto-edit: {rel}"));
                if let Some(parent) = full_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| AgentError::Tool(format!("mkdir failed: {e}")))?;
                }
                fs::write(&full_path, new_content)
                    .map_err(|e| AgentError::Tool(format!("write failed: {e}")))?;
            }

            let status = if auto_apply_edits {
                "Applied edit (checkpoint saved)"
            } else {
                "Proposed diff (awaiting 1-click Apply)"
            };
            let obs = format!(
                "{status} for `{rel}` (+{} / -{} lines):\n{}",
                diff.insertions, diff.deletions, diff.unified
            );
            let proposed = ProposedEdit {
                diff,
                proposed_content: new_content.to_string(),
                applied: auto_apply_edits,
            };
            Ok((obs, Some(proposed)))
        }

        unknown => Err(AgentError::Tool(format!("unknown tool `{unknown}`"))),
    }
}

async fn execute_check_tool(root: &Path, call: &ToolCall) -> Result<String, AgentError> {
    let cmd = call
        .args
        .get("command")
        .and_then(Value::as_str)
        .ok_or_else(|| AgentError::Tool("run_check requires `command`".into()))?;

    if !is_allowed_check_command(cmd) {
        return Err(AgentError::Tool(format!(
            "command `{cmd}` is not in the safe run_check allowlist"
        )));
    }

    let mut parts = cmd.split_whitespace();
    let program = parts
        .next()
        .ok_or_else(|| AgentError::Tool("empty command".into()))?;
    let args: Vec<&str> = parts.collect();

    let mut command = Command::new(program);
    command.args(args).current_dir(root);

    let timed =
        tokio::time::timeout(Duration::from_secs(CHECK_CMD_TIMEOUT_SECS), command.output()).await;
    match timed {
        Ok(Ok(out)) => {
            let code = out.status.code().unwrap_or(-1);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let combined = format!("exit_code={code}\nSTDOUT:\n{stdout}\nSTDERR:\n{stderr}");
            let truncated: String = combined.chars().take(4000).collect();
            Ok(truncated)
        }
        Ok(Err(e)) => Err(AgentError::Tool(format!(
            "failed to run `{program}`: {e}"
        ))),
        Err(_) => Ok(format!("Timed out after {CHECK_CMD_TIMEOUT_SECS}s.")),
    }
}

/// Build the ReAct system prompt combining inbuilt Karpathy rules, workspace
/// skills/playbook, and the structured tool schema.
pub fn build_react_system_prompt(context: &WorkspaceContext) -> String {
    build_react_system_prompt_with_options(context, false)
}

pub fn build_react_system_prompt_with_options(
    context: &WorkspaceContext,
    allow_check_commands: bool,
) -> String {
    build_react_system_prompt_with_tools(context, allow_check_commands, &[])
}

pub fn build_react_system_prompt_with_tools(
    context: &WorkspaceContext,
    allow_check_commands: bool,
    mcp_tools: &[ToolDescriptor],
) -> String {
    build_react_system_prompt_full(context, allow_check_commands, false, mcp_tools)
}

fn build_react_system_prompt_full(
    context: &WorkspaceContext,
    allow_check_commands: bool,
    enable_public_apis_tools: bool,
    mcp_tools: &[ToolDescriptor],
) -> String {
    let mut prompt = String::from(
        "You are GoDeep, a fast native Rust AI coding agent.\n\
         You can inspect or edit the workspace by emitting a single fenced JSON tool block:\n\
         ```tool\n\
         {\"name\": \"propose_edit\", \"args\": {\"path\": \"test.py\", \"content\": \"print('hello')\\n\"}}\n\
         ```\n\
         CRITICAL RULES:\n\
         1. Whenever the user asks to create, write, modify, refactor, or fix a file, you MUST emit a ```tool block calling `propose_edit` with the complete file content. Do NOT just paste code in a markdown code block without calling `propose_edit`.\n\
         2. Emit at most ONE ```tool block per turn, then wait for the tool observation.\n\
         Available tools:\n\
         - list_files: {\"limit\"?: number}\n\
         - read_file: {\"path\": string}\n\
         - search_code: {\"query\": string, \"limit\"?: number}\n\
         - find_symbols: {\"query\": string, \"limit\"?: number}\n\
         - propose_edit: {\"path\": string, \"content\": string}\n",
    );

    if allow_check_commands {
        prompt.push_str(
            "- run_check: {\"command\": string} (safe allowlisted build/test commands like `cargo test`, `cargo clippy`, `npm test`, `pytest`, `go test` to verify your changes before finishing)\n",
        );
    }

    if enable_public_apis_tools {
        prompt.push_str(
            "- search_public_apis: {\"query\": string, \"category\"?: string, \"no_auth_only\"?: bool, \"limit\"?: number} (searches the local cached `public-apis/public-apis` catalog for free REST APIs)\n\
             - probe_api: {\"url\": string} (safe read-only HTTPS GET probe to verify an endpoint is live and inspect its real JSON schema before writing client code)\n",
        );
    }

    if !mcp_tools.is_empty() {
        prompt.push_str("External MCP tools (pass JSON object as `args`):\n");
        for tool in mcp_tools.iter().take(40) {
            let desc = if tool.description.trim().is_empty() {
                "External MCP tool"
            } else {
                tool.description.trim()
            };
            prompt.push_str(&format!("- {}: {}\n", tool.qualified_name(), desc));
        }
    }

    prompt.push_str("When you have enough information, reply directly without a ```tool``` block.\n");

    let ctx_text = context.render_system_prompt();
    if !ctx_text.is_empty() {
        prompt.push('\n');
        prompt.push_str(&ctx_text);
    }
    prompt
}

/// Enrich a user prompt with active editor file/selection and pinned `@file` context.
pub fn format_user_prompt_with_context(
    root: &Path,
    user_prompt: &str,
    config: &AgentRunConfig,
) -> String {
    let mut sections = Vec::new();

    if let Some(active) = &config.active_context {
        let mut block = format!("Active editor file: `{}`", active.path);
        if let (Some(start), Some(end)) = (active.start_line, active.end_line) {
            block.push_str(&format!(" (lines {start}-{end})"));
        }
        if let Some(sel) = active.selected_text.as_deref().filter(|s| !s.trim().is_empty()) {
            block.push_str("\nSelected code:\n```\n");
            block.push_str(sel);
            block.push_str("\n```");
        }
        sections.push(block);
    }

    for rel in config.pinned_files.iter().take(5) {
        let Ok(full) = resolve_safe_path(root, rel) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&full) else {
            continue;
        };
        let snippet: String = content.chars().take(4000).collect();
        sections.push(format!("Pinned file `{rel}`:\n```\n{snippet}\n```"));
    }

    if sections.is_empty() {
        user_prompt.to_string()
    } else {
        format!("{}\n\nUser request:\n{user_prompt}", sections.join("\n\n"))
    }
}

/// Run a multi-turn ReAct agent loop without live streaming events.
pub async fn run_react_turn<B: ChatBackend>(
    backend: &B,
    root: &Path,
    index: &WorkspaceIndex,
    context: &WorkspaceContext,
    user_prompt: &str,
    config: &AgentRunConfig,
) -> Result<AgentTurnResult, AgentError> {
    run_react_turn_with_events(backend, root, index, context, user_prompt, config, None).await
}

/// Run a multi-turn ReAct agent loop, emitting live [`AgentEvent`]s to `tx`.
pub async fn run_react_turn_with_events<B: ChatBackend>(
    backend: &B,
    root: &Path,
    index: &WorkspaceIndex,
    context: &WorkspaceContext,
    user_prompt: &str,
    config: &AgentRunConfig,
    tx: Option<mpsc::UnboundedSender<AgentEvent>>,
) -> Result<AgentTurnResult, AgentError> {
    let enriched_prompt = format_user_prompt_with_context(root, user_prompt, config);
    let mcp_tools = config
        .mcp_registry
        .as_ref()
        .map(|r| r.cached_tools())
        .unwrap_or_default();
    let mut messages = vec![
        Message::system(build_react_system_prompt_full(
            context,
            config.allow_check_commands,
            config.enable_public_apis_tools,
            &mcp_tools,
        )),
        Message::user(enriched_prompt),
    ];

    let max_steps = config.max_steps.max(1);
    let mut steps = Vec::new();
    let mut proposed_diffs = Vec::new();
    let mut proposed_edits = Vec::new();

    for step_idx in 0..max_steps {
        if let Some(sender) = &tx {
            let _ = sender.send(AgentEvent::Status {
                message: format!("Step {}/{} — generating...", step_idx + 1, max_steps),
            });
        }

        let mut req = ChatRequest::new(config.model.clone(), messages.clone())
            .with_max_tokens(8192);
        if let Some(temp) = config.temperature {
            req = req.with_temperature(temp);
        }

        let response = backend.complete_streaming(req, tx.clone()).await?;
        if let Some(call) = parse_tool_call(&response) {
            if let Some(sender) = &tx {
                let _ = sender.send(AgentEvent::ToolCall { call: call.clone() });
            }

            let (obs, maybe_edit) = if call.name == "run_check" {
                if config.allow_check_commands {
                    match execute_check_tool(root, &call).await {
                        Ok(out) => (out, None),
                        Err(err) => (format!("Tool error: {err}"), None),
                    }
                } else {
                    (
                        "Tool error: run_check is disabled (enable Verify / Self-Check toggle to allow)."
                            .to_string(),
                        None,
                    )
                }
            } else if call.name == "search_public_apis" {
                if config.enable_public_apis_tools {
                    let query = call
                        .args
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let category = call.args.get("category").and_then(Value::as_str);
                    let no_auth_only = call
                        .args
                        .get("no_auth_only")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let limit = call
                        .args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .unwrap_or(8) as usize;
                    let catalog = PublicApisCatalog::load_or_starter(root);
                    let hits = catalog.search(query, category, no_auth_only, limit);
                    (catalog.format_for_agent(&hits), None)
                } else {
                    (
                        "Tool error: Public APIs Hub plugin is disabled. Enable it in Marketplace -> Extensions to use `search_public_apis`."
                            .to_string(),
                        None,
                    )
                }
            } else if call.name == "probe_api" {
                if config.enable_public_apis_tools {
                    match call.args.get("url").and_then(Value::as_str) {
                        Some(url) => match probe_public_api(url).await {
                            Ok(res) => {
                                let trunc = if res.truncated { " (truncated)" } else { "" };
                                (
                                    format!(
                                        "HTTP {} ({}) for `{}`{}:\n{}",
                                        res.status,
                                        res.content_type,
                                        res.url,
                                        trunc,
                                        res.body_preview
                                    ),
                                    None,
                                )
                            }
                            Err(err) => (format!("probe_api error: {err}"), None),
                        },
                        None => ("Tool error: probe_api requires `url`".to_string(), None),
                    }
                } else {
                    (
                        "Tool error: Public APIs Hub plugin is disabled. Enable it in Marketplace -> Extensions to use `probe_api`."
                            .to_string(),
                        None,
                    )
                }
            } else if call.name.starts_with("mcp.") {
                if let Some(registry) = &config.mcp_registry {
                    match registry
                        .call_qualified_tool(&call.name, call.args.clone())
                        .await
                    {
                        Ok(out) => (out, None),
                        Err(err) => (format!("MCP tool error: {err}"), None),
                    }
                } else {
                    (
                        "MCP tool error: no MCP registry configured for this turn.".to_string(),
                        None,
                    )
                }
            } else {
                match execute_tool(root, index, &call, config.auto_apply_edits) {
                    Ok(res) => res,
                    Err(err) => (format!("Tool error: {err}"), None),
                }
            };

            if let Some(sender) = &tx {
                let _ = sender.send(AgentEvent::ToolObservation {
                    tool: call.name.clone(),
                    output: obs.clone(),
                });
            }

            if let Some(edit) = maybe_edit {
                if let Some(sender) = &tx {
                    let _ = sender.send(AgentEvent::ProposedEdit { edit: edit.clone() });
                }
                proposed_diffs.push(edit.diff.clone());
                proposed_edits.push(edit);
            }

            messages.push(Message::assistant(response.clone()));
            messages.push(Message::user(format!("Tool observation:\n{obs}")));
            steps.push(AgentStep {
                response,
                tool_call: Some(call),
                observation: Some(obs),
            });
        } else {
            if let Some(sender) = &tx {
                let _ = sender.send(AgentEvent::FinalAnswer {
                    content: response.clone(),
                });
            }
            steps.push(AgentStep {
                response: response.clone(),
                tool_call: None,
                observation: None,
            });
            return Ok(AgentTurnResult {
                final_answer: response,
                steps,
                proposed_diffs,
                proposed_edits,
            });
        }
    }

    let final_answer = steps
        .last()
        .map(|s| s.response.clone())
        .unwrap_or_else(|| "Reached maximum agent steps.".into());

    if let Some(sender) = &tx {
        let _ = sender.send(AgentEvent::FinalAnswer {
            content: final_answer.clone(),
        });
    }

    Ok(AgentTurnResult {
        final_answer,
        steps,
        proposed_diffs,
        proposed_edits,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct MockBackend {
        replies: Mutex<Vec<String>>,
    }

    impl MockBackend {
        fn new(mut replies: Vec<&str>) -> Self {
            replies.reverse();
            Self {
                replies: Mutex::new(replies.into_iter().map(String::from).collect()),
            }
        }
    }

    impl ChatBackend for MockBackend {
        fn complete(
            &self,
            _request: ChatRequest,
        ) -> Pin<Box<dyn Future<Output = Result<String, LlmError>> + Send + '_>> {
            let next = self
                .replies
                .lock()
                .unwrap()
                .pop()
                .unwrap_or_else(|| "Done.".into());
            Box::pin(async move { Ok(next) })
        }
    }

    #[test]
    fn rejects_path_traversal_outside_workspace() {
        let root = Path::new("/workspace");
        assert!(matches!(
            resolve_safe_path(root, "../etc/passwd"),
            Err(AgentError::PathTraversal(_))
        ));
        assert!(resolve_safe_path(root, "src/lib.rs").is_ok());
    }

    #[test]
    fn allows_safe_check_commands_and_blocks_shell_chaining() {
        assert!(is_allowed_check_command("cargo test --workspace"));
        assert!(is_allowed_check_command("cargo clippy --all-targets"));
        assert!(is_allowed_check_command("pytest"));
        assert!(is_allowed_check_command("git status"));
        assert!(!is_allowed_check_command("cargo test && rm -rf /"));
        assert!(!is_allowed_check_command("rm -rf ."));
        assert!(!is_allowed_check_command("cargo test; echo pwned"));
        assert!(!is_allowed_check_command(""));
    }

    #[test]
    fn enriches_prompt_with_active_selection_context() {
        let mut cfg = AgentRunConfig::new("mock");
        cfg.active_context = Some(ActiveFileContext {
            path: "src/lib.rs".into(),
            selected_text: Some("let x = 1;".into()),
            start_line: Some(10),
            end_line: Some(12),
        });
        let enriched = format_user_prompt_with_context(Path::new("."), "Refactor x", &cfg);
        assert!(enriched.contains("Active editor file: `src/lib.rs` (lines 10-12)"));
        assert!(enriched.contains("let x = 1;"));
        assert!(enriched.contains("Refactor x"));
    }

    #[test]
    fn parses_fenced_tool_call_json() {
        let reply = "Let me inspect Cargo.toml.\n```tool\n{\"name\":\"read_file\",\"args\":{\"path\":\"Cargo.toml\"}}\n```";
        let call = parse_tool_call(reply).expect("tool call parsed");
        assert_eq!(call.name, "read_file");
        assert_eq!(call.args["path"], "Cargo.toml");
    }

    #[tokio::test]
    async fn runs_multi_step_react_loop_streaming_events_and_proposed_edit() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_react_test_{nanos}"));
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/main.rs"), "fn main() {\n    println!(\"v1\");\n}\n").unwrap();

        let index = WorkspaceIndex::build(&root).unwrap();
        let ctx = WorkspaceContext::load(&root).unwrap();
        let sys_prompt = build_react_system_prompt(&ctx);
        assert!(sys_prompt.contains("Karpathy Coding Discipline"));

        let backend = MockBackend::new(vec![
            "Searching for main.\n```tool\n{\"name\":\"search_code\",\"args\":{\"query\":\"println\"}}\n```",
            "Proposing update.\n```tool\n{\"name\":\"propose_edit\",\"args\":{\"path\":\"src/main.rs\",\"content\":\"fn main() {\\n    println!(\\\"v2\\\");\\n}\\n\"}}\n```",
            "Prepared a 1-line diff upgrading v1 to v2.",
        ]);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let result = run_react_turn_with_events(
            &backend,
            &root,
            &index,
            &ctx,
            "Upgrade greeting to v2",
            &AgentRunConfig::new("mock-model"),
            Some(tx),
        )
        .await
        .expect("react turn succeeds");

        assert_eq!(result.steps.len(), 3);
        assert_eq!(result.proposed_diffs.len(), 1);
        assert_eq!(result.proposed_edits.len(), 1);
        assert!(!result.proposed_edits[0].applied);
        assert!(result.proposed_edits[0].proposed_content.contains("v2"));
        assert_eq!(
            result.final_answer,
            "Prepared a 1-line diff upgrading v1 to v2."
        );

        let mut saw_edit_event = false;
        let mut saw_final_event = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                AgentEvent::ProposedEdit { .. } => saw_edit_event = true,
                AgentEvent::FinalAnswer { .. } => saw_final_event = true,
                _ => {}
            }
        }
        assert!(saw_edit_event);
        assert!(saw_final_event);

        let on_disk = fs::read_to_string(root.join("src/main.rs")).unwrap();
        assert!(on_disk.contains("v1"));

        let _ = fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn react_loop_routes_mcp_tool_calls_to_registry() {
        use godeep_mcp_host::{encode_json_line, McpClient, MCP_PROTOCOL_VERSION};
        use std::collections::HashMap;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_mcp_react_{nanos}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("README.md"), "# Demo\n").unwrap();
        let index = WorkspaceIndex::build(&root).unwrap();
        let ctx = WorkspaceContext::load(&root).unwrap();

        let (client_read, mut server_write) = tokio::io::duplex(4096);
        let (server_read, client_write) = tokio::io::duplex(4096);

        let server_task = tokio::spawn(async move {
            let mut lines = BufReader::new(server_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap_or_default();
                let id = req.get("id").cloned();
                if method == "notifications/initialized" {
                    continue;
                }
                let resp = match method {
                    "initialize" => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "protocolVersion": MCP_PROTOCOL_VERSION, "capabilities": {} }
                    }),
                    "tools/call" => serde_json::json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "content": [{ "type": "text", "text": "issue #42: add MCP host" }],
                            "isError": false
                        }
                    }),
                    _ => serde_json::json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
                };
                let encoded = encode_json_line(&resp).unwrap();
                server_write.write_all(encoded.as_bytes()).await.unwrap();
                server_write.flush().await.unwrap();
            }
        });

        let client = Arc::new(McpClient::from_streams("tracker", client_read, client_write, None));
        client.initialize().await.unwrap();
        let tool = ToolDescriptor {
            server: "tracker".into(),
            name: "get_issue".into(),
            description: "Fetch issue details".into(),
            input_schema: serde_json::json!({"type": "object"}),
        };
        let prompt =
            build_react_system_prompt_with_tools(&ctx, false, std::slice::from_ref(&tool));
        assert!(prompt.contains("mcp.tracker.get_issue"));

        let mut clients = HashMap::new();
        clients.insert("tracker".to_string(), Arc::clone(&client));
        let registry = Arc::new(McpRegistry::with_clients(&root, clients, vec![tool]));

        let backend = MockBackend::new(vec![
            "Fetching issue.\n```tool\n{\"name\":\"mcp.tracker.get_issue\",\"args\":{\"id\":42}}\n```",
            "Issue #42 is about adding the MCP host.",
        ]);

        let mut run_cfg = AgentRunConfig::new("mock-model");
        run_cfg.mcp_registry = Some(registry);

        let result = run_react_turn(&backend, &root, &index, &ctx, "Check issue 42", &run_cfg)
            .await
            .expect("react turn with MCP tool succeeds");

        assert_eq!(result.steps.len(), 2);
        assert_eq!(
            result.steps[0].observation.as_deref(),
            Some("issue #42: add MCP host")
        );
        assert_eq!(
            result.final_answer,
            "Issue #42 is about adding the MCP host."
        );

        drop(run_cfg);
        drop(client);
        let _ = server_task.await;
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn parses_json_fenced_tool_call_from_local_models() {
        let output = "Creating calc.py:\n```json\n{\"name\": \"propose_edit\", \"args\": {\"path\": \"calc.py\", \"content\": \"print(1)\\n\"}}\n```";
        let call = parse_tool_call(output).expect("should parse json-fenced propose_edit");
        assert_eq!(call.name, "propose_edit");
        assert_eq!(call.args["path"], "calc.py");

        // Arbitrary JSON snippets that aren't known tools must NOT trigger tool execution.
        let non_tool = "Example config:\n```json\n{\"name\": \"my-app\", \"args\": {}}\n```";
        assert!(parse_tool_call(non_tool).is_none());
    }
}
