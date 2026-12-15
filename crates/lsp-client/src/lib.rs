//! Pure-Rust Language Server Protocol (LSP) client, diagnostics streaming,
//! and Agent auto-fix formatting helpers.

mod client;
mod protocol;
mod servers;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use thiserror::Error;

pub use client::{LspClient, LspManager};
pub use protocol::{
    encode_frame, file_uri_to_path, parse_publish_diagnostics, path_to_file_uri, read_frame,
};
pub use servers::{
    default_server_for_language, detect_server_for_path, language_id_for_path, LanguageServerSpec,
};

#[derive(Debug, Error)]
pub enum LspError {
    #[error("failed to spawn language server `{command}`: {source}")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("I/O error communicating with language server: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("LSP protocol error: {0}")]
    Protocol(String),
    #[error("LSP request `{0}` timed out")]
    Timeout(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
    Hint,
}

impl DiagnosticSeverity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Error => "ERROR",
            Self::Warning => "WARN",
            Self::Info => "INFO",
            Self::Hint => "HINT",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub path: PathBuf,
    pub line: u32,
    pub column: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// Asynchronous events streamed from active language servers to the IDE UI.
#[derive(Debug, Clone)]
pub enum LspEvent {
    ServerReady {
        language_id: String,
        command: String,
    },
    DiagnosticsUpdated {
        language_id: String,
        path: PathBuf,
        diagnostics: Vec<Diagnostic>,
    },
}

/// Interface for language server lifecycle and diagnostic queries.
pub trait LspSession {
    fn language_id(&self) -> &str;
    fn diagnostics(&self, path: &Path) -> Vec<Diagnostic>;
}

/// Format a list of LSP diagnostics into a concise prompt payload for the
/// GoDeep ReAct Agent auto-fix loop.
pub fn format_diagnostics_for_agent(diagnostics: &[Diagnostic], workspace_root: &Path) -> String {
    let mut out = String::from(
        "Fix the following LSP diagnostics cleanly with surgical edits using `propose_edit`:\n",
    );
    for d in diagnostics.iter().take(25) {
        let rel = d
            .path
            .strip_prefix(workspace_root)
            .unwrap_or(&d.path)
            .to_string_lossy()
            .replace('\\', "/");
        let _ = writeln!(
            out,
            "- [{}] {}:{}:{} — {}",
            d.severity.as_str(),
            rel,
            d.line,
            d.column,
            d.message
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::BufReader;

    #[tokio::test]
    async fn json_rpc_frame_roundtrip_with_utf8() {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": "window/logMessage",
            "params": { "message": "GoDeep ✓ ready" }
        });
        let encoded = encode_frame(&payload).expect("encode frame");
        let mut reader = BufReader::new(encoded.as_slice());
        let decoded = read_frame(&mut reader)
            .await
            .expect("read frame")
            .expect("frame present");
        assert_eq!(decoded, payload);
        assert!(read_frame(&mut reader).await.expect("eof").is_none());
    }

    #[test]
    fn file_uri_roundtrip_unix_and_windows() {
        let unix = Path::new("/home/dev/project/src/main.rs");
        let unix_uri = path_to_file_uri(unix);
        assert_eq!(unix_uri, "file:///home/dev/project/src/main.rs");
        assert_eq!(file_uri_to_path(&unix_uri), Some(unix.to_path_buf()));

        let win = Path::new(r"C:\Users\dev\My Project\main.rs");
        let win_uri = path_to_file_uri(win);
        assert_eq!(win_uri, "file:///C:/Users/dev/My%20Project/main.rs");
        assert_eq!(
            file_uri_to_path(&win_uri),
            Some(PathBuf::from("C:/Users/dev/My Project/main.rs"))
        );
    }

    #[test]
    fn parses_publish_diagnostics_to_one_based_positions() {
        let params = json!({
            "uri": "file:///workspace/src/lib.rs",
            "diagnostics": [
                {
                    "range": {
                        "start": { "line": 9, "character": 4 },
                        "end": { "line": 9, "character": 10 }
                    },
                    "severity": 1,
                    "message": "cannot find value `foo` in this scope"
                },
                {
                    "range": {
                        "start": { "line": 2, "character": 0 },
                        "end": { "line": 2, "character": 5 }
                    },
                    "severity": 2,
                    "message": "unused variable: `bar`"
                }
            ]
        });

        let (path, diags) = parse_publish_diagnostics(&params).expect("parsed");
        assert_eq!(path, PathBuf::from("/workspace/src/lib.rs"));
        assert_eq!(diags.len(), 2);
        assert_eq!(diags[0].line, 10);
        assert_eq!(diags[0].column, 5);
        assert_eq!(diags[0].severity, DiagnosticSeverity::Error);
        assert_eq!(diags[1].severity, DiagnosticSeverity::Warning);
    }

    #[test]
    fn detects_known_language_servers() {
        assert_eq!(
            detect_server_for_path(Path::new("src/main.rs"))
                .unwrap()
                .command,
            "rust-analyzer"
        );
        assert_eq!(
            detect_server_for_path(Path::new("app.py")).unwrap().command,
            "pyright-langserver"
        );
        assert_eq!(
            detect_server_for_path(Path::new("main.go")).unwrap().command,
            "gopls"
        );
        assert!(detect_server_for_path(Path::new("README.md")).is_none());
    }

    #[test]
    fn formats_diagnostics_for_agent_autofix() {
        let root = Path::new("/repo");
        let diags = vec![Diagnostic {
            path: PathBuf::from("/repo/src/main.rs"),
            line: 12,
            column: 3,
            severity: DiagnosticSeverity::Error,
            message: "expected `;`".into(),
        }];
        let prompt = format_diagnostics_for_agent(&diags, root);
        assert!(prompt.contains("[ERROR] src/main.rs:12:3 — expected `;`"));
    }
}
