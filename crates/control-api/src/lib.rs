//! Transport-agnostic control plane.
//!
//! [`ControlService`] is the single implementation of the command set. The gRPC
//! adapter (`tonic`) and the REST/WebSocket adapter (`axum`) are thin wrappers
//! over it, and the conformance suite runs the same commands over all three to
//! prove parity.

pub mod auth;
pub mod command;
pub mod grpc;
pub mod model;
pub mod rest;
pub mod service;
pub mod webui;

pub mod pb {
    //! Generated gRPC types.
    // The generated code is not ours to lint.
    #![allow(clippy::all, clippy::pedantic, missing_docs)]
    tonic::include_proto!("aegis.v1");
}

pub use auth::{AuthError, check_header, constant_time_eq, require_bearer};
pub use command::{COMMAND_NAMES, CommandRequest, CommandResponse};
pub use grpc::{GrpcService, bearer_interceptor, serve_grpc};
pub use model::{
    ArmReport, ArmStateSnapshot, AuditQuery, AuditRow, BacktestReport, FlattenReport, LogLine,
    ModeSnapshot, PausedSnapshot, PositionView, ResumedSnapshot, RiskConfigPatch, StatusSnapshot,
    StrategyValidation, StreamEvent,
};
pub use rest::{RestRouter, serve_rest};
pub use service::{ControlError, ControlService, SharedControl};
pub use webui::serve_asset;
