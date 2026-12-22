//! The gRPC adapter.
//!
//! Every method is a one-line translation of the [`ControlService`] call into
//! its protobuf message. No business logic lives here.

use std::sync::Arc;

use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::{Stream, StreamExt};
use tonic::{Request, Response, Status};

use crate::model::{
    ArmStateSnapshot, AuditQuery, LogLine, ModeSnapshot, RiskConfigPatch, StreamEvent,
    level_at_least,
};
use crate::pb;
use crate::service::{ControlError, ControlService};

/// gRPC implementation of the control service.
pub struct GrpcService {
    inner: Arc<dyn ControlService>,
}

impl GrpcService {
    /// Wraps a control service for gRPC exposure.
    #[must_use]
    pub fn new(inner: Arc<dyn ControlService>) -> Self {
        Self { inner }
    }
}

fn to_status(err: ControlError) -> Status {
    match err {
        ControlError::NotPermitted(msg) => Status::failed_precondition(msg),
        ControlError::Invalid(msg) => Status::invalid_argument(msg),
        ControlError::NotFound(msg) => Status::not_found(msg),
        ControlError::Internal(msg) => Status::internal(msg),
    }
}

fn mode_to_pb(mode: ModeSnapshot) -> i32 {
    match mode {
        ModeSnapshot::DryRun => pb::Mode::DryRun as i32,
        ModeSnapshot::Replay => pb::Mode::Replay as i32,
        ModeSnapshot::Live => pb::Mode::Live as i32,
    }
}

fn arm_to_pb(state: ArmStateSnapshot) -> i32 {
    match state {
        ArmStateSnapshot::Disarmed => pb::ArmState::Disarmed as i32,
        ArmStateSnapshot::Armed => pb::ArmState::Armed as i32,
    }
}

#[tonic::async_trait]
impl pb::control_server::Control for GrpcService {
    async fn get_status(
        &self,
        _request: Request<pb::GetStatusRequest>,
    ) -> Result<Response<pb::GetStatusResponse>, Status> {
        let status = self.inner.get_status().await.map_err(to_status)?;
        Ok(Response::new(pb::GetStatusResponse {
            mode: mode_to_pb(status.mode),
            arm_state: arm_to_pb(status.arm_state),
            paused: status.paused,
            locked: status.locked,
            equity: status.equity,
            tick_count: i64::try_from(status.tick_count).unwrap_or(i64::MAX),
            signal_count: i64::try_from(status.signal_count).unwrap_or(i64::MAX),
            order_count: i64::try_from(status.order_count).unwrap_or(i64::MAX),
            fill_count: i64::try_from(status.fill_count).unwrap_or(i64::MAX),
            veto_count: i64::try_from(status.veto_count).unwrap_or(i64::MAX),
            backend: status.backend,
            loaded_eas: status.loaded_eas,
            positions: status
                .positions
                .into_iter()
                .map(|p| pb::Position {
                    symbol: p.symbol,
                    side: p.side,
                    volume: p.volume,
                    avg_price: p.avg_price,
                    sl: p.sl,
                    tp: p.tp,
                })
                .collect(),
            uptime_ms: status.uptime_ms,
            version: status.version,
        }))
    }

    async fn pause(
        &self,
        _request: Request<pb::PauseRequest>,
    ) -> Result<Response<pb::PauseResponse>, Status> {
        let result = self.inner.pause().await.map_err(to_status)?;
        Ok(Response::new(pb::PauseResponse {
            paused: result.paused,
            detail: result.detail,
        }))
    }

    async fn resume(
        &self,
        _request: Request<pb::ResumeRequest>,
    ) -> Result<Response<pb::ResumeResponse>, Status> {
        let result = self.inner.resume().await.map_err(to_status)?;
        Ok(Response::new(pb::ResumeResponse {
            paused: result.paused,
            locked: result.locked,
            detail: result.detail,
        }))
    }

    async fn flatten_all(
        &self,
        _request: Request<pb::FlattenAllRequest>,
    ) -> Result<Response<pb::FlattenAllResponse>, Status> {
        let result = self.inner.flatten_all().await.map_err(to_status)?;
        Ok(Response::new(pb::FlattenAllResponse {
            closed: i32::try_from(result.closed).unwrap_or(i32::MAX),
            detail: result.detail,
        }))
    }

    async fn get_config(
        &self,
        _request: Request<pb::GetConfigRequest>,
    ) -> Result<Response<pb::GetConfigResponse>, Status> {
        let config = self.inner.get_config().await.map_err(to_status)?;
        Ok(Response::new(pb::GetConfigResponse {
            config_json: config,
        }))
    }

    async fn patch_risk_config(
        &self,
        request: Request<pb::PatchRiskConfigRequest>,
    ) -> Result<Response<pb::PatchRiskConfigResponse>, Status> {
        let patch: RiskConfigPatch = serde_json::from_str(&request.get_ref().risk_config_json)
            .map_err(|e| Status::invalid_argument(format!("invalid risk config JSON: {e}")))?;
        let config = self
            .inner
            .patch_risk_config(patch)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::PatchRiskConfigResponse {
            risk_config_json: config,
            detail: "risk configuration updated".to_string(),
        }))
    }

    async fn run_backtest(
        &self,
        request: Request<pb::RunBacktestRequest>,
    ) -> Result<Response<pb::RunBacktestResponse>, Status> {
        let req = request.get_ref();
        let report = self
            .inner
            .run_backtest(&req.strategy_path, &req.tick_source, req.seed)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::RunBacktestResponse {
            signals: i64::try_from(report.signals).unwrap_or(i64::MAX),
            orders: i64::try_from(report.orders).unwrap_or(i64::MAX),
            fills: i64::try_from(report.fills).unwrap_or(i64::MAX),
            vetoes: i64::try_from(report.vetoes).unwrap_or(i64::MAX),
            detail: report.detail,
        }))
    }

    async fn validate_strategy(
        &self,
        request: Request<pb::ValidateStrategyRequest>,
    ) -> Result<Response<pb::ValidateStrategyResponse>, Status> {
        let validation = self
            .inner
            .validate_strategy(&request.get_ref().strategy_path)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::ValidateStrategyResponse {
            valid: validation.valid,
            errors: validation.errors,
            subscriptions: validation.subscriptions,
        }))
    }

    async fn arm_live(
        &self,
        request: Request<pb::ArmLiveRequest>,
    ) -> Result<Response<pb::ArmLiveResponse>, Status> {
        let report = self
            .inner
            .arm_live(&request.get_ref().confirm_token)
            .await
            .map_err(to_status)?;
        Ok(Response::new(pb::ArmLiveResponse {
            arm_state: arm_to_pb(report.arm_state),
            ttl_ms: report.ttl_ms,
            detail: report.detail,
        }))
    }

    async fn disarm_live(
        &self,
        _request: Request<pb::DisarmLiveRequest>,
    ) -> Result<Response<pb::DisarmLiveResponse>, Status> {
        let report = self.inner.disarm_live().await.map_err(to_status)?;
        Ok(Response::new(pb::DisarmLiveResponse {
            arm_state: arm_to_pb(report.arm_state),
            detail: report.detail,
        }))
    }

    async fn get_audit(
        &self,
        request: Request<pb::GetAuditRequest>,
    ) -> Result<Response<pb::GetAuditResponse>, Status> {
        let req = request.get_ref();
        let query = AuditQuery {
            table: (!req.table.is_empty()).then(|| req.table.clone()),
            limit: (req.limit > 0).then_some(u64::try_from(req.limit).unwrap_or(u64::MAX)),
            trace_id: (!req.trace_id.is_empty()).then(|| req.trace_id.clone()),
        };
        let rows = self.inner.get_audit(query).await.map_err(to_status)?;
        Ok(Response::new(pb::GetAuditResponse {
            rows_json: rows.into_iter().map(|r| r.json).collect(),
        }))
    }

    type StreamEventsStream = BoxStream<pb::PipelineEvent>;

    async fn stream_events(
        &self,
        _request: Request<pb::StreamEventsRequest>,
    ) -> Result<Response<Self::StreamEventsStream>, Status> {
        let rx = self.inner.subscribe_events();
        let stream = BroadcastStream::new(rx).filter_map(|item| match item {
            Ok(event) => Some(Ok(event_to_pb(event))),
            Err(_) => None,
        });
        Ok(Response::new(Box::pin(stream)))
    }

    type StreamLogsStream = BoxStream<pb::LogRecord>;

    async fn stream_logs(
        &self,
        request: Request<pb::StreamLogsRequest>,
    ) -> Result<Response<Self::StreamLogsStream>, Status> {
        let min_level = request.get_ref().level.clone();
        let rx = self.inner.subscribe_logs();
        let stream = BroadcastStream::new(rx).filter_map(move |item| match item {
            Ok(line) => {
                if !min_level.is_empty() && !level_at_least(&line.level, &min_level) {
                    return None;
                }
                Some(Ok(log_to_pb(line)))
            }
            Err(_) => None,
        });
        Ok(Response::new(Box::pin(stream)))
    }
}

/// Type alias for a boxed tonic stream.
pub type BoxStream<T> = std::pin::Pin<Box<dyn Stream<Item = Result<T, Status>> + Send + 'static>>;

fn event_to_pb(event: StreamEvent) -> pb::PipelineEvent {
    pb::PipelineEvent {
        stage: event.stage,
        trace_id: event.trace_id,
        ts: event.ts,
        payload_json: event.payload_json,
    }
}

fn log_to_pb(line: LogLine) -> pb::LogRecord {
    pb::LogRecord {
        level: line.level,
        target: line.target,
        message: line.message,
        ts: line.ts,
    }
}

/// Builds a tonic interceptor that enforces the bearer token on every RPC.
pub fn bearer_interceptor(
    token: &str,
) -> impl Fn(Request<()>) -> Result<Request<()>, Status> + Clone + Send + Sync + 'static {
    let expected = Arc::<str>::from(token);
    move |request: Request<()>| {
        let header = request
            .metadata()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| Status::unauthenticated("missing authorization metadata"))?;
        match crate::auth::check_header(header, &expected) {
            Ok(_) => Ok(request),
            Err(crate::auth::AuthError::Missing | crate::auth::AuthError::Malformed) => {
                Err(Status::unauthenticated("malformed authorization metadata"))
            }
            Err(crate::auth::AuthError::Invalid) => {
                Err(Status::permission_denied("invalid bearer token"))
            }
        }
    }
}

/// Serves the gRPC control service with bearer-token authentication.
pub async fn serve_grpc(
    addr: std::net::SocketAddr,
    service: Arc<dyn ControlService>,
    token: String,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), tonic::transport::Error> {
    let server = pb::control_server::ControlServer::with_interceptor(
        GrpcService::new(service),
        bearer_interceptor(&token),
    );
    tonic::transport::Server::builder()
        .add_service(server)
        .serve_with_shutdown(addr, shutdown)
        .await
}

/// Broadcast channel capacity for event and log streams.
pub const STREAM_CAPACITY: usize = 1024;

/// Creates a broadcast channel for pipeline events.
pub fn event_channel() -> broadcast::Sender<StreamEvent> {
    broadcast::channel(STREAM_CAPACITY).0
}
