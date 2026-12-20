//! The LLM router: advisory-only trade context from Ollama or an
//! OpenAI-compatible endpoint.
//!
//! Properties that make the output safe to feed the arbiter:
//!
//! - **Advisory only** — the result is an `LlmAdvisory`; it can never create
//!   an `OrderRequest` or override a risk veto.
//! - **Schema validated** — the provider's text is parsed as JSON and checked
//!   against [`LlmAdvisory`]'s shape; anything malformed is rejected, never
//!   interpreted loosely.
//! - **Budgeted** — a per-call latency budget and a process-wide call budget
//!   bound cost and tail latency. Requests that would exceed the budget do
//!   not reach the provider.
//! - **Circuit-broken** — consecutive failures trip the breaker; calls fail
//!   fast until the cooldown passes, then one probe closes it again.
//! - **Context-injected** — the prompt carries recent trade memory (recent
//!   signals, risk verdicts, and fills) assembled from the audit store, so the
//!   advice is grounded in what the system actually did.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use domain::{LlmAdvisory, OrderSide, SignalKind, Tick};
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Failure of an advisory request.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum RouterError {
    #[error("llm routing is disabled")]
    Disabled,
    #[error("llm call budget exhausted ({used} of {budget})")]
    BudgetExhausted { used: u64, budget: u64 },
    #[error("llm circuit breaker is open")]
    CircuitOpen,
    #[error("llm request timed out after {0} ms")]
    Timeout(u64),
    #[error("llm provider failed: {0}")]
    Provider(String),
    #[error("llm returned an invalid advisory: {0}")]
    InvalidOutput(String),
}

/// Budgets applied to advisory calls.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RouterBudget {
    /// Maximum wall-clock time for one provider call.
    pub timeout: Duration,
    /// Maximum provider calls for the process lifetime; `None` means
    /// unlimited.
    pub max_calls: Option<u64>,
    /// Consecutive failures that open the circuit breaker.
    pub failure_threshold: u32,
    /// How long the breaker stays open before a probe is allowed.
    pub cooldown: Duration,
}

impl Default for RouterBudget {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(10),
            max_calls: Some(1_000),
            failure_threshold: 3,
            cooldown: Duration::from_secs(30),
        }
    }
}

/// One recent fact injected into the prompt as trade memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TradeMemoryEntry {
    pub ts: i64,
    pub kind: String,
    pub summary: String,
}

/// Recent trade memory for one symbol.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TradeMemory {
    pub symbol: String,
    pub entries: Vec<TradeMemoryEntry>,
}

impl TradeMemory {
    /// Trims the memory to the most recent `max_entries` entries.
    #[must_use]
    pub fn trimmed(&self, max_entries: usize) -> Self {
        let skip = self.entries.len().saturating_sub(max_entries);
        Self {
            symbol: self.symbol.clone(),
            entries: self.entries[skip..].to_vec(),
        }
    }
}

/// Everything the router needs to ask for an advisory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdvisoryRequest {
    pub symbol: String,
    pub kind: SignalKind,
    pub confidence: f64,
    pub tick: Option<Tick>,
    pub regime: Option<String>,
    pub setup_score: Option<f64>,
    pub memory: TradeMemory,
}

/// The provider-neutral prompt sent to a model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub system: String,
    pub user: String,
}

impl Prompt {
    /// Builds the advisory prompt from a request.
    #[must_use]
    pub fn from_request(request: &AdvisoryRequest) -> Self {
        let system = "You are a risk-aware trading assistant. You are advisory only: \
never propose executing an order, never override risk limits. Reply with a single JSON \
object with optional fields: side (\"buy\" or \"sell\" or null), confidence (0..1), \
rationale (short string). Reply with no text outside the JSON object."
            .to_string();
        let memory = request
            .memory
            .trimmed(10)
            .entries
            .iter()
            .map(|e| format!("{} {} {}", e.ts, e.kind, e.summary))
            .collect::<Vec<_>>()
            .join("\n");
        let tick = match &request.tick {
            Some(t) => format!("bid={} ask={} ts={}", t.bid, t.ask, t.ts),
            None => "no quote".to_string(),
        };
        let user = format!(
            "Symbol: {}\nSignal: {:?} confidence={}\nQuote: {}\nRegime: {}\nSetup score: {}\nRecent trade memory:\n{}\nReturn the JSON advisory.",
            request.symbol,
            request.kind,
            request.confidence,
            tick,
            request.regime.as_deref().unwrap_or("unknown"),
            request
                .setup_score
                .map_or_else(|| "unknown".to_string(), |s| format!("{s:.3}")),
            memory
        );
        Self { system, user }
    }
}

/// A raw completion returned by a provider.
#[derive(Debug, Clone, PartialEq)]
pub struct Completion {
    pub text: String,
}

/// A model provider: Ollama or OpenAI-compatible.
#[async_trait]
#[allow(clippy::unnecessary_literal_bound)]
pub trait LlmProvider: Send + Sync {
    /// Human-readable provider name, recorded in audit rows.
    fn name(&self) -> &str;

    /// Complete one prompt.
    async fn complete(&self, prompt: &Prompt) -> Result<Completion, RouterError>;
}

/// An Ollama chat endpoint (`POST {base}/api/chat`).
pub struct OllamaProvider {
    base_url: String,
    model: String,
    client: reqwest::Client,
}

impl OllamaProvider {
    /// Builds an Ollama provider.
    #[must_use]
    pub fn new(base_url: impl Into<String>, model: impl Into<String>, timeout: Duration) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            client,
        }
    }
}

#[derive(Debug, Serialize)]
struct OllamaChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage>,
    stream: bool,
    format: &'static str,
}

#[derive(Debug, Serialize, Deserialize)]
struct ChatMessage {
    role: String,
    content: String,
}

#[derive(Debug, Deserialize)]
struct OllamaChatResponse {
    message: Option<ChatMessage>,
}

#[async_trait]
#[allow(clippy::unnecessary_literal_bound)]
impl LlmProvider for OllamaProvider {
    fn name(&self) -> &str {
        "ollama"
    }

    async fn complete(&self, prompt: &Prompt) -> Result<Completion, RouterError> {
        let url = format!("{}/api/chat", self.base_url);
        let body = OllamaChatRequest {
            model: &self.model,
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: prompt.system.clone(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: prompt.user.clone(),
                },
            ],
            stream: false,
            format: "json",
        };
        let response = self
            .client
            .post(&url)
            .json(&body)
            .send()
            .await
            .map_err(|e| RouterError::Provider(e.to_string()))?;
        if !response.status().is_success() {
            return Err(RouterError::Provider(format!(
                "ollama returned {}",
                response.status()
            )));
        }
        let parsed: OllamaChatResponse = response
            .json()
            .await
            .map_err(|e| RouterError::Provider(format!("ollama response: {e}")))?;
        let text = parsed
            .message
            .map(|m| m.content)
            .ok_or_else(|| RouterError::Provider("ollama returned no message".into()))?;
        Ok(Completion { text })
    }
}

/// An OpenAI-compatible chat-completions endpoint
/// (`POST {base}/v1/chat/completions` or `{base}/chat/completions`).
pub struct OpenAiProvider {
    base_url: String,
    model: String,
    api_key: Option<String>,
    client: reqwest::Client,
}

impl OpenAiProvider {
    /// Builds an OpenAI-compatible provider. `base_url` may end at the API root
    /// (`https://api.openai.com/v1`) or at the host.
    #[must_use]
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: Option<String>,
        timeout: Duration,
    ) -> Self {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            model: model.into(),
            api_key,
            client,
        }
    }
}

#[derive(Debug, Serialize)]
struct OpenAiRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage>,
    response_format: ResponseFormat,
}

#[derive(Debug, Serialize)]
struct ResponseFormat {
    #[serde(rename = "type")]
    kind: &'static str,
}

#[derive(Debug, Deserialize)]
struct OpenAiResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    message: ChatMessage,
}

#[async_trait]
#[allow(clippy::unnecessary_literal_bound)]
impl LlmProvider for OpenAiProvider {
    fn name(&self) -> &str {
        "openai-compatible"
    }

    async fn complete(&self, prompt: &Prompt) -> Result<Completion, RouterError> {
        let url = format!("{}/chat/completions", self.base_url);
        let body = OpenAiRequest {
            model: &self.model,
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: prompt.system.clone(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: prompt.user.clone(),
                },
            ],
            response_format: ResponseFormat {
                kind: "json_object",
            },
        };
        let mut request = self.client.post(&url).json(&body);
        if let Some(key) = &self.api_key {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .await
            .map_err(|e| RouterError::Provider(e.to_string()))?;
        if !response.status().is_success() {
            return Err(RouterError::Provider(format!(
                "openai-compatible endpoint returned {}",
                response.status()
            )));
        }
        let parsed: OpenAiResponse = response
            .json()
            .await
            .map_err(|e| RouterError::Provider(format!("openai-compatible response: {e}")))?;
        let text = parsed
            .choices
            .into_iter()
            .next()
            .map(|c| c.message.content)
            .ok_or_else(|| RouterError::Provider("no completion choice".into()))?;
        Ok(Completion { text })
    }
}

/// Parses and validates the model's advisory JSON.
///
/// # Errors
/// Returns [`RouterError::InvalidOutput`] when the text is not a JSON object
/// with only the allowed fields, or has an out-of-range confidence or an
/// unknown side.
pub fn parse_advisory(
    text: &str,
    symbol: &str,
    provider: &str,
) -> Result<LlmAdvisory, RouterError> {
    let value: serde_json::Value = serde_json::from_str(text.trim())
        .map_err(|e| RouterError::InvalidOutput(format!("not JSON: {e}")))?;
    let obj = value
        .as_object()
        .ok_or_else(|| RouterError::InvalidOutput("advisory must be a JSON object".into()))?;
    for key in obj.keys() {
        if !matches!(key.as_str(), "side" | "confidence" | "rationale") {
            return Err(RouterError::InvalidOutput(format!(
                "unexpected field {key:?}"
            )));
        }
    }
    let side = match obj.get("side") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => match s.as_str() {
            "buy" => Some(OrderSide::Buy),
            "sell" => Some(OrderSide::Sell),
            other => {
                return Err(RouterError::InvalidOutput(format!(
                    "side must be buy, sell, or null, got {other:?}"
                )));
            }
        },
        Some(_) => {
            return Err(RouterError::InvalidOutput(
                "side must be a string or null".into(),
            ));
        }
    };
    let confidence = match obj.get("confidence") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::Number(n)) => {
            let Some(c) = n.as_f64() else {
                return Err(RouterError::InvalidOutput(
                    "confidence is not a number".into(),
                ));
            };
            if !c.is_finite() || !(0.0..=1.0).contains(&c) {
                return Err(RouterError::InvalidOutput(format!(
                    "confidence {c} is outside 0..=1"
                )));
            }
            Some(c)
        }
        Some(_) => {
            return Err(RouterError::InvalidOutput(
                "confidence must be a number or null".into(),
            ));
        }
    };
    let rationale = match obj.get("rationale") {
        None | Some(serde_json::Value::Null) => None,
        Some(serde_json::Value::String(s)) => Some(s.clone()),
        Some(_) => {
            return Err(RouterError::InvalidOutput(
                "rationale must be a string or null".into(),
            ));
        }
    };
    Ok(LlmAdvisory {
        model: provider.to_string(),
        symbol: symbol.to_string(),
        side,
        confidence,
        rationale,
    })
}

#[derive(Debug)]
struct BreakerState {
    consecutive_failures: AtomicU32,
    open_until: std::sync::Mutex<Option<Instant>>,
}

/// The router: budgets, circuit breaker, prompt building, and parsing around
/// one provider.
pub struct LlmRouter {
    provider: Arc<dyn LlmProvider>,
    budget: RouterBudget,
    calls: AtomicU64,
    breaker: BreakerState,
}

impl LlmRouter {
    /// Builds a router around a provider.
    #[must_use]
    pub fn new(provider: Arc<dyn LlmProvider>, budget: RouterBudget) -> Self {
        Self {
            provider,
            budget,
            calls: AtomicU64::new(0),
            breaker: BreakerState {
                consecutive_failures: AtomicU32::new(0),
                open_until: std::sync::Mutex::new(None),
            },
        }
    }

    /// The provider's name.
    #[must_use]
    pub fn provider_name(&self) -> &str {
        self.provider.name()
    }

    /// Whether the circuit breaker is currently open.
    #[must_use]
    pub fn breaker_is_open(&self) -> bool {
        let guard = self.breaker.open_until.lock().expect("breaker poisoned");
        guard.is_some_and(|until| Instant::now() < until)
    }

    /// Number of provider calls attempted (including failures).
    #[must_use]
    pub fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }

    /// Asks the provider for an advisory for one request.
    ///
    /// # Errors
    /// Returns [`RouterError`] when the budget is exhausted, the breaker is
    /// open, the provider fails or times out, or the output is invalid.
    pub async fn advise(&self, request: &AdvisoryRequest) -> Result<LlmAdvisory, RouterError> {
        self.check_breaker()?;
        self.reserve_call()?;

        let prompt = Prompt::from_request(request);
        let completion = match tokio::time::timeout(
            self.budget.timeout,
            self.provider.complete(&prompt),
        )
        .await
        {
            Ok(Ok(completion)) => {
                self.record_success();
                completion
            }
            Ok(Err(error)) => {
                self.record_failure();
                return Err(error);
            }
            Err(_) => {
                self.record_failure();
                return Err(RouterError::Timeout(self.budget.timeout.as_millis() as u64));
            }
        };

        parse_advisory(&completion.text, &request.symbol, self.provider.name())
    }

    fn reserve_call(&self) -> Result<(), RouterError> {
        let used = self.calls.fetch_add(1, Ordering::Relaxed) + 1;
        if let Some(budget) = self.budget.max_calls {
            if used > budget {
                self.calls.fetch_sub(1, Ordering::Relaxed);
                return Err(RouterError::BudgetExhausted { used, budget });
            }
        }
        Ok(())
    }

    fn check_breaker(&self) -> Result<(), RouterError> {
        let mut guard = self.breaker.open_until.lock().expect("breaker poisoned");
        if let Some(until) = *guard {
            if Instant::now() < until {
                return Err(RouterError::CircuitOpen);
            }
            *guard = None;
        }
        Ok(())
    }

    fn record_success(&self) {
        self.breaker
            .consecutive_failures
            .store(0, Ordering::Relaxed);
    }

    fn record_failure(&self) {
        let failures = self
            .breaker
            .consecutive_failures
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        if failures >= self.budget.failure_threshold {
            *self.breaker.open_until.lock().expect("breaker poisoned") =
                Some(Instant::now() + self.budget.cooldown);
        }
    }
}

/// Disabled-provider router: always refuses.
pub struct NoopProvider;

#[async_trait]
#[allow(clippy::unnecessary_literal_bound)]
impl LlmProvider for NoopProvider {
    fn name(&self) -> &str {
        "disabled"
    }

    async fn complete(&self, _prompt: &Prompt) -> Result<Completion, RouterError> {
        Err(RouterError::Disabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug)]
    struct FakeProvider {
        replies: Mutex<Vec<Result<String, RouterError>>>,
    }

    impl FakeProvider {
        fn new(replies: Vec<Result<String, RouterError>>) -> Arc<Self> {
            Arc::new(Self {
                replies: Mutex::new(replies),
            })
        }
    }

    #[async_trait]
    #[allow(clippy::unnecessary_literal_bound)]
    impl LlmProvider for FakeProvider {
        fn name(&self) -> &str {
            "fake"
        }

        async fn complete(&self, _prompt: &Prompt) -> Result<Completion, RouterError> {
            let mut replies = self.replies.lock().unwrap();
            if replies.is_empty() {
                return Err(RouterError::Provider("no scripted reply".into()));
            }
            match replies.remove(0) {
                Ok(text) => Ok(Completion { text }),
                Err(e) => Err(e),
            }
        }
    }

    fn request() -> AdvisoryRequest {
        AdvisoryRequest {
            symbol: "EURUSD".into(),
            kind: SignalKind::EnterLong,
            confidence: 0.8,
            tick: None,
            regime: Some("trending_up".into()),
            setup_score: Some(0.7),
            memory: TradeMemory::default(),
        }
    }

    #[tokio::test]
    async fn parses_a_valid_advisory() {
        let provider = FakeProvider::new(vec![Ok(
            r#"{"side":"buy","confidence":0.7,"rationale":"trend is up"}"#.into(),
        )]);
        let router = LlmRouter::new(provider, RouterBudget::default());
        let advisory = router.advise(&request()).await.unwrap();
        assert_eq!(advisory.side, Some(OrderSide::Buy));
        assert!((advisory.confidence.unwrap() - 0.7).abs() < f64::EPSILON);
        assert_eq!(advisory.rationale.as_deref(), Some("trend is up"));
        assert_eq!(advisory.model, "fake");
    }

    #[tokio::test]
    async fn rejects_malformed_output() {
        for reply in [
            "not json".to_string(),
            r#"{"confidence": 2.0}"#.to_string(),
            r#"{"side":"moon"}"#.to_string(),
            r#"{"side":"buy","order":"execute"}"#.to_string(),
            r#"{"confidence":"high"}"#.to_string(),
        ] {
            let provider = FakeProvider::new(vec![Ok(reply.clone())]);
            let router = LlmRouter::new(provider, RouterBudget::default());
            let err = router.advise(&request()).await.unwrap_err();
            assert!(
                matches!(err, RouterError::InvalidOutput(_)),
                "reply {reply:?} gave {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn budget_exhaustion_blocks_further_calls() {
        let replies = (0..5)
            .map(|_| Ok(r#"{"side":"buy","confidence":0.5}"#.to_string()))
            .collect();
        let provider = FakeProvider::new(replies);
        let router = LlmRouter::new(
            provider,
            RouterBudget {
                max_calls: Some(2),
                ..RouterBudget::default()
            },
        );
        assert!(router.advise(&request()).await.is_ok());
        assert!(router.advise(&request()).await.is_ok());
        let err = router.advise(&request()).await.unwrap_err();
        assert!(matches!(err, RouterError::BudgetExhausted { .. }));
    }

    #[tokio::test]
    async fn failures_trip_the_circuit_breaker_then_recover() {
        let provider = FakeProvider::new(vec![
            Err(RouterError::Provider("down".into())),
            Err(RouterError::Provider("down".into())),
            Ok(r#"{"side":"buy","confidence":0.5}"#.into()),
        ]);
        let router = LlmRouter::new(
            Arc::clone(&provider) as Arc<dyn LlmProvider>,
            RouterBudget {
                failure_threshold: 2,
                cooldown: Duration::from_millis(30),
                ..RouterBudget::default()
            },
        );
        assert!(router.advise(&request()).await.is_err());
        assert!(router.advise(&request()).await.is_err());
        assert!(router.breaker_is_open());
        assert!(matches!(
            router.advise(&request()).await,
            Err(RouterError::CircuitOpen)
        ));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!router.breaker_is_open());
        assert!(router.advise(&request()).await.is_ok());
    }

    #[tokio::test]
    async fn timeout_maps_to_a_timeout_error() {
        struct SlowProvider;
        #[async_trait]
        #[allow(clippy::unnecessary_literal_bound)]
        impl LlmProvider for SlowProvider {
            fn name(&self) -> &str {
                "slow"
            }
            async fn complete(&self, _prompt: &Prompt) -> Result<Completion, RouterError> {
                tokio::time::sleep(Duration::from_millis(200)).await;
                Ok(Completion {
                    text: r#"{"side":null}"#.into(),
                })
            }
        }
        let router = LlmRouter::new(
            Arc::new(SlowProvider),
            RouterBudget {
                timeout: Duration::from_millis(10),
                ..RouterBudget::default()
            },
        );
        let err = router.advise(&request()).await.unwrap_err();
        assert!(matches!(err, RouterError::Timeout(_)));
    }

    #[test]
    fn prompt_includes_trade_memory_and_quote() {
        let mut request = request();
        request.tick = Some(Tick {
            ts: 10,
            symbol: "EURUSD".into(),
            bid: 1.1,
            ask: 1.1001,
            volume: 1.0,
        });
        request.memory = TradeMemory {
            symbol: "EURUSD".into(),
            entries: vec![TradeMemoryEntry {
                ts: 9,
                kind: "signal".into(),
                summary: "enter_long accepted".into(),
            }],
        };
        let prompt = Prompt::from_request(&request);
        assert!(prompt.user.contains("enter_long accepted"));
        assert!(prompt.user.contains("bid=1.1"));
        assert!(prompt.system.contains("advisory only"));
    }

    #[test]
    fn memory_trims_to_the_most_recent_entries() {
        let memory = TradeMemory {
            symbol: "EURUSD".into(),
            entries: (0..20)
                .map(|i| TradeMemoryEntry {
                    ts: i,
                    kind: "signal".into(),
                    summary: format!("entry {i}"),
                })
                .collect(),
        };
        let trimmed = memory.trimmed(5);
        assert_eq!(trimmed.entries.len(), 5);
        assert_eq!(trimmed.entries[0].ts, 15);
        assert_eq!(trimmed.entries[4].ts, 19);
    }
}
