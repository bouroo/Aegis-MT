//! Conformance suite: the same command set over gRPC, REST, and WebSocket.
//!
//! The suite drives one command per transport and asserts that all three
//! produce the same observable outcome. That is the only way to prove the
//! adapters cannot drift apart.

use std::net::SocketAddr;
use std::sync::Arc;

use control_api::model::{AuditQuery, RiskConfigPatch};
use control_api::pb;
use control_api::service::ControlService;
use tokio::sync::broadcast;
use tonic::transport::Channel;

/// A control service that records what it was asked to do.
struct RecordingService {
    events: broadcast::Sender<control_api::model::StreamEvent>,
    logs: broadcast::Sender<control_api::model::LogLine>,
    paused: std::sync::atomic::AtomicBool,
    armed: std::sync::atomic::AtomicBool,
}

impl RecordingService {
    fn new() -> Arc<Self> {
        let (events, _) = broadcast::channel(64);
        let (logs, _) = broadcast::channel(64);
        Arc::new(Self {
            events,
            logs,
            paused: std::sync::atomic::AtomicBool::new(false),
            armed: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

#[async_trait::async_trait]
impl ControlService for RecordingService {
    async fn get_status(
        &self,
    ) -> Result<control_api::model::StatusSnapshot, control_api::ControlError> {
        Ok(control_api::model::StatusSnapshot {
            mode: control_api::model::ModeSnapshot::DryRun,
            arm_state: if self.armed.load(std::sync::atomic::Ordering::SeqCst) {
                control_api::model::ArmStateSnapshot::Armed
            } else {
                control_api::model::ArmStateSnapshot::Disarmed
            },
            paused: self.paused.load(std::sync::atomic::Ordering::SeqCst),
            locked: false,
            equity: 100_000.0,
            tick_count: 7,
            signal_count: 3,
            order_count: 2,
            fill_count: 2,
            veto_count: 1,
            backend: "dry_run".into(),
            loaded_eas: vec!["ema_cross".into()],
            positions: vec![],
            uptime_ms: 1_234,
            version: "0.1.0".into(),
        })
    }

    async fn pause(&self) -> Result<control_api::model::PausedSnapshot, control_api::ControlError> {
        self.paused.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(control_api::model::PausedSnapshot {
            paused: true,
            detail: "paused".into(),
        })
    }

    async fn resume(
        &self,
    ) -> Result<control_api::model::ResumedSnapshot, control_api::ControlError> {
        self.paused
            .store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(control_api::model::ResumedSnapshot {
            paused: false,
            locked: false,
            detail: "resumed".into(),
        })
    }

    async fn flatten_all(
        &self,
    ) -> Result<control_api::model::FlattenReport, control_api::ControlError> {
        Ok(control_api::model::FlattenReport {
            closed: 2,
            detail: "flattened".into(),
        })
    }

    async fn get_config(&self) -> Result<String, control_api::ControlError> {
        Ok("{\"mode\":\"dry_run\"}".to_string())
    }

    async fn patch_risk_config(
        &self,
        _patch: RiskConfigPatch,
    ) -> Result<String, control_api::ControlError> {
        Ok("{\"mode\":\"dry_run\"}".to_string())
    }

    async fn run_backtest(
        &self,
        _strategy_path: &str,
        _tick_source: &str,
        _seed: i64,
    ) -> Result<control_api::model::BacktestReport, control_api::ControlError> {
        Ok(control_api::model::BacktestReport {
            signals: 5,
            orders: 3,
            fills: 3,
            vetoes: 1,
            detail: "backtest".into(),
        })
    }

    async fn validate_strategy(
        &self,
        _strategy_path: &str,
    ) -> Result<control_api::model::StrategyValidation, control_api::ControlError> {
        Ok(control_api::model::StrategyValidation {
            valid: true,
            errors: vec![],
            subscriptions: vec!["EURUSD".into()],
        })
    }

    async fn arm_live(
        &self,
        _confirm_token: &str,
    ) -> Result<control_api::model::ArmReport, control_api::ControlError> {
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
        Ok(control_api::model::ArmReport {
            arm_state: control_api::model::ArmStateSnapshot::Armed,
            ttl_ms: 60_000,
            detail: "armed".into(),
        })
    }

    async fn disarm_live(
        &self,
    ) -> Result<control_api::model::ArmReport, control_api::ControlError> {
        self.armed.store(false, std::sync::atomic::Ordering::SeqCst);
        Ok(control_api::model::ArmReport {
            arm_state: control_api::model::ArmStateSnapshot::Disarmed,
            ttl_ms: 0,
            detail: "disarmed".into(),
        })
    }

    async fn get_audit(
        &self,
        _query: AuditQuery,
    ) -> Result<Vec<control_api::model::AuditRow>, control_api::ControlError> {
        Ok(vec![control_api::model::AuditRow {
            table: "signals".into(),
            json: "{\"trace_id\":\"01ABC\"}".into(),
        }])
    }

    fn subscribe_events(&self) -> broadcast::Receiver<control_api::model::StreamEvent> {
        self.events.subscribe()
    }

    fn subscribe_logs(&self) -> broadcast::Receiver<control_api::model::LogLine> {
        self.logs.subscribe()
    }

    fn mode(&self) -> control_api::model::ModeSnapshot {
        control_api::model::ModeSnapshot::DryRun
    }

    fn arm_state(&self) -> control_api::model::ArmStateSnapshot {
        if self.armed.load(std::sync::atomic::Ordering::SeqCst) {
            control_api::model::ArmStateSnapshot::Armed
        } else {
            control_api::model::ArmStateSnapshot::Disarmed
        }
    }
}

const TOKEN: &str = "conformance-token";

/// The three transports, each reachable at its own address.
struct Harness {
    rest_addr: SocketAddr,
    grpc_addr: SocketAddr,
    service: Arc<RecordingService>,
}

impl Harness {
    async fn start() -> Self {
        let service = RecordingService::new();
        let rest_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let grpc_addr: SocketAddr = "127.0.0.1:0".parse().unwrap();

        let rest_listener = tokio::net::TcpListener::bind(rest_addr).await.unwrap();
        let rest_addr = rest_listener.local_addr().unwrap();
        let app = control_api::rest::router(Arc::clone(&service) as Arc<dyn ControlService>, TOKEN);
        tokio::spawn(async move {
            let _ = axum::serve(rest_listener, app).await;
        });

        let grpc_listener = tokio::net::TcpListener::bind(grpc_addr).await.unwrap();
        let grpc_addr = grpc_listener.local_addr().unwrap();
        let server = pb::control_server::ControlServer::with_interceptor(
            control_api::grpc::GrpcService::new(Arc::clone(&service) as Arc<dyn ControlService>),
            control_api::grpc::bearer_interceptor(TOKEN),
        );
        tokio::spawn(async move {
            let incoming = tokio_stream::wrappers::TcpListenerStream::new(grpc_listener);
            let _ = tonic::transport::Server::builder()
                .add_service(server)
                .serve_with_incoming(incoming)
                .await;
        });

        // Give the listeners a moment to be ready.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;

        Self {
            rest_addr,
            grpc_addr,
            service,
        }
    }
}

/// A tiny HTTP client for the REST adapter.
struct RestClient {
    base: String,
}

impl RestClient {
    fn new(addr: SocketAddr) -> Self {
        Self {
            base: format!("http://{addr}"),
        }
    }

    async fn request(&self, method: &str, path: &str, body: Option<&str>) -> (u16, String) {
        let client = reqwest::Client::new();
        let url = format!("{}{path}", self.base);
        let mut request = match method {
            "GET" => client.get(&url),
            "POST" => client.post(&url),
            "PATCH" => client.patch(&url),
            other => panic!("unsupported method {other}"),
        };
        request = request.bearer_auth(TOKEN);
        if let Some(body) = body {
            request = request
                .body(body.to_string())
                .header("content-type", "application/json");
        }
        let response = request.send().await.expect("rest request");
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        (status, text)
    }
}

type AuthedGrpcClient = pb::control_client::ControlClient<
    tonic::service::interceptor::InterceptedService<Channel, AuthInterceptor>,
>;

#[derive(Clone)]
struct AuthInterceptor {
    header: tonic::metadata::MetadataValue<tonic::metadata::Ascii>,
}

impl tonic::service::Interceptor for AuthInterceptor {
    fn call(
        &mut self,
        mut request: tonic::Request<()>,
    ) -> Result<tonic::Request<()>, tonic::Status> {
        request
            .metadata_mut()
            .insert("authorization", self.header.clone());
        Ok(request)
    }
}

/// A gRPC client for the tonic adapter carrying the test bearer token.
async fn grpc_client(addr: SocketAddr) -> AuthedGrpcClient {
    let endpoint = format!("http://{addr}");
    let channel = tonic::transport::Channel::from_shared(endpoint)
        .expect("endpoint")
        .connect()
        .await
        .expect("grpc connect");
    let header: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        format!("Bearer {TOKEN}").parse().expect("bearer header");
    pb::control_client::ControlClient::with_interceptor(channel, AuthInterceptor { header })
}

/// An unauthenticated gRPC client used to verify interceptor rejection.
async fn unauthed_grpc_client(addr: SocketAddr) -> pb::control_client::ControlClient<Channel> {
    let endpoint = format!("http://{addr}");
    let channel = tonic::transport::Channel::from_shared(endpoint)
        .expect("endpoint")
        .connect()
        .await
        .expect("grpc connect");
    pb::control_client::ControlClient::new(channel)
}

#[tokio::test]
async fn get_status_matches_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest.request("GET", "/api/v1/status", None).await;
    assert_eq!(rest_status, 200);

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_response = client.get_status(pb::GetStatusRequest {}).await.unwrap();
    let grpc = grpc_response.get_ref();

    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();

    assert_eq!(
        rest_value.get("mode").and_then(serde_json::Value::as_str),
        Some(match grpc.mode {
            x if x == pb::Mode::DryRun as i32 => "dry_run",
            x if x == pb::Mode::Replay as i32 => "replay",
            x if x == pb::Mode::Live as i32 => "live",
            _ => "unknown",
        })
    );
    assert_eq!(
        rest_value
            .get("arm_state")
            .and_then(serde_json::Value::as_str),
        Some(match grpc.arm_state {
            x if x == pb::ArmState::Armed as i32 => "armed",
            _ => "disarmed",
        })
    );
    assert_eq!(
        rest_value.get("paused"),
        Some(&serde_json::Value::Bool(grpc.paused))
    );
    assert_eq!(
        rest_value.get("locked"),
        Some(&serde_json::Value::Bool(grpc.locked))
    );
    assert_eq!(
        rest_value.get("equity").and_then(serde_json::Value::as_f64),
        Some(grpc.equity)
    );
    assert_eq!(
        rest_value
            .get("tick_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.tick_count)
    );
    assert_eq!(
        rest_value
            .get("signal_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.signal_count)
    );
    assert_eq!(
        rest_value
            .get("order_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.order_count)
    );
    assert_eq!(
        rest_value
            .get("fill_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.fill_count)
    );
    assert_eq!(
        rest_value
            .get("veto_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.veto_count)
    );
    assert_eq!(
        rest_value
            .get("backend")
            .and_then(serde_json::Value::as_str),
        Some(grpc.backend.as_str())
    );
    assert_eq!(
        rest_value
            .get("loaded_eas")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(grpc.loaded_eas.len())
    );
    assert_eq!(
        rest_value
            .get("version")
            .and_then(serde_json::Value::as_str),
        Some(grpc.version.as_str())
    );
}

#[tokio::test]
async fn pause_and_resume_match_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest.request("POST", "/api/v1/pause", None).await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    assert_eq!(
        rest_value.get("paused"),
        Some(&serde_json::Value::Bool(true))
    );

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_pause = client.pause(pb::PauseRequest {}).await.unwrap();
    assert!(grpc_pause.get_ref().paused);
    assert_eq!(
        grpc_pause.get_ref().detail,
        rest_value.get("detail").unwrap().as_str().unwrap()
    );

    let (_, rest_resume) = rest.request("POST", "/api/v1/resume", None).await;
    let rest_value: serde_json::Value = serde_json::from_str(&rest_resume).unwrap();
    assert_eq!(
        rest_value.get("paused"),
        Some(&serde_json::Value::Bool(false))
    );

    let grpc_resume = client.resume(pb::ResumeRequest {}).await.unwrap();
    assert!(!grpc_resume.get_ref().paused);
    assert_eq!(
        grpc_resume.get_ref().detail,
        rest_value.get("detail").unwrap().as_str().unwrap()
    );
}

#[tokio::test]
async fn flatten_matches_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest.request("POST", "/api/v1/flatten", None).await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_flatten = client.flatten_all(pb::FlattenAllRequest {}).await.unwrap();

    assert_eq!(
        rest_value.get("closed").and_then(serde_json::Value::as_i64),
        Some(i64::from(grpc_flatten.get_ref().closed))
    );
    assert_eq!(
        rest_value.get("detail").and_then(serde_json::Value::as_str),
        Some(grpc_flatten.get_ref().detail.as_str())
    );
}

#[tokio::test]
async fn config_and_risk_patch_match_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest.request("GET", "/api/v1/config", None).await;
    assert_eq!(rest_status, 200);

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_config = client.get_config(pb::GetConfigRequest {}).await.unwrap();
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    assert_eq!(
        rest_value.get("config").and_then(serde_json::Value::as_str),
        Some(grpc_config.get_ref().config_json.as_str())
    );

    let patch = "{\"max_order_lots\":2.5}";
    let (rest_status, rest_body) = rest
        .request("PATCH", "/api/v1/config/risk", Some(patch))
        .await;
    assert_eq!(rest_status, 200);

    let grpc_patch = client
        .patch_risk_config(pb::PatchRiskConfigRequest {
            risk_config_json: patch.to_string(),
        })
        .await
        .unwrap();
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    assert_eq!(
        rest_value
            .get("risk_config")
            .and_then(serde_json::Value::as_str),
        Some(grpc_patch.get_ref().risk_config_json.as_str())
    );
}

#[tokio::test]
async fn backtest_and_validate_match_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest
        .request(
            "POST",
            "/api/v1/backtest",
            Some("{\"strategy_path\":\"x.ts\"}"),
        )
        .await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_backtest = client
        .run_backtest(pb::RunBacktestRequest {
            strategy_path: "x.ts".into(),
            tick_source: String::new(),
            seed: 0,
        })
        .await
        .unwrap();

    assert_eq!(
        rest_value
            .get("signals")
            .and_then(serde_json::Value::as_i64),
        Some(grpc_backtest.get_ref().signals)
    );
    assert_eq!(
        rest_value.get("orders").and_then(serde_json::Value::as_i64),
        Some(grpc_backtest.get_ref().orders)
    );
    assert_eq!(
        rest_value.get("fills").and_then(serde_json::Value::as_i64),
        Some(grpc_backtest.get_ref().fills)
    );
    assert_eq!(
        rest_value.get("vetoes").and_then(serde_json::Value::as_i64),
        Some(grpc_backtest.get_ref().vetoes)
    );

    let (rest_status, rest_body) = rest
        .request(
            "POST",
            "/api/v1/validate",
            Some("{\"strategy_path\":\"x.ts\"}"),
        )
        .await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();

    let grpc_validate = client
        .validate_strategy(pb::ValidateStrategyRequest {
            strategy_path: "x.ts".into(),
        })
        .await
        .unwrap();
    assert_eq!(
        rest_value.get("valid"),
        Some(&serde_json::Value::Bool(grpc_validate.get_ref().valid))
    );
    assert_eq!(
        rest_value
            .get("subscriptions")
            .and_then(serde_json::Value::as_array)
            .map(Vec::len),
        Some(grpc_validate.get_ref().subscriptions.len())
    );
}

#[tokio::test]
async fn arming_matches_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest
        .request(
            "POST",
            "/api/v1/arm-live",
            Some("{\"confirm_token\":\"t\"}"),
        )
        .await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    assert_eq!(
        rest_value
            .get("arm_state")
            .and_then(serde_json::Value::as_str),
        Some("armed")
    );

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_arm = client
        .arm_live(pb::ArmLiveRequest {
            confirm_token: "t".into(),
        })
        .await
        .unwrap();
    assert_eq!(grpc_arm.get_ref().arm_state, pb::ArmState::Armed as i32);
    assert_eq!(
        rest_value.get("ttl_ms").and_then(serde_json::Value::as_i64),
        Some(grpc_arm.get_ref().ttl_ms)
    );

    let (_, rest_body) = rest.request("POST", "/api/v1/disarm-live", None).await;
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    assert_eq!(
        rest_value
            .get("arm_state")
            .and_then(serde_json::Value::as_str),
        Some("disarmed")
    );

    let grpc_disarm = client.disarm_live(pb::DisarmLiveRequest {}).await.unwrap();
    assert_eq!(
        grpc_disarm.get_ref().arm_state,
        pb::ArmState::Disarmed as i32
    );
}

#[tokio::test]
async fn audit_matches_across_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);

    let (rest_status, rest_body) = rest.request("GET", "/api/v1/audit", None).await;
    assert_eq!(rest_status, 200);
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    let rest_rows = rest_value
        .get("rows")
        .and_then(serde_json::Value::as_array)
        .expect("rows");

    let mut client = grpc_client(harness.grpc_addr).await;
    let grpc_audit = client
        .get_audit(pb::GetAuditRequest {
            table: String::new(),
            limit: 0,
            trace_id: String::new(),
        })
        .await
        .unwrap();

    assert_eq!(rest_rows.len(), grpc_audit.get_ref().rows_json.len());
    for (rest_row, grpc_row) in rest_rows.iter().zip(grpc_audit.get_ref().rows_json.iter()) {
        let rest_json = rest_row
            .get("json")
            .and_then(serde_json::Value::as_str)
            .unwrap();
        assert_eq!(rest_json, grpc_row);
    }
}

#[tokio::test]
async fn events_stream_over_websocket_and_grpc() {
    let harness = Harness::start().await;

    // Subscribe first, so the event is not missed.
    let mut ws = connect_ws(harness.rest_addr, "/api/v1/events").await;
    let mut client = grpc_client(harness.grpc_addr).await;
    let mut grpc_stream = client
        .stream_events(pb::StreamEventsRequest {})
        .await
        .unwrap()
        .into_inner();

    let event = control_api::model::StreamEvent {
        stage: "tick".into(),
        trace_id: "01ABC".into(),
        ts: 1_700_000_000_000,
        payload_json: "{\"symbol\":\"EURUSD\"}".into(),
    };
    let _ = harness.service.events.send(event.clone());

    let ws_message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next_message())
        .await
        .expect("websocket event timed out")
        .expect("websocket error");
    let ws_value: serde_json::Value = serde_json::from_str(&ws_message).unwrap();
    assert_eq!(
        ws_value.get("stage"),
        Some(&serde_json::Value::String("tick".into()))
    );
    assert_eq!(
        ws_value.get("trace_id"),
        Some(&serde_json::Value::String("01ABC".into()))
    );

    let grpc_event = tokio::time::timeout(std::time::Duration::from_secs(5), grpc_stream.message())
        .await
        .expect("grpc event timed out")
        .expect("grpc stream error")
        .expect("grpc event");
    assert_eq!(grpc_event.stage, "tick");
    assert_eq!(grpc_event.trace_id, "01ABC");
    assert_eq!(grpc_event.payload_json, event.payload_json);
}

#[tokio::test]
async fn logs_stream_over_websocket() {
    let harness = Harness::start().await;
    let mut ws = connect_ws(harness.rest_addr, "/api/v1/logs").await;

    let line = control_api::model::LogLine {
        level: "warn".into(),
        target: "ema_cross".into(),
        message: "careful".into(),
        ts: 1_700_000_000_000,
    };
    let _ = harness.service.logs.send(line);

    let ws_message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next_message())
        .await
        .expect("websocket log timed out")
        .expect("websocket error");
    let ws_value: serde_json::Value = serde_json::from_str(&ws_message).unwrap();
    assert_eq!(
        ws_value.get("level"),
        Some(&serde_json::Value::String("warn".into()))
    );
    assert_eq!(
        ws_value.get("message"),
        Some(&serde_json::Value::String("careful".into()))
    );
}

/// The WebSocket command endpoint must expose the same command set as gRPC
/// and REST, and produce the same results.
#[tokio::test]
async fn the_websocket_command_endpoint_matches_the_other_transports() {
    let harness = Harness::start().await;
    let rest = RestClient::new(harness.rest_addr);
    let mut ws = connect_ws(harness.rest_addr, "/api/v1/commands").await;
    let mut client = grpc_client(harness.grpc_addr).await;

    // GetStatus
    let ws_status = ws_command(&mut ws, "GetStatus", serde_json::json!({})).await;
    assert!(
        ws_status
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap()
    );
    let ws_result = ws_status.get("result").cloned().unwrap();

    let (_, rest_body) = rest.request("GET", "/api/v1/status", None).await;
    let rest_value: serde_json::Value = serde_json::from_str(&rest_body).unwrap();
    let grpc_response = client.get_status(pb::GetStatusRequest {}).await.unwrap();
    let grpc = grpc_response.get_ref();

    for field in ["paused", "locked", "equity", "backend", "version"] {
        assert_eq!(
            ws_result.get(field),
            rest_value.get(field),
            "field {field} differs between the WebSocket and REST transports"
        );
    }
    assert_eq!(
        ws_result
            .get("tick_count")
            .and_then(serde_json::Value::as_i64),
        Some(grpc.tick_count)
    );
    assert_eq!(
        ws_result.get("backend").and_then(serde_json::Value::as_str),
        Some(grpc.backend.as_str())
    );

    // Pause
    let ws_pause = ws_command(&mut ws, "Pause", serde_json::json!({})).await;
    let ws_result = ws_pause.get("result").cloned().unwrap();
    let grpc_pause = client.pause(pb::PauseRequest {}).await.unwrap();
    assert_eq!(
        ws_result.get("paused"),
        Some(&serde_json::Value::Bool(grpc_pause.get_ref().paused))
    );

    // Resume
    let ws_resume = ws_command(&mut ws, "Resume", serde_json::json!({})).await;
    assert!(
        ws_resume
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap()
    );

    // FlattenAll
    let ws_flatten = ws_command(&mut ws, "FlattenAll", serde_json::json!({})).await;
    let ws_result = ws_flatten.get("result").cloned().unwrap();
    let grpc_flatten = client.flatten_all(pb::FlattenAllRequest {}).await.unwrap();
    assert_eq!(
        ws_result.get("closed").and_then(serde_json::Value::as_i64),
        Some(i64::from(grpc_flatten.get_ref().closed))
    );

    // GetConfig
    let ws_config = ws_command(&mut ws, "GetConfig", serde_json::json!({})).await;
    let ws_result = ws_config.get("result").cloned().unwrap();
    let grpc_config = client.get_config(pb::GetConfigRequest {}).await.unwrap();
    assert_eq!(
        ws_result.as_str(),
        Some(grpc_config.get_ref().config_json.as_str())
    );

    // PatchRiskConfig
    let ws_patch = ws_command(
        &mut ws,
        "PatchRiskConfig",
        serde_json::json!({"max_order_lots": 2.5}),
    )
    .await;
    assert!(
        ws_patch
            .get("ok")
            .and_then(serde_json::Value::as_bool)
            .unwrap()
    );

    // ValidateStrategy
    let ws_validate = ws_command(
        &mut ws,
        "ValidateStrategy",
        serde_json::json!({"strategy_path": "x.ts"}),
    )
    .await;
    let ws_result = ws_validate.get("result").cloned().unwrap();
    assert_eq!(ws_result.get("valid"), Some(&serde_json::Value::Bool(true)));

    // RunBacktest
    let ws_backtest = ws_command(
        &mut ws,
        "RunBacktest",
        serde_json::json!({"strategy_path": "x.ts"}),
    )
    .await;
    let ws_result = ws_backtest.get("result").cloned().unwrap();
    let grpc_backtest = client
        .run_backtest(pb::RunBacktestRequest {
            strategy_path: "x.ts".into(),
            tick_source: String::new(),
            seed: 0,
        })
        .await
        .unwrap();
    assert_eq!(
        ws_result.get("signals").and_then(serde_json::Value::as_i64),
        Some(grpc_backtest.get_ref().signals)
    );

    // ArmLive
    let ws_arm = ws_command(
        &mut ws,
        "ArmLive",
        serde_json::json!({"confirm_token": "t"}),
    )
    .await;
    let ws_result = ws_arm.get("result").cloned().unwrap();
    assert_eq!(
        ws_result
            .get("arm_state")
            .and_then(serde_json::Value::as_str),
        Some("armed")
    );

    // DisarmLive
    let ws_disarm = ws_command(&mut ws, "DisarmLive", serde_json::json!({})).await;
    let ws_result = ws_disarm.get("result").cloned().unwrap();
    assert_eq!(
        ws_result
            .get("arm_state")
            .and_then(serde_json::Value::as_str),
        Some("disarmed")
    );

    // GetAudit
    let ws_audit = ws_command(&mut ws, "GetAudit", serde_json::json!({})).await;
    let ws_result = ws_audit.get("result").cloned().unwrap();
    assert_eq!(
        ws_result.as_array().map(Vec::len),
        Some(grpc_audit_len(&mut client).await)
    );

    // An unknown command must fail cleanly rather than hang the socket.
    let unknown = ws_command(&mut ws, "NoSuchCommand", serde_json::json!({})).await;
    assert_eq!(
        unknown.get("ok").and_then(serde_json::Value::as_bool),
        Some(false)
    );
}

/// Sends one command over the WebSocket and returns the parsed response.
async fn ws_command(
    ws: &mut WsClient,
    command: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    let request = serde_json::json!({ "command": command, "params": params });
    ws.send_text(request.to_string()).await;
    let message = tokio::time::timeout(std::time::Duration::from_secs(5), ws.next_message())
        .await
        .expect("websocket command timed out")
        .expect("websocket error");
    serde_json::from_str(&message).expect("the websocket response must be JSON")
}

async fn grpc_audit_len(client: &mut AuthedGrpcClient) -> usize {
    client
        .get_audit(pb::GetAuditRequest {
            table: String::new(),
            limit: 0,
            trace_id: String::new(),
        })
        .await
        .unwrap()
        .get_ref()
        .rows_json
        .len()
}

#[tokio::test]
async fn the_webui_is_served_publicly_and_its_api_stays_guarded() {
    let harness = Harness::start().await;
    let client = reqwest::Client::new();

    // The shell is public so a browser can load it before entering a token.
    let response = client
        .get(format!("http://{}/ui/", harness.rest_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let html = response.text().await.unwrap();
    assert!(html.contains("<div id=\"root\">"), "shell HTML: {html}");
    assert!(html.contains("/ui/assets/"), "asset base path: {html}");

    // Client-side routes fall back to the shell.
    let response = client
        .get(format!("http://{}/ui/audit", harness.rest_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert!(response.text().await.unwrap().contains("<div id=\"root\">"));

    // An embedded asset is served with a JavaScript content type.
    let html = client
        .get(format!("http://{}/ui/", harness.rest_addr))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let asset = html
        .split("/ui/assets/")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("script asset name");
    let response = client
        .get(format!("http://{}/ui/assets/{asset}", harness.rest_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    assert!(
        content_type.starts_with("text/javascript"),
        "content type: {content_type}"
    );

    // The API the UI calls is still guarded.
    let response = client
        .get(format!("http://{}/api/v1/status", harness.rest_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);
}

#[tokio::test]
async fn stream_endpoints_accept_a_query_token_but_rest_does_not() {
    let harness = Harness::start().await;
    let client = reqwest::Client::new();

    // REST rejects the token via query string.
    let response = client
        .get(format!(
            "http://{}/api/v1/status?token={TOKEN}",
            harness.rest_addr
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    // The WebSocket stream accepts it (upgrade is attempted, so a 101 or a
    // WebSocket handshake error means auth passed; 401 means it did not).
    let request = tokio_tungstenite::tungstenite::client::IntoClientRequest::into_client_request(
        format!("ws://{}/api/v1/events?token={TOKEN}", harness.rest_addr),
    )
    .unwrap();
    let result = tokio_tungstenite::connect_async(request).await;
    assert!(
        result.is_ok(),
        "query token must authorize the stream: {result:?}"
    );
}

#[tokio::test]
async fn the_rest_api_rejects_a_missing_token() {
    let harness = Harness::start().await;
    let client = reqwest::Client::new();
    let response = client
        .get(format!("http://{}/api/v1/status", harness.rest_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 401);

    let response = client
        .get(format!("http://{}/api/v1/status", harness.rest_addr))
        .bearer_auth("wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 403);
}

#[tokio::test]
async fn the_grpc_api_rejects_missing_malformed_and_wrong_tokens() {
    let harness = Harness::start().await;

    let mut unauthed = unauthed_grpc_client(harness.grpc_addr).await;
    let err = unauthed
        .get_status(pb::GetStatusRequest {})
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    let channel = tonic::transport::Channel::from_shared(format!("http://{}", harness.grpc_addr))
        .unwrap()
        .connect()
        .await
        .unwrap();
    let malformed: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        "Token nope".parse().unwrap();
    let mut bad_scheme = pb::control_client::ControlClient::with_interceptor(
        channel.clone(),
        AuthInterceptor { header: malformed },
    );
    let err = bad_scheme
        .get_status(pb::GetStatusRequest {})
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::Unauthenticated);

    let wrong: tonic::metadata::MetadataValue<tonic::metadata::Ascii> =
        "Bearer wrong".parse().unwrap();
    let mut bad_token = pb::control_client::ControlClient::with_interceptor(
        channel,
        AuthInterceptor { header: wrong },
    );
    let err = bad_token
        .get_status(pb::GetStatusRequest {})
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::PermissionDenied);
}

/// A minimal WebSocket client, enough to read one text frame.
struct WsClient {
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl WsClient {
    async fn send_text(&mut self, text: String) {
        use futures_util::SinkExt;
        self.stream
            .send(tokio_tungstenite::tungstenite::Message::Text(text.into()))
            .await
            .expect("websocket send");
    }

    async fn next_message(&mut self) -> Result<String, Box<dyn std::error::Error>> {
        use futures_util::StreamExt;
        loop {
            let Some(message) = self.stream.next().await else {
                return Err("websocket closed".into());
            };
            let message = message?;
            if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
                return Ok(text.to_string());
            }
        }
    }
}

async fn connect_ws(addr: SocketAddr, path: &str) -> WsClient {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};

    let url = format!("ws://{addr}{path}");
    let mut request = url.into_client_request().expect("ws request");
    let mut header = HeaderValue::from_str(&format!("Bearer {TOKEN}")).expect("auth header");
    header.set_sensitive(true);
    request.headers_mut().insert(AUTHORIZATION, header);
    let (stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("websocket connect");
    WsClient { stream }
}
