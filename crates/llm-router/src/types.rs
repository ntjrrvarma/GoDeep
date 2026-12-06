use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Conversational role supported across all LLM backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// Single chat message in a prompt conversation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
}

impl Message {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: content.into(),
        }
    }
}

/// Provider-agnostic chat completion request.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub temperature: Option<f32>,
    pub max_tokens: Option<u32>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>, messages: Vec<Message>) -> Self {
        Self {
            model: model.into(),
            messages,
            temperature: None,
            max_tokens: None,
        }
    }

    pub fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = Some(temperature);
        self
    }

    pub fn with_max_tokens(mut self, max_tokens: u32) -> Self {
        self.max_tokens = Some(max_tokens);
        self
    }
}

/// Token accounting reported by providers at stream completion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Incremental text chunk emitted by a streaming LLM response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamChunk {
    pub delta: String,
    pub done: bool,
    pub finish_reason: Option<String>,
    pub usage: Option<TokenUsage>,
}

/// Wire protocol family for a configured LLM backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    Ollama,
    OpenAiCompatible,
    OpenAi,
    Anthropic,
    Gemini,
}

/// Connection configuration for local or BYOK LLM providers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderConfig {
    /// Local Ollama server (default `http://127.0.0.1:11434`).
    Ollama { base_url: String },
    /// Local llama.cpp, vLLM, or any OpenAI-compatible `/v1` endpoint.
    OpenAiCompatible {
        base_url: String,
        api_key: Option<String>,
    },
    /// OpenAI cloud API (BYOK).
    OpenAi { base_url: String, api_key: String },
    /// Anthropic Claude Messages API (BYOK).
    Anthropic { base_url: String, api_key: String },
    /// Google Gemini Generative Language API (BYOK).
    Gemini { base_url: String, api_key: String },
}

impl ProviderConfig {
    pub fn ollama(base_url: impl Into<String>) -> Self {
        Self::Ollama {
            base_url: base_url.into(),
        }
    }

    pub fn ollama_default() -> Self {
        Self::ollama("http://127.0.0.1:11434")
    }

    pub fn openai_compatible(base_url: impl Into<String>, api_key: Option<String>) -> Self {
        Self::OpenAiCompatible {
            base_url: base_url.into(),
            api_key,
        }
    }

    pub fn openai(api_key: impl Into<String>) -> Self {
        Self::OpenAi {
            base_url: "https://api.openai.com/v1".to_string(),
            api_key: api_key.into(),
        }
    }

    pub fn anthropic(api_key: impl Into<String>) -> Self {
        Self::Anthropic {
            base_url: "https://api.anthropic.com/v1".to_string(),
            api_key: api_key.into(),
        }
    }

    pub fn gemini(api_key: impl Into<String>) -> Self {
        Self::Gemini {
            base_url: "https://generativelanguage.googleapis.com/v1beta".to_string(),
            api_key: api_key.into(),
        }
    }

    pub fn kind(&self) -> ProviderKind {
        match self {
            Self::Ollama { .. } => ProviderKind::Ollama,
            Self::OpenAiCompatible { .. } => ProviderKind::OpenAiCompatible,
            Self::OpenAi { .. } => ProviderKind::OpenAi,
            Self::Anthropic { .. } => ProviderKind::Anthropic,
            Self::Gemini { .. } => ProviderKind::Gemini,
        }
    }
}

/// Errors returned by `LlmRouter` and wire protocol parsers.
#[derive(Debug, Error)]
pub enum LlmError {
    #[error("invalid provider configuration: {0}")]
    InvalidConfig(String),
    #[error("missing API key for provider {0}")]
    MissingApiKey(&'static str),
    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("provider returned HTTP {status}: {body}")]
    ApiStatus { status: u16, body: String },
    #[error("failed to parse provider stream payload: {0}")]
    Parse(String),
}
