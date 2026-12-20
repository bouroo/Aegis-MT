//! End-to-end M3 scoring tests: ONNX decision models, weighted scoring with
//! provenance in the audit trail, and the LLM advisory path (with a local fake
//! provider) including circuit-breaker failure handling.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use botd::audit::AuditStore;
use botd::config::{AegisConfig, DecisionConfig, LlmConfig, Mode, ScoringConfig};
use botd::service::Daemon;
use domain::{Signal, SignalKind, Tick};

fn models_dir() -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("models")
        .to_string_lossy()
        .to_string()
}

fn tick(ts: i64, mid: f64) -> Tick {
    Tick {
        ts,
        symbol: "EURUSD".into(),
        bid: mid - 0.0001,
        ask: mid + 0.0001,
        volume: 1.0,
    }
}

fn signal(confidence: f64) -> Signal {
    Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: SignalKind::EnterLong,
        confidence,
        sl: None,
        tp: None,
        rationale: None,
    }
}

fn temp_db(name: &str) -> String {
    let path = std::env::temp_dir().join(format!("aegis-m3-{name}.db"));
    let _ = std::fs::remove_file(&path);
    path.to_string_lossy().to_string()
}

/// Records a rising tick series so the ONNX models see a trend.
async fn feed_rising(daemon: &Daemon, n: usize) {
    for i in 0..n {
        let t = tick(i64::try_from(i).unwrap(), 1.1000 + i as f64 * 0.0002);
        daemon.backend.publish_tick(&t);
        daemon.process_tick(&t).await;
    }
}

async fn rows_after_flush(db: &str) -> Vec<(String, serde_json::Value)> {
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let store = AuditStore::open(std::path::Path::new(db)).unwrap();
    store
        .query(None, Some(10_000), None)
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.table,
                serde_json::from_str(&row.json).unwrap_or(serde_json::Value::Null),
            )
        })
        .collect()
}

#[tokio::test]
async fn decision_models_score_each_signal_and_record_provenance() {
    let db = temp_db("decision_models");
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        decision: DecisionConfig {
            enabled: true,
            models_dir: models_dir(),
        },
        scoring: ScoringConfig {
            ea_weight: 0.5,
            model_weight: 0.5,
            llm_weight: 0.0,
        },
        ..AegisConfig::default()
    };
    let daemon = Arc::new(Daemon::new(config).unwrap());
    feed_rising(&daemon, 30).await;
    let final_tick = tick(99, 1.1000 + 30.0 * 0.0002);
    daemon.backend.publish_tick(&final_tick);
    let dispatched = daemon
        .orchestrator
        .process_tick(&final_tick, vec![signal(0.6)])
        .await;
    assert_eq!(dispatched.len(), 1, "the weighted signal should dispatch");

    let rows = rows_after_flush(&db).await;
    let signal_rows: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|(table, _)| table == "signals")
        .map(|(_, value)| value)
        .collect();
    assert_eq!(signal_rows.len(), 1, "one accepted signal row");
    let provenance = &signal_rows[0]["provenance"];
    assert_eq!(provenance["model"]["version"], "1.0.0");
    assert_eq!(provenance["model"]["regime_label"], "trending_up");
    assert_eq!(provenance["model"]["regime"], "trending_up");
    assert!(provenance["model"]["setup"].as_f64().unwrap() > 0.5);
    assert_eq!(provenance["components"], serde_json::json!(["ea", "model"]));
    let weighted = provenance["weighted_confidence"].as_f64().unwrap();
    let expected = 0.6 * 0.5 + provenance["model"]["confidence"].as_f64().unwrap() * 0.5;
    assert!(
        (weighted - expected).abs() < 1e-6,
        "weighted {weighted}, expected {expected}"
    );
    assert_eq!(
        signal_rows[0]["effective_confidence"].as_f64(),
        Some(weighted)
    );

    // The decision-model stage also leaves an event row with its own payload.
    assert!(
        rows.iter()
            .any(|(table, value)| { table == "events" && value["stage"] == "decision_model" })
    );
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn model_weight_can_gate_a_low_confidence_ea_signal() {
    let db = temp_db("model_gate");
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        decision: DecisionConfig {
            enabled: true,
            models_dir: models_dir(),
        },
        risk: botd::config::RiskConfig {
            min_confidence: 0.7,
            ..botd::config::RiskConfig::default()
        },
        scoring: ScoringConfig {
            ea_weight: 0.4,
            model_weight: 0.6,
            llm_weight: 0.0,
        },
        ..AegisConfig::default()
    };
    let daemon = Arc::new(Daemon::new(config).unwrap());
    feed_rising(&daemon, 30).await;

    // EA confidence 0.5 alone is below 0.7, but the model score lifts the
    // weighted confidence over the threshold.
    let high = tick(100, 1.1000 + 30.0 * 0.0002);
    daemon.backend.publish_tick(&high);
    let dispatched = daemon
        .orchestrator
        .process_tick(&high, vec![signal(0.5)])
        .await;
    assert_eq!(dispatched.len(), 1, "weighted score should pass the gate");

    // With both inputs low the weighted score stays below 0.7 and is rejected.
    let low = tick(101, 1.1000);
    daemon.backend.publish_tick(&low);
    let dispatched = daemon
        .orchestrator
        .process_tick(&low, vec![signal(0.2)])
        .await;
    assert!(dispatched.is_empty(), "low weighted score must be rejected");
    let rows = rows_after_flush(&db).await;
    let rejected: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|(table, value)| {
            table == "signals" && value["accepted"] == serde_json::Value::Bool(false)
        })
        .map(|(_, value)| value)
        .collect();
    assert!(
        !rejected.is_empty(),
        "the rejected signal must be audited with provenance"
    );
    let _ = std::fs::remove_file(&db);
}

/// A minimal local HTTP server speaking the Ollama `/api/chat` shape.
async fn spawn_ollama_stub(reply: &'static str) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use axum::{Json, Router, routing::post};
    let app = Router::new().route(
        "/api/chat",
        post(move |Json(_body): Json<serde_json::Value>| async move {
            Json(serde_json::json!({
                "message": {"role": "assistant", "content": reply}
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (addr, handle)
}

#[tokio::test]
async fn llm_advisory_is_requested_validated_and_audited() {
    let db = temp_db("llm_advisory");
    let (addr, _server) =
        spawn_ollama_stub(r#"{"side":"buy","confidence":0.9,"rationale":"trend continuation"}"#)
            .await;
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        decision: DecisionConfig {
            enabled: true,
            models_dir: models_dir(),
        },
        llm: LlmConfig {
            enabled: true,
            provider: "ollama".into(),
            base_url: format!("http://{addr}"),
            model: "stub".into(),
            timeout_ms: 2_000,
            ..LlmConfig::default()
        },
        scoring: ScoringConfig {
            ea_weight: 0.5,
            model_weight: 0.3,
            llm_weight: 0.2,
        },
        ..AegisConfig::default()
    };
    let daemon = Arc::new(Daemon::new(config).unwrap());
    feed_rising(&daemon, 30).await;
    let final_tick = tick(200, 1.1000 + 30.0 * 0.0002);
    daemon.backend.publish_tick(&final_tick);
    let dispatched = daemon
        .orchestrator
        .process_tick(&final_tick, vec![signal(0.7)])
        .await;
    assert_eq!(dispatched.len(), 1);

    let rows = rows_after_flush(&db).await;
    let advisory_rows: Vec<&serde_json::Value> = rows
        .iter()
        .filter(|(table, _)| table == "advisories")
        .map(|(_, value)| value)
        .collect();
    assert_eq!(advisory_rows.len(), 1, "one advisory row per scored signal");
    assert_eq!(advisory_rows[0]["model"], "ollama");
    assert_eq!(advisory_rows[0]["side"], "buy");
    assert_eq!(advisory_rows[0]["rationale"], "trend continuation");

    let signal_row = rows
        .iter()
        .find(|(table, value)| table == "signals" && value["accepted"] == true)
        .map(|(_, value)| value)
        .expect("accepted signal");
    let components = signal_row["provenance"]["components"].as_array().unwrap();
    assert!(components.contains(&serde_json::json!("llm")));
    assert_eq!(signal_row["provenance"]["llm"]["side"], "buy");
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn malformed_llm_output_is_rejected_and_the_eas_confidence_is_used() {
    let db = temp_db("llm_malformed");
    let (addr, _server) = spawn_ollama_stub("not json at all").await;
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        decision: DecisionConfig {
            enabled: true,
            models_dir: models_dir(),
        },
        llm: LlmConfig {
            enabled: true,
            provider: "ollama".into(),
            base_url: format!("http://{addr}"),
            model: "stub".into(),
            timeout_ms: 2_000,
            failure_threshold: 5,
            ..LlmConfig::default()
        },
        scoring: ScoringConfig {
            ea_weight: 0.5,
            model_weight: 0.3,
            llm_weight: 0.2,
        },
        ..AegisConfig::default()
    };
    let daemon = Arc::new(Daemon::new(config).unwrap());
    feed_rising(&daemon, 30).await;
    let final_tick = tick(300, 1.1000 + 30.0 * 0.0002);
    daemon.backend.publish_tick(&final_tick);
    let dispatched = daemon
        .orchestrator
        .process_tick(&final_tick, vec![signal(0.7)])
        .await;
    assert_eq!(dispatched.len(), 1, "model + EA score still dispatches");
    let rows = rows_after_flush(&db).await;
    assert!(
        rows.iter().all(|(table, _)| table != "advisories"),
        "a malformed advisory must not be recorded as an advisory"
    );
    let signal_row = rows
        .iter()
        .find(|(table, value)| table == "signals" && value["accepted"] == true)
        .map(|(_, value)| value)
        .unwrap();
    let components = signal_row["provenance"]["components"].as_array().unwrap();
    assert!(!components.contains(&serde_json::json!("llm")));
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn disabled_scoring_keeps_the_existing_ea_only_path() {
    let db = temp_db("scoring_disabled");
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        ..AegisConfig::default()
    };
    let daemon = Arc::new(Daemon::new(config).unwrap());
    feed_rising(&daemon, 5).await;
    let final_tick = tick(400, 1.1010);
    daemon.backend.publish_tick(&final_tick);
    let dispatched = daemon
        .orchestrator
        .process_tick(&final_tick, vec![signal(0.8)])
        .await;
    assert_eq!(dispatched.len(), 1);
    let rows = rows_after_flush(&db).await;
    let signal_row = rows
        .iter()
        .find(|(table, value)| table == "signals" && value["accepted"] == true)
        .map(|(_, value)| value)
        .unwrap();
    // With both components disabled the provenance still names the only input.
    let provenance = &signal_row["provenance"];
    assert_eq!(provenance["components"], serde_json::json!(["ea"]));
    assert_eq!(provenance["ea_confidence"], 0.8);
    assert_eq!(provenance["weighted_confidence"], 0.8);
    assert!(provenance["model"].is_null());
    assert!(provenance["llm"].is_null());
    assert!(rows.iter().all(|(table, _)| table != "advisories"));
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn enabled_models_with_a_missing_directory_fail_startup() {
    let db = temp_db("missing_models");
    let config = AegisConfig {
        audit: botd::config::AuditConfig { path: db.clone() },
        decision: DecisionConfig {
            enabled: true,
            models_dir: std::env::temp_dir()
                .join("aegis-missing-models-dir")
                .to_string_lossy()
                .to_string(),
        },
        ..AegisConfig::default()
    };
    assert!(Daemon::new(config).is_err());
    let _ = std::fs::remove_file(&db);
}
