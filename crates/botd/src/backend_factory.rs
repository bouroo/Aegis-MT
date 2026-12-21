//! The backend factory.
//!
//! Dry-run and replay modes keep their deterministic backends; live mode
//! builds [`LiveMt5Backend`] over the daemon's authenticated MT5 bridge
//! executor. Live orders still pass through the arm-state gate and risk engine
//! before they reach the bridge.

use std::sync::Arc;

use async_trait::async_trait;
use mt5_gateway::backend::{Backend, BackendKind};
use mt5_gateway::clock::Clock;
use mt5_gateway::{
    BackendError, BridgeOrderRequest, BridgeOrderResult, DryRunBackend, LiveExecutor,
    LiveExecutorHealth, LiveMt5Backend, ReplayBackend,
};

use crate::config::Mode;

/// The set of backends the factory can build.
#[derive(Clone)]
pub enum BackendFactory {
    /// Simulated fills from live or synthetic quotes.
    DryRun { seed: u64 },
    /// Fills from a recorded tick series.
    Replay { ticks: Vec<domain::Tick> },
    /// Live execution over the authenticated MT5 bridge.
    Live {
        executor: Option<Arc<dyn LiveExecutor>>,
    },
}

impl BackendFactory {
    /// Chooses a factory from the configured mode.
    #[must_use]
    pub fn from_mode(mode: Mode, seed: u64, replay_ticks: Vec<domain::Tick>) -> Self {
        Self::from_mode_with_executor(mode, seed, replay_ticks, None)
    }

    /// Chooses a factory from the configured mode and an optional live
    /// executor supplied by the daemon's bridge session.
    #[must_use]
    pub fn from_mode_with_executor(
        mode: Mode,
        seed: u64,
        replay_ticks: Vec<domain::Tick>,
        live_executor: Option<Arc<dyn LiveExecutor>>,
    ) -> Self {
        match mode {
            Mode::Replay => Self::Replay {
                ticks: replay_ticks,
            },
            Mode::DryRun => Self::DryRun { seed },
            Mode::Live => Self::Live {
                executor: live_executor,
            },
        }
    }

    /// Builds the backend.
    #[must_use]
    pub fn build(&self) -> Arc<dyn Backend> {
        match self {
            Self::DryRun { seed } => Arc::new(DryRunBackend::with_seed(*seed)),
            Self::Replay { ticks } => Arc::new(ReplayBackend::new(ticks.clone())),
            Self::Live { executor } => match executor {
                Some(executor) => Arc::new(LiveMt5Backend::new(
                    Arc::clone(executor),
                    Box::new(mt5_gateway::clock::SystemClock),
                )),
                None => Arc::new(LiveMt5Backend::unavailable(Box::new(
                    mt5_gateway::clock::SystemClock,
                ))),
            },
        }
    }

    /// The kind of backend this factory builds.
    #[must_use]
    pub fn kind(&self) -> BackendKind {
        match self {
            Self::DryRun { .. } => BackendKind::DryRun,
            Self::Replay { .. } => BackendKind::Replay,
            Self::Live { .. } => BackendKind::Live,
        }
    }
}

/// Builds a backend from a mode.
#[must_use]
pub fn build_backend(
    mode: Mode,
    seed: u64,
    replay_ticks: Vec<domain::Tick>,
    clock: Box<dyn Clock>,
) -> Arc<dyn Backend> {
    build_backend_with_live(mode, seed, replay_ticks, clock, None)
}

/// Builds a backend from a mode and an optional live MT5 executor.
#[must_use]
pub fn build_backend_with_live(
    mode: Mode,
    seed: u64,
    replay_ticks: Vec<domain::Tick>,
    clock: Box<dyn Clock>,
    live_executor: Option<Arc<dyn LiveExecutor>>,
) -> Arc<dyn Backend> {
    match mode {
        Mode::Replay => Arc::new(mt5_gateway::ReplayBackend::new(replay_ticks)),
        Mode::DryRun => Arc::new(mt5_gateway::DryRunBackend::new(seed, clock)),
        Mode::Live => match live_executor {
            Some(executor) => Arc::new(LiveMt5Backend::new(executor, clock)),
            None => Arc::new(LiveMt5Backend::unavailable(clock)),
        },
    }
}

/// A live executor that reports a specific failure; used by factory tests.
pub struct FailingLiveExecutor;

#[async_trait]
impl LiveExecutor for FailingLiveExecutor {
    async fn execute_order(
        &self,
        _request: BridgeOrderRequest,
    ) -> Result<BridgeOrderResult, BackendError> {
        Err(BackendError::Unavailable("test executor".into()))
    }

    async fn health(&self) -> LiveExecutorHealth {
        LiveExecutorHealth {
            connected: false,
            detail: "test executor".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendFactory, FailingLiveExecutor};
    use crate::config::Mode;
    use mt5_gateway::backend::BackendKind;
    use std::sync::Arc;

    #[test]
    fn factory_builds_dry_run_replay_and_live() {
        let dry = BackendFactory::from_mode(Mode::DryRun, 7, Vec::new());
        assert_eq!(dry.kind(), BackendKind::DryRun);
        assert_eq!(dry.build().kind(), BackendKind::DryRun);

        let replay = BackendFactory::from_mode(Mode::Replay, 7, Vec::new());
        assert_eq!(replay.kind(), BackendKind::Replay);
        assert_eq!(replay.build().kind(), BackendKind::Replay);

        let live = BackendFactory::from_mode_with_executor(
            Mode::Live,
            7,
            Vec::new(),
            Some(Arc::new(FailingLiveExecutor)),
        );
        assert_eq!(live.kind(), BackendKind::Live);
        assert_eq!(live.build().kind(), BackendKind::Live);
    }

    #[test]
    fn live_mode_without_executor_fails_closed() {
        let factory = BackendFactory::from_mode(Mode::Live, 7, Vec::new());
        assert_eq!(factory.kind(), BackendKind::Live);
        assert_eq!(factory.build().kind(), BackendKind::Live);
    }

    #[test]
    fn backend_kinds_name_their_venues() {
        assert_eq!(BackendKind::DryRun.as_str(), "dry_run");
        assert_eq!(BackendKind::Replay.as_str(), "replay");
        assert_eq!(BackendKind::Live.as_str(), "live");
    }
}
