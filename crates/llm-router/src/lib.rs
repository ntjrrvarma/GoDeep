//! Unified async streaming LLM router supporting local endpoints
//! (Ollama, llama.cpp / OpenAI-compatible) and BYOK cloud providers
//! (OpenAI, Anthropic, Gemini).

pub mod types;
pub mod wire;

use std::pin::Pin;
use std::time::Duration;

use async_stream::try_stream;
use futures_core::Stream;
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

pub use types::{
    ChatRequest, LlmError, Message, ProviderConfig, ProviderKind, Role, StreamChunk, TokenUsage,
};
pub use wire::{
    build_request, parse_gemini_models, parse_ollama_tags, parse_openai_models, parse_stream_line,
    LineFramer, PreparedRequest,
};

/// Boxed async stream of incremental LLM token chunks.
pub type ChunkStream = Pin<Box<dyn Stream<Item = Result<StreamChunk, LlmError>> + Send>>;

/// Scan Ollama's local `manifests` directory on disk so installed local models
/// are still discovered even when the Ollama daemon (`127.0.0.1:11434`) is stopped.
pub fn discover_local_ollama_models_on_disk() -> Vec<String> {
    let base = std::env::var_os("OLLAMA_MODELS")
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(|h| std::path::PathBuf::from(h).join(".ollama").join("models"))
        });
    let Some(models_root) = base else {
        return Vec::new();
    };
    discover_ollama_models_in_dir(&models_root.join("manifests"))
}

fn discover_ollama_models_in_dir(manifests_dir: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(registries) = std::fs::read_dir(manifests_dir) else {
        return found;
    };
    for reg_entry in registries.flatten() {
        if !reg_entry.path().is_dir() {
            continue;
        }
        let Ok(namespaces) = std::fs::read_dir(reg_entry.path()) else {
            continue;
        };
        for ns_entry in namespaces.flatten() {
            if !ns_entry.path().is_dir() {
                continue;
            }
            let ns_name = ns_entry.file_name().to_string_lossy().to_string();
            let Ok(repos) = std::fs::read_dir(ns_entry.path()) else {
                continue;
            };
            for repo_entry in repos.flatten() {
                if !repo_entry.path().is_dir() {
                    continue;
                }
                let repo_name = repo_entry.file_name().to_string_lossy().to_string();
                let Ok(tags) = std::fs::read_dir(repo_entry.path()) else {
                    continue;
                };
                for tag_entry in tags.flatten() {
                    if !tag_entry.path().is_file() {
                        continue;
                    }
                    let tag = tag_entry.file_name().to_string_lossy().to_string();
                    let full = if ns_name == "library" {
                        format!("{repo_name}:{tag}")
                    } else {
                        format!("{ns_name}/{repo_name}:{tag}")
                    };
                    if !found.contains(&full) {
                        found.push(full);
                    }
                }
            }
        }
    }
    found.sort();
    found
}

/// Infer the likely cloud LLM provider from a pasted BYOK API key prefix.
pub fn detect_provider_from_api_key(key: &str) -> Option<&'static str> {
    let k = key.trim();
    if k.len() < 20 {
        return None;
    }
    if k.starts_with("AIza") {
        Some("gemini")
    } else if k.starts_with("sk-ant-") {
        Some("anthropic")
    } else if k.starts_with("sk-") {
        Some("openai")
    } else {
        None
    }
}

/// Async streaming client for local and BYOK LLM providers.
#[derive(Debug, Clone)]
pub struct LlmRouter {
    client: reqwest::Client,
    config: ProviderConfig,
}

impl LlmRouter {
    pub fn new(config: ProviderConfig) -> Result<Self, LlmError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .build()?;
        Ok(Self { client, config })
    }

    /// Connect to a local Ollama server at `http://127.0.0.1:11434`.
    pub fn local_ollama() -> Result<Self, LlmError> {
        Self::new(ProviderConfig::ollama_default())
    }

    /// Build a BYOK OpenAI router from `OPENAI_API_KEY`.
    pub fn from_env_openai() -> Result<Self, LlmError> {
        let key = std::env::var("OPENAI_API_KEY")
            .map_err(|_| LlmError::MissingApiKey("OpenAI (OPENAI_API_KEY)"))?;
        Self::new(ProviderConfig::openai(key))
    }

    /// Build a BYOK Anthropic router from `ANTHROPIC_API_KEY`.
    pub fn from_env_anthropic() -> Result<Self, LlmError> {
        let key = std::env::var("ANTHROPIC_API_KEY")
            .map_err(|_| LlmError::MissingApiKey("Anthropic (ANTHROPIC_API_KEY)"))?;
        Self::new(ProviderConfig::anthropic(key))
    }

    /// Build a BYOK Gemini router from `GEMINI_API_KEY`.
    pub fn from_env_gemini() -> Result<Self, LlmError> {
        let key = std::env::var("GEMINI_API_KEY")
            .map_err(|_| LlmError::MissingApiKey("Gemini (GEMINI_API_KEY)"))?;
        Self::new(ProviderConfig::gemini(key))
    }

    pub fn provider_kind(&self) -> ProviderKind {
        self.config.kind()
    }

    /// Query a local Ollama server's `/api/tags` endpoint to list installed models.
    pub async fn list_ollama_models(base_url: &str) -> Result<Vec<String>, LlmError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build()?;
        let url = format!("{}/api/tags", base_url.trim_end_matches('/'));
        let resp = client.get(&url).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(LlmError::ApiStatus {
                status: status.as_u16(),
                body,
            });
        }
        let body = resp.text().await?;
        wire::parse_ollama_tags(&body)
    }

    /// Ask a local Ollama server to immediately unload `model` from RAM/VRAM (`keep_alive: 0`).
    pub async fn unload_ollama_model(base_url: &str, model: &str) -> Result<(), LlmError> {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let url = format!("{}/api/generate", base_url.trim_end_matches('/'));
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(1))
            .timeout(Duration::from_secs(2))
            .build()?;
        let body = serde_json::json!({
            "model": trimmed,
            "keep_alive": 0
        });
        let resp = client.post(&url).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(LlmError::ApiStatus {
                status: status.as_u16(),
                body: text,
            });
        }
        Ok(())
    }

    /// Fetch available models from the currently configured provider using its API key/base URL.
    pub async fn list_models(&self) -> Result<Vec<String>, LlmError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(10))
            .build()?;

        match &self.config {
            ProviderConfig::Ollama { base_url } => Self::list_ollama_models(base_url).await,
            ProviderConfig::OpenAiCompatible { base_url, api_key } => {
                let url = format!("{}/models", base_url.trim_end_matches('/'));
                let mut req = client.get(&url);
                if let Some(key) = api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                    req = req.bearer_auth(key);
                }
                let resp = req.send().await?;
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    return Err(LlmError::ApiStatus {
                        status: status.as_u16(),
                        body,
                    });
                }
                wire::parse_openai_models(&body)
            }
            ProviderConfig::OpenAi { base_url, api_key } => {
                if api_key.trim().is_empty() {
                    return Err(LlmError::MissingApiKey("OpenAI"));
                }
                let url = format!("{}/models", base_url.trim_end_matches('/'));
                let resp = client.get(&url).bearer_auth(api_key).send().await?;
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    return Err(LlmError::ApiStatus {
                        status: status.as_u16(),
                        body,
                    });
                }
                wire::parse_openai_models(&body)
            }
            ProviderConfig::Anthropic { base_url, api_key } => {
                if api_key.trim().is_empty() {
                    return Err(LlmError::MissingApiKey("Anthropic"));
                }
                let url = format!("{}/models", base_url.trim_end_matches('/'));
                let resp = client
                    .get(&url)
                    .header("x-api-key", api_key)
                    .header("anthropic-version", "2023-06-01")
                    .send()
                    .await?;
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    return Err(LlmError::ApiStatus {
                        status: status.as_u16(),
                        body,
                    });
                }
                wire::parse_openai_models(&body)
            }
            ProviderConfig::Gemini { base_url, api_key } => {
                if api_key.trim().is_empty() {
                    return Err(LlmError::MissingApiKey("Gemini"));
                }
                let url = format!("{}/models", base_url.trim_end_matches('/'));
                let resp = client
                    .get(&url)
                    .header("x-goog-api-key", api_key)
                    .send()
                    .await?;
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                if !status.is_success() {
                    return Err(LlmError::ApiStatus {
                        status: status.as_u16(),
                        body,
                    });
                }
                wire::parse_gemini_models(&body)
            }
        }
    }

    /// Initiate a streaming chat completion request.
    pub async fn stream_chat(&self, request: ChatRequest) -> Result<ChunkStream, LlmError> {
        let prepared = wire::build_request(&self.config, &request)?;
        let kind = self.config.kind();

        let mut headers = HeaderMap::new();
        for (k, v) in prepared.headers {
            let name = HeaderName::from_bytes(k.as_bytes())
                .map_err(|e| LlmError::InvalidConfig(format!("invalid header name {k}: {e}")))?;
            let value = HeaderValue::from_str(&v)
                .map_err(|e| LlmError::InvalidConfig(format!("invalid header value: {e}")))?;
            headers.insert(name, value);
        }

        let response = self
            .client
            .post(&prepared.url)
            .headers(headers)
            .json(&prepared.body)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(LlmError::ApiStatus {
                status: status.as_u16(),
                body,
            });
        }

        let mut byte_stream = response.bytes_stream();
        let stream = try_stream! {
            let mut framer = wire::LineFramer::default();

            while let Some(next_bytes) = byte_stream.next().await {
                let bytes = next_bytes?;
                for line in framer.push_bytes(&bytes) {
                    if let Some(chunk) = wire::parse_stream_line(kind, &line)? {
                        yield chunk;
                    }
                }
            }

            if let Some(trailing) = framer.finish() {
                if let Some(chunk) = wire::parse_stream_line(kind, &trailing)? {
                    yield chunk;
                }
            }
        };

        Ok(Box::pin(stream))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_provider_from_api_key_prefixes_and_scans_ollama_manifests() {
        assert_eq!(
            detect_provider_from_api_key("AIzaSyDemoKey1234567890abcdef"),
            Some("gemini")
        );
        assert_eq!(
            detect_provider_from_api_key("sk-ant-api03-1234567890abcdef"),
            Some("anthropic")
        );
        assert_eq!(
            detect_provider_from_api_key("sk-proj-1234567890abcdefghij"),
            Some("openai")
        );
        assert_eq!(detect_provider_from_api_key("short"), None);

        let root = std::env::temp_dir().join(format!("godeep_ollama_scan_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let manifest = root
            .join("registry.ollama.ai")
            .join("library")
            .join("qwen3.5");
        std::fs::create_dir_all(&manifest).unwrap();
        std::fs::write(manifest.join("4b"), "{}").unwrap();

        let models = discover_ollama_models_in_dir(&root);
        assert_eq!(models, vec!["qwen3.5:4b"]);
        let _ = std::fs::remove_dir_all(&root);
    }
}
