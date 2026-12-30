//! Autonomous ReAct / plan-execute agent loop, inbuilt Karpathy coding
//! discipline rules, portable rollback checkpoints, skill & playbook ingestion,
//! safe multi-file diff proposals, and `git2` worktree sandbox interfaces.

pub mod checkpoint;
pub mod public_apis;
pub mod react;
pub mod rules;
pub mod skill_loader;

use std::path::PathBuf;

use godeep_editor_core::FileDiff;
pub use checkpoint::{CheckpointRecord, CheckpointStore};
pub use public_apis::{
    parse_public_apis_markdown, probe_public_api, starter_public_apis, validate_public_https_url,
    ApiProbeResult, PublicApiEntry, PublicApisCatalog, PUBLIC_APIS_README_URL,
};
pub use react::{
    build_react_system_prompt, build_react_system_prompt_with_options,
    build_react_system_prompt_with_tools, execute_tool, format_user_prompt_with_context,
    is_allowed_check_command, parse_tool_call, resolve_safe_path, run_react_turn,
    run_react_turn_with_events, ActiveFileContext, AgentError, AgentEvent, AgentRunConfig,
    AgentStep, AgentTurnResult, ChatBackend, ProposedEdit, ToolCall,
};
pub use rules::{load_rules, RuleDoc, RuleSource, KARPATHY_DISCIPLINE_RULE, KARPATHY_RULE_NAME};
pub use skill_loader::{PlaybookDoc, PlaybookSection, SkillDoc, SkillLoadError, WorkspaceContext};

/// Planning mode for the autonomous agent execution loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentMode {
    ReAct,
    PlanExecute,
}

/// Isolated Git worktree handle used to sandbox filesystem mutations before merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSandbox {
    pub branch_name: String,
    pub worktree_path: PathBuf,
}

/// Proposed multi-file patch produced by an agent turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchProposal {
    pub summary: String,
    pub diffs: Vec<FileDiff>,
}
