//! Lightweight Debug Adapter Protocol (DAP) client for GoDeep (`v0.4`).
//!
//! Speaks standard `Content-Length` JSON framing over stdio (`lldb-dap`, `debugpy`,
//! `dlv dap`, etc.) with zero additional external crates.

use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{mpsc, oneshot, Mutex};

const DAP_TIMEOUT_SECS: u64 = 10;

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// A single call-stack frame returned by DAP `stackTrace`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StackFrameInfo {
    pub id: i64,
    pub name: String,
    pub path: Option<String>,
    pub line: usize,
}

/// Live events emitted by a running debug adapter session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DapEvent {
    Initialized,
    Stopped { reason: String, thread_id: i64 },
    Output(String),
    Terminated,
    StackFrames(Vec<StackFrameInfo>),
    Error(String),
}

/// Suggest a default DAP adapter command `(program, args)` for a source file extension.
pub fn default_dap_adapter_for_file(rel_path: &str) -> Option<(&'static str, Vec<&'static str>)> {
    let ext = Path::new(rel_path).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "c" | "cpp" | "cc" | "h" | "hpp" => Some(("lldb-dap", Vec::new())),
        "py" => Some(("python", vec!["-m", "debugpy.adapter"])),
        "go" => Some(("dlv", vec!["dap"])),
        _ => None,
    }
}

/// Encode a DAP JSON payload with `Content-Length` header.
pub fn encode_dap_frame(payload: &Value) -> Result<Vec<u8>, String> {
    let body = serde_json::to_string(payload).map_err(|e| e.to_string())?;
    Ok(format!("Content-Length: {}\r\n\r\n{}", body.len(), body).into_bytes())
}

/// Read a single `Content-Length` DAP JSON message from `reader`.
pub async fn read_dap_frame<R: AsyncBufReadExt + Unpin>(
    reader: &mut R,
) -> Result<Option<Value>, String> {
    let mut content_length: Option<usize> = None;
    let mut header = String::new();
    loop {
        header.clear();
        let n = reader
            .read_line(&mut header)
            .await
            .map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(None);
        }
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("Content-Length") {
                content_length = v.trim().parse::<usize>().ok();
            }
        }
    }

    let len = content_length.ok_or_else(|| "missing DAP Content-Length header".to_string())?;
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
    serde_json::from_slice::<Value>(&buf)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// Async Debug Adapter Protocol client.
pub struct DapClient {
    writer: Mutex<Box<dyn AsyncWrite + Unpin + Send>>,
    pending: PendingMap,
    next_seq: AtomicU64,
    _child: Option<Mutex<Child>>,
}

impl DapClient {
    /// Spawn a stdio DAP adapter process and wire event forwarding.
    pub async fn spawn(
        program: &str,
        args: &[String],
        cwd: &Path,
        events_tx: mpsc::UnboundedSender<DapEvent>,
    ) -> Result<Self, String> {
        let mut cmd = Command::new(program);
        cmd.args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to launch DAP adapter `{program}`: {e}"))?;
        let stdin = child.stdin.take().ok_or("missing DAP stdin")?;
        let stdout = child.stdout.take().ok_or("missing DAP stdout")?;

        Ok(Self::from_streams(stdout, stdin, Some(child), events_tx))
    }

    /// Construct a DAP client over arbitrary async streams (used by offline unit tests).
    pub fn from_streams<R, W>(
        reader: R,
        writer: W,
        child: Option<Child>,
        events_tx: mpsc::UnboundedSender<DapEvent>,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let pending_reader = Arc::clone(&pending);

        tokio::spawn(async move {
            let mut buf = BufReader::new(reader);
            while let Ok(Some(msg)) = read_dap_frame(&mut buf).await {
                let kind = msg.get("type").and_then(Value::as_str).unwrap_or_default();
                match kind {
                    "response" => {
                        if let Some(req_seq) = msg.get("request_seq").and_then(Value::as_u64) {
                            if let Some(tx) = pending_reader.lock().await.remove(&req_seq) {
                                let success = msg
                                    .get("success")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false);
                                if success {
                                    let body = msg.get("body").cloned().unwrap_or(Value::Null);
                                    let _ = tx.send(Ok(body));
                                } else {
                                    let err = msg
                                        .get("message")
                                        .and_then(Value::as_str)
                                        .unwrap_or("DAP request failed")
                                        .to_string();
                                    let _ = tx.send(Err(err));
                                }
                            }
                        }
                    }
                    "event" => {
                        let ev_name = msg.get("event").and_then(Value::as_str).unwrap_or_default();
                        let body = msg.get("body").cloned().unwrap_or(Value::Null);
                        match ev_name {
                            "initialized" => {
                                let _ = events_tx.send(DapEvent::Initialized);
                            }
                            "stopped" => {
                                let reason = body
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .unwrap_or("breakpoint")
                                    .to_string();
                                let thread_id = body
                                    .get("threadId")
                                    .and_then(Value::as_i64)
                                    .unwrap_or(1);
                                let _ = events_tx.send(DapEvent::Stopped { reason, thread_id });
                            }
                            "output" => {
                                if let Some(text) = body.get("output").and_then(Value::as_str) {
                                    let _ = events_tx.send(DapEvent::Output(text.to_string()));
                                }
                            }
                            "terminated" | "exited" => {
                                let _ = events_tx.send(DapEvent::Terminated);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
            let _ = events_tx.send(DapEvent::Terminated);
        });

        Self {
            writer: Mutex::new(Box::new(writer)),
            pending,
            next_seq: AtomicU64::new(1),
            _child: child.map(Mutex::new),
        }
    }

    pub async fn initialize(&self, adapter_id: &str) -> Result<Value, String> {
        self.request(
            "initialize",
            json!({
                "clientID": "godeep",
                "clientName": "GoDeep",
                "adapterID": adapter_id,
                "linesStartAt1": true,
                "columnsStartAt1": true,
                "pathFormat": "path"
            }),
        )
        .await
    }

    pub async fn set_breakpoints(&self, path: &str, lines: &[usize]) -> Result<Value, String> {
        let bps: Vec<Value> = lines.iter().map(|l| json!({ "line": l })).collect();
        self.request(
            "setBreakpoints",
            json!({
                "source": { "path": path },
                "breakpoints": bps
            }),
        )
        .await
    }

    pub async fn launch(&self, program_path: &str) -> Result<Value, String> {
        self.request(
            "launch",
            json!({
                "program": program_path,
                "stopOnEntry": false
            }),
        )
        .await
    }

    pub async fn configuration_done(&self) -> Result<Value, String> {
        self.request("configurationDone", json!({})).await
    }

    pub async fn continue_exec(&self, thread_id: i64) -> Result<Value, String> {
        self.request("continue", json!({ "threadId": thread_id }))
            .await
    }

    pub async fn step_over(&self, thread_id: i64) -> Result<Value, String> {
        self.request("next", json!({ "threadId": thread_id })).await
    }

    pub async fn step_in(&self, thread_id: i64) -> Result<Value, String> {
        self.request("stepIn", json!({ "threadId": thread_id }))
            .await
    }

    pub async fn stack_trace(&self, thread_id: i64) -> Result<Vec<StackFrameInfo>, String> {
        let body = self
            .request(
                "stackTrace",
                json!({ "threadId": thread_id, "startFrame": 0, "levels": 20 }),
            )
            .await?;
        let frames = body
            .get("stackFrames")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|f| StackFrameInfo {
                        id: f.get("id").and_then(Value::as_i64).unwrap_or(0),
                        name: f
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("<frame>")
                            .to_string(),
                        path: f
                            .get("source")
                            .and_then(|s| s.get("path"))
                            .and_then(Value::as_str)
                            .map(String::from),
                        line: f.get("line").and_then(Value::as_u64).unwrap_or(1) as usize,
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(frames)
    }

    pub async fn disconnect(&self) -> Result<Value, String> {
        self.request("disconnect", json!({ "terminateDebuggee": true }))
            .await
    }

    async fn request(&self, command: &str, arguments: Value) -> Result<Value, String> {
        let seq = self.next_seq.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(seq, tx);

        let payload = json!({
            "seq": seq,
            "type": "request",
            "command": command,
            "arguments": arguments,
        });
        let frame = encode_dap_frame(&payload)?;
        {
            let mut w = self.writer.lock().await;
            w.write_all(&frame).await.map_err(|e| e.to_string())?;
            w.flush().await.map_err(|e| e.to_string())?;
        }

        match tokio::time::timeout(Duration::from_secs(DAP_TIMEOUT_SECS), rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("DAP adapter disconnected".to_string()),
            Err(_) => {
                self.pending.lock().await.remove(&seq);
                Err(format!("DAP `{command}` timed out"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggests_dap_adapters_by_extension() {
        assert_eq!(default_dap_adapter_for_file("src/main.rs").unwrap().0, "lldb-dap");
        assert_eq!(default_dap_adapter_for_file("app.py").unwrap().0, "python");
        assert_eq!(default_dap_adapter_for_file("main.go").unwrap().0, "dlv");
        assert!(default_dap_adapter_for_file("README.md").is_none());
    }

    #[tokio::test]
    async fn dap_client_roundtrip_over_duplex() {
        let (client_read, mut server_write) = tokio::io::duplex(4096);
        let (server_read, client_write) = tokio::io::duplex(4096);
        let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();

        let server = tokio::spawn(async move {
            let mut reader = BufReader::new(server_read);
            let mut seq = 1u64;
            while let Ok(Some(req)) = read_dap_frame(&mut reader).await {
                let cmd = req["command"].as_str().unwrap_or_default();
                let req_seq = req["seq"].as_u64().unwrap_or(0);
                let body = match cmd {
                    "stackTrace" => json!({
                        "stackFrames": [{
                            "id": 1,
                            "name": "main",
                            "source": { "path": "src/main.rs" },
                            "line": 12
                        }]
                    }),
                    _ => json!({}),
                };
                let resp = json!({
                    "seq": seq,
                    "type": "response",
                    "request_seq": req_seq,
                    "success": true,
                    "command": cmd,
                    "body": body,
                });
                seq += 1;
                let frame = encode_dap_frame(&resp).unwrap();
                server_write.write_all(&frame).await.unwrap();

                if cmd == "initialize" {
                    let ev = json!({ "seq": seq, "type": "event", "event": "initialized" });
                    seq += 1;
                    let ef = encode_dap_frame(&ev).unwrap();
                    server_write.write_all(&ef).await.unwrap();
                }
                server_write.flush().await.unwrap();
                if cmd == "disconnect" {
                    break;
                }
            }
        });

        let client = DapClient::from_streams(client_read, client_write, None, ev_tx);
        client.initialize("lldb-dap").await.expect("init ok");
        client
            .set_breakpoints("src/main.rs", &[12])
            .await
            .expect("bps ok");
        let frames = client.stack_trace(1).await.expect("stackTrace ok");
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].name, "main");
        assert_eq!(frames[0].line, 12);
        client.disconnect().await.expect("disconnect ok");

        let ev = ev_rx.recv().await.unwrap();
        assert_eq!(ev, DapEvent::Initialized);
        let _ = server.await;
    }
}
