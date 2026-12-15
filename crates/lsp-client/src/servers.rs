//! Language server specification registry for common languages.

use std::path::Path;

/// Specification for launching a stdio-based Language Server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageServerSpec {
    pub language_id: String,
    pub command: String,
    pub args: Vec<String>,
}

impl LanguageServerSpec {
    pub fn new(language_id: impl Into<String>, command: impl Into<String>, args: &[&str]) -> Self {
        Self {
            language_id: language_id.into(),
            command: command.into(),
            args: args.iter().map(|s| (*s).to_string()).collect(),
        }
    }
}

/// Detect the canonical LSP language ID for a file path based on its extension.
pub fn language_id_for_path(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" => Some("rust"),
        "py" => Some("python"),
        "ts" => Some("typescript"),
        "tsx" => Some("typescriptreact"),
        "js" => Some("javascript"),
        "jsx" => Some("javascriptreact"),
        "go" => Some("go"),
        "c" | "h" => Some("c"),
        "cc" | "cpp" | "cxx" | "hpp" => Some("cpp"),
        _ => None,
    }
}

/// Return the default stdio language server command for a given LSP language ID.
pub fn default_server_for_language(language_id: &str) -> Option<LanguageServerSpec> {
    match language_id {
        "rust" => Some(LanguageServerSpec::new("rust", "rust-analyzer", &[])),
        "python" => Some(LanguageServerSpec::new(
            "python",
            "pyright-langserver",
            &["--stdio"],
        )),
        "typescript" | "typescriptreact" | "javascript" | "javascriptreact" => Some(
            LanguageServerSpec::new("typescript", "typescript-language-server", &["--stdio"]),
        ),
        "go" => Some(LanguageServerSpec::new("go", "gopls", &[])),
        "c" | "cpp" => Some(LanguageServerSpec::new("cpp", "clangd", &[])),
        _ => None,
    }
}

/// Convenience lookup: map a file path directly to its default `LanguageServerSpec`.
pub fn detect_server_for_path(path: &Path) -> Option<LanguageServerSpec> {
    let lang = language_id_for_path(path)?;
    default_server_for_language(lang)
}
