use serde::{Deserialize, Serialize};

use crate::id::TraceId;

/// Milliseconds since the Unix epoch.
pub type Timestamp = i64;

/// A raw market quote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tick {
    pub ts: Timestamp,
    pub symbol: String,
    pub bid: f64,
    pub ask: f64,
    pub volume: f64,
}

impl Tick {
    /// Mid price, the reference used by spread and fill math.
    #[must_use]
    pub fn mid(&self) -> f64 {
        f64::midpoint(self.bid, self.ask)
    }

    /// Absolute spread in price units.
    #[must_use]
    pub fn spread(&self) -> f64 {
        (self.ask - self.bid).abs()
    }
}

/// An aggregated OHLC bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bar {
    pub ts: Timestamp,
    pub symbol: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

/// Direction of an order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderSide {
    Buy,
    Sell,
}

impl OrderSide {
    /// The opposing side, used when flattening.
    #[must_use]
    pub fn opposite(self) -> Self {
        match self {
            Self::Buy => Self::Sell,
            Self::Sell => Self::Buy,
        }
    }

    /// Stable lowercase name used in status output and audit rows.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }
}

/// Order execution style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderType {
    Market,
    Limit,
    Stop,
}

/// What an EA is asking the pipeline to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SignalKind {
    EnterLong,
    EnterShort,
    Exit,
}

/// An EA-emitted candidate intent. Never an order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    pub ea: String,
    pub symbol: String,
    pub kind: SignalKind,
    /// Confidence in `0.0..=1.0`.
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

impl Signal {
    /// Signals below this confidence never reach the arbiter.
    pub const MIN_CONFIDENCE: f64 = 0.0;

    /// Direction implied by the signal kind, if it opens or closes exposure.
    #[must_use]
    pub fn side(&self) -> Option<OrderSide> {
        match self.kind {
            SignalKind::EnterLong => Some(OrderSide::Buy),
            SignalKind::EnterShort => Some(OrderSide::Sell),
            SignalKind::Exit => None,
        }
    }

    /// Whether the confidence is inside the documented `0.0..=1.0` range.
    #[must_use]
    pub fn confidence_is_valid(&self) -> bool {
        self.confidence.is_finite() && (0.0..=1.0).contains(&self.confidence)
    }
}

/// A concrete, arbiter- and risk-approved order intent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderRequest {
    pub trace_id: TraceId,
    pub symbol: String,
    pub side: OrderSide,
    /// Volume in lots.
    pub lots: f64,
    #[serde(default = "default_order_type")]
    pub order_type: OrderType,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

fn default_order_type() -> OrderType {
    OrderType::Market
}

/// Lifecycle status of a submitted order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderStatus {
    Accepted,
    Filled,
    Rejected,
}

/// An order as recorded by the backend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Order {
    pub id: String,
    pub request: OrderRequest,
    pub status: OrderStatus,
    pub ts: Timestamp,
}

/// An execution against an order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fill {
    pub order_id: String,
    pub symbol: String,
    pub side: OrderSide,
    pub ts: Timestamp,
    pub price: f64,
    /// Volume in lots.
    pub volume: f64,
}

/// An open position tracked by the position tracker.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Position {
    pub symbol: String,
    pub side: OrderSide,
    /// Volume in lots.
    pub volume: f64,
    pub avg_price: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened_at: Option<Timestamp>,
}

/// Verdict of the deterministic risk engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RiskDecision {
    Allow,
    ReduceTo(f64),
    Veto { rule: String, detail: String },
}

impl RiskDecision {
    /// Whether the decision permits dispatch at all.
    #[must_use]
    pub fn is_veto(&self) -> bool {
        matches!(self, Self::Veto { .. })
    }

    /// The lots the order may proceed with, if it may proceed.
    ///
    /// `Allow` means "use the requested lots", so it has no override to report.
    #[must_use]
    pub fn allowed_lots(&self) -> Option<f64> {
        match self {
            Self::ReduceTo(lots) => Some(*lots),
            Self::Allow | Self::Veto { .. } => None,
        }
    }
}

/// Advisory input from an LLM. Never authoritative.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LlmAdvisory {
    pub model: String,
    pub symbol: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<OrderSide>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}
