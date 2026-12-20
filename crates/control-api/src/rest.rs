//! The REST and WebSocket adapter.
//!
//! REST paths mirror the command names one-for-one:
//!
//! | Command | REST |
//! | --- | --- |
//! | `GetStatus` | `GET /api/v1/status` |
//! | `Pause` | `POST /api/v1/pause` |
//! | `Resume` | `POST /api/v1/resume` |
//! | `FlattenAll` | `POST /api/v1/flatten` |
//! | `GetConfig` | `GET /api/v1/config` |
//! | `PatchRiskConfig` | `PATCH /api/v1/config/risk` |
//! | `RunBacktest` | `POST /api/v1/backtest` |
//! | `ValidateStrategy` | `POST /api/v1/validate` |
//! | `ArmLive` | `POST /api/v1/arm-live` |
//! | `DisarmLive` | `POST /api/v1/disarm-live` |
//! | `GetAudit` | `GET /api/v1/audit` |
//! | `StreamEvents` | `WS /api/v1/events` |
//! | `StreamLogs` | `WS /api/v1/logs` |

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

use crate::model::{AuditQuery, RiskConfigPatch, level_at_least};
use crate::service::ControlError;

/// Shared router state: the control service.
#[derive(Clone)]
pub struct RestState {
    pub service: Arc<dyn crate::service::ControlService>,
}

/// Builds the REST + WebSocket router.
///
/// The bearer token is enforced by middleware over the `/api` prefix, so every
/// command needs the same header.
pub fn router(service: Arc<dyn crate::service::ControlService>, token: &str) -> Router {
    let state = RestState { service };

    let api = Router::new()
        .route("/api/v1/status", get(get_status))
        .route("/api/v1/pause", post(pause))
        .route("/api/v1/resume", post(resume))
        .route("/api/v1/flatten", post(flatten_all))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/config/risk", patch(patch_risk_config))
        .route("/api/v1/backtest", post(run_backtest))
        .route("/api/v1/validate", post(validate_strategy))
        .route("/api/v1/arm-live", post(arm_live))
        .route("/api/v1/disarm-live", post(disarm_live))
        .route("/api/v1/audit", get(get_audit))
        .route("/api/v1/events", get(stream_events))
        .route("/api/v1/logs", get(stream_logs))
        .route("/api/v1/commands", get(command_socket));

    // The bearer token guards the command surface. The health probe stays
    // open so a supervisor can check liveness without holding a secret.
    let api = api.layer(axum::middleware::from_fn_with_state(
        Arc::<str>::from(token),
        crate::auth::require_bearer,
    ));

    // The WebUI shell and its static assets are public; all data comes from
    // the bearer-guarded API above.
    Router::new()
        .merge(api)
        .route("/healthz", get(healthz))
        .route("/ui", get(crate::webui::serve_asset))
        .route("/ui/", get(crate::webui::serve_asset))
        .route("/ui/{*path}", get(crate::webui::serve_asset))
        .with_state(state)
}

/// A ready-to-serve REST router.
pub type RestRouter = Router;

/// Serves the REST router.
pub async fn serve_rest(
    addr: SocketAddr,
    service: Arc<dyn crate::service::ControlService>,
    token: String,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), std::io::Error> {
    let app = router(service, &token);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown)
        .await
}

fn error_response(err: &ControlError) -> Response {
    let status = match err {
        ControlError::NotPermitted(_) => StatusCode::PRECONDITION_FAILED,
        ControlError::Invalid(_) => StatusCode::BAD_REQUEST,
        ControlError::NotFound(_) => StatusCode::NOT_FOUND,
        ControlError::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (
        status,
        Json(serde_json::json!({ "error": err.to_string() })),
    )
        .into_response()
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn get_status(State(state): State<RestState>) -> Response {
    match state.service.get_status().await {
        Ok(status) => Json(status).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn pause(State(state): State<RestState>) -> Response {
    match state.service.pause().await {
        Ok(result) => Json(result).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn resume(State(state): State<RestState>) -> Response {
    match state.service.resume().await {
        Ok(result) => Json(result).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn flatten_all(State(state): State<RestState>) -> Response {
    match state.service.flatten_all().await {
        Ok(result) => Json(result).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn get_config(State(state): State<RestState>) -> Response {
    match state.service.get_config().await {
        Ok(config) => Json(serde_json::json!({ "config": config })).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn patch_risk_config(
    State(state): State<RestState>,
    Json(patch): Json<RiskConfigPatch>,
) -> Response {
    match state.service.patch_risk_config(patch).await {
        Ok(config) => {
            Json(serde_json::json!({ "risk_config": config, "detail": "updated" })).into_response()
        }
        Err(e) => error_response(&e),
    }
}

#[derive(Debug, Deserialize)]
struct BacktestBody {
    #[serde(default)]
    strategy_path: String,
    #[serde(default)]
    tick_source: String,
    #[serde(default)]
    seed: i64,
}

async fn run_backtest(
    State(state): State<RestState>,
    body: Option<Json<BacktestBody>>,
) -> Response {
    let body = body.map_or_else(
        || BacktestBody {
            strategy_path: String::new(),
            tick_source: String::new(),
            seed: 0,
        },
        |Json(b)| b,
    );
    match state
        .service
        .run_backtest(&body.strategy_path, &body.tick_source, body.seed)
        .await
    {
        Ok(report) => Json(report).into_response(),
        Err(e) => error_response(&e),
    }
}

#[derive(Debug, Deserialize)]
struct ValidateBody {
    #[serde(default)]
    strategy_path: String,
}

async fn validate_strategy(
    State(state): State<RestState>,
    body: Option<Json<ValidateBody>>,
) -> Response {
    let path = body.map(|Json(b)| b.strategy_path).unwrap_or_default();
    match state.service.validate_strategy(&path).await {
        Ok(result) => Json(result).into_response(),
        Err(e) => error_response(&e),
    }
}

#[derive(Debug, Deserialize)]
struct ArmBody {
    #[serde(default)]
    confirm_token: String,
}

async fn arm_live(State(state): State<RestState>, body: Option<Json<ArmBody>>) -> Response {
    let token = body.map(|Json(b)| b.confirm_token).unwrap_or_default();
    match state.service.arm_live(&token).await {
        Ok(report) => Json(report).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn disarm_live(State(state): State<RestState>) -> Response {
    match state.service.disarm_live().await {
        Ok(report) => Json(report).into_response(),
        Err(e) => error_response(&e),
    }
}

#[derive(Debug, Deserialize)]
struct AuditParams {
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    limit: Option<u64>,
    #[serde(default)]
    trace_id: Option<String>,
}

async fn get_audit(State(state): State<RestState>, Query(params): Query<AuditParams>) -> Response {
    let query = AuditQuery {
        table: params.table,
        limit: params.limit,
        trace_id: params.trace_id,
    };
    match state.service.get_audit(query).await {
        Ok(rows) => Json(serde_json::json!({ "rows": rows })).into_response(),
        Err(e) => error_response(&e),
    }
}

async fn stream_events(State(state): State<RestState>, upgrade: WebSocketUpgrade) -> Response {
    let rx = state.service.subscribe_events();
    upgrade.on_upgrade(move |socket| pump_events(socket, rx))
}

async fn pump_events(mut socket: WebSocket, rx: broadcast::Receiver<crate::model::StreamEvent>) {
    let mut stream = BroadcastStream::new(rx);
    while let Some(item) = stream.next().await {
        let Ok(event) = item else { continue };
        let Ok(text) = serde_json::to_string(&event) else {
            continue;
        };
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}

#[derive(Debug, Deserialize)]
struct LogParams {
    #[serde(default)]
    level: Option<String>,
}

async fn stream_logs(
    State(state): State<RestState>,
    Query(params): Query<LogParams>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let minimum = params.level.unwrap_or_default();
    let rx = state.service.subscribe_logs();
    upgrade.on_upgrade(move |socket| pump_logs(socket, rx, minimum))
}

async fn pump_logs(
    mut socket: WebSocket,
    rx: broadcast::Receiver<crate::model::LogLine>,
    minimum: String,
) {
    let mut stream = BroadcastStream::new(rx);
    while let Some(item) = stream.next().await {
        let Ok(line) = item else { continue };
        if !minimum.is_empty() && !level_at_least(&line.level, &minimum) {
            continue;
        }
        let Ok(text) = serde_json::to_string(&line) else {
            continue;
        };
        if socket.send(Message::Text(text.into())).await.is_err() {
            return;
        }
    }
}

/// The WebSocket command endpoint.
///
/// The client sends `{"command": "<Name>", "params": {...}}` and receives
/// `{"command": "<Name>", "ok": true, "result": {...}}`. This exposes exactly
/// the same command set as gRPC and REST.
async fn command_socket(State(state): State<RestState>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(move |socket| pump_commands(socket, state.service))
}

async fn pump_commands(mut socket: WebSocket, service: Arc<dyn crate::service::ControlService>) {
    while let Some(Ok(message)) = socket.recv().await {
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Close(_) => return,
            _ => continue,
        };
        let response = match serde_json::from_str::<crate::command::CommandRequest>(&text) {
            Ok(request) => crate::command::dispatch(service.as_ref(), &request).await,
            Err(e) => crate::command::CommandResponse::err("", format!("malformed request: {e}")),
        };
        let Ok(payload) = serde_json::to_string(&response) else {
            continue;
        };
        if socket.send(Message::Text(payload.into())).await.is_err() {
            return;
        }
    }
}
