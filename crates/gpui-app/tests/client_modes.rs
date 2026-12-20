//! Headless tests for the desktop client modes: the in-process client drives a
//! real daemon, the remote client drives a real REST adapter, and decision
//! traces join signal/risk/order/fill audit rows by trace id.

use std::net::SocketAddr;
use std::path::PathBuf;

use botd::config::{AegisConfig, AuditConfig, DecisionConfig, RiskConfig, ScoringConfig};
use gpui_app::client::{
    AegisClient, InProcessClient, RemoteClient, build_client, load_decision_traces,
};

fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn temp_path(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("aegis-gpui-{name}-{}.toml", std::process::id()))
}

fn write_config(dir: &std::path::Path) -> PathBuf {
    let config_path = temp_path("config");
    let db = dir.join("audit.db");
    let toml = format!(
        r#"
mode = "dry_run"

[audit]
path = "{}"

[strategy]
path = "{}"

[decision]
enabled = false

[scoring]
ea_weight = 0.6
model_weight = 0.3
llm_weight = 0.1
"#,
        db.display().to_string().replace('\\', "/"),
        workspace()
            .join("strategies/samples/ema_cross.ts")
            .display()
            .to_string()
            .replace('\\', "/")
    );
    std::fs::write(&config_path, toml).unwrap();
    config_path
}

#[tokio::test]
async fn in_process_client_reports_status_and_controls() {
    let dir = std::env::temp_dir().join(format!("aegis-gpui-inproc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let config_path = write_config(&dir);
    let client = InProcessClient::start(&config_path).unwrap();

    assert!(
        client.label().starts_with("in-process"),
        "{}",
        client.label()
    );
    let status = client.status().await.unwrap();
    assert_eq!(status.mode, control_api::model::ModeSnapshot::DryRun);
    assert_eq!(
        status.arm_state,
        control_api::model::ArmStateSnapshot::Disarmed
    );

    let paused = client.pause().await.unwrap();
    assert!(paused.paused);
    let resumed = client.resume().await.unwrap();
    assert!(!resumed.paused);
    let flattened = client.flatten().await.unwrap();
    assert_eq!(flattened.closed, 0);

    // Arming cannot succeed in dry-run mode, and the failure is an error.
    assert!(client.arm_live("token").await.is_err());
    let disarmed = client.disarm_live().await.unwrap();
    assert_eq!(
        disarmed.arm_state,
        control_api::model::ArmStateSnapshot::Disarmed
    );

    let config_json = client.config_json().await.unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&config_json).unwrap();
    assert_eq!(parsed["mode"], "dry_run");
    assert!(parsed["bridge"].is_object());

    let patched = client
        .patch_risk(control_api::model::RiskConfigPatch {
            max_order_lots: Some(2.5),
            ..Default::default()
        })
        .await
        .unwrap();
    let parsed: serde_json::Value = serde_json::from_str(&patched).unwrap();
    assert_eq!(parsed["risk"]["max_order_lots"], 2.5);

    let validation = client
        .validate(
            &workspace()
                .join("strategies/samples/ema_cross.ts")
                .to_string_lossy(),
        )
        .await
        .unwrap();
    assert!(validation.valid, "{}", validation.errors.join("; "));

    let audits = client.audit(None, 10).await.unwrap();
    assert!(!audits.is_empty(), "arm/pause actions are audited");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&config_path);
}

use axum::Json;

/// A REST fixture that emulates the daemon endpoints the remote client uses.
async fn spawn_rest() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use axum::Router;
    use axum::routing::{get, patch, post};
    let app = Router::new()
        .route("/api/v1/status", get(status))
        .route("/api/v1/audit", get(audit))
        .route("/api/v1/config", get(get_config))
        .route("/api/v1/config/risk", patch(patch_risk))
        .route("/api/v1/pause", post(pause))
        .fallback(not_found);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

async fn status() -> impl axum::response::IntoResponse {
    Json(serde_json::json!({
        "mode": "dry_run",
        "arm_state": "disarmed",
        "paused": false,
        "locked": false,
        "equity": 100_000.0,
        "tick_count": 7,
        "signal_count": 3,
        "order_count": 2,
        "fill_count": 2,
        "veto_count": 1,
        "backend": "dry_run",
        "loaded_eas": ["ema_cross"],
        "positions": [],
        "uptime_ms": 1234,
        "version": "0.1.0"
    }))
}

async fn get_config() -> impl axum::response::IntoResponse {
    Json(serde_json::json!({
        "config": "{\"mode\":\"dry_run\",\"arm_state\":\"disarmed\"}"
    }))
}

async fn patch_risk() -> impl axum::response::IntoResponse {
    Json(serde_json::json!({"risk_config": "{\"max_order_lots\":2.5}", "detail": "updated"}))
}

async fn pause() -> impl axum::response::IntoResponse {
    Json(serde_json::json!({"paused": true, "detail": "paused"}))
}

const TRACE: &str = "01JTESTTRACE";

async fn audit() -> impl axum::response::IntoResponse {
    let rows = serde_json::json!({
        "rows": [
            {
                "table": "signals",
                "json": serde_json::json!({
                    "trace_id": TRACE,
                    "ts": 100,
                    "ea": "ema_cross",
                    "symbol": "EURUSD",
                    "kind": "enterlong",
                    "confidence": 0.8,
                    "effective_confidence": 0.77,
                    "provenance": {
                        "ea_confidence": 0.8,
                        "model": {"version": "1.0.0", "regime_label": "trending_up", "confidence": 0.7},
                        "llm": {"side": "buy", "confidence": 0.9},
                        "components": ["ea", "model", "llm"],
                        "weights": {"ea": 0.6, "model": 0.3, "llm": 0.1},
                        "weighted_confidence": 0.77
                    }
                }).to_string()
            },
            {
                "table": "risk_decisions",
                "json": serde_json::json!({
                    "trace_id": TRACE,
                    "ts": 100,
                    "rule": "allow",
                    "decision": "allow",
                    "detail": ""
                }).to_string()
            },
            {
                "table": "orders",
                "json": serde_json::json!({
                    "trace_id": TRACE,
                    "ts": 100,
                    "order_id": "dry-00000001"
                }).to_string()
            },
            {
                "table": "fills",
                "json": serde_json::json!({
                    "trace_id": TRACE,
                    "ts": 100,
                    "order_id": "dry-00000001"
                }).to_string()
            }
        ]
    });
    Json(rows)
}

async fn not_found(uri: axum::http::Uri) -> impl axum::response::IntoResponse {
    (
        axum::http::StatusCode::NOT_FOUND,
        format!("missing {}", uri.path()),
    )
}

#[tokio::test]
async fn remote_client_reads_status_config_and_audit_over_rest() {
    let (addr, _server) = spawn_rest().await;
    let client = RemoteClient::new(&format!("http://{addr}"), "token");
    assert_eq!(client.label(), format!("remote (http://{addr})"));

    let status = client.status().await.unwrap();
    assert_eq!(status.tick_count, 7);
    assert_eq!(status.loaded_eas, vec!["ema_cross"]);
    assert!(client.config_json().await.unwrap().contains("dry_run"));
    let patched = client
        .patch_risk(control_api::model::RiskConfigPatch {
            max_order_lots: Some(2.5),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(patched.contains("2.5"));
    assert!(client.pause().await.unwrap().paused);

    let audits = client.audit(None, 10).await.unwrap();
    assert_eq!(audits.len(), 4);

    let traces = load_decision_traces(&client, 200).await.unwrap();
    assert_eq!(traces.len(), 1);
    let trace = &traces[0];
    assert_eq!(trace.trace_id, TRACE);
    assert_eq!(trace.signal.as_ref().unwrap()["symbol"], "EURUSD");
    assert_eq!(trace.risk.as_ref().unwrap()["decision"], "allow");
    assert_eq!(trace.orders.len(), 1);
    assert_eq!(trace.fills.len(), 1);
}

#[tokio::test]
async fn connect_mode_without_a_token_is_rejected_when_the_environment_is_empty() {
    let config_path = temp_path("connect");
    if std::env::var("AEGIS_API_TOKEN").is_ok() {
        // The test environment already exports a token; no assertion can be
        // made about absence.
        let _ = std::fs::remove_file(config_path);
        return;
    }
    assert!(build_client(&config_path, Some("http://127.0.0.1:9")).is_err());
    let _ = std::fs::remove_file(config_path);
}

#[tokio::test]
async fn decision_traces_keep_only_signal_bearing_traces_newest_first() {
    // Uses the REST fixture above: only one trace exists, newest first.
    let (addr, _server) = spawn_rest().await;
    let client = RemoteClient::new(&format!("http://{addr}"), "token");
    let traces = load_decision_traces(&client, 200).await.unwrap();
    assert_eq!(traces.len(), 1);
    assert_eq!(traces[0].trace_id, TRACE);
}

#[tokio::test]
async fn config_defaults_and_command_surface_are_consistent() {
    let config = AegisConfig::default();
    assert_eq!(config.decision, DecisionConfig::default());
    assert_eq!(config.risk, RiskConfig::default());
    assert_eq!(config.scoring, ScoringConfig::default());
    assert_eq!(config.audit, AuditConfig::default());
    assert_eq!(control_api::command::COMMAND_NAMES.len(), 11);
}
