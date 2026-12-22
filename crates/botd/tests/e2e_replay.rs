//! End-to-end replay test.
//!
//! The sample EA runs the full pipeline over a recorded tick series: EA →
//! signal → arbiter → order request → risk → dispatch → fill → audit. The test
//! asserts that every stage left an audit row, and that two runs produce
//! identical audit output.

use std::path::PathBuf;
use std::sync::Arc;

use botd::arm::{ArmState, ArmStateMachine};
use botd::audit::AuditStore;
use botd::config::{AegisConfig, Mode};
use botd::orchestrator::Orchestrator;
use botd::service::Daemon;
use domain::{OrderRequest, OrderSide, OrderType, Tick, TraceId};

/// A deterministic price series with a rising and a falling leg, so the EMA
/// crossover actually fires.
fn recorded_ticks() -> Vec<Tick> {
    let mut ticks = Vec::new();
    let mut ts = 1_700_000_000_000_i64;
    let mut price = 1.1000_f64;

    // Falling leg: 30 ticks.
    for _ in 0..30 {
        price -= 0.0002;
        ticks.push(tick(ts, price));
        ts += 1_000;
    }
    // Rising leg: 40 ticks.
    for _ in 0..40 {
        price += 0.0004;
        ticks.push(tick(ts, price));
        ts += 1_000;
    }
    // Falling leg again: 30 ticks.
    for _ in 0..30 {
        price -= 0.0003;
        ticks.push(tick(ts, price));
        ts += 1_000;
    }
    ticks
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

fn strategy_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("strategies/samples/ema_cross.ts")
}

/// Runs the replay and returns the audit rows, keyed by table.
///
/// The replay follows the real path: ticks are recorded into the audit store,
/// the daemon reads them back through the `ReplayBackend`, and the pipeline
/// consumes them.
async fn run_replay(db: &str) -> Vec<(String, String)> {
    seed_ticks(db);

    let config = AegisConfig {
        mode: botd::config::Mode::Replay,
        audit: botd::config::AuditConfig {
            path: db.to_string(),
        },
        strategy: botd::config::StrategyConfig {
            path: strategy_path().to_string_lossy().to_string(),
            symbols: Vec::new(),
        },
        ..AegisConfig::default()
    };

    let daemon = Daemon::new(config).expect("daemon");
    daemon.load_strategy().expect("strategy");

    let processed = daemon.run_replay(None).await;
    assert!(processed > 0, "the pipeline must have processed ticks");
    assert_eq!(
        processed as usize,
        recorded_ticks().len(),
        "the replay backend must supply every recorded tick"
    );

    let counters = daemon.orchestrator.counters().snapshot();
    assert!(counters.ticks > 0, "the pipeline must have counted ticks");

    // Let the audit writer drain.
    daemon.audit.flush().expect("audit flush");

    let store = AuditStore::open(std::path::Path::new(db)).expect("audit store");
    let rows = store.query(None, Some(10_000), None).expect("query");
    rows.into_iter().map(|r| (r.table, r.json)).collect()
}

/// Records the tick series into the audit store so it can be replayed.
fn seed_ticks(db: &str) {
    let store = AuditStore::open(std::path::Path::new(db)).expect("audit store");
    for tick in recorded_ticks() {
        let json = serde_json::json!({
            "ts": tick.ts,
            "symbol": tick.symbol,
            "bid": tick.bid,
            "ask": tick.ask,
            "volume": tick.volume,
        });
        store
            .record_sync(botd::audit::AuditRow {
                table: "ticks".into(),
                json: json.to_string(),
            })
            .expect("seed tick");
    }
}

/// Counts the rows in each table.
fn table_counts(rows: &[(String, String)]) -> std::collections::BTreeMap<String, usize> {
    let mut counts = std::collections::BTreeMap::new();
    for (table, _) in rows {
        *counts.entry(table.clone()).or_insert(0) += 1;
    }
    counts
}

#[tokio::test]
async fn replay_drives_the_full_pipeline_and_audits_every_stage() {
    let db = temp_db("e2e_replay");
    let rows = run_replay(&db).await;

    let counts = table_counts(&rows);

    assert!(
        counts.get("events").copied().unwrap_or(0) > 0,
        "no event rows"
    );
    assert!(
        counts.get("ticks").copied().unwrap_or(0) > 0,
        "no tick rows"
    );
    assert!(
        counts.get("signals").copied().unwrap_or(0) > 0,
        "the sample EA emitted no signals"
    );
    assert!(
        counts.get("risk_decisions").copied().unwrap_or(0) > 0,
        "the risk engine recorded no decisions"
    );
    assert!(
        counts.get("orders").copied().unwrap_or(0) > 0,
        "no orders were dispatched"
    );
    assert!(
        counts.get("fills").copied().unwrap_or(0) > 0,
        "no fills were recorded"
    );

    // The audit trail must carry a trace id on every row that has one.
    for (table, json) in &rows {
        if table == "arm_events" || table == "ticks" {
            continue;
        }
        let value: serde_json::Value = serde_json::from_str(json).expect("audit row is JSON");
        assert!(
            value
                .get("trace_id")
                .and_then(serde_json::Value::as_str)
                .is_some(),
            "{table} row has no trace id: {json}"
        );
    }

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn replay_is_deterministic_across_runs() {
    let db_a = temp_db("e2e_det_a");
    let db_b = temp_db("e2e_det_b");

    let first = normalise(&run_replay(&db_a).await);
    let second = normalise(&run_replay(&db_b).await);

    assert_eq!(
        first.len(),
        second.len(),
        "the two runs produced a different number of audit rows"
    );
    for (a, b) in first.iter().zip(second.iter()) {
        assert_eq!(a.0, b.0, "table order differs between runs");
        assert_eq!(a.1, b.1, "audit content differs between runs");
    }

    let _ = std::fs::remove_file(&db_a);
    let _ = std::fs::remove_file(&db_b);
}

/// Removes fields that legitimately differ between runs (ids, wall-clock).
fn normalise(rows: &[(String, String)]) -> Vec<(String, String)> {
    rows.iter()
        .map(|(table, json)| {
            let mut value: serde_json::Value =
                serde_json::from_str(json).unwrap_or(serde_json::Value::Null);
            if let Some(obj) = value.as_object_mut() {
                obj.remove("id");
                obj.remove("trace_id");
            }
            (table.clone(), value.to_string())
        })
        .collect()
}

fn temp_db(name: &str) -> String {
    let path = std::env::temp_dir().join(format!("aegis-{name}.db"));
    let _ = std::fs::remove_file(&path);
    path.to_string_lossy().to_string()
}

#[tokio::test]
async fn the_orchestrator_vetoes_when_paused() {
    let db = temp_db("e2e_paused");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::DryRunBackend::with_seed(1));
    let orchestrator = Orchestrator::new(backend, audit, risk_engine::RiskConfig::default());
    orchestrator.pause();

    let signal = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.9,
        sl: None,
        tp: None,
        rationale: None,
    };
    let tick = tick(1_000, 1.1000);
    let dispatched = orchestrator.process_tick(&tick, vec![signal]).await;
    assert!(dispatched.is_empty(), "a paused pipeline must not dispatch");
    assert_eq!(orchestrator.counters().snapshot().vetoes, 1);

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn the_orchestrator_dispatches_when_healthy() {
    let db = temp_db("e2e_dispatch");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::DryRunBackend::with_seed(1));
    backend.set_tick(tick(1_000, 1.1000));
    let orchestrator = Orchestrator::new(backend, audit, risk_engine::RiskConfig::default());

    let signal = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.9,
        sl: None,
        tp: None,
        rationale: None,
    };
    let dispatched = orchestrator
        .process_tick(&tick(1_000, 1.1000), vec![signal])
        .await;
    assert_eq!(dispatched.len(), 1, "a healthy pipeline must dispatch");
    assert_eq!(orchestrator.counters().snapshot().orders, 1);
    assert_eq!(orchestrator.counters().snapshot().fills, 1);
    assert_eq!(orchestrator.positions().len(), 1);

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn low_confidence_signals_never_reach_the_risk_engine() {
    let db = temp_db("e2e_confidence");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::DryRunBackend::with_seed(1));
    backend.set_tick(tick(1_000, 1.1000));
    let orchestrator = Orchestrator::new(backend, audit, risk_engine::RiskConfig::default());

    let signal = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.1,
        sl: None,
        tp: None,
        rationale: None,
    };
    let dispatched = orchestrator
        .process_tick(&tick(1_000, 1.1000), vec![signal])
        .await;
    assert_eq!(dispatched.len(), 0);
    assert_eq!(orchestrator.counters().snapshot().rejected_signals, 1);
    assert_eq!(orchestrator.counters().snapshot().orders, 0);

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn live_dispatch_requires_arming_and_then_succeeds() {
    let db = temp_db("e2e_live_arm");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::LiveMt5Backend::new(
        Arc::new(mt5_gateway::StaticExecutor::filled_at(1.1002)),
        Box::new(mt5_gateway::SystemClock),
    ));
    let arm = Arc::new(ArmStateMachine::new(
        Mode::Live,
        std::time::Duration::from_secs(60),
    ));
    let orchestrator = Orchestrator::new(
        backend,
        Arc::clone(&audit),
        risk_engine::RiskConfig::default(),
    )
    .with_live_arm(Arc::clone(&arm));

    let signal = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.9,
        sl: Some(1.09),
        tp: Some(1.11),
        rationale: Some("arm test".into()),
    };
    let quote = tick(1_000, 1.1000);

    let dispatched = orchestrator
        .process_tick(&quote, vec![signal.clone()])
        .await;
    assert!(
        dispatched.is_empty(),
        "an unarmed live venue must not dispatch"
    );
    let counters = orchestrator.counters().snapshot();
    assert_eq!(counters.orders, 0);
    assert_eq!(counters.fills, 0);
    assert_eq!(counters.vetoes, 1);

    audit.flush().unwrap();
    let risk_rows = audit.query(Some("risk_decisions"), Some(10), None).unwrap();
    assert!(
        risk_rows
            .iter()
            .any(|row| row.json.contains("\"live_not_armed\"")),
        "the unarmed veto must be audited: {risk_rows:?}"
    );

    let request = OrderRequest {
        trace_id: TraceId::new(),
        symbol: "EURUSD".into(),
        side: OrderSide::Buy,
        lots: 1.0,
        order_type: OrderType::Market,
        price: None,
        sl: Some(1.09),
        tp: Some(1.11),
        strategy: Some("test".into()),
        rationale: None,
    };
    assert!(
        orchestrator
            .dispatch(request, TraceId::new())
            .await
            .is_err(),
        "direct live dispatch must also be refused while disarmed"
    );

    let outcome = arm.arm("test-token", "test-token");
    assert_eq!(outcome.state, ArmState::Armed);
    assert!(orchestrator.live_dispatch_armed());

    let dispatched = orchestrator.process_tick(&quote, vec![signal]).await;
    assert_eq!(dispatched.len(), 1, "an armed live venue must dispatch");
    let counters = orchestrator.counters().snapshot();
    assert_eq!(counters.orders, 1);
    assert_eq!(counters.fills, 1);
    assert_eq!(orchestrator.positions().len(), 1);

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn live_exit_closes_the_position_with_an_opposing_market_order() {
    let db = temp_db("e2e_live_exit");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::LiveMt5Backend::new(
        Arc::new(mt5_gateway::StaticExecutor::filled_at(1.1002)),
        Box::new(mt5_gateway::SystemClock),
    ));
    let arm = Arc::new(ArmStateMachine::new(
        Mode::Live,
        std::time::Duration::from_secs(60),
    ));
    let orchestrator = Orchestrator::new(
        backend,
        Arc::clone(&audit),
        risk_engine::RiskConfig::default(),
    )
    .with_live_arm(Arc::clone(&arm));
    arm.arm("test-token", "test-token");

    let entry = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.9,
        sl: Some(1.09),
        tp: Some(1.11),
        rationale: Some("entry".into()),
    };
    let exit = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::Exit,
        confidence: 0.8,
        sl: None,
        tp: None,
        rationale: Some("exit".into()),
    };
    let quote = tick(2_000, 1.1000);

    orchestrator.process_tick(&quote, vec![entry]).await;
    assert_eq!(orchestrator.positions().len(), 1);

    arm.disarm();
    let blocked = orchestrator.process_tick(&quote, vec![exit.clone()]).await;
    assert!(
        blocked.is_empty(),
        "a disarmed live venue must not dispatch a close"
    );
    assert_eq!(orchestrator.positions().len(), 1);
    assert_eq!(orchestrator.counters().snapshot().orders, 1);
    arm.arm("test-token", "test-token");
    orchestrator.pause();

    let dispatched = orchestrator.process_tick(&quote, vec![exit]).await;
    assert_eq!(dispatched.len(), 1, "an armed exit must close the position");
    assert_eq!(orchestrator.counters().snapshot().orders, 2);
    assert_eq!(orchestrator.counters().snapshot().fills, 2);
    assert_eq!(orchestrator.positions().len(), 0);

    audit.flush().unwrap();
    let orders = audit.query(Some("orders"), Some(10), None).unwrap();
    assert!(
        orders
            .iter()
            .any(|row| row.json.contains("\"side\":\"sell\"")),
        "the exit must dispatch an opposing sell order: {orders:?}"
    );

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn live_flatten_closes_positions_and_pauses() {
    let db = temp_db("e2e_live_flatten");
    let audit = AuditStore::open(std::path::Path::new(&db)).unwrap();
    let backend = Arc::new(mt5_gateway::LiveMt5Backend::new(
        Arc::new(mt5_gateway::StaticExecutor::filled_at(1.1002)),
        Box::new(mt5_gateway::SystemClock),
    ));
    let arm = Arc::new(ArmStateMachine::new(
        Mode::Live,
        std::time::Duration::from_secs(60),
    ));
    let orchestrator = Orchestrator::new(
        backend,
        Arc::clone(&audit),
        risk_engine::RiskConfig::default(),
    )
    .with_live_arm(Arc::clone(&arm));
    arm.arm("test-token", "test-token");

    let entry = domain::Signal {
        ea: "test".into(),
        symbol: "EURUSD".into(),
        kind: domain::SignalKind::EnterLong,
        confidence: 0.9,
        sl: None,
        tp: None,
        rationale: None,
    };
    let quote = tick(3_000, 1.1000);
    orchestrator.process_tick(&quote, vec![entry]).await;
    assert_eq!(orchestrator.positions().len(), 1);
    orchestrator.pause();

    let closed = orchestrator.flatten_all().await;
    assert_eq!(closed, 1, "flatten must close the live position");
    assert_eq!(orchestrator.positions().len(), 0);
    assert!(orchestrator.is_paused());
    let counters = orchestrator.counters().snapshot();
    assert_eq!(counters.orders, 2);
    assert_eq!(counters.fills, 2);

    let _ = std::fs::remove_file(&db);
}

#[test]
fn sample_strategies_load_and_emit_well_formed_signals() {
    use domain::SignalKind;
    use js_ea_runtime::host::HostEvent;

    let samples = [
        ("ema_cross", "strategies/samples/ema_cross.ts", "EURUSD"),
        (
            "rsi_reversion",
            "strategies/samples/rsi_reversion.ts",
            "EURUSD",
        ),
        (
            "bollinger_breakout",
            "strategies/samples/bollinger_breakout.ts",
            "EURUSD",
        ),
        (
            "momentum_breakout",
            "strategies/samples/momentum_breakout.ts",
            "GBPUSD",
        ),
    ];
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root");

    for (name, relative, symbol) in samples {
        let path = root.join(relative);
        let script = js_ea_runtime::loader::load_script(&path)
            .unwrap_or_else(|e| panic!("sample {relative} must transpile: {e}"));
        let runtime = js_ea_runtime::runtime::EaRuntime::new(
            name,
            &script.javascript,
            js_ea_runtime::runtime::RuntimeLimits::default(),
        )
        .unwrap_or_else(|e| panic!("sample {relative} must load: {e}"));
        assert_eq!(
            runtime.subscriptions(),
            vec![symbol],
            "sample {relative} must subscribe to {symbol}"
        );

        let mut emitted = 0;
        let mut ts = 1_700_000_000_000_i64;
        for price in synthetic_prices() {
            let tick = Tick {
                ts,
                symbol: symbol.into(),
                bid: price - 0.0001,
                ask: price + 0.0001,
                volume: 1.0,
            };
            ts += 1_000;
            let events = runtime
                .call_on_tick(&tick)
                .unwrap_or_else(|e| panic!("sample {relative} failed on tick: {e}"));
            for event in events {
                if let HostEvent::Signal(signal) = event {
                    assert_eq!(signal.symbol, symbol);
                    assert!(signal.confidence.is_finite());
                    assert!((0.0..=1.0).contains(&signal.confidence));
                    assert!(matches!(
                        signal.kind,
                        SignalKind::EnterLong | SignalKind::EnterShort | SignalKind::Exit
                    ));
                    emitted += 1;
                }
            }
        }
        assert!(
            emitted > 0,
            "sample {relative} should emit at least one signal on a trend reversal"
        );
    }
}

/// Falling then rising then falling mid prices, enough to trigger each sample's
/// indicator thresholds.
fn synthetic_prices() -> Vec<f64> {
    let mut prices = Vec::new();
    let mut price = 1.1000_f64;
    for _ in 0..30 {
        price -= 0.0004;
        prices.push(price);
    }
    for _ in 0..40 {
        price += 0.0005;
        prices.push(price);
    }
    for _ in 0..30 {
        price -= 0.0004;
        prices.push(price);
    }
    prices
}

#[test]
fn the_sample_strategy_file_exists() {
    assert!(
        strategy_path().exists(),
        "the sample strategy must exist at {}",
        strategy_path().display()
    );
}

#[tokio::test]
async fn daemon_publishes_tick_and_control_events_and_timestamps_arm_events() {
    use control_api::service::ControlService;

    let db = temp_db("events");
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        strategy: botd::config::StrategyConfig {
            path: strategy_path().to_string_lossy().to_string(),
            symbols: Vec::new(),
        },
        ..AegisConfig::default()
    };
    let daemon = Daemon::new(config).unwrap();
    let mut events = daemon.control.subscribe_events();

    let t = tick(1_700_000_000_000, 1.1000);
    daemon.process_tick(&t).await;
    let tick_event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("tick event timed out")
        .expect("tick event channel error");
    assert_eq!(tick_event.stage, "tick");
    assert_eq!(tick_event.ts, t.ts);
    let tick_payload: serde_json::Value = serde_json::from_str(&tick_event.payload_json).unwrap();
    assert_eq!(tick_payload["symbol"], t.symbol);
    assert_eq!(tick_payload["bid"], t.bid);
    assert_eq!(tick_payload["ask"], t.ask);
    assert_eq!(tick_payload["ts"], t.ts);

    daemon.control.pause().await.unwrap();
    let pause_event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("pause event timed out")
        .expect("pause event channel error");
    assert_eq!(pause_event.stage, "pause");

    daemon.audit.flush().unwrap();
    let arm_rows = daemon
        .audit
        .query(Some("arm_events"), Some(10), None)
        .unwrap();
    assert_eq!(arm_rows.len(), 1);
    let parsed: serde_json::Value = serde_json::from_str(&arm_rows[0].json).unwrap();
    assert!(
        parsed["ts"].as_i64().unwrap_or(0) > 0,
        "arm_events must carry a real timestamp: {parsed}"
    );

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn control_run_backtest_is_isolated_and_deterministic() {
    use control_api::service::ControlService;

    let db = temp_db("control-backtest");
    seed_ticks(&db);
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        strategy: botd::config::StrategyConfig {
            path: strategy_path().to_string_lossy().to_string(),
            symbols: Vec::new(),
        },
        ..AegisConfig::default()
    };
    let daemon = Daemon::new(config).unwrap();
    let strat = strategy_path().to_string_lossy().to_string();

    let first = daemon
        .control
        .run_backtest(&strat, "EURUSD", 42)
        .await
        .unwrap();
    let second = daemon
        .control
        .run_backtest(&strat, "EURUSD", 42)
        .await
        .unwrap();
    assert_eq!(first.signals, second.signals);
    assert_eq!(first.orders, second.orders);
    assert_eq!(first.fills, second.fills);
    assert_eq!(first.vetoes, second.vetoes);
    assert!(first.signals > 0, "expected backtest to emit signals");

    let status = daemon.control.get_status().await.unwrap();
    assert_eq!(
        status.tick_count, 0,
        "backtest must not mutate live counters"
    );
    assert_eq!(
        status.order_count, 0,
        "backtest must not mutate live counters"
    );
    assert!(
        status.positions.is_empty(),
        "backtest must not mutate live positions"
    );

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn patch_risk_config_rejects_invalid_values() {
    use control_api::model::RiskConfigPatch;
    use control_api::service::{ControlError, ControlService};

    let db = temp_db("risk-patch-validation");
    let config = AegisConfig {
        mode: Mode::DryRun,
        audit: botd::config::AuditConfig { path: db.clone() },
        ..AegisConfig::default()
    };
    let daemon = Daemon::new(config).unwrap();

    for patch in [
        RiskConfigPatch {
            min_confidence: Some(1.5),
            ..Default::default()
        },
        RiskConfigPatch {
            max_order_lots: Some(-1.0),
            ..Default::default()
        },
        RiskConfigPatch {
            max_order_lots: Some(f64::NAN),
            ..Default::default()
        },
        RiskConfigPatch {
            max_drawdown_pct: Some(2.0),
            ..Default::default()
        },
        RiskConfigPatch {
            max_daily_loss: Some(0.0),
            ..Default::default()
        },
        RiskConfigPatch {
            max_orders_per_window: Some(0),
            ..Default::default()
        },
    ] {
        assert!(
            matches!(
                daemon.control.patch_risk_config(patch.clone()).await,
                Err(ControlError::Invalid(_))
            ),
            "expected invalid patch error for {patch:?}"
        );
    }

    let _ = std::fs::remove_file(&db);
}
