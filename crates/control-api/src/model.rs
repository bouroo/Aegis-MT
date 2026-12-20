//! Transport-agnostic data types used by the control plane.
//!
//! These are the shapes the CLI and the `WebUI` see. The gRPC adapter converts
//! them to protobuf messages; the REST adapter serialises them as JSON.

use serde::{Deserialize, Serialize};

/// Trading mode of the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeSnapshot {
    DryRun,
    Replay,
    Live,
}

impl std::fmt::Display for ModeSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::DryRun => f.write_str("dry_run"),
            Self::Replay => f.write_str("replay"),
            Self::Live => f.write_str("live"),
        }
    }
}

/// Arm state of the live-trading gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmStateSnapshot {
    Disarmed,
    Armed,
}

impl std::fmt::Display for ArmStateSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disarmed => f.write_str("disarmed"),
            Self::Armed => f.write_str("armed"),
        }
    }
}

/// One open position.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionView {
    pub symbol: String,
    pub side: String,
    pub volume: f64,
    pub avg_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp: Option<f64>,
}

/// Full pipeline status.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub mode: ModeSnapshot,
    pub arm_state: ArmStateSnapshot,
    pub paused: bool,
    pub locked: bool,
    pub equity: f64,
    pub tick_count: u64,
    pub signal_count: u64,
    pub order_count: u64,
    pub fill_count: u64,
    pub veto_count: u64,
    pub backend: String,
    pub loaded_eas: Vec<String>,
    pub positions: Vec<PositionView>,
    pub uptime_ms: i64,
    pub version: String,
}

/// Result of a pause command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PausedSnapshot {
    pub paused: bool,
    pub detail: String,
}

/// Result of a resume command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResumedSnapshot {
    pub paused: bool,
    pub locked: bool,
    pub detail: String,
}

/// Result of a flatten command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FlattenReport {
    pub closed: u32,
    pub detail: String,
}

/// A risk-config patch: every field is optional and only the present ones change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RiskConfigPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_order_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_symbol_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_total_lots: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_drawdown_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_daily_loss: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_orders_per_window: Option<u32>,
}

/// Result of a backtest run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BacktestReport {
    pub signals: u64,
    pub orders: u64,
    pub fills: u64,
    pub vetoes: u64,
    pub detail: String,
}

/// Result of validating a strategy file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StrategyValidation {
    pub valid: bool,
    pub errors: Vec<String>,
    pub subscriptions: Vec<String>,
}

/// One audit row, serialised as JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AuditRow {
    pub table: String,
    pub json: String,
}

/// Query over the audit store.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    pub table: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub trace_id: Option<String>,
}

/// One pipeline event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StreamEvent {
    pub stage: String,
    pub trace_id: String,
    pub ts: i64,
    pub payload_json: String,
}

/// One log line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogLine {
    pub level: String,
    pub target: String,
    pub message: String,
    pub ts: i64,
}

/// An arming result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmReport {
    pub arm_state: ArmStateSnapshot,
    pub ttl_ms: i64,
    pub detail: String,
}

/// The numeric rank of a log level, for threshold comparisons.
///
/// Unknown levels are treated as `info`.
#[must_use]
pub fn level_rank(level: &str) -> u8 {
    match level.to_ascii_lowercase().as_str() {
        "trace" => 0,
        "debug" => 1,
        "warn" => 3,
        "error" => 4,
        _ => 2,
    }
}

/// Whether `actual` is at least as severe as `minimum`.
#[must_use]
pub fn level_at_least(actual: &str, minimum: &str) -> bool {
    level_rank(actual) >= level_rank(minimum)
}
