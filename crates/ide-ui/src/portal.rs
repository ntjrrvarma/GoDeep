//! Local Portable Portal IDE HTTP server backed purely by the headless
//! workspace crates (`index-core`, `editor-core`, `llm-router`, `agent-core`).

use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::{get, post};
use axum::{Json, Router};
use godeep_agent_core::{
    resolve_safe_path, run_react_turn, AgentRunConfig, AgentTurnResult, WorkspaceContext,
};
use godeep_editor_core::{compute_unified_diff, FileDiff};
use godeep_index_core::{CodebaseIndexer, SearchHit, SymbolChunk, WorkspaceIndex};
use godeep_llm_router::{LlmRouter, ProviderConfig};
use serde::{Deserialize, Serialize};

const PORTAL_HTML: &str = include_str!("portal.html");

/// Shared server state holding the portable workspace root, Merkle index, and skill context.
#[derive(Clone)]
pub struct PortalState {
    pub root: PathBuf,
    pub index: Arc<RwLock<WorkspaceIndex>>,
    pub context: Arc<RwLock<WorkspaceContext>>,
}

impl PortalState {
    pub fn load(root: PathBuf) -> Result<Self, String> {
        let index = WorkspaceIndex::build(&root).map_err(|e| e.to_string())?;
        let context = WorkspaceContext::load(&root).map_err(|e| e.to_string())?;
        Ok(Self {
            root,
            index: Arc::new(RwLock::new(index)),
            context: Arc::new(RwLock::new(context)),
        })
    }
}

#[derive(Serialize)]
struct SkillSummary {
    name: String,
    description: String,
}

#[derive(Serialize)]
struct WorkspaceSummary {
    root: String,
    root_hash: String,
    file_count: usize,
    symbol_count: usize,
    skills: Vec<SkillSummary>,
    playbook_repos: usize,
}

#[derive(Serialize)]
struct FilesResponse {
    files: Vec<String>,
}

#[derive(Deserialize)]
struct FileQuery {
    path: String,
}

#[derive(Serialize)]
struct FileContentResponse {
    path: String,
    content: String,
}

#[derive(Deserialize)]
struct SaveFileRequest {
    path: String,
    content: String,
}

#[derive(Serialize)]
struct SaveFileResponse {
    diff: FileDiff,
    root_hash: String,
}

#[derive(Deserialize)]
struct SearchQuery {
    q: String,
}

#[derive(Serialize)]
struct SearchResponse {
    hits: Vec<SearchHit>,
    symbols: Vec<SymbolChunk>,
}

#[derive(Deserialize)]
struct AgentRequest {
    prompt: String,
    provider: String,
    model: String,
    base_url: Option<String>,
    api_key: Option<String>,
    #[serde(default)]
    auto_apply: bool,
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

fn err_json(status: StatusCode, msg: impl Into<String>) -> (StatusCode, Json<ErrorBody>) {
    (status, Json(ErrorBody { error: msg.into() }))
}

/// Build the Axum router for the portable Portal IDE.
pub fn build_router(state: PortalState) -> Router {
    Router::new()
        .route("/", get(serve_ui))
        .route("/api/workspace", get(api_workspace))
        .route("/api/reindex", post(api_reindex))
        .route("/api/files", get(api_files))
        .route("/api/file", get(api_read_file).post(api_save_file))
        .route("/api/search", get(api_search))
        .route("/api/agent", post(api_agent))
        .with_state(state)
}

/// Start the local Portal IDE HTTP server on `127.0.0.1:<port>`.
pub async fn serve_portal(root: PathBuf, port: u16) -> Result<(), String> {
    let state = PortalState::load(root.clone())?;
    let app = build_router(state);
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("failed to bind {addr}: {e}"))?;

    println!("GoDeep Portable Portal IDE running at http://{addr}");
    println!("Workspace: {}", root.display());
    println!("Press Ctrl+C to stop.");

    axum::serve(listener, app)
        .await
        .map_err(|e| format!("portal server error: {e}"))
}

async fn serve_ui() -> Html<&'static str> {
    Html(PORTAL_HTML)
}

async fn api_workspace(State(state): State<PortalState>) -> Json<WorkspaceSummary> {
    let idx = state.index.read().expect("index lock poisoned");
    let ctx = state.context.read().expect("context lock poisoned");

    let skills = ctx
        .skills
        .iter()
        .map(|s| SkillSummary {
            name: s.name.clone(),
            description: s.description.clone(),
        })
        .collect();

    let playbook_repos = ctx
        .playbook
        .as_ref()
        .map(|p| p.repo_references.len())
        .unwrap_or(0);

    Json(WorkspaceSummary {
        root: state.root.display().to_string(),
        root_hash: idx.root_hash().to_hex(),
        file_count: idx.file_count(),
        symbol_count: idx.symbol_count(),
        skills,
        playbook_repos,
    })
}

async fn api_reindex(
    State(state): State<PortalState>,
) -> Result<Json<WorkspaceSummary>, (StatusCode, Json<ErrorBody>)> {
    {
        let mut idx = state.index.write().expect("index lock poisoned");
        idx.refresh()
            .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    {
        let new_ctx = WorkspaceContext::load(&state.root)
            .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let mut ctx = state.context.write().expect("context lock poisoned");
        *ctx = new_ctx;
    }
    Ok(api_workspace(State(state)).await)
}

async fn api_files(State(state): State<PortalState>) -> Json<FilesResponse> {
    let idx = state.index.read().expect("index lock poisoned");
    let files = idx
        .list_files()
        .into_iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    Json(FilesResponse { files })
}

async fn api_read_file(
    State(state): State<PortalState>,
    Query(query): Query<FileQuery>,
) -> Result<Json<FileContentResponse>, (StatusCode, Json<ErrorBody>)> {
    let full = resolve_safe_path(&state.root, &query.path)
        .map_err(|e| err_json(StatusCode::BAD_REQUEST, e.to_string()))?;
    let content = fs::read_to_string(&full)
        .map_err(|e| err_json(StatusCode::NOT_FOUND, format!("cannot read file: {e}")))?;
    Ok(Json(FileContentResponse {
        path: query.path,
        content,
    }))
}

async fn api_save_file(
    State(state): State<PortalState>,
    Json(req): Json<SaveFileRequest>,
) -> Result<Json<SaveFileResponse>, (StatusCode, Json<ErrorBody>)> {
    let full = resolve_safe_path(&state.root, &req.path)
        .map_err(|e| err_json(StatusCode::BAD_REQUEST, e.to_string()))?;
    let old = fs::read_to_string(&full).unwrap_or_default();
    let diff = compute_unified_diff(&req.path, &old, &req.content);

    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    }
    fs::write(&full, &req.content)
        .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let root_hash = {
        let mut idx = state.index.write().expect("index lock poisoned");
        idx.refresh()
            .map_err(|e| err_json(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        idx.root_hash().to_hex()
    };

    Ok(Json(SaveFileResponse { diff, root_hash }))
}

async fn api_search(
    State(state): State<PortalState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<SearchResponse>, (StatusCode, Json<ErrorBody>)> {
    let idx = state.index.read().expect("index lock poisoned");
    let hits = idx
        .search_lexical(&query.q, 50)
        .map_err(|e| err_json(StatusCode::BAD_REQUEST, e.to_string()))?;
    let symbols = idx.find_symbols(&query.q, 25).into_iter().cloned().collect();
    Ok(Json(SearchResponse { hits, symbols }))
}

async fn api_agent(
    State(state): State<PortalState>,
    Json(req): Json<AgentRequest>,
) -> Result<Json<AgentTurnResult>, (StatusCode, Json<ErrorBody>)> {
    let provider_cfg = resolve_provider_config(
        &req.provider,
        req.base_url.as_deref(),
        req.api_key.as_deref(),
    )
    .map_err(|e| err_json(StatusCode::BAD_REQUEST, e))?;

    let router =
        LlmRouter::new(provider_cfg).map_err(|e| err_json(StatusCode::BAD_REQUEST, e.to_string()))?;
    let idx_snapshot = state.index.read().expect("index lock poisoned").clone();
    let ctx_snapshot = state.context.read().expect("context lock poisoned").clone();

    let mut cfg = AgentRunConfig::new(req.model);
    cfg.auto_apply_edits = req.auto_apply;

    let result = run_react_turn(
        &router,
        &state.root,
        &idx_snapshot,
        &ctx_snapshot,
        &req.prompt,
        &cfg,
    )
    .await
    .map_err(|e| err_json(StatusCode::BAD_GATEWAY, e.to_string()))?;

    if req.auto_apply && !result.proposed_diffs.is_empty() {
        let mut idx = state.index.write().expect("index lock poisoned");
        let _ = idx.refresh();
    }

    Ok(Json(result))
}

/// Build a [`ProviderConfig`] from CLI/UI provider parameters with env-var fallbacks.
pub fn resolve_provider_config(
    provider: &str,
    base_url: Option<&str>,
    api_key: Option<&str>,
) -> Result<ProviderConfig, String> {
    let env_or = |explicit: Option<&str>, var: &str| -> Option<String> {
        explicit
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| std::env::var(var).ok().filter(|s| !s.trim().is_empty()))
    };

    match provider.to_ascii_lowercase().as_str() {
        "ollama" => Ok(match base_url {
            Some(url) if !url.trim().is_empty() => ProviderConfig::ollama(url.trim()),
            _ => ProviderConfig::ollama_default(),
        }),
        "openai_compatible" | "llama.cpp" | "vllm" => {
            let url = base_url
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("http://127.0.0.1:8080/v1");
            Ok(ProviderConfig::openai_compatible(
                url,
                api_key.map(ToString::to_string),
            ))
        }
        "openai" => {
            let key = env_or(api_key, "OPENAI_API_KEY")
                .ok_or_else(|| "missing OpenAI API key (pass api_key or set OPENAI_API_KEY)".to_string())?;
            Ok(match base_url.map(str::trim).filter(|s| !s.is_empty()) {
                Some(url) => ProviderConfig::OpenAi {
                    base_url: url.to_string(),
                    api_key: key,
                },
                None => ProviderConfig::openai(key),
            })
        }
        "anthropic" => {
            let key = env_or(api_key, "ANTHROPIC_API_KEY").ok_or_else(|| {
                "missing Anthropic API key (pass api_key or set ANTHROPIC_API_KEY)".to_string()
            })?;
            Ok(match base_url.map(str::trim).filter(|s| !s.is_empty()) {
                Some(url) => ProviderConfig::Anthropic {
                    base_url: url.to_string(),
                    api_key: key,
                },
                None => ProviderConfig::anthropic(key),
            })
        }
        "gemini" => {
            let key = env_or(api_key, "GEMINI_API_KEY").ok_or_else(|| {
                "missing Gemini API key (pass api_key or set GEMINI_API_KEY)".to_string()
            })?;
            Ok(match base_url.map(str::trim).filter(|s| !s.is_empty()) {
                Some(url) => ProviderConfig::Gemini {
                    base_url: url.to_string(),
                    api_key: key,
                },
                None => ProviderConfig::gemini(key),
            })
        }
        other => Err(format!(
            "unsupported provider `{other}` (use ollama, openai_compatible, openai, anthropic, gemini)"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn resolves_local_and_byok_provider_configs() {
        let ollama = resolve_provider_config("ollama", None, None).unwrap();
        assert_eq!(ollama, ProviderConfig::ollama_default());

        let llama = resolve_provider_config("llama.cpp", Some("http://127.0.0.1:9090/v1"), None)
            .unwrap();
        assert_eq!(
            llama,
            ProviderConfig::openai_compatible("http://127.0.0.1:9090/v1", None)
        );

        let openai = resolve_provider_config("openai", None, Some("sk-demo")).unwrap();
        assert_eq!(openai, ProviderConfig::openai("sk-demo"));
    }

    #[test]
    fn loads_portal_state_and_builds_router() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_portal_test_{nanos}"));
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("hello.rs"), "pub fn greet() {}\n").unwrap();

        let state = PortalState::load(root.clone()).expect("portal state loads");
        assert_eq!(state.index.read().unwrap().file_count(), 1);
        let _router = build_router(state);

        let _ = fs::remove_dir_all(&root);
    }
}
