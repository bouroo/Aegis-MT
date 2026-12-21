//! Tests for the M2 bridge transport: payload codec, handshake, MACs, and
//! sequence/oversize defenses.

use std::net::SocketAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use super::message::{
    BRIDGE_PROTOCOL_VERSION, BridgeErrorPayload, BridgeMessage, BridgeOrderRequest,
    BridgeOrderResult, BridgeOrderStatus, BridgeOrderType, BridgeSide, BridgeSignal,
    BridgeSignalKind, BridgeTick, DEFAULT_CAPABILITIES, Hello, HelloAck, Reject,
};
use super::{BridgeConnection, BridgeError, BridgeKeys, server_handshake_with_nonce};
use crate::auth::{FrameMac, SessionNonce, frame_mac, verify_frame_mac};
use crate::codec::{Frame, FrameCodec, MAX_FRAME_BYTES};

fn keys() -> BridgeKeys {
    BridgeKeys::new([0x22; 32], [0x33; 32])
}

async fn spawn_server(
    nonce: SessionNonce,
    keys: BridgeKeys,
) -> (
    SocketAddr,
    tokio::task::JoinHandle<
        Result<(super::AcceptedPeer, BridgeConnection<TcpStream>), BridgeError>,
    >,
) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        server_handshake_with_nonce(stream, keys, nonce).await
    });
    (addr, handle)
}

#[tokio::test]
async fn messages_roundtrip_through_postcard() {
    let messages = vec![
        BridgeMessage::Hello(Hello {
            protocol_version: BRIDGE_PROTOCOL_VERSION,
            capabilities: DEFAULT_CAPABILITIES,
        }),
        BridgeMessage::HelloAck(HelloAck {
            client_id: "ea-1".into(),
            ea_version: "1.0".into(),
        }),
        BridgeMessage::Ready,
        BridgeMessage::Tick(BridgeTick {
            ts: 1_700_000_000_000,
            symbol: "EURUSD".into(),
            bid: 1.1,
            ask: 1.1002,
            volume: 1.0,
        }),
        BridgeMessage::Signal(BridgeSignal {
            symbol: "EURUSD".into(),
            kind: BridgeSignalKind::EnterLong,
            confidence: 0.8,
            sl: Some(1.09),
            tp: Some(1.11),
            rationale: Some("ema cross".into()),
        }),
        BridgeMessage::Signal(BridgeSignal {
            symbol: "EURUSD".into(),
            kind: BridgeSignalKind::Exit,
            confidence: 0.8,
            sl: None,
            tp: None,
            rationale: Some("exit".into()),
        }),
        BridgeMessage::Heartbeat,
        BridgeMessage::Error(BridgeErrorPayload {
            code: "bad".into(),
            message: "nope".into(),
        }),
        BridgeMessage::OrderRequest(BridgeOrderRequest {
            order_id: "live-00000001".into(),
            symbol: "EURUSD".into(),
            side: BridgeSide::Buy,
            volume: 1.0,
            order_type: BridgeOrderType::Market,
            price: None,
            sl: Some(1.09),
            tp: None,
            strategy: Some("ema_cross".into()),
            rationale: Some("ema cross".into()),
        }),
        BridgeMessage::OrderResult(BridgeOrderResult {
            order_id: "live-00000001".into(),
            status: BridgeOrderStatus::Filled,
            fill_price: 1.1002,
            filled_volume: 1.0,
            error: None,
            ts: 1_700_000_000_000,
        }),
        BridgeMessage::OrderResult(BridgeOrderResult {
            order_id: "live-00000002".into(),
            status: BridgeOrderStatus::Rejected,
            fill_price: 0.0,
            filled_volume: 0.0,
            error: Some("market closed".into()),
            ts: 1_700_000_001_000,
        }),
    ];
    for message in messages {
        let bytes = postcard::to_allocvec(&message).unwrap();
        let decoded: BridgeMessage = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, message);
    }
}

#[test]
fn message_variant_indices_are_pinned() {
    // The MQ5 client switches on these exact bytes.
    let hello = postcard::to_allocvec(&BridgeMessage::Hello(Hello {
        protocol_version: BRIDGE_PROTOCOL_VERSION,
        capabilities: DEFAULT_CAPABILITIES,
    }))
    .unwrap();
    assert_eq!(hello, vec![0x00, 0x02, 0x71]);

    // Live order messages are appended after every v1 variant so existing
    // variant indices 0..=12 remain byte-stable.
    let request = postcard::to_allocvec(&BridgeMessage::OrderRequest(BridgeOrderRequest {
        order_id: String::new(),
        symbol: String::new(),
        side: BridgeSide::Buy,
        volume: 0.0,
        order_type: BridgeOrderType::Market,
        price: None,
        sl: None,
        tp: None,
        strategy: None,
        rationale: None,
    }))
    .unwrap();
    let mut expected_request = vec![0x0d, 0x00, 0x00, 0x00];
    expected_request.extend_from_slice(&[0u8; 8]); // volume f64
    expected_request.extend_from_slice(&[0u8; 6]); // order type + 5 option tags
    assert_eq!(request, expected_request);

    let result = postcard::to_allocvec(&BridgeMessage::OrderResult(BridgeOrderResult {
        order_id: String::new(),
        status: BridgeOrderStatus::Filled,
        fill_price: 0.0,
        filled_volume: 0.0,
        error: None,
        ts: 0,
    }))
    .unwrap();
    assert_eq!(result[0], 0x0e);

    assert_eq!(
        postcard::to_allocvec(&BridgeMessage::Ready).unwrap(),
        vec![0x04]
    );
    assert_eq!(
        postcard::to_allocvec(&BridgeMessage::Heartbeat).unwrap(),
        vec![0x0b]
    );
    assert_eq!(
        postcard::to_allocvec(&BridgeMessage::Reject(Reject {
            reason: "no".into()
        }))
        .unwrap(),
        vec![0x05, 0x02, b'n', b'o']
    );
}

#[test]
fn live_order_payloads_have_stable_postcard_layout() {
    // MQ5 reads/writes these fields in order. Option<T> is a one-byte tag
    // followed by the value when present; f64 is little-endian IEEE-754.
    let request = BridgeMessage::OrderRequest(BridgeOrderRequest {
        order_id: "live-00000001".into(),
        symbol: "EURUSD".into(),
        side: BridgeSide::Sell,
        volume: 0.5,
        order_type: BridgeOrderType::Market,
        price: Some(1.1),
        sl: None,
        tp: Some(1.2),
        strategy: None,
        rationale: Some("test".into()),
    });
    let bytes = postcard::to_allocvec(&request).unwrap();
    assert_eq!(bytes[0], 0x0d);
    // String length prefix is a varint; the first field is "live-00000001".
    assert_eq!(bytes[1], 13);
    assert_eq!(&bytes[2..15], b"live-00000001");
    // The decoded value must round-trip exactly.
    let decoded: BridgeMessage = postcard::from_bytes(&bytes).unwrap();
    assert_eq!(decoded, request);
}

#[test]
fn ready_frame_matches_golden_vector() {
    // Frame carrying `Ready`: postcard envelope = seq(0), ts(0), payload len 1,
    // payload byte 0x04; length prefix is 4 BE bytes.
    let frame = Frame {
        seq: 0,
        ts: 0,
        payload: postcard::to_allocvec(&BridgeMessage::Ready).unwrap(),
    };
    let bytes = FrameCodec::encode(&frame).unwrap();
    assert_eq!(bytes, vec![0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x01, 0x04]);
}

#[tokio::test]
async fn handshake_succeeds_with_matching_keys() {
    let nonce = SessionNonce::from_bytes([7u8; 16]);
    let (addr, server) = spawn_server(nonce, keys()).await;

    let mut client = super::dial(addr, keys(), "ea-1", "1.0").await.unwrap();
    let (peer, mut server_conn) = server.await.unwrap().unwrap();

    assert_eq!(peer.identity.client_id, "ea-1");
    assert_eq!(peer.identity.ea_version, "1.0");
    assert_eq!(peer.capabilities, DEFAULT_CAPABILITIES);

    // Authenticated traffic works both ways after the handshake.
    let tick = BridgeTick {
        ts: 42,
        symbol: "EURUSD".into(),
        bid: 1.1,
        ask: 1.1002,
        volume: 2.0,
    };
    server_conn
        .send(&BridgeMessage::Tick(tick.clone()))
        .await
        .unwrap();
    assert_eq!(client.recv().await.unwrap(), BridgeMessage::Tick(tick));
    client.send(&BridgeMessage::Heartbeat).await.unwrap();
    assert_eq!(server_conn.recv().await.unwrap(), BridgeMessage::Heartbeat);
}

#[tokio::test]
async fn handshake_rejects_a_wrong_session_key() {
    let nonce = SessionNonce::from_bytes([9u8; 16]);
    let (addr, server) = spawn_server(nonce, keys()).await;

    let wrong = BridgeKeys::new([0x44; 32], [0x33; 32]);
    let Err(err) = super::dial(addr, wrong, "ea-1", "1.0").await else {
        panic!("wrong key must not authenticate");
    };
    assert!(matches!(err, BridgeError::Unauthorized(_)), "got {err:?}");

    let server_result = server.await.unwrap();
    assert!(matches!(server_result, Err(BridgeError::Unauthorized(_))));
}

#[tokio::test]
async fn tampered_frame_fails_its_mac() {
    let (a, mut writer) = tokio::io::duplex(4096);
    let mut conn = BridgeConnection::new(a, keys().frame_key);
    let frame = Frame {
        seq: 1,
        ts: 100,
        payload: postcard::to_allocvec(&BridgeMessage::Heartbeat).unwrap(),
    };
    let wire = FrameCodec::encode(&frame).unwrap();
    let mac = frame_mac(&keys().frame_key, 1, 100, &wire);
    writer.write_all(&wire).await.unwrap();
    let mut tampered = mac.0;
    tampered[0] ^= 0xff;
    writer.write_all(&tampered).await.unwrap();

    let err = conn.recv().await.unwrap_err();
    assert!(matches!(err, BridgeError::Unauthorized(_)), "got {err:?}");
}

#[tokio::test]
async fn replayed_sequence_number_is_rejected() {
    let (a, mut wire_peer) = tokio::io::duplex(4096);
    let mut conn = BridgeConnection::new(a, keys().frame_key);

    let frame = Frame {
        seq: 1,
        ts: 100,
        payload: postcard::to_allocvec(&BridgeMessage::Heartbeat).unwrap(),
    };
    let wire = FrameCodec::encode(&frame).unwrap();
    let mac = frame_mac(&keys().frame_key, 1, 100, &wire);
    wire_peer.write_all(&wire).await.unwrap();
    wire_peer.write_all(&mac.0).await.unwrap();

    assert_eq!(conn.recv().await.unwrap(), BridgeMessage::Heartbeat);

    // Replaying the same seq must be rejected.
    wire_peer.write_all(&wire).await.unwrap();
    wire_peer.write_all(&mac.0).await.unwrap();
    let err = conn.recv().await.unwrap_err();
    assert!(matches!(err, BridgeError::Unauthorized(_)), "got {err:?}");
}

#[tokio::test]
async fn oversized_length_prefix_is_rejected() {
    let (a, mut wire_peer) = tokio::io::duplex(4096);
    let mut conn = BridgeConnection::new(a, keys().frame_key);

    let len = u32::try_from(MAX_FRAME_BYTES + 1).unwrap();
    wire_peer.write_all(&len.to_be_bytes()).await.unwrap();

    let err = conn.recv().await.unwrap_err();
    assert!(matches!(err, BridgeError::Protocol(_)), "got {err:?}");
}

#[tokio::test]
async fn sequence_numbers_advance_on_send() {
    let (a, mut wire_peer) = tokio::io::duplex(4096);
    let mut conn = BridgeConnection::new(a, keys().frame_key);
    conn.send(&BridgeMessage::Heartbeat).await.unwrap();
    conn.send(&BridgeMessage::Heartbeat).await.unwrap();

    let mut seen = Vec::new();
    for _ in 0..2 {
        let mut len_buf = [0u8; 4];
        wire_peer.read_exact(&mut len_buf).await.unwrap();
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut body = vec![0u8; len];
        wire_peer.read_exact(&mut body).await.unwrap();
        let mut mac = [0u8; 32];
        wire_peer.read_exact(&mut mac).await.unwrap();
        let mut wire = Vec::from(len_buf);
        wire.extend_from_slice(&body);
        let (frame, _) = FrameCodec::decode(&wire).unwrap().unwrap();
        assert!(verify_frame_mac(
            &keys().frame_key,
            frame.seq,
            frame.ts,
            &wire,
            &FrameMac(mac)
        ));
        seen.push(frame.seq);
    }
    assert_eq!(seen, vec![1, 2]);
}

#[test]
fn bridge_signal_to_domain_carries_ea_name() {
    let signal = BridgeSignal {
        symbol: "EURUSD".into(),
        kind: BridgeSignalKind::EnterShort,
        confidence: 0.7,
        sl: None,
        tp: None,
        rationale: None,
    };
    let domain = signal.to_domain_signal("bridge-ea");
    assert_eq!(domain.ea, "bridge-ea");
    assert_eq!(domain.symbol, "EURUSD");
    assert_eq!(domain.kind, domain::SignalKind::EnterShort);
    assert!((domain.confidence - 0.7).abs() < f64::EPSILON);
}

#[test]
fn golden_mq5_message_vectors_are_stable() {
    // Byte-exact expectations for mq5/AegisBridge.mq5. Changing any of these
    // breaks the EA encoder and must be treated as a protocol version bump.
    let ack = postcard::to_allocvec(&BridgeMessage::HelloAck(HelloAck {
        client_id: "ea-1".into(),
        ea_version: "1.0".into(),
    }))
    .unwrap();
    assert_eq!(
        ack,
        vec![0x01, 0x04, 0x65, 0x61, 0x2d, 0x31, 0x03, 0x31, 0x2e, 0x30]
    );

    let challenge = postcard::to_allocvec(&BridgeMessage::Challenge(super::Challenge {
        nonce: [0xab; 16],
    }))
    .unwrap();
    assert_eq!(
        challenge,
        vec![
            0x02, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab, 0xab,
            0xab, 0xab, 0xab
        ]
    );

    let response = postcard::to_allocvec(&BridgeMessage::ChallengeResponse(
        super::ChallengeResponse { mac: [0xab; 32] },
    ))
    .unwrap();
    let mut expected_response = vec![0x03];
    expected_response.extend_from_slice(&[0xab; 32]);
    assert_eq!(response, expected_response);

    let tick_message = BridgeMessage::Tick(BridgeTick {
        ts: 1_700_000_000_000,
        symbol: "EURUSD".into(),
        bid: 1.1,
        ask: 1.1002,
        volume: 1.0,
    });
    let payload = postcard::to_allocvec(&tick_message).unwrap();
    assert_eq!(
        payload,
        vec![
            0x06, 0x80, 0xa0, 0xab, 0xfe, 0xf9, 0x62, 0x06, 0x45, 0x55, 0x52, 0x55, 0x53, 0x44,
            0x9a, 0x99, 0x99, 0x99, 0x99, 0x99, 0xf1, 0x3f, 0x7c, 0xf2, 0xb0, 0x50, 0x6b, 0x9a,
            0xf1, 0x3f, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x3f
        ]
    );
}

#[test]
fn golden_mq5_tick_frame_and_mac_are_stable() {
    let key = [0x33u8; 32];
    let frame = Frame {
        seq: 2,
        ts: 1_700_000_000_000,
        payload: postcard::to_allocvec(&BridgeMessage::Tick(BridgeTick {
            ts: 1_700_000_000_000,
            symbol: "EURUSD".into(),
            bid: 1.1,
            ask: 1.1002,
            volume: 1.0,
        }))
        .unwrap(),
    };
    let wire = FrameCodec::encode(&frame).unwrap();
    assert_eq!(
        wire,
        vec![
            0x00, 0x00, 0x00, 0x2e, 0x02, 0x80, 0xa0, 0xab, 0xfe, 0xf9, 0x62, 0x26, 0x06, 0x80,
            0xa0, 0xab, 0xfe, 0xf9, 0x62, 0x06, 0x45, 0x55, 0x52, 0x55, 0x53, 0x44, 0x9a, 0x99,
            0x99, 0x99, 0x99, 0x99, 0xf1, 0x3f, 0x7c, 0xf2, 0xb0, 0x50, 0x6b, 0x9a, 0xf1, 0x3f,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf0, 0x3f
        ]
    );
    let mac = frame_mac(&key, frame.seq, frame.ts, &wire);
    assert_eq!(
        mac.to_hex(),
        "1031b1997673bb501175229d7b5990b7987cef356c93e9bb7ef80af5a2ad1044"
    );
}
