//! The desktop client's backend abstraction.
//!
//! The app supports two connection modes:
//!
//! - **`--connect <url>`** — a remote (or local) `botd` over the REST/WebSocket
//!   control API, the same surface `botctl` and the `WebUI` use.
//! - **in-process** (no `--connect`) — the app starts `botd`'s own daemon and
//!   control service in the same process, so there is no network hop and no
//!   token to manage.
//!
//! Both modes expose the same [`AegisClient`] trait, so the views are written
//! once and the mode is chosen at startup.

#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use botd::config::AegisConfig;
use botd::service::Daemon;
use control_api::model::{
    ArmReport, AuditQuery, BacktestReport, FlattenReport, PausedSnapshot, ResumedSnapshot,
    RiskConfigPatch, StatusSnapshot, StrategyValidation,
};
use control_api::service::ControlService;
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::Value;

/// One line from the audit trail.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct AuditEntry {
    pub table: String,
    pub json: String,
}

/// One recent decision trace: the signal plus whatever risk verdict and order
/// rows share its trace id.
#[derive(Debug, Clone, PartialEq, Default, serde::Serialize, serde::Deserialize)]
pub struct DecisionTrace {
    pub trace_id: String,
    pub signal: Option<Value>,
    pub risk: Option<Value>,
    pub orders: Vec<Value>,
    pub fills: Vec<Value>,
}

/// The control operations the desktop client needs.
#[async_trait::async_trait]
pub trait AegisClient: Send + Sync {
    /// A short label for the connection mode shown in the status bar.
    fn label(&self) -> String;

    async fn status(&self) -> Result<StatusSnapshot, String>;
    async fn pause(&self) -> Result<PausedSnapshot, String>;
    async fn resume(&self) -> Result<ResumedSnapshot, String>;
    async fn flatten(&self) -> Result<FlattenReport, String>;
    async fn arm_live(&self, token: &str) -> Result<ArmReport, String>;
    async fn disarm_live(&self) -> Result<ArmReport, String>;
    async fn config_json(&self) -> Result<String, String>;
    async fn patch_risk(&self, patch: RiskConfigPatch) -> Result<String, String>;
    async fn backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        seed: i64,
    ) -> Result<BacktestReport, String>;
    async fn validate(&self, strategy_path: &str) -> Result<StrategyValidation, String>;
    async fn audit(&self, table: Option<&str>, limit: u64) -> Result<Vec<AuditEntry>, String>;
}

/// In-process client wrapping the daemon's control service.
pub struct InProcessClient {
    service: Arc<dyn ControlService>,
    label: String,
}

impl InProcessClient {
    /// Starts a daemon in the current process and wraps its control service.
    ///
    /// # Errors
    /// Returns an error when the configuration cannot be loaded or the daemon
    /// cannot start (for example, a configured model directory is missing).
    pub fn start(config_path: &Path) -> Result<Self> {
        let config = AegisConfig::load(&config_path.to_string_lossy())
            .map_err(|e| anyhow::anyhow!("cannot load {}: {e}", config_path.display()))?;
        let mode = config.mode;
        let daemon = Daemon::new(config)?;
        daemon.load_strategy()?;
        let service: Arc<dyn ControlService> =
            Arc::clone(&daemon.control) as Arc<dyn ControlService>;
        Ok(Self {
            service,
            label: format!("in-process ({}, {})", mode.as_str(), config_path.display()),
        })
    }
}

#[async_trait::async_trait]
impl AegisClient for InProcessClient {
    fn label(&self) -> String {
        self.label.clone()
    }

    async fn status(&self) -> Result<StatusSnapshot, String> {
        self.service.get_status().await.map_err(|e| e.to_string())
    }

    async fn pause(&self) -> Result<PausedSnapshot, String> {
        self.service.pause().await.map_err(|e| e.to_string())
    }

    async fn resume(&self) -> Result<ResumedSnapshot, String> {
        self.service.resume().await.map_err(|e| e.to_string())
    }

    async fn flatten(&self) -> Result<FlattenReport, String> {
        self.service.flatten_all().await.map_err(|e| e.to_string())
    }

    async fn arm_live(&self, token: &str) -> Result<ArmReport, String> {
        self.service
            .arm_live(token)
            .await
            .map_err(|e| e.to_string())
    }

    async fn disarm_live(&self) -> Result<ArmReport, String> {
        self.service.disarm_live().await.map_err(|e| e.to_string())
    }

    async fn config_json(&self) -> Result<String, String> {
        self.service.get_config().await.map_err(|e| e.to_string())
    }

    async fn patch_risk(&self, patch: RiskConfigPatch) -> Result<String, String> {
        self.service
            .patch_risk_config(patch)
            .await
            .map_err(|e| e.to_string())
    }

    async fn backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        seed: i64,
    ) -> Result<BacktestReport, String> {
        self.service
            .run_backtest(strategy_path, tick_source, seed)
            .await
            .map_err(|e| e.to_string())
    }

    async fn validate(&self, strategy_path: &str) -> Result<StrategyValidation, String> {
        self.service
            .validate_strategy(strategy_path)
            .await
            .map_err(|e| e.to_string())
    }

    async fn audit(&self, table: Option<&str>, limit: u64) -> Result<Vec<AuditEntry>, String> {
        let rows = self
            .service
            .get_audit(AuditQuery {
                table: table.map(ToString::to_string),
                limit: Some(limit),
                trace_id: None,
            })
            .await
            .map_err(|e| e.to_string())?;
        Ok(rows
            .into_iter()
            .map(|row| AuditEntry {
                table: row.table,
                json: row.json,
            })
            .collect())
    }
}

/// REST client for `--connect` mode.
pub struct RemoteClient {
    base: String,
    token: String,
    http: reqwest::Client,
}

impl RemoteClient {
    /// Builds a REST client for a daemon.
    #[must_use]
    pub fn new(base: &str, token: &str) -> Self {
        Self {
            base: base.trim_end_matches('/').to_string(),
            token: token.to_string(),
            http: reqwest::Client::new(),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn request<T: for<'de> Deserialize<'de>>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<T, String> {
        let url = self.url(path);
        let mut request = self.http.request(method, &url).bearer_auth(&self.token);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request
            .send()
            .await
            .map_err(|e| format!("cannot reach {url}: {e}"))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| format!("response from {url}: {e}"))?;
        if !status.is_success() {
            let message = serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|value| {
                    value
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or(text);
            return Err(format!("{status}: {message}"));
        }
        serde_json::from_str(&text).map_err(|e| format!("malformed response from {url}: {e}"))
    }

    /// The WebSocket URL for a path, rewritten from http(s) and carrying the
    /// token as a query parameter.
    fn ws_url(&self, path: &str) -> String {
        let base = self
            .base
            .replace("https://", "wss://")
            .replace("http://", "ws://");
        format!("{base}{path}")
    }

    /// Reads recent ticks from the audit store, oldest first.
    pub async fn recent_ticks(&self, limit: u64) -> Result<Vec<domain::Tick>, String> {
        let rows = self.audit(Some("ticks"), limit).await?;
        let mut ticks: Vec<domain::Tick> = rows
            .into_iter()
            .filter_map(|row| serde_json::from_str(&row.json).ok())
            .collect();
        ticks.sort_by_key(|t| t.ts);
        Ok(ticks)
    }

    /// Subscribes to the event stream and forwards decoded events.
    pub async fn stream_events(&self, mut on_event: impl FnMut(Value) + Send) -> Result<()> {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let url = format!(
            "{}?token={}",
            self.ws_url("/api/v1/events"),
            urlencoding(&self.token)
        );
        let request = url
            .into_client_request()
            .context("invalid event stream URL")?;
        let (mut stream, _) = tokio_tungstenite::connect_async(request)
            .await
            .context("cannot open the event stream")?;
        while let Some(message) = stream.next().await {
            let message = message.context("event stream failed")?;
            if let tokio_tungstenite::tungstenite::Message::Text(text) = message
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                on_event(value);
            }
        }
        Ok(())
    }
}

fn urlencoding(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                char::from(byte).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

#[async_trait::async_trait]
impl AegisClient for RemoteClient {
    fn label(&self) -> String {
        format!("remote ({})", self.base)
    }

    async fn status(&self) -> Result<StatusSnapshot, String> {
        self.request(reqwest::Method::GET, "/api/v1/status", None)
            .await
    }

    async fn pause(&self) -> Result<PausedSnapshot, String> {
        self.request(reqwest::Method::POST, "/api/v1/pause", None)
            .await
    }

    async fn resume(&self) -> Result<ResumedSnapshot, String> {
        self.request(reqwest::Method::POST, "/api/v1/resume", None)
            .await
    }

    async fn flatten(&self) -> Result<FlattenReport, String> {
        self.request(reqwest::Method::POST, "/api/v1/flatten", None)
            .await
    }

    async fn arm_live(&self, token: &str) -> Result<ArmReport, String> {
        self.request(
            reqwest::Method::POST,
            "/api/v1/arm-live",
            Some(serde_json::json!({ "confirm_token": token })),
        )
        .await
    }

    async fn disarm_live(&self) -> Result<ArmReport, String> {
        self.request(reqwest::Method::POST, "/api/v1/disarm-live", None)
            .await
    }

    async fn config_json(&self) -> Result<String, String> {
        let value: Value = self
            .request(reqwest::Method::GET, "/api/v1/config", None)
            .await?;
        Ok(value
            .get("config")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn patch_risk(&self, patch: RiskConfigPatch) -> Result<String, String> {
        let value: Value = self
            .request(
                reqwest::Method::PATCH,
                "/api/v1/config/risk",
                Some(serde_json::to_value(patch).map_err(|e| e.to_string())?),
            )
            .await?;
        Ok(value
            .get("risk_config")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string())
    }

    async fn backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        seed: i64,
    ) -> Result<BacktestReport, String> {
        self.request(
            reqwest::Method::POST,
            "/api/v1/backtest",
            Some(serde_json::json!({
                "strategy_path": strategy_path,
                "tick_source": tick_source,
                "seed": seed,
            })),
        )
        .await
    }

    async fn validate(&self, strategy_path: &str) -> Result<StrategyValidation, String> {
        self.request(
            reqwest::Method::POST,
            "/api/v1/validate",
            Some(serde_json::json!({ "strategy_path": strategy_path })),
        )
        .await
    }

    async fn audit(&self, table: Option<&str>, limit: u64) -> Result<Vec<AuditEntry>, String> {
        let mut path = format!("/api/v1/audit?limit={limit}");
        if let Some(table) = table {
            path.push_str("&table=");
            path.push_str(&urlencoding(table));
        }
        let value: Value = self.request(reqwest::Method::GET, &path, None).await?;
        let rows = value
            .get("rows")
            .cloned()
            .unwrap_or_else(|| Value::Array(Vec::new()));
        serde_json::from_value(rows).map_err(|e| format!("malformed audit response: {e}"))
    }
}

/// Loads recent decision traces: one per signal row, joined to risk decisions,
/// orders, and fills sharing its trace id.
pub async fn load_decision_traces(
    client: &dyn AegisClient,
    limit: u64,
) -> Result<Vec<DecisionTrace>, String> {
    let rows = client.audit(None, limit.max(200)).await?;
    let mut traces: Vec<DecisionTrace> = Vec::new();
    let mut index = std::collections::HashMap::new();
    for row in rows {
        let Ok(value) = serde_json::from_str::<Value>(&row.json) else {
            continue;
        };
        let trace_id = value
            .get("trace_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if trace_id.is_empty() {
            continue;
        }
        let position = if let Some(position) = index.get(&trace_id) {
            *position
        } else {
            traces.push(DecisionTrace {
                trace_id: trace_id.clone(),
                ..DecisionTrace::default()
            });
            let position = traces.len() - 1;
            index.insert(trace_id.clone(), position);
            position
        };
        let trace = &mut traces[position];
        match row.table.as_str() {
            "signals" => trace.signal = Some(value),
            "risk_decisions" => trace.risk = Some(value),
            "orders" => trace.orders.push(value),
            "fills" => trace.fills.push(value),
            _ => {}
        }
    }
    traces.retain(|trace| trace.signal.is_some());
    traces.reverse();
    Ok(traces)
}

/// Connects in the requested mode.
///
/// # Errors
/// Returns an error when the CLI arguments are incoherent (for example
/// `--connect` without a token in the environment).
pub fn build_client(config_path: &Path, connect: Option<&str>) -> Result<Arc<dyn AegisClient>> {
    match connect {
        Some(url) => {
            let token = std::env::var("AEGIS_API_TOKEN")
                .ok()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .context("AEGIS_API_TOKEN must be set for --connect mode")?;
            Ok(Arc::new(RemoteClient::new(url, &token)))
        }
        None => Ok(Arc::new(InProcessClient::start(config_path)?)),
    }
}

/// Keeps `bail` reachable for validation helpers.
pub fn ensure_non_empty(value: &str, what: &str) -> Result<()> {
    if value.trim().is_empty() && what.starts_with("the --connect") {
        bail!("{what} must not be empty");
    }
    Ok(())
}
