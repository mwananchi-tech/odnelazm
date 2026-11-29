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

/// A model fails fast into the next one instead of hanging for the whole
/// request timeout: this caps how long a stalled generation (e.g. a
/// demand-queued free-tier pool) may sit without sending any bytes.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// How long a model that just failed is deprioritised before the chain tries
/// it again. The chain self-heals in both directions: a spiking model is
/// skipped, and a recovered model is preferred again once the window passes.
const MODEL_CHAIN_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// An ordered fallback chain of models, parsed from a comma-separated spec
/// such as `gemini-3.8-flash,gemini-3-flash-preview`.
///
/// The first model is the preference; the rest are fallbacks used when an
/// earlier model errors or stalls. A model that failed recently is moved to
/// the back of the attempt order for [`MODEL_CHAIN_COOLDOWN`] so one spiking
/// model cannot eat the read timeout on every call. If every model is in its
/// cooldown window they are still attempted in chain order — best effort
/// beats failing the item outright.
#[derive(Debug)]
struct ModelChain {
    models: Vec<String>,
    last_failures: Vec<Option<std::time::Instant>>,
}

impl ModelChain {
    fn new(spec: &str) -> Self {
        let mut models: Vec<String> = spec
            .split(',')
            .map(str::trim)
            .filter(|model| !model.is_empty())
            .map(str::to_owned)
            .collect();
        models.dedup();
        let last_failures = vec![None; models.len()];
        Self {
            models,
            last_failures,
        }
    }

    /// Attempt order for one call: models outside their cooldown window first
    /// (in chain order), then cooled-down models as a last resort.
    fn attempt_order(&self, now: std::time::Instant) -> Vec<usize> {
        let (fresh, cooling): (Vec<_>, Vec<_>) = (0..self.models.len()).partition(|&idx| {
            self.last_failures[idx]
                .is_none_or(|failed| now.duration_since(failed) >= MODEL_CHAIN_COOLDOWN)
        });
        [fresh, cooling].concat()
    }

    fn model(&self, idx: usize) -> &str {
        &self.models[idx]
    }

    fn record_failure(&mut self, idx: usize, now: std::time::Instant) {
        self.last_failures[idx] = Some(now);
    }

    fn record_success(&mut self, idx: usize) {
        self.last_failures[idx] = None;
    }
}

/// One provider endpoint with its own model fallback chain.
#[derive(Debug)]
struct EndpointChain {
    url: String,
    api_key: Option<String>,
    chain: ModelChain,
}

impl EndpointChain {
    fn new(base_url: &str, model: &str, api_key: Option<&str>) -> Self {
        Self {
            url: chat_completions_url(base_url),
            api_key: api_key.map(str::to_owned),
            chain: ModelChain::new(model),
        }
    }
}

/// Attempt plan across provider endpoints: each endpoint's cooldown-aware
/// model order, primary endpoint first. Every model of an earlier endpoint
/// outranks the next endpoint, so a fallback provider is only consulted
/// after the previous provider's whole chain — including cooled-down
/// retries — has failed: a last resort stays last.
fn attempt_plan(endpoints: &[EndpointChain], now: std::time::Instant) -> Vec<(usize, usize)> {
    endpoints
        .iter()
        .enumerate()
        .flat_map(|(endpoint_idx, endpoint)| {
            endpoint
                .chain
                .attempt_order(now)
                .into_iter()
                .map(move |model_idx| (endpoint_idx, model_idx))
        })
        .collect()
}

/// Summarizer that speaks the OpenAI-compatible chat-completions API.
///
/// Provider-agnostic: the base URL selects the provider, the model spec
/// selects the model (a comma-separated list gives an automatic fallback
/// order), and the API key is optional for local servers such as LM Studio.
/// An optional fallback provider — a different base URL with its own model
/// chain — is the last resort when the primary provider's whole chain fails.
/// When the `LLM_SESSION_ID` environment variable is set, its value is sent
/// as `x-opencode-session` — the OpenCode Go gateway requires this header and
/// other providers ignore it.
pub struct ChatCompletionsSummarizer {
    client: Client,
    endpoints: std::sync::Mutex<Vec<EndpointChain>>,
    session: Option<String>,
    temperature: Option<f32>,
    metrics: Option<std::sync::Arc<dyn MetricsSink>>,
}

impl ChatCompletionsSummarizer {
    pub fn new(base_url: &str, model: &str, temperature: f32, api_key: Option<&str>) -> Self {
        Self {
            client: Client::builder()
                .timeout(std::time::Duration::from_secs(600))
                .read_timeout(READ_TIMEOUT)
                .build()
                .expect("failed to build HTTP client"),
            endpoints: std::sync::Mutex::new(vec![EndpointChain::new(base_url, model, api_key)]),
            session: std::env::var("LLM_SESSION_ID").ok(),
            temperature: Some(temperature),
            metrics: None,
        }
    }

    /// Add a last-resort provider, tried only after the primary provider's
    /// whole model chain has failed. Use it for a paid or metered endpoint
    /// (e.g. an OpenCode Go key) that should stay untouched while free
    /// providers answer.
    pub fn with_fallback_provider(
        self,
        base_url: &str,
        model: &str,
        api_key: Option<&str>,
    ) -> Self {
        self.endpoints
            .lock()
            .expect("endpoint chains poisoned")
            .push(EndpointChain::new(base_url, model, api_key));
        self
    }

    pub fn with_metrics(mut self, sink: std::sync::Arc<dyn MetricsSink>) -> Self {
        self.metrics = Some(sink);
        self
    }

    fn emit_stats(&self, stats: &UsageStats, elapsed_secs: f64, model: &str) {
        let Some(metrics) = &self.metrics else { return };
        let labels: &[(&str, &str)] = &[("model", model)];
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

    async fn complete_with_model(
        &self,
        url: &str,
        api_key: Option<&str>,
        model: &str,
        prompt: &str,
    ) -> Result<String> {
        let body = ChatCompletionsRequest {
            model,
            messages: [Message {
                role: "user",
                content: prompt,
            }],
            temperature: self.temperature,
        };
        let mut request = self
            .client
            .post(url)
            .header(
                "User-Agent",
                "odnelazm-pipeline (https://github.com/mwananchi-tech/odnelazm)",
            )
            .json(&body);
        if let Some(key) = api_key {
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
                model,
            );
        }

        message_content(&response).map(str::to_owned)
    }

    /// Complete a prompt through the first model that answers, across every
    /// provider endpoint in order.
    ///
    /// Models that fail (network stall, rate limit, empty content) fall
    /// through to the next candidate — first within a provider's chain, then
    /// on to the fallback provider — and a failing model is deprioritised for
    /// the cooldown window so repeated calls skip it quickly. When everything
    /// fails, the first error is returned — the primary model's failure is
    /// the most representative diagnosis.
    pub async fn complete(&self, prompt: &str) -> Result<String> {
        let plan = attempt_plan(
            &self.endpoints.lock().expect("endpoint chains poisoned"),
            Instant::now(),
        );
        let mut first_error = None;
        for (endpoint_idx, model_idx) in plan {
            let (url, api_key, model) = {
                let endpoints = self.endpoints.lock().expect("endpoint chains poisoned");
                let endpoint = &endpoints[endpoint_idx];
                (
                    endpoint.url.clone(),
                    endpoint.api_key.clone(),
                    endpoint.chain.model(model_idx).to_owned(),
                )
            };
            match self
                .complete_with_model(&url, api_key.as_deref(), &model, prompt)
                .await
            {
                Ok(content) => {
                    self.endpoints.lock().expect("endpoint chains poisoned")[endpoint_idx]
                        .chain
                        .record_success(model_idx);
                    return Ok(content);
                }
                Err(error) => {
                    if let Some(metrics) = &self.metrics {
                        metrics.counter("llm_model_fallbacks", 1, &[("model", &model)]);
                    }
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                    self.endpoints.lock().expect("endpoint chains poisoned")[endpoint_idx]
                        .chain
                        .record_failure(model_idx, Instant::now());
                }
            }
        }
        Err(first_error.unwrap_or_else(|| IngestError::Embed("no models configured".into())))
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

    #[test]
    fn model_chain_parses_trims_and_dedupes() {
        let chain = ModelChain::new(
            " gemini-3.8-flash , gemini-3-flash-preview ,, gemini-3-flash-preview ,",
        );
        assert_eq!(chain.models, ["gemini-3.8-flash", "gemini-3-flash-preview"]);

        let single = ModelChain::new("google/gemma-4-e4b");
        assert_eq!(single.models, ["google/gemma-4-e4b"]);

        assert_eq!(ModelChain::new(" ,, ").models, Vec::<String>::new());
    }

    #[test]
    fn attempt_plan_spans_providers_with_primary_first() {
        let t0 = Instant::now();
        let primary = EndpointChain::new("https://primary.example/v1", "p1,p2", None);
        let fallback = EndpointChain::new("https://fallback.example/v1", "f1", None);
        let mut endpoints = vec![primary, fallback];

        // Fresh: the primary provider's models first, then the fallback
        // provider's.
        assert_eq!(attempt_plan(&endpoints, t0), vec![(0, 0), (0, 1), (1, 0)]);

        // The primary's first model fails: its healthy second model comes
        // next, and the cooled-down retry still outranks the fallback
        // provider — a last resort stays last.
        endpoints[0].chain.record_failure(0, t0);
        assert_eq!(attempt_plan(&endpoints, t0), vec![(0, 1), (0, 0), (1, 0)]);

        // After the cooldown the primary's preference is restored.
        assert_eq!(
            attempt_plan(&endpoints, t0 + MODEL_CHAIN_COOLDOWN),
            vec![(0, 0), (0, 1), (1, 0)]
        );
    }

    #[test]
    fn model_chain_deprioritises_and_recovers_failed_models() {
        let mut chain = ModelChain::new("primary,fallback");
        let t0 = Instant::now();

        // Fresh chain: preference order.
        assert_eq!(chain.attempt_order(t0), vec![0, 1]);

        // The primary fails: it moves to the back for the cooldown window.
        chain.record_failure(0, t0);
        assert_eq!(chain.attempt_order(t0), vec![1, 0]);

        // After the cooldown window the primary is preferred again —
        // the chain self-heals back to the configured preference.
        assert_eq!(chain.attempt_order(t0 + MODEL_CHAIN_COOLDOWN), vec![0, 1]);

        // A success clears the cooldown immediately: the model that just
        // worked becomes the immediate preference, ahead of the cooling one.
        chain.record_failure(1, t0);
        chain.record_success(1);
        assert_eq!(chain.attempt_order(t0), vec![1, 0]);

        // All models cooling down: still attempted (best effort), primary first.
        chain.record_failure(0, t0);
        chain.record_failure(1, t0);
        assert_eq!(chain.attempt_order(t0), vec![0, 1]);
        assert_eq!(chain.model(1), "fallback");
    }

    // ── Wire-level fallback test ─────────────────────────────────────────
    //
    // A minimal offline chat-completions server: the first request it ever
    // receives fails with a 500; every later request succeeds with content
    // naming the model that was asked for. That pins both halves of the
    // chaining behaviour — the fall-through on a real HTTP failure, and the
    // cooldown keeping the failed model out of the next call's path.

    #[derive(Default)]
    struct RecordingSink {
        counters: std::sync::Mutex<Vec<(String, u64, String)>>,
    }

    #[async_trait]
    impl MetricsSink for RecordingSink {
        fn counter(&self, name: &str, value: u64, labels: &[(&str, &str)]) {
            let model = labels
                .iter()
                .find(|(key, _)| *key == "model")
                .map(|(_, value)| (*value).to_owned())
                .unwrap_or_default();
            self.counters
                .lock()
                .unwrap()
                .push((name.to_owned(), value, model));
        }

        fn gauge(&self, _: &str, _: f64, _: &[(&str, &str)]) {}

        async fn flush(&self) {}
    }

    async fn read_request_body(socket: &mut tokio::net::TcpStream) -> Option<String> {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end = loop {
            let n = socket.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            raw.extend_from_slice(&chunk[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&raw[..header_end]).to_ascii_lowercase();
        let content_length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(0);
        while raw.len() < header_end + content_length {
            let n = socket.read(&mut chunk).await.ok()?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&chunk[..n]);
        }
        Some(String::from_utf8_lossy(&raw[header_end..]).into_owned())
    }

    fn requested_model(body: &str) -> String {
        let key = "\"model\":\"";
        let start = body.find(key).expect("model in request body") + key.len();
        let end = start + body[start..].find('"').expect("closing quote");
        body[start..end].to_owned()
    }

    async fn spawn_mock_chat_server() -> std::net::SocketAddr {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let first_request = std::sync::Arc::new(AtomicBool::new(true));
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let first_request = first_request.clone();
                tokio::spawn(async move {
                    while let Some(body) = read_request_body(&mut socket).await {
                        let is_first = first_request.swap(false, Ordering::SeqCst);
                        let (status, body_out) = if is_first {
                            (
                                "500 Internal Server Error",
                                r#"{"error":{"message":"boom"}}"#.to_owned(),
                            )
                        } else {
                            (
                                "200 OK",
                                format!(
                                    r#"{{"choices":[{{"message":{{"content":"answered by {}"}}}}],"usage":{{"prompt_tokens":10,"completion_tokens":5}}}}"#,
                                    requested_model(&body)
                                ),
                            )
                        };
                        let response = format!(
                            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{body_out}",
                            body_out.len()
                        );
                        let _ = socket.write_all(response.as_bytes()).await;
                    }
                });
            }
        });
        addr
    }

    #[tokio::test]
    async fn a_failing_model_falls_through_and_is_cooldown_skipped() {
        let addr = spawn_mock_chat_server().await;
        let sink = std::sync::Arc::new(RecordingSink::default());
        let summarizer =
            ChatCompletionsSummarizer::new(&format!("http://{addr}"), "broken,healthy", 0.3, None)
                .with_metrics(sink.clone());

        // Call 1: "broken" gets a 500 and falls through to "healthy".
        assert_eq!(
            summarizer.complete("prompt").await.unwrap(),
            "answered by healthy"
        );

        // The failure was recorded against the model that failed.
        {
            let counters = sink.counters.lock().unwrap();
            assert!(
                counters
                    .iter()
                    .any(|(name, _, model)| name == "llm_model_fallbacks" && *model == "broken"),
                "expected an llm_model_fallbacks counter for the broken model, got {counters:?}"
            );
        }

        // Call 2: "broken" is inside its cooldown window, so the attempt
        // order puts "healthy" first — the mock labels the answer with the
        // model that asked, so a broken cooldown would read "answered by
        // broken" here.
        assert_eq!(
            summarizer.complete("prompt").await.unwrap(),
            "answered by healthy"
        );
    }
}
