//! M2 bridge integration: a real TCP dial-out client authenticates against a
//! running daemon, streams ticks, emits a candidate signal, and the next
//! replay session replays the recorded ticks.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use botd::audit::AuditStore;
use botd::config::{AegisConfig, AuditConfig, BridgeConfig, Mode, StrategyConfig};
use botd::service::Daemon;
use mt5_gateway::bridge::{
    BridgeKeys, BridgeListener, BridgeMessage, BridgeOrderResult, BridgeOrderStatus, BridgeSide,
    BridgeSignal, BridgeSignalKind, BridgeTick, dial,
};

const SESSION_KEY: [u8; 32] = [0x11; 32];
const FRAME_KEY: [u8; 32] = [0x22; 32];

fn keys() -> BridgeKeys {
    BridgeKeys::new(SESSION_KEY, FRAME_KEY)
}

fn temp_db(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("aegis-bridge-{name}-{}.db", std::process::id()));
    let _ = std::fs::remove_file(&path);
    path
}

fn strategy_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("strategies/samples/ema_cross.ts")
}

fn daemon_config(db: &Path) -> AegisConfig {
    AegisConfig {
        mode: Mode::DryRun,
        audit: AuditConfig {
            path: db.to_string_lossy().to_string(),
        },
        strategy: StrategyConfig {
            path: strategy_path().to_string_lossy().to_string(),
            symbols: Vec::new(),
        },
        bridge: BridgeConfig {
            enabled: true,
            bind: "127.0.0.1:0".into(),
        },
        ..AegisConfig::default()
    }
}

fn live_daemon_config(db: &Path) -> AegisConfig {
    AegisConfig {
        mode: Mode::Live,
        ..daemon_config(db)
    }
}

/// Binds a bridge listener on an ephemeral port with the test keys.
async fn bind_listener() -> BridgeListener {
    BridgeListener::bind("127.0.0.1:0".parse::<SocketAddr>().unwrap(), keys())
        .await
        .unwrap()
}

/// Reads one unauthenticated handshake frame from a raw socket.
async fn read_plain(stream: &mut tokio::net::TcpStream) -> BridgeMessage {
    use tokio::io::AsyncReadExt;
    let mut prefix = [0u8; 4];
    stream.read_exact(&mut prefix).await.unwrap();
    let len = u32::from_be_bytes(prefix) as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await.unwrap();
    let mut wire = prefix.to_vec();
    wire.extend_from_slice(&body);
    let (frame, _) = mt5_gateway::FrameCodec::decode(&wire).unwrap().unwrap();
    postcard::from_bytes::<BridgeMessage>(&frame.payload).unwrap()
}

fn signal() -> BridgeSignal {
    BridgeSignal {
        symbol: "EURUSD".into(),
        kind: BridgeSignalKind::EnterLong,
        confidence: 0.9,
        sl: Some(1.09),
        tp: Some(1.11),
        rationale: Some("bridge test".into()),
    }
}

fn exit_signal() -> BridgeSignal {
    BridgeSignal {
        symbol: "EURUSD".into(),
        kind: BridgeSignalKind::Exit,
        confidence: 0.8,
        sl: None,
        tp: None,
        rationale: Some("bridge exit".into()),
    }
}

#[tokio::test]
async fn bridge_tick_is_recorded_and_a_later_replay_uses_it() {
    let db = temp_db("record");
    let daemon = Arc::new(Daemon::new(daemon_config(&db)).unwrap());
    daemon.load_strategy().unwrap();

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    let mut client = dial(addr, keys(), "mq5-test", "1.00").await.unwrap();
    let tick = BridgeTick {
        ts: 1_700_000_001_000,
        symbol: "EURUSD".into(),
        bid: 1.0999,
        ask: 1.1001,
        volume: 3.0,
    };
    client
        .send(&BridgeMessage::Tick(tick.clone()))
        .await
        .unwrap();

    // Wait until the daemon has processed the tick.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if daemon.orchestrator.counters().snapshot().ticks >= 1 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "bridge tick was not ingested"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Drain the audit writer before opening a fresh reader.
    daemon.audit.flush().unwrap();
    let audit = AuditStore::open(&db).unwrap();
    let recorded = audit.read_ticks(Some("EURUSD")).unwrap();
    assert_eq!(recorded.len(), 1, "the bridge tick must be recorded once");
    assert_eq!(recorded[0].ts, tick.ts);
    assert!((recorded[0].bid - tick.bid).abs() < 1e-12);
    assert!((recorded[0].ask - tick.ask).abs() < 1e-12);

    // The backend's latest quote is now usable to price orders.
    assert!(daemon.backend.health().await.connected);

    drop(client);
    server_task.abort();

    // A later replay session over the same audit store sees the bridge tick.
    let replay_config = AegisConfig {
        mode: Mode::Replay,
        ..daemon_config(&db)
    };
    let replay_daemon = Daemon::new(replay_config).unwrap();
    replay_daemon.load_strategy().unwrap();
    let processed = replay_daemon.run_replay(None).await;
    assert_eq!(processed, 1, "replay must read the bridge-recorded tick");

    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn bridge_signal_flows_through_arbiter_and_risk() {
    let db = temp_db("signal");
    let daemon = Arc::new(Daemon::new(daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    let mut client = dial(addr, keys(), "mq5-test", "1.00").await.unwrap();
    let tick = BridgeTick {
        ts: 1_700_000_002_000,
        symbol: "EURUSD".into(),
        bid: 1.0999,
        ask: 1.1001,
        volume: 1.0,
    };
    client.send(&BridgeMessage::Tick(tick)).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().ticks < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "tick was not ingested"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.send(&BridgeMessage::Signal(signal())).await.unwrap();
    while daemon.orchestrator.counters().snapshot().orders < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "bridge signal did not dispatch an order"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let counters = daemon.orchestrator.counters().snapshot();
    assert_eq!(counters.signals, 1);
    assert_eq!(counters.orders, 1);
    assert_eq!(counters.fills, 1);
    assert_eq!(daemon.orchestrator.positions().len(), 1);
    // The signal was attributed to the authenticated client id.
    assert_eq!(daemon.orchestrator.positions()[0].symbol, "EURUSD");

    daemon.audit.flush().unwrap();
    let audit = AuditStore::open(&db).unwrap();
    let signals = audit.query(Some("signals"), Some(10), None).unwrap();
    assert_eq!(signals.len(), 1);
    assert!(signals[0].json.contains("mq5-test"));

    drop(client);
    server_task.abort();
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn live_bridge_order_round_trips_through_the_ea() {
    let db = temp_db("live-order");
    let daemon = Arc::new(Daemon::new(live_daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    let mut client = dial(addr, keys(), "mq5-live", "2.00").await.unwrap();
    let tick = BridgeTick {
        ts: 1_700_000_004_000,
        symbol: "EURUSD".into(),
        bid: 1.0999,
        ask: 1.1001,
        volume: 1.0,
    };
    client
        .send(&BridgeMessage::Tick(tick.clone()))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().ticks < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "tick was not ingested"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let outcome = daemon.arm.arm("test-token", "test-token");
    assert_eq!(outcome.state, botd::arm::ArmState::Armed);
    assert!(daemon.orchestrator.live_dispatch_armed());

    client.send(&BridgeMessage::Signal(signal())).await.unwrap();
    let order = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.recv().await.expect("bridge recv") {
                BridgeMessage::OrderRequest(order) => break order,
                BridgeMessage::Heartbeat => {}
                other => panic!("unexpected bridge message: {other:?}"),
            }
        }
    })
    .await
    .expect("daemon did not send an OrderRequest");
    assert_eq!(order.symbol, "EURUSD");
    assert_eq!(order.side, BridgeSide::Buy);
    assert!((order.volume - 1.0).abs() < f64::EPSILON);
    assert_eq!(order.order_type, mt5_gateway::BridgeOrderType::Market);

    client
        .send(&BridgeMessage::OrderResult(BridgeOrderResult::new(
            order.order_id,
            BridgeOrderStatus::Filled,
            1.1002,
            1.0,
            None,
            1_700_000_002_500,
        )))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().fills < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "live order result was not applied"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let counters = daemon.orchestrator.counters().snapshot();
    assert_eq!(counters.orders, 1);
    assert_eq!(counters.fills, 1);
    assert_eq!(daemon.orchestrator.positions().len(), 1);

    daemon.audit.flush().unwrap();
    let audit = AuditStore::open(&db).unwrap();
    assert!(
        !audit
            .query(Some("orders"), Some(10), None)
            .unwrap()
            .is_empty()
    );
    assert!(
        !audit
            .query(Some("fills"), Some(10), None)
            .unwrap()
            .is_empty()
    );

    // An EA exit must close the live position through an opposing order and
    // round-trip the terminal result, not just clear local state.
    client
        .send(&BridgeMessage::Signal(exit_signal()))
        .await
        .unwrap();
    let close = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match client.recv().await.expect("bridge recv") {
                BridgeMessage::OrderRequest(order) => break order,
                BridgeMessage::Heartbeat => {}
                other => panic!("unexpected bridge message: {other:?}"),
            }
        }
    })
    .await
    .expect("daemon did not send a close OrderRequest");
    assert_eq!(close.side, BridgeSide::Sell);
    assert!((close.volume - 1.0).abs() < f64::EPSILON);
    client
        .send(&BridgeMessage::OrderResult(BridgeOrderResult::new(
            close.order_id,
            BridgeOrderStatus::Filled,
            1.0998,
            1.0,
            None,
            1_700_000_002_700,
        )))
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().fills < 2 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "live close result was not applied"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let counters = daemon.orchestrator.counters().snapshot();
    assert_eq!(counters.orders, 2);
    assert_eq!(counters.fills, 2);
    assert_eq!(daemon.orchestrator.positions().len(), 0);

    drop(client);
    server_task.abort();
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn live_bridge_refuses_orders_while_disarmed() {
    let db = temp_db("live-disarmed");
    let daemon = Arc::new(Daemon::new(live_daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    let mut client = dial(addr, keys(), "mq5-live", "2.00").await.unwrap();
    client
        .send(&BridgeMessage::Tick(BridgeTick {
            ts: 1_700_000_005_000,
            symbol: "EURUSD".into(),
            bid: 1.0999,
            ask: 1.1001,
            volume: 1.0,
        }))
        .await
        .unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().ticks < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "tick was not ingested"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.send(&BridgeMessage::Signal(signal())).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().vetoes < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "disarmed live signal was not vetoed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(daemon.orchestrator.counters().snapshot().orders, 0);
    assert!(
        tokio::time::timeout(Duration::from_millis(300), client.recv())
            .await
            .is_err(),
        "a disarmed live bridge must not send an OrderRequest"
    );

    daemon.audit.flush().unwrap();
    let audit = AuditStore::open(&db).unwrap();
    let risk = audit.query(Some("risk_decisions"), Some(10), None).unwrap();
    assert!(
        risk.iter()
            .any(|row| row.json.contains("\"live_not_armed\"")),
        "the live-not-armed veto must be audited: {risk:?}"
    );

    drop(client);
    server_task.abort();
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn bridge_signal_without_a_quote_is_dropped_not_dispatched() {
    let db = temp_db("fallback");
    let daemon = Arc::new(Daemon::new(daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    let mut client = dial(addr, keys(), "mq5-test", "1.00").await.unwrap();
    client.send(&BridgeMessage::Signal(signal())).await.unwrap();
    client.send(&BridgeMessage::Heartbeat).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let counters = daemon.orchestrator.counters().snapshot();
    assert_eq!(counters.signals, 0);
    assert_eq!(counters.orders, 0);

    drop(client);
    server_task.abort();
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn bridge_rejects_an_unauthenticated_client_and_keeps_serving() {
    let db = temp_db("reject");
    let daemon = Arc::new(Daemon::new(daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    // Wrong session key: the handshake fails.
    let wrong = BridgeKeys::new([0x99; 32], FRAME_KEY);
    assert!(dial(addr, wrong, "impostor", "0.0").await.is_err());

    // The listener is still alive and accepts a legitimate client.
    let mut client = dial(addr, keys(), "mq5-test", "1.00").await.unwrap();
    let tick = BridgeTick {
        ts: 1_700_000_003_000,
        symbol: "EURUSD".into(),
        bid: 1.1,
        ask: 1.1002,
        volume: 1.0,
    };
    client.send(&BridgeMessage::Tick(tick)).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while daemon.orchestrator.counters().snapshot().ticks < 1 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "legitimate client was not served"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    drop(client);
    server_task.abort();
    let _ = std::fs::remove_file(&db);
}

#[tokio::test]
async fn bridge_tampered_frame_drops_the_peer() {
    let db = temp_db("tampered");
    let daemon = Arc::new(Daemon::new(daemon_config(&db)).unwrap());

    let listener = bind_listener().await;
    let addr = listener.local_addr();
    let server_daemon = Arc::clone(&daemon);
    let server_task = tokio::spawn(async move {
        botd::bridge::serve_listener(listener, server_daemon, std::future::pending::<()>()).await;
    });

    // Raw client: complete the handshake, then send a frame with a corrupt MAC.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let hello = read_plain(&mut stream).await;
    assert!(matches!(hello, BridgeMessage::Hello(_)));
    let ack = postcard::to_allocvec(&BridgeMessage::HelloAck(mt5_gateway::HelloAck {
        client_id: "raw".into(),
        ea_version: "0".into(),
    }))
    .unwrap();
    let wire = mt5_gateway::FrameCodec::encode(&mt5_gateway::Frame {
        seq: 0,
        ts: 0,
        payload: ack,
    })
    .unwrap();
    stream.write_all(&wire).await.unwrap();
    let challenge = read_plain(&mut stream).await;
    let nonce = match challenge {
        BridgeMessage::Challenge(c) => c.nonce,
        other => panic!("expected challenge, got {other:?}"),
    };
    let mac = mt5_gateway::challenge_response(
        &SESSION_KEY,
        &mt5_gateway::SessionNonce::from_bytes(nonce),
    );
    let response = postcard::to_allocvec(&BridgeMessage::ChallengeResponse(
        mt5_gateway::ChallengeResponse { mac: mac.0 },
    ))
    .unwrap();
    let wire = mt5_gateway::FrameCodec::encode(&mt5_gateway::Frame {
        seq: 0,
        ts: 0,
        payload: response,
    })
    .unwrap();
    stream.write_all(&wire).await.unwrap();

    // Read Ready (authenticated frame: 4-byte len + envelope + 32-byte mac).
    let mut prefix = [0u8; 4];
    stream.read_exact(&mut prefix).await.unwrap();
    let len = u32::from_be_bytes(prefix) as usize;
    let mut rest = vec![0u8; len + 32];
    stream.read_exact(&mut rest).await.unwrap();

    // Send a frame whose MAC is all zeros about a valid envelope.
    let payload = postcard::to_allocvec(&BridgeMessage::Heartbeat).unwrap();
    let envelope = {
        let mut e = Vec::new();
        e.push(1); // seq varint
        e.push(0); // ts zigzag 0
        e.push(u8::try_from(payload.len()).unwrap());
        e.extend_from_slice(&payload);
        e
    };
    let mut frame = Vec::new();
    frame.extend_from_slice(&u32::try_from(envelope.len()).unwrap().to_be_bytes());
    frame.extend_from_slice(&envelope);
    frame.extend_from_slice(&[0u8; 32]);
    stream.write_all(&frame).await.unwrap();

    // The daemon must drop the connection without processing a tick/signal.
    let mut probe = [0u8; 64];
    let closed = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut probe)).await;
    assert!(
        matches!(closed, Ok(Ok(0) | Err(_))),
        "tampered peer should be disconnected, got {closed:?}"
    );
    assert_eq!(daemon.orchestrator.counters().snapshot().ticks, 0);

    server_task.abort();
    let _ = std::fs::remove_file(&db);
}
