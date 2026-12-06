//! Future-proof stub for Language Server Protocol (LSP) client,
//! diagnostics streaming, and agent auto-fix loops.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// Interface for language server lifecycle and diagnostic queries.
pub trait LspSession {
    fn language_id(&self) -> &str;
    fn diagnostics(&self, path: &Path) -> Vec<Diagnostic>;
}
