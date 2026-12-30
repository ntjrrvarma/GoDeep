//! Non-secret workspace configuration (`<workspace>/.godeep/config.json`)
//! and LLM provider resolution shared by the native GPU desktop app and CLI.

use std::fs;
use std::path::{Path, PathBuf};

use godeep_llm_router::ProviderConfig;
use serde::{Deserialize, Serialize};

use crate::platform;

/// Workspace UI & provider defaults (API keys are never written to disk).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceConfig {
    #[serde(default = "default_provider")]
    pub provider: String,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub allow_check_commands: bool,
    #[serde(default = "default_theme")]
    pub theme: String,
    #[serde(default)]
    pub show_enterprise_features: bool,
    #[serde(default)]
    pub public_apis_enabled: bool,
    #[serde(default)]
    pub recent_workspaces: Vec<String>,
    #[serde(default)]
    pub open_tabs: Vec<String>,
}

fn default_theme() -> String {
    "system".to_string()
}

fn default_provider() -> String {
    "ollama".to_string()
}

fn default_model() -> String {
    "qwen2.5-coder:7b".to_string()
}

impl Default for WorkspaceConfig {
    fn default() -> Self {
        Self {
            provider: default_provider(),
            model: default_model(),
            base_url: String::new(),
            allow_check_commands: false,
            theme: default_theme(),
            show_enterprise_features: false,
            public_apis_enabled: false,
            recent_workspaces: Vec::new(),
            open_tabs: Vec::new(),
        }
    }
}

impl WorkspaceConfig {
    pub fn config_path(workspace_root: &Path) -> PathBuf {
        platform::workspace_state_dir(workspace_root).join("config.json")
    }

    pub fn load(workspace_root: &Path) -> Self {
        let path = Self::config_path(workspace_root);
        fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, workspace_root: &Path) -> Result<(), String> {
        let path = Self::config_path(workspace_root);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create .godeep dir: {e}"))?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize config: {e}"))?;
        fs::write(&path, json).map_err(|e| format!("failed to write config: {e}"))
    }
}

/// Build a [`ProviderConfig`] from GUI/CLI provider parameters with env-var fallbacks.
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
            let key = env_or(api_key, "OPENAI_API_KEY").ok_or_else(|| {
                "missing OpenAI API key (enter key in app or set OPENAI_API_KEY)".to_string()
            })?;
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
                "missing Anthropic API key (enter key in app or set ANTHROPIC_API_KEY)".to_string()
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
                "missing Gemini API key (enter key in app or set GEMINI_API_KEY)".to_string()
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
    fn round_trips_workspace_config_in_godeep_dir() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("godeep_cfg_test_{nanos}"));
        fs::create_dir_all(&root).unwrap();

        let initial = WorkspaceConfig::load(&root);
        assert_eq!(initial.provider, "ollama");
        assert_eq!(initial.model, "qwen2.5-coder:7b");

        let custom = WorkspaceConfig {
            provider: "anthropic".into(),
            model: "claude-sonnet-4-5".into(),
            base_url: String::new(),
            allow_check_commands: true,
            open_tabs: vec!["Cargo.toml".into()],
            ..WorkspaceConfig::default()
        };
        custom.save(&root).expect("config saves");

        let reloaded = WorkspaceConfig::load(&root);
        assert_eq!(reloaded, custom);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn resolves_local_and_byok_provider_configs() {
        let ollama = resolve_provider_config("ollama", None, None).unwrap();
        assert_eq!(ollama, ProviderConfig::ollama_default());

        let openai = resolve_provider_config("openai", None, Some("sk-demo")).unwrap();
        assert_eq!(openai, ProviderConfig::openai("sk-demo"));
    }
}
