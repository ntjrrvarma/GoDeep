//! Multi-turn ReAct agent loop with sandboxed workspace tools, inbuilt Karpathy
//! discipline + skill-loader prompt injection, live token streaming, and 1-click
//! unified diff proposals.

use std::fs;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;

use futures_util::StreamExt;
use godeep_editor_core::{compute_unified_diff, FileDiff};
use godeep_index_core::{CodebaseIndexer, WorkspaceIndex};
use godeep_llm_router::{ChatRequest, LlmError, LlmRouter, Message};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::sync::mpsc;

use crate::skill_loader::WorkspaceContext;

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
    pub temperature: Option<f32>,
}

impl AgentRunConfig {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            max_steps: 6,
            auto_apply_edits: false,
            temperature: Some(0.2),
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
            if let Some(sender) = tx {
                if !full.is_empty() {
                    let _ = sender.send(AgentEvent::Token {
                        delta: full.clone(),
                    });
                }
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

/// Extract the first fenced ```tool ... ``` JSON call from an LLM response.
pub fn parse_tool_call(text: &str) -> Option<ToolCall> {
    let start_marker = "```tool";
    let start = text.find(start_marker)?;
    let after_marker = &text[start + start_marker.len()..];
    let body_start = after_marker.find('\n')? + 1;
    let rest = &after_marker[body_start..];
    let end = rest.find("```")?;
    let json_str = rest[..end].trim();
    serde_json::from_str::<ToolCall>(json_str).ok()
}

/// Execute a single tool call against the workspace root & index.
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
                if let Some(parent) = full_path.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| AgentError::Tool(format!("mkdir failed: {e}")))?;
                }
                fs::write(&full_path, new_content)
                    .map_err(|e| AgentError::Tool(format!("write failed: {e}")))?;
            }

            let status = if auto_apply_edits {
                "Applied edit"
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

/// Build the ReAct system prompt combining inbuilt Karpathy rules, workspace
/// skills/playbook, and the structured tool schema.
pub fn build_react_system_prompt(context: &WorkspaceContext) -> String {
    let mut prompt = String::from(
        "You are GoDeep, a fast native Rust AI coding agent.\n\
         You may inspect or edit the workspace by emitting a single fenced JSON block:\n\
         ```tool\n\
         {\"name\": \"search_code\", \"args\": {\"query\": \"LlmRouter\"}}\n\
         ```\n\
         Available tools:\n\
         - list_files: {\"limit\"?: number}\n\
         - read_file: {\"path\": string}\n\
         - search_code: {\"query\": string, \"limit\"?: number}\n\
         - find_symbols: {\"query\": string, \"limit\"?: number}\n\
         - propose_edit: {\"path\": string, \"content\": string}\n\
         When you have enough information, reply directly without a ```tool``` block.\n",
    );

    let ctx_text = context.render_system_prompt();
    if !ctx_text.is_empty() {
        prompt.push('\n');
        prompt.push_str(&ctx_text);
    }
    prompt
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
    let mut messages = vec![
        Message::system(build_react_system_prompt(context)),
        Message::user(user_prompt),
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

        let mut req = ChatRequest::new(config.model.clone(), messages.clone());
        if let Some(temp) = config.temperature {
            req = req.with_temperature(temp);
        }

        let response = backend.complete_streaming(req, tx.clone()).await?;
        if let Some(call) = parse_tool_call(&response) {
            if let Some(sender) = &tx {
                let _ = sender.send(AgentEvent::ToolCall { call: call.clone() });
            }

            let (obs, maybe_edit) = match execute_tool(root, index, &call, config.auto_apply_edits)
            {
                Ok(res) => res,
                Err(err) => (format!("Tool error: {err}"), None),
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
        // Verify inbuilt Karpathy rule is always injected into system prompt.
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

        // Dry-run by default: original file must remain untouched on disk.
        let on_disk = fs::read_to_string(root.join("src/main.rs")).unwrap();
        assert!(on_disk.contains("v1"));

        let _ = fs::remove_dir_all(&root);
    }
}
