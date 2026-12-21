//! The Aegis-MT daemon.
//!
//! `botd` owns the pipeline, the audit store, the arm-state machine, and the
//! control API. It is the only binary that talks to backends.

pub mod arm;
pub mod audit;
pub mod backend_factory;
pub mod bridge;
pub mod config;
pub mod control;
pub mod orchestrator;
pub mod scoring;
pub mod service;

pub use arm::{ArmState, ArmStateMachine};
pub use audit::{AuditError, AuditRow, AuditStore};
pub use backend_factory::{BackendFactory, build_backend, build_backend_with_live};
pub use config::{AegisConfig, ConfigError, DecisionConfig, LlmConfig, ScoringConfig};
pub use control::{DaemonControlService, RiskPatch};
pub use orchestrator::{Orchestrator, PipelineCounters};
pub use scoring::{ModelProvenance, ScoringEngine, ScoringWeights, SignalProvenance};
pub use service::Daemon;
