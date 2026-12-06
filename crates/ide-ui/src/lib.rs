//! Thin native GPU shell for GoDeep.
//!
//! Business logic lives in the headless workspace crates so this shell stays
//! thin and fast to compile. Future UI patches will wire `gpui-ce`,
//! `gpui-component`, and `portable-pty` into these panel contracts.

/// Top-level panels hosted by the native GPU workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchPanel {
    FileTree,
    EditorTabs,
    FuzzyFinder,
    TerminalPty,
    InlineDiffPreview,
    AgentComposer,
}

/// High-level shell state hydrated from headless crates.
#[derive(Debug, Default)]
pub struct WorkbenchShell {
    pub active_panels: Vec<WorkbenchPanel>,
}

impl WorkbenchShell {
    pub fn default_layout() -> Self {
        Self {
            active_panels: vec![
                WorkbenchPanel::FileTree,
                WorkbenchPanel::EditorTabs,
                WorkbenchPanel::TerminalPty,
                WorkbenchPanel::AgentComposer,
            ],
        }
    }
}
