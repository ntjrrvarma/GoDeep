//! JSON-RPC 2.0 framing (`Content-Length`) and LSP URI / diagnostics codecs.

use std::path::{Path, PathBuf};

use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

use crate::{Diagnostic, DiagnosticSeverity, LspError};

/// Encode a JSON-RPC 2.0 message with an LSP `Content-Length` header.
pub fn encode_frame(payload: &Value) -> Result<Vec<u8>, LspError> {
    let body = serde_json::to_vec(payload)?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    let mut frame = Vec::with_capacity(header.len() + body.len());
    frame.extend_from_slice(header.as_bytes());
    frame.extend_from_slice(&body);
    Ok(frame)
}

/// Read the next JSON-RPC 2.0 frame from an async buffered reader.
///
/// Returns `Ok(None)` when the underlying stream reaches EOF cleanly.
pub async fn read_frame<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, LspError> {
    let mut content_length: Option<usize> = None;
    let mut header_line = String::new();

    loop {
        header_line.clear();
        let bytes = reader.read_line(&mut header_line).await?;
        if bytes == 0 {
            return Ok(None);
        }
        let trimmed = header_line.trim();
        if trimmed.is_empty() {
            if content_length.is_some() {
                break;
            }
            continue;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim().eq_ignore_ascii_case("Content-Length") {
                let parsed = value
                    .trim()
                    .parse::<usize>()
                    .map_err(|e| LspError::Protocol(format!("invalid Content-Length: {e}")))?;
                content_length = Some(parsed);
            }
        }
    }

    let len = content_length
        .ok_or_else(|| LspError::Protocol("missing Content-Length header".into()))?;
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await?;
    let value: Value = serde_json::from_slice(&body)?;
    Ok(Some(value))
}

/// Convert a filesystem path into an RFC 8089 `file://` URI suitable for LSP.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy().replace('\\', "/");
    let encoded = raw.replace(' ', "%20");
    if encoded.starts_with('/') {
        format!("file://{encoded}")
    } else {
        format!("file:///{encoded}")
    }
}

/// Convert an LSP `file://` URI back into a local `PathBuf`.
pub fn file_uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let decoded = rest.replace("%20", " ");
    let bytes = decoded.as_bytes();
    // Handle Windows drive URI like `/C:/Users/...` -> `C:/Users/...`
    if bytes.len() >= 3
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
    {
        return Some(PathBuf::from(&decoded[1..]));
    }
    Some(PathBuf::from(decoded))
}

/// Parse an LSP `textDocument/publishDiagnostics` notification parameter object.
///
/// LSP line and character indices are 0-based; this converts them to 1-based
/// line/column numbers for editor display and AI agent prompts.
pub fn parse_publish_diagnostics(params: &Value) -> Option<(PathBuf, Vec<Diagnostic>)> {
    let uri = params.get("uri")?.as_str()?;
    let path = file_uri_to_path(uri)?;
    let items = params.get("diagnostics")?.as_array()?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let message = item
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if message.is_empty() {
            continue;
        }
        let start = item.get("range").and_then(|r| r.get("start"));
        let line = start
            .and_then(|s| s.get("line"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
            + 1;
        let column = start
            .and_then(|s| s.get("character"))
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32
            + 1;
        let severity = match item.get("severity").and_then(Value::as_u64) {
            Some(1) => DiagnosticSeverity::Error,
            Some(2) => DiagnosticSeverity::Warning,
            Some(3) => DiagnosticSeverity::Info,
            Some(4) => DiagnosticSeverity::Hint,
            _ => DiagnosticSeverity::Error,
        };
        out.push(Diagnostic {
            path: path.clone(),
            line,
            column,
            severity,
            message,
        });
    }

    Some((path, out))
}
