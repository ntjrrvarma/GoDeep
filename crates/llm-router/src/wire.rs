use serde_json::{json, Value};

use crate::types::{ChatRequest, LlmError, ProviderConfig, ProviderKind, Role, StreamChunk, TokenUsage};

/// Serialized HTTP request ready to be dispatched by `reqwest`.
#[derive(Debug, Clone, PartialEq)]
pub struct PreparedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Incremental UTF-8 line framer that safely handles chunk splits mid-line across TCP frames.
#[derive(Debug, Default)]
pub struct LineFramer {
    buffer: String,
}

impl LineFramer {
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(bytes);
        self.buffer.push_str(&text);

        let mut lines = Vec::new();
        while let Some(idx) = self.buffer.find('\n') {
            let line = self.buffer[..idx].trim_end_matches('\r').to_string();
            self.buffer.drain(..=idx);
            lines.push(line);
        }
        lines
    }

    pub fn finish(&mut self) -> Option<String> {
        let trailing = self.buffer.trim().to_string();
        self.buffer.clear();
        if trailing.is_empty() {
            None
        } else {
            Some(trailing)
        }
    }
}

/// Build the provider-specific URL, HTTP headers, and JSON body for a streaming chat call.
pub fn build_request(
    config: &ProviderConfig,
    request: &ChatRequest,
) -> Result<PreparedRequest, LlmError> {
    if request.model.trim().is_empty() {
        return Err(LlmError::InvalidConfig("model name cannot be empty".into()));
    }
    if request.messages.is_empty() {
        return Err(LlmError::InvalidConfig(
            "chat request must contain at least one message".into(),
        ));
    }

    match config {
        ProviderConfig::Ollama { base_url } => {
            let url = format!("{}/api/chat", base_url.trim_end_matches('/'));
            let mut options = serde_json::Map::new();
            if let Some(temp) = request.temperature {
                options.insert("temperature".into(), json!(temp));
            }
            if let Some(max_tokens) = request.max_tokens {
                options.insert("num_predict".into(), json!(max_tokens));
            }

            let mut body = json!({
                "model": request.model,
                "messages": request.messages,
                "stream": true,
            });
            if !options.is_empty() {
                body["options"] = Value::Object(options);
            }

            Ok(PreparedRequest {
                url,
                headers: vec![("content-type".into(), "application/json".into())],
                body,
            })
        }

        ProviderConfig::OpenAiCompatible { base_url, api_key } => {
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let mut headers = vec![("content-type".into(), "application/json".into())];
            if let Some(key) = api_key.as_deref().filter(|k| !k.trim().is_empty()) {
                headers.push(("authorization".into(), format!("Bearer {key}")));
            }
            Ok(PreparedRequest {
                url,
                headers,
                body: build_openai_body(request),
            })
        }

        ProviderConfig::OpenAi { base_url, api_key } => {
            if api_key.trim().is_empty() {
                return Err(LlmError::MissingApiKey("OpenAI"));
            }
            let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
            let headers = vec![
                ("content-type".into(), "application/json".into()),
                ("authorization".into(), format!("Bearer {api_key}")),
            ];
            Ok(PreparedRequest {
                url,
                headers,
                body: build_openai_body(request),
            })
        }

        ProviderConfig::Anthropic { base_url, api_key } => {
            if api_key.trim().is_empty() {
                return Err(LlmError::MissingApiKey("Anthropic"));
            }
            let url = format!("{}/messages", base_url.trim_end_matches('/'));

            let system_parts: Vec<&str> = request
                .messages
                .iter()
                .filter(|m| m.role == Role::System)
                .map(|m| m.content.as_str())
                .collect();

            let non_system: Vec<Value> = request
                .messages
                .iter()
                .filter(|m| m.role != Role::System)
                .map(|m| json!({ "role": m.role, "content": m.content }))
                .collect();

            let mut body = json!({
                "model": request.model,
                "max_tokens": request.max_tokens.unwrap_or(4096),
                "messages": non_system,
                "stream": true,
            });
            if !system_parts.is_empty() {
                body["system"] = json!(system_parts.join("\n\n"));
            }
            if let Some(temp) = request.temperature {
                body["temperature"] = json!(temp);
            }

            let headers = vec![
                ("content-type".into(), "application/json".into()),
                ("x-api-key".into(), api_key.clone()),
                ("anthropic-version".into(), "2023-06-01".into()),
            ];

            Ok(PreparedRequest { url, headers, body })
        }

        ProviderConfig::Gemini { base_url, api_key } => {
            if api_key.trim().is_empty() {
                return Err(LlmError::MissingApiKey("Gemini"));
            }
            let clean_model = request.model.trim().trim_start_matches("models/");
            let url = format!(
                "{}/models/{}:streamGenerateContent?alt=sse",
                base_url.trim_end_matches('/'),
                clean_model
            );

            let system_parts: Vec<&str> = request
                .messages
                .iter()
                .filter(|m| m.role == Role::System)
                .map(|m| m.content.as_str())
                .collect();

            let contents: Vec<Value> = request
                .messages
                .iter()
                .filter(|m| m.role != Role::System)
                .map(|m| {
                    let role = match m.role {
                        Role::Assistant => "model",
                        Role::User | Role::System => "user",
                    };
                    json!({
                        "role": role,
                        "parts": [{ "text": m.content }]
                    })
                })
                .collect();

            let mut body = json!({ "contents": contents });
            if !system_parts.is_empty() {
                body["systemInstruction"] = json!({
                    "parts": [{ "text": system_parts.join("\n\n") }]
                });
            }

            let mut gen_config = serde_json::Map::new();
            if let Some(temp) = request.temperature {
                gen_config.insert("temperature".into(), json!(temp));
            }
            if let Some(max_tokens) = request.max_tokens {
                gen_config.insert("maxOutputTokens".into(), json!(max_tokens));
            }
            if !gen_config.is_empty() {
                body["generationConfig"] = Value::Object(gen_config);
            }

            let headers = vec![
                ("content-type".into(), "application/json".into()),
                ("x-goog-api-key".into(), api_key.clone()),
            ];

            Ok(PreparedRequest { url, headers, body })
        }
    }
}

fn build_openai_body(request: &ChatRequest) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": request.messages,
        "stream": true,
    });
    if let Some(temp) = request.temperature {
        body["temperature"] = json!(temp);
    }
    if let Some(max_tokens) = request.max_tokens {
        body["max_tokens"] = json!(max_tokens);
    }
    body
}

/// Dispatch a single framed line to the appropriate provider parser.
pub fn parse_stream_line(
    kind: ProviderKind,
    line: &str,
) -> Result<Option<StreamChunk>, LlmError> {
    let line = line.trim_end_matches('\r');
    match kind {
        ProviderKind::Ollama => parse_ollama_line(line),
        ProviderKind::OpenAi | ProviderKind::OpenAiCompatible => match line.strip_prefix("data:") {
            Some(data) => parse_openai_sse_data(data),
            None => Ok(None),
        },
        ProviderKind::Anthropic => match line.strip_prefix("data:") {
            Some(data) => parse_anthropic_sse_data(data),
            None => Ok(None),
        },
        ProviderKind::Gemini => match line.strip_prefix("data:") {
            Some(data) => parse_gemini_sse_data(data),
            None => Ok(None),
        },
    }
}

/// Parse a single NDJSON line from Ollama `/api/chat`.
pub fn parse_ollama_line(line: &str) -> Result<Option<StreamChunk>, LlmError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|e| LlmError::Parse(format!("invalid Ollama NDJSON: {e}")))?;

    let delta = value
        .pointer("/message/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let done = value.get("done").and_then(Value::as_bool).unwrap_or(false);
    let finish_reason = if done {
        Some(
            value
                .get("done_reason")
                .and_then(Value::as_str)
                .unwrap_or("stop")
                .to_string(),
        )
    } else {
        None
    };

    let usage = if done {
        let prompt = value.get("prompt_eval_count").and_then(Value::as_u64);
        let completion = value.get("eval_count").and_then(Value::as_u64);
        match (prompt, completion) {
            (Some(p), Some(c)) => Some(TokenUsage {
                prompt_tokens: p,
                completion_tokens: c,
            }),
            _ => None,
        }
    } else {
        None
    };

    if delta.is_empty() && !done {
        return Ok(None);
    }

    Ok(Some(StreamChunk {
        delta,
        done,
        finish_reason,
        usage,
    }))
}

/// Parse an SSE `data:` payload from OpenAI / llama.cpp `/v1/chat/completions`.
pub fn parse_openai_sse_data(data: &str) -> Result<Option<StreamChunk>, LlmError> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed == "[DONE]" {
        return Ok(Some(StreamChunk {
            delta: String::new(),
            done: true,
            finish_reason: Some("stop".into()),
            usage: None,
        }));
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|e| LlmError::Parse(format!("invalid OpenAI SSE JSON: {e}")))?;

    let delta = value
        .pointer("/choices/0/delta/content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    let finish_reason = value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let done = finish_reason.is_some();

    let usage = value.get("usage").and_then(|u| {
        Some(TokenUsage {
            prompt_tokens: u.get("prompt_tokens")?.as_u64()?,
            completion_tokens: u.get("completion_tokens")?.as_u64()?,
        })
    });

    if delta.is_empty() && !done && usage.is_none() {
        return Ok(None);
    }

    Ok(Some(StreamChunk {
        delta,
        done,
        finish_reason,
        usage,
    }))
}

/// Parse an SSE `data:` payload from Anthropic `/v1/messages`.
pub fn parse_anthropic_sse_data(data: &str) -> Result<Option<StreamChunk>, LlmError> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|e| LlmError::Parse(format!("invalid Anthropic SSE JSON: {e}")))?;

    match value.get("type").and_then(Value::as_str) {
        Some("content_block_delta") => {
            let delta = value
                .pointer("/delta/text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if delta.is_empty() {
                return Ok(None);
            }
            Ok(Some(StreamChunk {
                delta,
                done: false,
                finish_reason: None,
                usage: None,
            }))
        }
        Some("message_delta") => {
            let finish_reason = value
                .pointer("/delta/stop_reason")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let completion_tokens = value.pointer("/usage/output_tokens").and_then(Value::as_u64);
            let usage = completion_tokens.map(|c| TokenUsage {
                prompt_tokens: 0,
                completion_tokens: c,
            });
            Ok(Some(StreamChunk {
                delta: String::new(),
                done: finish_reason.is_some(),
                finish_reason,
                usage,
            }))
        }
        Some("message_stop") => Ok(Some(StreamChunk {
            delta: String::new(),
            done: true,
            finish_reason: Some("end_turn".into()),
            usage: None,
        })),
        _ => Ok(None),
    }
}

/// Parse an SSE `data:` payload from Google Gemini `:streamGenerateContent?alt=sse`.
pub fn parse_gemini_sse_data(data: &str) -> Result<Option<StreamChunk>, LlmError> {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let value: Value = serde_json::from_str(trimmed)
        .map_err(|e| LlmError::Parse(format!("invalid Gemini SSE JSON: {e}")))?;

    let delta = value
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
        .map(|parts| {
            let mut out = String::new();
            for part in parts {
                if part.get("thought").and_then(Value::as_bool).unwrap_or(false) {
                    continue;
                }
                if let Some(t) = part.get("text").and_then(Value::as_str) {
                    out.push_str(t);
                }
            }
            out
        })
        .unwrap_or_default();

    let finish_reason = value
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    let done = finish_reason.is_some();

    let usage = value.get("usageMetadata").and_then(|u| {
        Some(TokenUsage {
            prompt_tokens: u.get("promptTokenCount")?.as_u64()?,
            completion_tokens: u.get("candidatesTokenCount")?.as_u64()?,
        })
    });

    if delta.is_empty() && !done && usage.is_none() {
        return Ok(None);
    }

    Ok(Some(StreamChunk {
        delta,
        done,
        finish_reason,
        usage,
    }))
}

/// Parse Ollama `/api/tags` JSON response into sorted local model names.
pub fn parse_ollama_tags(body: &str) -> Result<Vec<String>, LlmError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|e| LlmError::Parse(format!("invalid Ollama /api/tags JSON: {e}")))?;

    let mut models: Vec<String> = value
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("name").and_then(Value::as_str).map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();
    Ok(models)
}

/// Parse OpenAI / Anthropic / OpenAI-compatible `/v1/models` JSON response into sorted model IDs.
pub fn parse_openai_models(body: &str) -> Result<Vec<String>, LlmError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|e| LlmError::Parse(format!("invalid /models JSON: {e}")))?;

    let mut models: Vec<String> = value
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| m.get("id").and_then(Value::as_str).map(ToString::to_string))
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();
    Ok(models)
}

/// Parse Google Gemini `/v1beta/models` JSON response into sorted `generateContent`-capable IDs.
pub fn parse_gemini_models(body: &str) -> Result<Vec<String>, LlmError> {
    let value: Value = serde_json::from_str(body)
        .map_err(|e| LlmError::Parse(format!("invalid Gemini /models JSON: {e}")))?;

    let mut models: Vec<String> = value
        .get("models")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|m| {
                    m.get("supportedGenerationMethods")
                        .and_then(Value::as_array)
                        .is_none_or(|methods| {
                            methods
                                .iter()
                                .any(|v| v.as_str() == Some("generateContent"))
                        })
                })
                .filter_map(|m| {
                    m.get("name")
                        .and_then(Value::as_str)
                        .map(|n| n.trim_start_matches("models/").to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort();
    models.dedup();
    Ok(models)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Message;

    fn sample_request() -> ChatRequest {
        ChatRequest::new(
            "qwen2.5-coder:7b",
            vec![
                Message::system("You are a concise Rust assistant."),
                Message::user("Explain ownership in one sentence."),
            ],
        )
        .with_temperature(0.2)
        .with_max_tokens(256)
    }

    #[test]
    fn line_framer_reassembles_split_frames_and_crlf() {
        let mut framer = LineFramer::default();
        assert!(framer.push_bytes(b"data: {\"a\":").is_empty());
        let lines = framer.push_bytes(b"1}\r\ndata: {\"a\":2}\npartial");
        assert_eq!(lines, vec!["data: {\"a\":1}", "data: {\"a\":2}"]);
        assert_eq!(framer.finish().as_deref(), Some("partial"));
        assert_eq!(framer.finish(), None);
    }

    #[test]
    fn builds_ollama_and_llama_cpp_requests() {
        let ollama = ProviderConfig::ollama_default();
        let req = build_request(&ollama, &sample_request()).expect("ollama spec");
        assert_eq!(req.url, "http://127.0.0.1:11434/api/chat");
        assert_eq!(req.body["stream"], true);
        assert_eq!(req.body["options"]["num_predict"], 256);

        let llama = ProviderConfig::openai_compatible("http://127.0.0.1:8080/v1", None);
        let llama_req = build_request(&llama, &sample_request()).expect("llama spec");
        assert_eq!(llama_req.url, "http://127.0.0.1:8080/v1/chat/completions");
        assert!(llama_req.headers.iter().all(|(k, _)| k != "authorization"));
    }

    #[test]
    fn builds_byok_openai_anthropic_and_gemini_requests() {
        let openai = ProviderConfig::openai("sk-openai-test");
        let oa_req = build_request(&openai, &sample_request()).expect("openai spec");
        assert_eq!(oa_req.url, "https://api.openai.com/v1/chat/completions");
        assert!(oa_req
            .headers
            .iter()
            .any(|(k, v)| k == "authorization" && v == "Bearer sk-openai-test"));

        let anthropic = ProviderConfig::anthropic("sk-ant-test");
        let ant_req = build_request(&anthropic, &sample_request()).expect("anthropic spec");
        assert_eq!(ant_req.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(ant_req.body["system"], "You are a concise Rust assistant.");
        assert_eq!(ant_req.body["messages"].as_array().unwrap().len(), 1);
        assert!(ant_req
            .headers
            .iter()
            .any(|(k, v)| k == "anthropic-version" && v == "2023-06-01"));

        let gemini = ProviderConfig::gemini("gem-test-key");
        let gem_req = build_request(
            &gemini,
            &ChatRequest::new(
                "gemini-2.5-pro",
                vec![
                    Message::system("Be exact."),
                    Message::user("Hi"),
                    Message::assistant("Hello"),
                ],
            ),
        )
        .expect("gemini spec");
        assert_eq!(
            gem_req.url,
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-pro:streamGenerateContent?alt=sse"
        );
        assert_eq!(
            gem_req.body["systemInstruction"]["parts"][0]["text"],
            "Be exact."
        );
        assert_eq!(gem_req.body["contents"][1]["role"], "model");
    }

    #[test]
    fn rejects_empty_byok_api_key() {
        let err = build_request(&ProviderConfig::openai("  "), &sample_request()).unwrap_err();
        assert!(matches!(err, LlmError::MissingApiKey("OpenAI")));
    }

    #[test]
    fn parses_ollama_ndjson_stream() {
        let c1 = parse_stream_line(
            ProviderKind::Ollama,
            r#"{"model":"qwen","message":{"role":"assistant","content":"Rust "},"done":false}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c1.delta, "Rust ");
        assert!(!c1.done);

        let c2 = parse_stream_line(
            ProviderKind::Ollama,
            r#"{"model":"qwen","message":{"role":"assistant","content":""},"done":true,"done_reason":"stop","prompt_eval_count":12,"eval_count":34}"#,
        )
        .unwrap()
        .unwrap();
        assert!(c2.done);
        assert_eq!(c2.finish_reason.as_deref(), Some("stop"));
        assert_eq!(
            c2.usage,
            Some(TokenUsage {
                prompt_tokens: 12,
                completion_tokens: 34,
            })
        );
    }

    #[test]
    fn parses_openai_anthropic_and_gemini_sse_lines() {
        let oa = parse_stream_line(
            ProviderKind::OpenAi,
            r#"data: {"choices":[{"delta":{"content":"hello"},"finish_reason":null}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(oa.delta, "hello");
        assert!(!oa.done);

        let oa_done = parse_stream_line(ProviderKind::OpenAi, "data: [DONE]")
            .unwrap()
            .unwrap();
        assert!(oa_done.done);

        let ant = parse_stream_line(
            ProviderKind::Anthropic,
            r#"data: {"type":"content_block_delta","delta":{"type":"text_delta","text":"world"}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(ant.delta, "world");

        let gem = parse_stream_line(
            ProviderKind::Gemini,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":5}}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(gem.delta, "hi");
        assert!(gem.done);
        assert_eq!(
            gem.usage,
            Some(TokenUsage {
                prompt_tokens: 10,
                completion_tokens: 5,
            })
        );
    }

    #[test]
    fn parses_ollama_tags_response() {
        let body = r#"{"models":[{"name":"qwen2.5-coder:7b"},{"name":"llama3.2:3b"},{"name":"qwen2.5-coder:7b"}]}"#;
        let models = parse_ollama_tags(body).expect("valid tags");
        assert_eq!(models, vec!["llama3.2:3b", "qwen2.5-coder:7b"]);
    }

    #[test]
    fn parses_openai_and_gemini_model_lists_and_multipart_gemini_sse() {
        let openai_body = r#"{"data":[{"id":"gpt-4o"},{"id":"gpt-4o-mini"}]}"#;
        assert_eq!(
            parse_openai_models(openai_body).unwrap(),
            vec!["gpt-4o", "gpt-4o-mini"]
        );

        let gemini_body = r#"{"models":[
            {"name":"models/gemini-2.5-flash","supportedGenerationMethods":["generateContent"]},
            {"name":"models/embedding-001","supportedGenerationMethods":["embedContent"]},
            {"name":"models/gemini-2.5-pro","supportedGenerationMethods":["generateContent"]}
        ]}"#;
        assert_eq!(
            parse_gemini_models(gemini_body).unwrap(),
            vec!["gemini-2.5-flash", "gemini-2.5-pro"]
        );

        let multi = parse_stream_line(
            ProviderKind::Gemini,
            r#"data: {"candidates":[{"content":{"parts":[{"text":"hidden","thought":true},{"text":"hello "},{"text":"world"}]}}]}"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(multi.delta, "hello world");
    }
}
