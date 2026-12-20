//! Shared domain types for the Aegis-MT pipeline.

pub mod id;
pub mod types;

pub use id::TraceId;
pub use types::{
    Bar, Fill, LlmAdvisory, Order, OrderRequest, OrderSide, OrderStatus, OrderType, Position,
    RiskDecision, Signal, SignalKind, Tick,
};
