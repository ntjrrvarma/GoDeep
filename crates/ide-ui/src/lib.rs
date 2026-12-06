//! Thin presentation & portable Portal IDE shell for GoDeep.
//!
//! All business logic lives inside headless workspace crates so this shell stays
//! thin, fast to compile, and portable across macOS and Windows.
//!
//! - **Phase 2 (Current):** Embedded local Portal IDE (`portal` module), OS boundary
//!   (`platform` module), and ACP-style CLI.
//! - **Phase 3 (Next):** Native GPU shell (`gpui-ce`, `gpui-component`, `portable-pty`)
//!   wired onto the exact same headless crates and `event-bus`.

pub mod platform;
pub mod portal;

/// Top-level panels hosted by the GoDeep workbench (Portal + future GPUI shell).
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
