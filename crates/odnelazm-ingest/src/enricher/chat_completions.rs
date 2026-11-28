use std::time::Instant;

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::metrics::MetricsSink;
use crate::summarize::Summarizer;
use crate::{IngestError, Result};

/// Build the chat-completions endpoint URL from a provider base URL.
///
/// - a URL that already targets `chat/completions` is used as-is;
/// - a URL ending in `/v1` gets `/chat/completions` appended;
/// - anything else gets `/v1/chat/completions` appended.
///
/// This works unchanged for every OpenAI-compatible provider:
/// LM Studio (`http://127.0.0.1:1234`), OpenRouter
/// (`https://openrouter.ai/api/v1`), OpenAI (`https://api.openai.com/v1`),
/// Groq (`https://api.groq.com/openai/v1`), and the OpenCode Go gateway
/// (`https://opencode.ai/inference/go/openai/v1`).
pub fn chat_completions_url(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        return base.to_owned();
    }
    if base.ends_with("/v1") {
        return format!("{base}/chat/completions");
    }
    format!("{base}/v1/chat/completions")
}

#[derive(Serialize)]
struct ChatCompletionsRequest<'a> {
    model: &'a str,
    messages: [Message<'a>; 1],
    temperature: Option<f32>,
}

#[derive(Serialize)]
struct Message<'a> {
    role: &'a str,
    content: &'a str,
}

#[derive(Deserialize)]
struct ChatCompletionsResponse {
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
}

#[derive(Deserialize)]
struct Choice {
    message: ResponseMessage,
}

#[derive(Deserialize)]
struct ResponseMessage {
    #[serde(default)]
    content: Option<String>,
}

#[derive(Deserialize)]
struct Usage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionTokensDetails>,
}

#[derive(Deserialize)]
struct CompletionTokensDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

/// Return the first choice's message content, or an error when the provider
/// returned no usable output (empty choices or empty content — some reasoning
/// models answer in a separate reasoning field, which must not be used as a
/// summary).
fn message_content(response: &ChatCompletionsResponse) -> Result<&str> {
    let content = response
        .choices
        .first()
        .and_then(|choice| choice.message.content.as_deref())
        .map(str::trim)
        .filter(|content| !content.is_empty())
        .ok_or_else(|| IngestError::Embed("LLM returned no message output".into()))?;
    Ok(content)
}

/// Token accounting reported by the provider, if any.
#[derive(Debug, Default, PartialEq, Eq)]
struct UsageStats {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
}

impl UsageStats {
    fn from_usage(usage: &Usage) -> Self {
        Self {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
            reasoning_tokens: usage
                .completion_tokens_details
                .as_ref()
                .and_then(|details| details.reasoning_tokens),
        }
    }
}

/// Summarizer that speaks the OpenAI-compatible chat-completions API.
///
/// Provider-agnostic: the base URL selects the provider, the model string
/// selects the model, and the API key is optional for local servers such as
/// LM Studio. When the `LLM_SESSION_ID` environment variable is set, its
/// value is sent as `x-opencode-session` — the OpenCode Go gateway requires
/// this header and other providers ignore it.
pub struct ChatCompletionsSummarizer {
    client: Client,
    url: String,
    model: String,
    api_key: Option<String>,
    session: Option<String>,
    temperature: Option<f32>,
    metrics: Option<std::sync::Arc<dyn MetricsSink>>,
}

impl ChatCompletionsSummarizer {
    pub fn new(base_url: &str, model: &str, temperature: f32, api_key: Option<&str>) -> Self {
        Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(600))
                .build()
                .expect("failed to build HTTP client"),
            url: chat_completions_url(base_url),
            model: model.to_string(),
            api_key: api_key.map(str::to_owned),
            session: std::env::var("LLM_SESSION_ID").ok(),
            temperature: Some(temperature),
            metrics: None,
        }
    }

    pub fn with_metrics(mut self, sink: std::sync::Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    fn emit_stats(&self, stats: &UsageStats, elapsed_secs: f64) {
        let Some(metrics) = &self.metrics else { return };
        let labels: &[(&str, &str)] = &[("model", &self.model)];
        if let Some(v) = stats.input_tokens {
            metrics.counter("llm_input_tokens", v, labels);
        }
        if let Some(v) = stats.output_tokens {
            metrics.counter("llm_output_tokens", v, labels);
        }
        if let Some(v) = stats.reasoning_tokens {
            metrics.counter("llm_reasoning_tokens", v, labels);
        }
        if let Some(v) = stats.output_tokens
            && elapsed_secs > 0.0
        {
            metrics.gauge("llm_tokens_per_second", v as f64 / elapsed_secs, labels);
        }
    }

    pub async fn complete(&self, prompt: &str) -> Result<String> {
        let body = ChatCompletionsRequest {
            model: &self.model,
            messages: [Message {
                role: "user",
                content: prompt,
            }],
            temperature: self.temperature,
        };
        let mut request = self
            .client
            .post(&self.url)
            .header(
                "User-Agent",
                "odnelazm-pipeline (https://github.com/mwananchi-tech/odnelazm)",
            )
            .json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        if let Some(session) = &self.session {
            request = request.header("x-opencode-session", session);
        }

        let started = Instant::now();
        let response = request
            .send()
            .await
            .map_err(|e| IngestError::Embed(e.to_string()))?
            .error_for_status()
            .map_err(|e| IngestError::Embed(e.to_string()))?
            .json::<ChatCompletionsResponse>()
            .await
            .map_err(|e| IngestError::Embed(e.to_string()))?;

        if let Some(usage) = &response.usage {
            self.emit_stats(
                &UsageStats::from_usage(usage),
                started.elapsed().as_secs_f64(),
            );
        }

        message_content(&response).map(str::to_owned)
    }
}

#[async_trait]
impl Summarizer for ChatCompletionsSummarizer {
    async fn summarize(&self, prompt: &str) -> Result<String> {
        self.complete(prompt).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_url_supports_every_provider_shape() {
        // Bare local server (LM Studio, Ollama).
        assert_eq!(
            chat_completions_url("http://127.0.0.1:1234"),
            "http://127.0.0.1:1234/v1/chat/completions"
        );
        // Routers and direct providers that already expose /v1.
        assert_eq!(
            chat_completions_url("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api/v1/chat/completions"
        );
        assert_eq!(
            chat_completions_url("https://api.groq.com/openai/v1"),
            "https://api.groq.com/openai/v1/chat/completions"
        );
        // Gateways with a nonstandard prefix: pass the full /v1 base.
        assert_eq!(
            chat_completions_url("https://opencode.ai/inference/go/openai/v1"),
            "https://opencode.ai/inference/go/openai/v1/chat/completions"
        );
        // A complete endpoint is used as-is; trailing slashes are trimmed.
        assert_eq!(
            chat_completions_url("https://example.com/v1/chat/completions/"),
            "https://example.com/v1/chat/completions"
        );
    }

    #[test]
    fn message_content_requires_a_non_empty_choice() {
        let response: ChatCompletionsResponse =
            serde_json::from_str(r#"{"choices":[{"message":{"content":"  A summary.  "}}]}"#)
                .unwrap();
        assert_eq!(message_content(&response).unwrap(), "A summary.");

        let empty_choices: ChatCompletionsResponse =
            serde_json::from_str(r#"{"choices":[]}"#).unwrap();
        assert!(message_content(&empty_choices).is_err());

        let empty_content: ChatCompletionsResponse =
            serde_json::from_str(r#"{"choices":[{"message":{"content":"   "}}]}"#).unwrap();
        assert!(message_content(&empty_content).is_err());
    }

    #[test]
    fn usage_stats_map_provider_fields() {
        let usage: Usage = serde_json::from_str(
            r#"{
                "prompt_tokens": 1200,
                "completion_tokens": 80,
                "completion_tokens_details": {"reasoning_tokens": 40}
            }"#,
        )
        .unwrap();
        assert_eq!(
            UsageStats::from_usage(&usage),
            UsageStats {
                input_tokens: Some(1200),
                output_tokens: Some(80),
                reasoning_tokens: Some(40),
            }
        );

        let minimal: Usage = serde_json::from_str(r#"{"prompt_tokens": 5}"#).unwrap();
        assert_eq!(
            UsageStats::from_usage(&minimal),
            UsageStats {
                input_tokens: Some(5),
                output_tokens: None,
                reasoning_tokens: None,
            }
        );
    }
}
