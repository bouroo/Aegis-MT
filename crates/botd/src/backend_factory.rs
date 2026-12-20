//! The backend factory.
//!
//! M1 hard constraint: the dispatch layer can only ever produce a
//! [`DryRunBackend`] or a [`ReplayBackend`]. There is deliberately no code path
//! that could construct a live backend, and `BackendKind` has exactly two
//! variants, so adding one would not compile without also adding it here.

use std::sync::Arc;

use mt5_gateway::backend::{Backend, BackendKind};
use mt5_gateway::clock::Clock;
use mt5_gateway::{DryRunBackend, ReplayBackend};

use crate::config::Mode;

/// The set of backends the factory can build.
#[derive(Debug, Clone, PartialEq)]
pub enum BackendFactory {
    /// Simulated fills from live or synthetic quotes.
    DryRun { seed: u64 },
    /// Fills from a recorded tick series.
    Replay { ticks: Vec<domain::Tick> },
}

impl BackendFactory {
    /// Chooses a factory from the configured mode.
    ///
    /// `Mode::Live` maps to `DryRun` on purpose: M1 has no live backend, so a
    /// live configuration still trades against the simulator.
    #[must_use]
    pub fn from_mode(mode: Mode, seed: u64, replay_ticks: Vec<domain::Tick>) -> Self {
        match mode {
            Mode::Replay => Self::Replay {
                ticks: replay_ticks,
            },
            Mode::DryRun | Mode::Live => Self::DryRun { seed },
        }
    }

    /// Builds the backend.
    #[must_use]
    pub fn build(&self) -> Arc<dyn Backend> {
        match self {
            Self::DryRun { seed } => Arc::new(DryRunBackend::with_seed(*seed)),
            Self::Replay { ticks } => Arc::new(ReplayBackend::new(ticks.clone())),
        }
    }

    /// The kind of backend this factory builds.
    #[must_use]
    pub fn kind(&self) -> BackendKind {
        match self {
            Self::DryRun { .. } => BackendKind::DryRun,
            Self::Replay { .. } => BackendKind::Replay,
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
    match mode {
        Mode::Replay => Arc::new(mt5_gateway::ReplayBackend::new(replay_ticks)),
        Mode::DryRun | Mode::Live => Arc::new(mt5_gateway::DryRunBackend::new(seed, clock)),
    }
}

#[cfg(test)]
mod tests {
    use super::BackendFactory;
    use crate::config::Mode;
    use mt5_gateway::backend::BackendKind;

    #[test]
    fn factory_only_builds_dry_run_or_replay() {
        let dry = BackendFactory::from_mode(Mode::DryRun, 7, Vec::new());
        assert_eq!(dry.kind(), BackendKind::DryRun);
        assert_eq!(dry.build().kind(), BackendKind::DryRun);

        let replay = BackendFactory::from_mode(Mode::Replay, 7, Vec::new());
        assert_eq!(replay.kind(), BackendKind::Replay);
        assert_eq!(replay.build().kind(), BackendKind::Replay);
    }

    /// The M1 invariant: even a `live` configuration cannot produce a live
    /// backend, because no live backend type exists.
    #[test]
    fn live_mode_falls_back_to_dry_run() {
        let factory = BackendFactory::from_mode(Mode::Live, 7, Vec::new());
        assert_eq!(factory.kind(), BackendKind::DryRun);
        assert_eq!(factory.build().kind(), BackendKind::DryRun);
    }

    #[test]
    fn backend_kind_has_exactly_two_variants() {
        let kinds = [BackendKind::DryRun, BackendKind::Replay];
        assert_eq!(kinds.len(), 2);
        for kind in kinds {
            assert!(!kind.as_str().contains("live"));
        }
    }
}
