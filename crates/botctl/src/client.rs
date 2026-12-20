//! The REST client the CLI talks to.

use anyhow::{Context, Result};
use control_api::model::{
    ArmReport, AuditRow, BacktestReport, FlattenReport, LogLine, PausedSnapshot, ResumedSnapshot,
    RiskConfigPatch, StatusSnapshot, StrategyValidation,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// A client for the daemon's REST API.
pub struct RestClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl RestClient {
    /// Builds a client for the given base URL and token.
    #[must_use]
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::new(),
        }
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.base);
        let response = self
            .http
            .get(&url)
            .bearer_auth(&self.token)
            .send()
            .await
            .with_context(|| format!("cannot reach {url}"))?;
        decode(response).await
    }

    async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<T> {
        let url = format!("{}{path}", self.base);
        let mut request = self.http.post(&url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .with_context(|| format!("cannot reach {url}"))?;
        decode(response).await
    }

    async fn patch<T: DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> Result<T> {
        let url = format!("{}{path}", self.base);
        let response = self
            .http
            .patch(&url)
            .bearer_auth(&self.token)
            .json(body)
            .send()
            .await
            .with_context(|| format!("cannot reach {url}"))?;
        decode(response).await
    }

    /// The pipeline status.
    pub async fn status(&self) -> Result<StatusSnapshot> {
        self.get("/api/v1/status").await
    }

    /// Pauses the pipeline.
    pub async fn pause(&self) -> Result<PausedSnapshot> {
        self.post("/api/v1/pause", None).await
    }

    /// Resumes the pipeline.
    pub async fn resume(&self) -> Result<ResumedSnapshot> {
        self.post("/api/v1/resume", None).await
    }

    /// Flattens every position.
    pub async fn flatten(&self) -> Result<FlattenReport> {
        self.post("/api/v1/flatten", None).await
    }

    /// The effective configuration.
    pub async fn config(&self) -> Result<String> {
        let value: serde_json::Value = self.get("/api/v1/config").await?;
        Ok(value
            .get("config")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    /// Patches the risk configuration.
    pub async fn patch_risk(&self, patch: &serde_json::Value) -> Result<String> {
        let body = RiskConfigPatch::deserialize(patch.clone())
            .context("the risk patch has an unknown field")?;
        let value: serde_json::Value = self
            .patch("/api/v1/config/risk", &serde_json::to_value(body)?)
            .await?;
        Ok(value
            .get("risk_config")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    /// Validates a strategy file.
    pub async fn validate(&self, strategy_path: &str) -> Result<StrategyValidation> {
        self.post(
            "/api/v1/validate",
            Some(&serde_json::json!({ "strategy_path": strategy_path })),
        )
        .await
    }

    /// Runs a backtest.
    pub async fn backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        seed: i64,
    ) -> Result<BacktestReport> {
        self.post(
            "/api/v1/backtest",
            Some(&serde_json::json!({
                "strategy_path": strategy_path,
                "tick_source": tick_source,
                "seed": seed,
            })),
        )
        .await
    }

    /// Arms live trading.
    pub async fn arm_live(&self, confirm_token: &str) -> Result<ArmReport> {
        self.post(
            "/api/v1/arm-live",
            Some(&serde_json::json!({ "confirm_token": confirm_token })),
        )
        .await
    }

    /// Disarms live trading.
    pub async fn disarm_live(&self) -> Result<ArmReport> {
        self.post("/api/v1/disarm-live", None).await
    }

    /// Reads audit rows.
    pub async fn audit(
        &self,
        table: Option<&str>,
        limit: u64,
        trace_id: Option<&str>,
    ) -> Result<Vec<AuditRow>> {
        let mut query = vec![format!("limit={limit}")];
        if let Some(table) = table {
            query.push(format!("table={table}"));
        }
        if let Some(trace) = trace_id {
            query.push(format!("trace_id={trace}"));
        }
        let value: serde_json::Value = self
            .get(&format!("/api/v1/audit?{}", query.join("&")))
            .await?;
        let rows = value
            .get("rows")
            .cloned()
            .unwrap_or_else(|| serde_json::Value::Array(Vec::new()));
        serde_json::from_value(rows).context("the audit response is malformed")
    }

    /// Tails the log stream over WebSocket.
    pub async fn tail_logs(&self, level: &str, count: Option<u64>) -> Result<()> {
        use futures_util::StreamExt;

        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};

        let url = format!(
            "{}{}",
            self.base
                .replace("http://", "ws://")
                .replace("https://", "wss://"),
            "/api/v1/logs"
        );
        // The bearer token is enforced by the server middleware, so the
        // upgrade request has to carry it.
        let mut request = url
            .into_client_request()
            .context("invalid log stream URL")?;
        let mut header = HeaderValue::from_str(&format!("Bearer {}", self.token))
            .context("the API token cannot be sent as a header")?;
        header.set_sensitive(true);
        request.headers_mut().insert(AUTHORIZATION, header);

        let mut stream = tokio_tungstenite::connect_async(request)
            .await
            .context("cannot open the log stream")?
            .0;

        let mut printed = 0_u64;
        while let Some(message) = stream.next().await {
            let message = message.context("the log stream failed")?;
            if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
                let line: LogLine = serde_json::from_str(&text).unwrap_or(LogLine {
                    level: "info".into(),
                    target: String::new(),
                    message: text.to_string(),
                    ts: 0,
                });
                if !level.is_empty() && !level_at_least(&line.level, level) {
                    continue;
                }
                println!("{} {} {}", line.level, line.target, line.message);
                printed += 1;
                if let Some(max) = count {
                    if printed >= max {
                        break;
                    }
                }
            }
        }
        Ok(())
    }
}

fn level_rank(level: &str) -> u8 {
    match level.to_ascii_lowercase().as_str() {
        "trace" => 0,
        "debug" => 1,
        "warn" => 3,
        "error" => 4,
        _ => 2,
    }
}

fn level_at_least(actual: &str, minimum: &str) -> bool {
    level_rank(actual) >= level_rank(minimum)
}

async fn decode<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let status = response.status();
    let text = response.text().await.unwrap_or_default();
    if !status.is_success() {
        anyhow::bail!("the daemon returned {status}: {text}");
    }
    serde_json::from_str(&text).context("the daemon returned a malformed response")
}
