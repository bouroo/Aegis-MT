//! Message payloads carried inside bridge frames.
//!
//! Every payload is postcard-encoded. The variant indices below are part of
//! the wire contract and must match `mq5/AegisBridge.mq5`:
//!
//! | Index | Variant | Direction |
//! | --- | --- | --- |
//! | 0 | `Hello` | botd → EA |
//! | 1 | `HelloAck` | EA → botd |
//! | 2 | `Challenge` | botd → EA |
//! | 3 | `ChallengeResponse` | EA → botd |
//! | 4 | `Ready` | botd → EA |
//! | 5 | `Reject` | botd → EA |
//! | 6 | `Tick` | both |
//! | 7 | `Bar` | botd → EA |
//! | 8 | `OrderUpdate` | botd → EA |
//! | 9 | `Account` | botd → EA |
//! | 10 | `Signal` | EA → botd |
//! | 11 | `Heartbeat` | botd → EA |
//! | 12 | `Error` | both |
//! | 13 | `OrderRequest` | botd → EA (live execution) |
//! | 14 | `OrderResult` | EA → botd (live execution) |

use domain::{OrderSide, OrderType, Signal, SignalKind, Tick};
use serde::{Deserialize, Serialize};

/// Protocol version carried in [`Hello`].
pub const BRIDGE_PROTOCOL_VERSION: u16 = 2;

/// Server capability: it sends market ticks.
pub const CAP_TICKS: u32 = 1 << 0;
/// Server capability: it sends aggregated bars.
pub const CAP_BARS: u32 = 1 << 1;
/// Server capability: it sends order updates.
pub const CAP_ORDER_UPDATES: u32 = 1 << 2;
/// Server capability: it sends account snapshots.
pub const CAP_ACCOUNT: u32 = 1 << 3;
/// Server capability: it accepts candidate signals.
pub const CAP_SIGNALS: u32 = 1 << 4;
/// Server capability: it accepts heartbeats.
pub const CAP_HEARTBEAT: u32 = 1 << 5;
/// Server capability: it can dispatch live MT5 orders.
pub const CAP_LIVE_ORDERS: u32 = 1 << 6;

/// Capabilities the reference daemon advertises: ticks, candidate signals,
/// heartbeats, and live order execution.
pub const DEFAULT_CAPABILITIES: u32 = CAP_TICKS | CAP_SIGNALS | CAP_HEARTBEAT | CAP_LIVE_ORDERS;

/// One bridge protocol message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum BridgeMessage {
    Hello(Hello),
    HelloAck(HelloAck),
    Challenge(Challenge),
    ChallengeResponse(ChallengeResponse),
    Ready,
    Reject(Reject),
    Tick(BridgeTick),
    Bar(BridgeBar),
    OrderUpdate(BridgeOrderUpdate),
    Account(BridgeAccount),
    Signal(BridgeSignal),
    Heartbeat,
    Error(BridgeErrorPayload),
    OrderRequest(BridgeOrderRequest),
    OrderResult(BridgeOrderResult),
}

/// First message from the daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u16,
    pub capabilities: u32,
}

/// First message from the EA.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloAck {
    pub client_id: String,
    pub ea_version: String,
}

/// A 16-byte random challenge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    pub nonce: [u8; 16],
}

/// `HMAC-SHA256(session_key, nonce)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub mac: [u8; 32],
}

/// Rejection of the handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reject {
    pub reason: String,
}

/// Market quote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeTick {
    pub ts: i64,
    pub symbol: String,
    pub bid: f64,
    pub ask: f64,
    pub volume: f64,
}

impl BridgeTick {
    /// Converts a domain tick into its wire form.
    #[must_use]
    pub fn from_domain(tick: &Tick) -> Self {
        Self {
            ts: tick.ts,
            symbol: tick.symbol.clone(),
            bid: tick.bid,
            ask: tick.ask,
            volume: tick.volume,
        }
    }

    /// Converts a wire tick into a domain tick.
    #[must_use]
    pub fn to_domain(&self) -> Tick {
        Tick {
            ts: self.ts,
            symbol: self.symbol.clone(),
            bid: self.bid,
            ask: self.ask,
            volume: self.volume,
        }
    }
}

/// Aggregated OHLC bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeBar {
    pub ts: i64,
    pub symbol: String,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
}

impl BridgeBar {
    /// Converts a domain bar into its wire form.
    #[must_use]
    pub fn from_domain(bar: &domain::Bar) -> Self {
        Self {
            ts: bar.ts,
            symbol: bar.symbol.clone(),
            open: bar.open,
            high: bar.high,
            low: bar.low,
            close: bar.close,
            volume: bar.volume,
        }
    }
}

/// Direction carried by an order update.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeSide {
    Buy,
    Sell,
}

impl From<OrderSide> for BridgeSide {
    fn from(side: OrderSide) -> Self {
        match side {
            OrderSide::Buy => Self::Buy,
            OrderSide::Sell => Self::Sell,
        }
    }
}

impl From<BridgeSide> for OrderSide {
    fn from(side: BridgeSide) -> Self {
        match side {
            BridgeSide::Buy => OrderSide::Buy,
            BridgeSide::Sell => OrderSide::Sell,
        }
    }
}

/// Lifecycle update for an order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeOrderUpdate {
    pub order_id: String,
    pub symbol: String,
    pub side: BridgeSide,
    pub volume: f64,
    pub price: f64,
    pub state: String,
}

/// Order execution style on the bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeOrderType {
    Market,
    Limit,
    Stop,
}

impl From<OrderType> for BridgeOrderType {
    fn from(order_type: OrderType) -> Self {
        match order_type {
            OrderType::Market => Self::Market,
            OrderType::Limit => Self::Limit,
            OrderType::Stop => Self::Stop,
        }
    }
}

impl From<BridgeOrderType> for OrderType {
    fn from(order_type: BridgeOrderType) -> Self {
        match order_type {
            BridgeOrderType::Market => Self::Market,
            BridgeOrderType::Limit => Self::Limit,
            BridgeOrderType::Stop => Self::Stop,
        }
    }
}

/// A fully specified order sent from botd to the MT5 EA for execution.
///
/// This is a daemon instruction, not an EA signal: it is emitted only after the
/// arbiter and risk engine have approved the order, and only while the live
/// execution gate is armed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeOrderRequest {
    pub order_id: String,
    pub symbol: String,
    pub side: BridgeSide,
    pub volume: f64,
    pub order_type: BridgeOrderType,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub sl: Option<f64>,
    #[serde(default)]
    pub tp: Option<f64>,
    #[serde(default)]
    pub strategy: Option<String>,
    #[serde(default)]
    pub rationale: Option<String>,
}

impl BridgeOrderRequest {
    /// Builds the wire request for a domain order.
    #[must_use]
    pub fn from_domain(order_id: String, req: &domain::OrderRequest) -> Self {
        Self {
            order_id,
            symbol: req.symbol.clone(),
            side: req.side.into(),
            volume: req.lots,
            order_type: req.order_type.into(),
            price: req.price,
            sl: req.sl,
            tp: req.tp,
            strategy: req.strategy.clone(),
            rationale: req.rationale.clone(),
        }
    }
}

/// Terminal outcome of an `OrderRequest` sent to the MT5 EA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeOrderStatus {
    Filled,
    Rejected,
}

/// Result returned by the MT5 EA after attempting an `OrderRequest`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeOrderResult {
    pub order_id: String,
    pub status: BridgeOrderStatus,
    pub fill_price: f64,
    pub filled_volume: f64,
    #[serde(default)]
    pub error: Option<String>,
    pub ts: i64,
}

impl BridgeOrderResult {
    /// Builds a terminal result for order correlation.
    #[must_use]
    pub fn new(
        order_id: String,
        status: BridgeOrderStatus,
        fill_price: f64,
        filled_volume: f64,
        error: Option<String>,
        ts: i64,
    ) -> Self {
        Self {
            order_id,
            status,
            fill_price,
            filled_volume,
            error,
            ts,
        }
    }
}

/// Account snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeAccount {
    pub balance: f64,
    pub equity: f64,
    pub margin: f64,
    pub free_margin: f64,
}

/// Candidate intent kind emitted by the EA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BridgeSignalKind {
    EnterLong,
    EnterShort,
    Exit,
}

impl From<SignalKind> for BridgeSignalKind {
    fn from(kind: SignalKind) -> Self {
        match kind {
            SignalKind::EnterLong => Self::EnterLong,
            SignalKind::EnterShort => Self::EnterShort,
            SignalKind::Exit => Self::Exit,
        }
    }
}

impl From<BridgeSignalKind> for SignalKind {
    fn from(kind: BridgeSignalKind) -> Self {
        match kind {
            BridgeSignalKind::EnterLong => SignalKind::EnterLong,
            BridgeSignalKind::EnterShort => SignalKind::EnterShort,
            BridgeSignalKind::Exit => SignalKind::Exit,
        }
    }
}

/// Candidate signal emitted by the EA. Never an order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BridgeSignal {
    pub symbol: String,
    pub kind: BridgeSignalKind,
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sl: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
}

impl BridgeSignal {
    /// Attaches the authenticated client id as the EA name.
    #[must_use]
    pub fn to_domain_signal(&self, ea: &str) -> Signal {
        Signal {
            ea: ea.to_string(),
            symbol: self.symbol.clone(),
            kind: self.kind.into(),
            confidence: self.confidence,
            sl: self.sl,
            tp: self.tp,
            rationale: self.rationale.clone(),
        }
    }
}

/// Error payload in either direction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeErrorPayload {
    pub code: String,
    pub message: String,
}
