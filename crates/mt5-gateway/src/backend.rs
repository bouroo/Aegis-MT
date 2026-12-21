use async_trait::async_trait;
use domain::{Fill, Order, OrderRequest, Tick};
use thiserror::Error;

/// Errors surfaced by a backend operation.
#[derive(Debug, Error)]
pub enum BackendError {
    #[error("backend rejected order: {0}")]
    Rejected(String),
    #[error("backend unavailable: {0}")]
    Unavailable(String),
    #[error("unknown order {0}")]
    UnknownOrder(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

/// Which backend implementation is in use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendKind {
    DryRun,
    Replay,
    Live,
}

impl BackendKind {
    /// Stable lowercase name used in status output and audit rows.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DryRun => "dry_run",
            Self::Replay => "replay",
            Self::Live => "live",
        }
    }
}

/// Health of a backend connection.
#[derive(Debug, Clone, PartialEq)]
pub struct HealthStatus {
    pub kind: BackendKind,
    pub connected: bool,
    pub detail: String,
}

/// Outcome of submitting an order.
#[derive(Debug, Clone, PartialEq)]
pub struct FillReport {
    pub order: Order,
    pub fill: Option<Fill>,
}

/// An execution venue.
///
/// Implementations must be deterministic for the same inputs so replay results
/// are reproducible.
#[async_trait]
pub trait Backend: Send + Sync {
    /// Which implementation this is.
    fn kind(&self) -> BackendKind;

    /// Health snapshot.
    async fn health(&self) -> HealthStatus;

    /// Submit an order request.
    async fn submit_order(&self, req: OrderRequest) -> Result<FillReport, BackendError>;

    /// Current open positions.
    async fn positions(&self) -> Result<Vec<domain::Position>, BackendError>;

    /// Next market tick, if the backend is streaming one.
    async fn next_tick(&self) -> Result<Option<Tick>, BackendError>;

    /// Publishes a quote received from an external feed, such as the M2
    /// bridge. Backends that derive prices from their own stream ignore it.
    fn publish_tick(&self, _tick: &Tick) {}
}
