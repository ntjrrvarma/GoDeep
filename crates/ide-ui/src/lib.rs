//! Native GPU-accelerated desktop shell for GoDeep (`eframe` / `egui`).
//!
//! All business logic lives inside headless workspace crates so this UI shell
//! stays thin, fast to compile, and native across macOS and Windows.

pub mod app;
pub mod config;
pub mod dap;
pub mod icons;
pub mod marketplace;
pub mod platform;
pub mod syntax;
pub mod theme;

/// Top-level panels hosted by the GoDeep native desktop workbench.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkbenchPanel {
    FileTree,
    EditorTabs,
    FuzzyFinder,
    Terminal,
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
                WorkbenchPanel::Terminal,
                WorkbenchPanel::AgentComposer,
            ],
        }
    }
}
