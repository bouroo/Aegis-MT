use crate::auth::{
    FrameMac, SessionNonce, challenge_response, frame_mac, key_to_hex, macs_equal, parse_key,
    verify_challenge_response, verify_frame_mac,
};
use crate::backend::{Backend, BackendKind};
use crate::clock::{Clock, ManualClock};
use crate::codec::{Frame, FrameCodec, FrameDecodeError};
use crate::{DryRunBackend, ReplayBackend};
use domain::{OrderRequest, OrderSide, OrderType, Tick, TraceId};

fn request(symbol: &str, lots: f64) -> OrderRequest {
    OrderRequest {
        trace_id: TraceId::new(),
        symbol: symbol.into(),
        side: OrderSide::Buy,
        lots,
        order_type: OrderType::Market,
        price: None,
        sl: None,
        tp: None,
        strategy: None,
        rationale: None,
    }
}

fn tick(ts: i64, symbol: &str, bid: f64, ask: f64) -> Tick {
    Tick {
        ts,
        symbol: symbol.into(),
        bid,
        ask,
        volume: 1.0,
    }
}

#[test]
fn frame_roundtrips() {
    let frame = Frame {
        seq: 7,
        ts: 1_700_000_000_000,
        payload: vec![1, 2, 3, 4, 5],
    };
    let bytes = FrameCodec::encode(&frame).unwrap();
    let (decoded, consumed) = FrameCodec::decode(&bytes).unwrap().unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(consumed, bytes.len());
}

#[test]
fn frame_length_prefix_is_big_endian_u32() {
    let frame = Frame {
        seq: 1,
        ts: 0,
        payload: vec![0u8; 3],
    };
    let bytes = FrameCodec::encode(&frame).unwrap();
    let len = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    assert_eq!(len + 4, bytes.len());
}

#[test]
fn decode_returns_none_for_partial_frame() {
    let frame = Frame {
        seq: 1,
        ts: 0,
        payload: vec![9u8; 16],
    };
    let bytes = FrameCodec::encode(&frame).unwrap();
    assert!(
        FrameCodec::decode(&bytes[..bytes.len() - 1])
            .unwrap()
            .is_none()
    );
    assert!(FrameCodec::decode(&bytes[..2]).unwrap().is_none());
}

#[test]
fn decode_rejects_oversized_length_prefix() {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u32::MAX.to_be_bytes());
    assert!(matches!(
        FrameCodec::decode(&bytes),
        Err(FrameDecodeError::TooLarge { .. })
    ));
}

#[test]
fn golden_frame_vector_is_stable() {
    // Golden vector: locks the wire format so M2's MQ5 client can be written
    // against a byte-exact expectation. Empty envelope encodes to three bytes
    // under postcard (varint seq, varint ts, varint-length empty payload).
    let frame = Frame {
        seq: 0,
        ts: 0,
        payload: Vec::new(),
    };
    let bytes = FrameCodec::encode(&frame).unwrap();
    assert_eq!(bytes.len(), 4 + 3);
    assert_eq!(&bytes[..4], &[0, 0, 0, 3]);
    assert_eq!(&bytes[4..], &[0, 0, 0]);
}

#[test]
fn frame_mac_detects_tampering() {
    let key = parse_key(&"11".repeat(32)).unwrap();
    let mac = frame_mac(&key, 1, 100, b"payload");
    assert!(verify_frame_mac(&key, 1, 100, b"payload", &mac));
    assert!(!verify_frame_mac(&key, 2, 100, b"payload", &mac));
    assert!(!verify_frame_mac(&key, 1, 101, b"payload", &mac));
    assert!(!verify_frame_mac(&key, 1, 100, b"payloae", &mac));
}

#[test]
fn challenge_response_verifies_only_for_its_nonce() {
    let key = parse_key(&"22".repeat(32)).unwrap();
    let nonce = SessionNonce::from_bytes([7u8; 16]);
    let other = SessionNonce::from_bytes([8u8; 16]);
    let response = challenge_response(&key, &nonce);
    assert!(verify_challenge_response(&key, &nonce, &response));
    assert!(!verify_challenge_response(&key, &other, &response));
}

#[test]
fn mac_comparison_is_exact() {
    let a = FrameMac([1u8; 32]);
    let b = FrameMac([1u8; 32]);
    let c = FrameMac([2u8; 32]);
    assert!(macs_equal(&a, &b));
    assert!(!macs_equal(&a, &c));
}

#[test]
fn key_hex_roundtrips() {
    let key = parse_key(&"ab".repeat(32)).unwrap();
    assert_eq!(parse_key(&key_to_hex(&key)).unwrap(), key);
}

#[test]
fn dry_run_fills_deterministically() {
    // The clock is injected, so the whole fill — price, volume, and timestamp
    // — is reproducible.
    let run = || {
        let backend = DryRunBackend::new(42, Box::new(ManualClock::new(1_000)));
        backend.set_tick(tick(1000, "EURUSD", 1.1000, 1.1002));
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let report = backend.submit_order(request("EURUSD", 1.0)).await.unwrap();
            report.fill.unwrap()
        })
    };
    let a = run();
    let b = run();
    assert_eq!(a, b, "same seed and input must yield identical fills");
    assert_eq!(
        a.ts, 1_000,
        "the fill timestamp comes from the injected clock"
    );
}

#[test]
fn dry_run_uses_ask_for_buys_and_bid_for_sells() {
    let backend = DryRunBackend::with_seed(1);
    backend.set_tick(tick(1000, "EURUSD", 1.1000, 1.1002));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let buy = backend.submit_order(request("EURUSD", 1.0)).await.unwrap();
        let buy_price = buy.fill.unwrap().price;
        assert!(buy_price >= 1.1002, "buy fills at or above the ask");

        let mut sell_req = request("EURUSD", 1.0);
        sell_req.side = OrderSide::Sell;
        let sell = backend.submit_order(sell_req).await.unwrap();
        let sell_price = sell.fill.unwrap().price;
        assert!(sell_price <= 1.1000, "sell fills at or below the bid");
    });
}

#[test]
fn dry_run_tracks_positions() {
    let backend = DryRunBackend::with_seed(7);
    backend.set_tick(tick(1000, "EURUSD", 1.1000, 1.1002));
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        backend.submit_order(request("EURUSD", 2.0)).await.unwrap();
        let positions = backend.positions().await.unwrap();
        assert_eq!(positions.len(), 1);
        assert_eq!(positions[0].symbol, "EURUSD");
        assert!((positions[0].volume - 2.0).abs() < f64::EPSILON);
    });
}

#[tokio::test]
async fn dry_run_rejects_unknown_symbol() {
    let backend = DryRunBackend::with_seed(3);
    assert!(backend.submit_order(request("GBPUSD", 1.0)).await.is_err());
}

#[tokio::test]
async fn replay_backend_replays_recorded_ticks() {
    let ticks = vec![
        tick(1000, "EURUSD", 1.1000, 1.1002),
        tick(2000, "EURUSD", 1.1010, 1.1012),
    ];
    let backend = ReplayBackend::new(ticks);
    assert_eq!(backend.tick_count(), 2);

    let first = backend.next_tick().await.unwrap().unwrap();
    assert_eq!(first.ts, 1000);
    let second = backend.next_tick().await.unwrap().unwrap();
    assert_eq!(second.ts, 2000);
    assert!(backend.next_tick().await.unwrap().is_none());
}

#[tokio::test]
async fn replay_backend_fills_at_recorded_price() {
    let backend = ReplayBackend::new(vec![tick(1000, "EURUSD", 1.1000, 1.1002)]);
    backend.next_tick().await.unwrap().unwrap();
    let report = backend.submit_order(request("EURUSD", 1.0)).await.unwrap();
    let fill = report.fill.unwrap();
    assert!(
        (fill.price - 1.1002).abs() < 1e-12,
        "replay fills exactly, got {}",
        fill.price
    );
    assert_eq!(
        fill.ts, 1000,
        "replay timestamps come from the recorded clock"
    );
}

#[tokio::test]
async fn replay_backend_nets_an_opposing_close() {
    let backend = ReplayBackend::new(vec![tick(1000, "EURUSD", 1.1000, 1.1002)]);
    backend.next_tick().await.unwrap().unwrap();
    backend.submit_order(request("EURUSD", 1.0)).await.unwrap();
    let mut close = request("EURUSD", 1.0);
    close.side = OrderSide::Sell;
    backend.submit_order(close).await.unwrap();
    assert_eq!(backend.positions().await.unwrap().len(), 0);
}

#[tokio::test]
async fn backend_kind_is_reported() {
    assert_eq!(DryRunBackend::with_seed(1).kind(), BackendKind::DryRun);
    assert_eq!(ReplayBackend::new(Vec::new()).kind(), BackendKind::Replay);
}

#[tokio::test]
async fn manual_clock_advances() {
    let clock = ManualClock::new(100);
    assert_eq!(clock.now_ms(), 100);
    clock.advance(std::time::Duration::from_millis(50));
    assert_eq!(clock.now_ms(), 150);
}

#[test]
fn backend_kinds_name_their_venues() {
    let kinds = [BackendKind::DryRun, BackendKind::Replay, BackendKind::Live];
    let names: Vec<&str> = kinds.into_iter().map(BackendKind::as_str).collect();
    assert_eq!(names, ["dry_run", "replay", "live"]);
}
