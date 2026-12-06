//! Autonomous ReAct / plan-execute agent loop, skill & playbook ingestion,
//! safe multi-file diff proposals, and `git2` worktree sandbox interfaces.

pub mod react;
pub mod skill_loader;

use std::path::PathBuf;

use godeep_editor_core::FileDiff;
pub use react::{
    build_react_system_prompt, execute_tool, parse_tool_call, resolve_safe_path, run_react_turn,
    AgentError, AgentRunConfig, AgentStep, AgentTurnResult, ChatBackend, ToolCall,
};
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
