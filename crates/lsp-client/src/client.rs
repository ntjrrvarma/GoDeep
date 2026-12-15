//! Async stdio JSON-RPC 2.0 LSP client and per-language manager.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio::time::timeout;

use crate::protocol::{encode_frame, parse_publish_diagnostics, path_to_file_uri, read_frame};
use crate::servers::{detect_server_for_path, language_id_for_path, LanguageServerSpec};
use crate::{Diagnostic, LspError, LspEvent, LspSession};

type PendingMap = Arc<Mutex<HashMap<i64, oneshot::Sender<Value>>>>;
type DiagnosticsStore = Arc<StdRwLock<HashMap<PathBuf, Vec<Diagnostic>>>>;

/// Live connection to a single stdio Language Server process.
pub struct LspClient {
    language_id: String,
    stdin: Arc<Mutex<ChildStdin>>,
    next_id: AtomicI64,
    pending: PendingMap,
    diagnostics: DiagnosticsStore,
    _child: Mutex<Child>,
}

impl LspClient {
    /// Spawn a language server, perform the LSP `initialize` / `initialized`
    /// handshake, and stream `publishDiagnostics` updates via `event_tx`.
    pub async fn start(
        spec: LanguageServerSpec,
        workspace_root: &Path,
        event_tx: Option<mpsc::UnboundedSender<LspEvent>>,
    ) -> Result<Self, LspError> {
        let mut cmd = Command::new(&spec.command);
        cmd.args(&spec.args)
            .current_dir(workspace_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| LspError::Spawn {
            command: spec.command.clone(),
            source: e,
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| LspError::Protocol("failed to capture language server stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| LspError::Protocol("failed to capture language server stdout".into()))?;

        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let diagnostics: DiagnosticsStore = Arc::new(StdRwLock::new(HashMap::new()));

        let pending_reader = Arc::clone(&pending);
        let diag_reader = Arc::clone(&diagnostics);
        let lang_reader = spec.language_id.clone();

        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(Some(msg)) = read_frame(&mut reader).await {
                // Response to a pending client request
                if let Some(id) = msg.get("id").and_then(Value::as_i64) {
                    if msg.get("method").is_none() {
                        if let Some(tx) = pending_reader.lock().await.remove(&id) {
                            let _ = tx.send(msg);
                        }
                        continue;
                    }
                }

                // Server-to-client notification
                if msg.get("method").and_then(Value::as_str)
                    == Some("textDocument/publishDiagnostics")
                {
                    if let Some(params) = msg.get("params") {
                        if let Some((path, items)) = parse_publish_diagnostics(params) {
                            if let Ok(mut map) = diag_reader.write() {
                                if items.is_empty() {
                                    map.remove(&path);
                                } else {
                                    map.insert(path.clone(), items.clone());
                                }
                            }
                            if let Some(tx) = &event_tx {
                                let _ = tx.send(LspEvent::DiagnosticsUpdated {
                                    language_id: lang_reader.clone(),
                                    path,
                                    diagnostics: items,
                                });
                            }
                        }
                    }
                }
            }
        });

        let client = Self {
            language_id: spec.language_id,
            stdin: Arc::new(Mutex::new(stdin)),
            next_id: AtomicI64::new(1),
            pending,
            diagnostics,
            _child: Mutex::new(child),
        };

        let root_uri = path_to_file_uri(workspace_root);
        let init_params = json!({
            "processId": std::process::id(),
            "rootUri": root_uri,
            "capabilities": {
                "textDocument": {
                    "publishDiagnostics": {
                        "relatedInformation": false
                    },
                    "synchronization": {
                        "didSave": true
                    }
                }
            }
        });

        let _ = client
            .send_request("initialize", init_params, Duration::from_secs(10))
            .await?;
        client.send_notification("initialized", json!({})).await?;

        Ok(client)
    }

    async fn write_payload(&self, payload: &Value) -> Result<(), LspError> {
        let frame = encode_frame(payload)?;
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&frame).await?;
        stdin.flush().await?;
        Ok(())
    }

    /// Send a JSON-RPC 2.0 request and await its response with a timeout.
    pub async fn send_request(
        &self,
        method: &str,
        params: Value,
        wait: Duration,
    ) -> Result<Value, LspError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if let Err(err) = self.write_payload(&payload).await {
            self.pending.lock().await.remove(&id);
            return Err(err);
        }

        match timeout(wait, rx).await {
            Ok(Ok(resp)) => Ok(resp),
            Ok(Err(_)) => Err(LspError::Protocol(format!(
                "language server closed channel while awaiting `{method}`"
            ))),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(LspError::Timeout(method.to_string()))
            }
        }
    }

    /// Send a JSON-RPC 2.0 notification (no response expected).
    pub async fn send_notification(&self, method: &str, params: Value) -> Result<(), LspError> {
        let payload = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.write_payload(&payload).await
    }

    /// Notify the language server that a document was opened.
    pub async fn did_open(
        &self,
        path: &Path,
        language_id: &str,
        version: i32,
        text: &str,
    ) -> Result<(), LspError> {
        self.send_notification(
            "textDocument/didOpen",
            json!({
                "textDocument": {
                    "uri": path_to_file_uri(path),
                    "languageId": language_id,
                    "version": version,
                    "text": text,
                }
            }),
        )
        .await
    }

    /// Notify the language server of updated full document text.
    pub async fn did_change(&self, path: &Path, version: i32, text: &str) -> Result<(), LspError> {
        self.send_notification(
            "textDocument/didChange",
            json!({
                "textDocument": {
                    "uri": path_to_file_uri(path),
                    "version": version,
                },
                "contentChanges": [{ "text": text }]
            }),
        )
        .await
    }

    /// Notify the language server that a document was saved.
    pub async fn did_save(&self, path: &Path, text: &str) -> Result<(), LspError> {
        self.send_notification(
            "textDocument/didSave",
            json!({
                "textDocument": {
                    "uri": path_to_file_uri(path),
                },
                "text": text,
            }),
        )
        .await
    }

    /// Return all diagnostics currently known by this language server.
    pub fn all_diagnostics(&self) -> Vec<Diagnostic> {
        self.diagnostics
            .read()
            .map(|map| map.values().flatten().cloned().collect())
            .unwrap_or_default()
    }

    /// Gracefully shut down the language server.
    pub async fn shutdown(&self) {
        let _ = self
            .send_request("shutdown", Value::Null, Duration::from_secs(2))
            .await;
        let _ = self.send_notification("exit", Value::Null).await;
    }
}

impl LspSession for LspClient {
    fn language_id(&self) -> &str {
        &self.language_id
    }

    fn diagnostics(&self, path: &Path) -> Vec<Diagnostic> {
        self.diagnostics
            .read()
            .ok()
            .and_then(|map| map.get(path).cloned())
            .unwrap_or_default()
    }
}

/// Manages lazily-started language servers for a workspace (one per language family).
pub struct LspManager {
    workspace_root: PathBuf,
    event_tx: Option<mpsc::UnboundedSender<LspEvent>>,
    clients: Mutex<HashMap<String, Arc<LspClient>>>,
    unavailable: Mutex<HashMap<String, String>>,
}

impl LspManager {
    pub fn new(
        workspace_root: PathBuf,
        event_tx: Option<mpsc::UnboundedSender<LspEvent>>,
    ) -> Self {
        Self {
            workspace_root,
            event_tx,
            clients: Mutex::new(HashMap::new()),
            unavailable: Mutex::new(HashMap::new()),
        }
    }

    async fn get_or_start_for_path(&self, path: &Path) -> Option<Arc<LspClient>> {
        let spec = detect_server_for_path(path)?;
        let key = spec.language_id.clone();

        if let Some(client) = self.clients.lock().await.get(&key).cloned() {
            return Some(client);
        }
        if self.unavailable.lock().await.contains_key(&key) {
            return None;
        }

        match LspClient::start(spec.clone(), &self.workspace_root, self.event_tx.clone()).await {
            Ok(client) => {
                let arc = Arc::new(client);
                self.clients.lock().await.insert(key, Arc::clone(&arc));
                if let Some(tx) = &self.event_tx {
                    let _ = tx.send(LspEvent::ServerReady {
                        language_id: spec.language_id,
                        command: spec.command,
                    });
                }
                Some(arc)
            }
            Err(err) => {
                self.unavailable
                    .lock()
                    .await
                    .insert(key, err.to_string());
                None
            }
        }
    }

    /// Notify the appropriate language server that `path` was opened.
    pub async fn notify_open(&self, path: &Path, version: i32, text: &str) {
        let Some(lang_id) = language_id_for_path(path) else {
            return;
        };
        if let Some(client) = self.get_or_start_for_path(path).await {
            let _ = client.did_open(path, lang_id, version, text).await;
        }
    }

    /// Notify the appropriate language server that `path` was saved with `text`.
    pub async fn notify_save(&self, path: &Path, version: i32, text: &str) {
        if let Some(client) = self.get_or_start_for_path(path).await {
            let _ = client.did_change(path, version, text).await;
            let _ = client.did_save(path, text).await;
        }
    }

    /// Snapshot all diagnostics across every active language server in this workspace.
    pub async fn all_diagnostics(&self) -> Vec<Diagnostic> {
        let clients: Vec<Arc<LspClient>> = self.clients.lock().await.values().cloned().collect();
        let mut all = Vec::new();
        for c in clients {
            all.extend(c.all_diagnostics());
        }
        all
    }

    /// Gracefully shut down and drop all active language server processes.
    pub async fn shutdown_all(&self) {
        let clients: Vec<Arc<LspClient>> = self
            .clients
            .lock()
            .await
            .drain()
            .map(|(_, c)| c)
            .collect();
        for c in clients {
            c.shutdown().await;
        }
    }
}
