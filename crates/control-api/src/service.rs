//! The transport-agnostic control service.
//!
//! Every command lives here exactly once. The gRPC and REST/WebSocket adapters
//! are mechanical translations of this trait, which is what makes the
//! conformance suite meaningful: it exercises the same trait through three
//! different wire formats.

use std::sync::Arc;

use thiserror::Error;
use tokio::sync::broadcast;

use crate::model::{
    ArmReport, ArmStateSnapshot, AuditQuery, AuditRow, BacktestReport, FlattenReport, LogLine,
    ModeSnapshot, PausedSnapshot, ResumedSnapshot, RiskConfigPatch, StatusSnapshot,
    StrategyValidation, StreamEvent,
};

/// Failure of a control command.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ControlError {
    #[error("not permitted: {0}")]
    NotPermitted(String),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("internal error: {0}")]
    Internal(String),
}

/// The command set, independent of transport.
///
/// Implementations are expected to be safe to call concurrently.
#[async_trait::async_trait]
pub trait ControlService: Send + Sync {
    /// Full pipeline status.
    async fn get_status(&self) -> Result<StatusSnapshot, ControlError>;

    /// Stop opening new positions.
    async fn pause(&self) -> Result<PausedSnapshot, ControlError>;

    /// Resume trading after a pause.
    async fn resume(&self) -> Result<ResumedSnapshot, ControlError>;

    /// Close all positions and cancel pending orders.
    async fn flatten_all(&self) -> Result<FlattenReport, ControlError>;

    /// The effective configuration, as JSON.
    async fn get_config(&self) -> Result<String, ControlError>;

    /// Patch the risk configuration.
    async fn patch_risk_config(&self, patch: RiskConfigPatch) -> Result<String, ControlError>;

    /// Run a strategy over recorded ticks.
    async fn run_backtest(
        &self,
        strategy_path: &str,
        tick_source: &str,
        seed: i64,
    ) -> Result<BacktestReport, ControlError>;

    /// Load and check a strategy file without running it.
    async fn validate_strategy(
        &self,
        strategy_path: &str,
    ) -> Result<StrategyValidation, ControlError>;

    /// Arm live trading for a bounded TTL.
    async fn arm_live(&self, confirm_token: &str) -> Result<ArmReport, ControlError>;

    /// Disarm live trading.
    async fn disarm_live(&self) -> Result<ArmReport, ControlError>;

    /// Query the audit store.
    async fn get_audit(&self, query: AuditQuery) -> Result<Vec<AuditRow>, ControlError>;

    /// Subscribe to pipeline events.
    fn subscribe_events(&self) -> broadcast::Receiver<StreamEvent>;

    /// Subscribe to log lines.
    fn subscribe_logs(&self) -> broadcast::Receiver<LogLine>;

    /// The mode the daemon runs in.
    fn mode(&self) -> ModeSnapshot;

    /// The current arm state.
    fn arm_state(&self) -> ArmStateSnapshot;
}

/// A shared handle to the control service.
pub type SharedControl = Arc<dyn ControlService>;
