//! The authenticated MT5 bridge transport (M2).
//!
//! Topology: MQL5 has client sockets only, so the daemon listens and the EA
//! dials out. Framing and authentication follow `docs/BRIDGE_PROTOCOL.md`:
//!
//! 1. The daemon sends `Hello` (plain frame).
//! 2. The EA answers `HelloAck` (plain frame).
//! 3. The daemon sends a 16-byte `Challenge` (plain frame).
//! 4. The EA answers `ChallengeResponse` = HMAC-SHA256(session_key, nonce).
//! 5. The daemon sends `Ready`, authenticated like every later frame.
//!
//! Every authenticated frame is `[u32 BE length][postcard envelope][mac]`, where
//! the MAC is `HMAC-SHA256(frame_key, seq_be64 || ts_be64 || wire_frame)` and
//! `wire_frame` is the length prefix plus the envelope bytes. The MAC therefore
//! covers the length prefix as well as the envelope.
//!
//! Confidentiality is *not* provided. Run the bridge over `WireGuard` or `stunnel`;
//! `SocketConnect` is raw TCP without TLS.

mod message;

use std::net::SocketAddr;
use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::auth::{
    FrameMac, SessionNonce, challenge_response, frame_mac, verify_challenge_response,
    verify_frame_mac,
};
use crate::codec::{Frame, FrameCodec, FrameDecodeError, MAX_FRAME_BYTES};

pub use message::{
    BRIDGE_PROTOCOL_VERSION, BridgeAccount, BridgeBar, BridgeErrorPayload, BridgeMessage,
    BridgeOrderRequest, BridgeOrderResult, BridgeOrderStatus, BridgeOrderType, BridgeOrderUpdate,
    BridgeSide, BridgeSignal, BridgeSignalKind, BridgeTick, CAP_ACCOUNT, CAP_BARS, CAP_HEARTBEAT,
    CAP_LIVE_ORDERS, CAP_ORDER_UPDATES, CAP_SIGNALS, CAP_TICKS, Challenge, ChallengeResponse,
    DEFAULT_CAPABILITIES, Hello, HelloAck, Reject,
};

/// Size of a frame MAC on the wire.
pub const MAC_BYTES: usize = 32;

/// How long a handshake may take before the peer is dropped.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Failure in the bridge transport.
#[derive(Debug, Error)]
pub enum BridgeError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("frame error: {0}")]
    Frame(#[from] FrameDecodeError),
    #[error("protocol violation: {0}")]
    Protocol(String),
    #[error("authentication failed: {0}")]
    Unauthorized(String),
    #[error("handshake timed out")]
    Timeout,
}

/// The two pre-shared keys the bridge needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeKeys {
    /// Key for the challenge-response handshake.
    pub session_key: [u8; 32],
    /// Key for per-frame MACs.
    pub frame_key: [u8; 32],
}

impl BridgeKeys {
    /// Builds keys from two 32-byte arrays.
    #[must_use]
    pub const fn new(session_key: [u8; 32], frame_key: [u8; 32]) -> Self {
        Self {
            session_key,
            frame_key,
        }
    }
}

/// What the EA claims about itself in `HelloAck`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientIdentity {
    pub client_id: String,
    pub ea_version: String,
}

/// A peer that completed the handshake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedPeer {
    pub identity: ClientIdentity,
    pub capabilities: u32,
}

/// A bridge connection over any byte stream.
pub struct BridgeConnection<S> {
    stream: S,
    frame_key: [u8; 32],
    /// Next outgoing sequence number.
    next_seq: u64,
    /// Highest incoming sequence number accepted so far.
    last_peer_seq: u64,
}

impl<S> BridgeConnection<S>
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    /// Wraps an already-handshaken stream.
    #[must_use]
    pub fn new(stream: S, frame_key: [u8; 32]) -> Self {
        Self {
            stream,
            frame_key,
            next_seq: 1,
            last_peer_seq: 0,
        }
    }

    /// Sends a message, authenticated with the frame key.
    ///
    /// # Errors
    /// Returns [`BridgeError::Io`] when the stream write fails.
    pub async fn send(&mut self, message: &BridgeMessage) -> Result<(), BridgeError> {
        let ts = now_ms();
        let seq = self.next_seq;
        let frame = Frame {
            seq,
            ts,
            payload: postcard::to_allocvec(message)
                .map_err(|e| BridgeError::Protocol(format!("cannot encode message: {e}")))?,
        };
        let wire = FrameCodec::encode(&frame)
            .map_err(|e| BridgeError::Protocol(format!("cannot encode frame: {e}")))?;
        let mac = frame_mac(&self.frame_key, seq, ts, &wire);
        self.stream.write_all(&wire).await?;
        self.stream.write_all(&mac.0).await?;
        self.stream.flush().await?;
        self.next_seq = seq.saturating_add(1);
        Ok(())
    }

    /// Receives one authenticated message.
    ///
    /// Frames whose MAC fails, whose sequence number does not advance, or whose
    /// payload does not decode are rejected.
    ///
    /// # Errors
    /// Returns [`BridgeError`] on a malformed, unauthenticated, or replayed frame.
    pub async fn recv(&mut self) -> Result<BridgeMessage, BridgeError> {
        let mut len_buf = [0u8; 4];
        self.stream.read_exact(&mut len_buf).await?;
        let len = u32::from_be_bytes(len_buf) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(BridgeError::Protocol(format!(
                "frame length {len} exceeds maximum {MAX_FRAME_BYTES}"
            )));
        }
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body).await?;
        let mut mac_buf = [0u8; MAC_BYTES];
        self.stream.read_exact(&mut mac_buf).await?;

        let mut wire = Vec::with_capacity(4 + len);
        wire.extend_from_slice(&len_buf);
        wire.extend_from_slice(&body);

        let (frame, consumed) = FrameCodec::decode(&wire)?.ok_or_else(|| {
            BridgeError::Protocol("complete frame could not be decoded".to_string())
        })?;
        debug_assert_eq!(consumed, wire.len());

        let presented = FrameMac(mac_buf);
        if !verify_frame_mac(&self.frame_key, frame.seq, frame.ts, &wire, &presented) {
            return Err(BridgeError::Unauthorized(format!(
                "frame {} failed its MAC",
                frame.seq
            )));
        }
        if frame.seq <= self.last_peer_seq {
            return Err(BridgeError::Unauthorized(format!(
                "frame sequence {} did not advance past {}",
                frame.seq, self.last_peer_seq
            )));
        }
        self.last_peer_seq = frame.seq;

        postcard::from_bytes(&frame.payload)
            .map_err(|e| BridgeError::Protocol(format!("cannot decode message: {e}")))
    }

    /// Signals the peer that the connection is closing with an `Error` message.
    pub async fn close_with_error(&mut self, code: &str, message: &str) {
        let error = BridgeMessage::Error(BridgeErrorPayload {
            code: code.into(),
            message: message.into(),
        });
        let _ = self.send(&error).await;
        let _ = self.stream.shutdown().await;
    }
}

/// A listening bridge endpoint.
pub struct BridgeListener {
    listener: TcpListener,
    keys: BridgeKeys,
    local_addr: SocketAddr,
}

impl BridgeListener {
    /// Binds the bridge listener.
    ///
    /// # Errors
    /// Returns [`BridgeError::Io`] when the address cannot be bound.
    pub async fn bind(addr: SocketAddr, keys: BridgeKeys) -> Result<Self, BridgeError> {
        let listener = TcpListener::bind(addr).await?;
        let local_addr = listener.local_addr()?;
        Ok(Self {
            listener,
            keys,
            local_addr,
        })
    }

    /// The bound address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// The pre-shared keys this listener authenticates with.
    #[must_use]
    pub fn keys(&self) -> BridgeKeys {
        self.keys
    }

    /// Accepts one TCP connection. Does not handshake yet.
    ///
    /// # Errors
    /// Returns [`BridgeError::Io`] when accepting fails.
    pub async fn accept_tcp(&self) -> Result<TcpStream, BridgeError> {
        let (stream, _peer) = self.listener.accept().await?;
        Ok(stream)
    }

    /// Accepts a TCP connection and runs the server side of the handshake.
    ///
    /// # Errors
    /// Returns [`BridgeError`] when the peer fails authentication or times out.
    pub async fn accept(&self) -> Result<(AcceptedPeer, BridgeConnection<TcpStream>), BridgeError> {
        let stream = self.accept_tcp().await?;
        let nonce = random_nonce()?;
        server_handshake_with_nonce(stream, self.keys, nonce).await
    }
}

/// Runs the server half of the handshake over `stream`.
///
/// Uses a fresh random nonce.
///
/// # Errors
/// Returns [`BridgeError`] when the peer fails authentication or times out.
pub async fn server_handshake(
    stream: TcpStream,
    keys: BridgeKeys,
) -> Result<(AcceptedPeer, BridgeConnection<TcpStream>), BridgeError> {
    server_handshake_with_nonce(stream, keys, random_nonce()?).await
}

/// Runs the server half of the handshake with a caller-supplied nonce.
///
/// Deterministic nonces keep the conformance tests reproducible.
///
/// # Errors
/// Returns [`BridgeError`] on protocol violation, authentication failure, or
/// timeout.
pub async fn server_handshake_with_nonce(
    stream: TcpStream,
    keys: BridgeKeys,
    nonce: SessionNonce,
) -> Result<(AcceptedPeer, BridgeConnection<TcpStream>), BridgeError> {
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async move {
        let mut stream = stream;
        stream.set_nodelay(true).ok();

        send_plain(
            &mut stream,
            &BridgeMessage::Hello(Hello {
                protocol_version: BRIDGE_PROTOCOL_VERSION,
                capabilities: DEFAULT_CAPABILITIES,
            }),
        )
        .await?;

        let hello_ack = match recv_plain(&mut stream).await? {
            BridgeMessage::HelloAck(ack) => ack,
            other => {
                return Err(BridgeError::Protocol(format!(
                    "expected HelloAck, got {}",
                    message_name(&other)
                )));
            }
        };
        if hello_ack.client_id.trim().is_empty() {
            return Err(BridgeError::Protocol(
                "HelloAck carries no client id".into(),
            ));
        }

        send_plain(
            &mut stream,
            &BridgeMessage::Challenge(Challenge {
                nonce: *nonce.as_bytes(),
            }),
        )
        .await?;

        let presented = match recv_plain(&mut stream).await? {
            BridgeMessage::ChallengeResponse(response) => FrameMac(response.mac),
            other => {
                return Err(BridgeError::Protocol(format!(
                    "expected ChallengeResponse, got {}",
                    message_name(&other)
                )));
            }
        };
        if !verify_challenge_response(&keys.session_key, &nonce, &presented) {
            let mut connection = BridgeConnection::new(stream, keys.frame_key);
            connection
                .close_with_error("unauthorized", "challenge response did not verify")
                .await;
            return Err(BridgeError::Unauthorized(
                "challenge response did not verify".into(),
            ));
        }

        let mut connection = BridgeConnection::new(stream, keys.frame_key);
        connection.send(&BridgeMessage::Ready).await?;
        Ok((
            AcceptedPeer {
                identity: ClientIdentity {
                    client_id: hello_ack.client_id,
                    ea_version: hello_ack.ea_version,
                },
                capabilities: DEFAULT_CAPABILITIES,
            },
            connection,
        ))
    })
    .await
    .map_err(|_| BridgeError::Timeout)?
}

/// Dials the daemon and runs the client half of the handshake.
///
/// # Errors
/// Returns [`BridgeError`] when the connection, protocol exchange, or the
/// `Ready` MAC fails.
pub async fn dial(
    addr: SocketAddr,
    keys: BridgeKeys,
    client_id: &str,
    ea_version: &str,
) -> Result<BridgeConnection<TcpStream>, BridgeError> {
    let stream = TcpStream::connect(addr).await?;
    tokio::time::timeout(HANDSHAKE_TIMEOUT, async move {
        let mut stream = stream;
        stream.set_nodelay(true).ok();

        let hello = match recv_plain(&mut stream).await? {
            BridgeMessage::Hello(hello) => hello,
            other => {
                return Err(BridgeError::Protocol(format!(
                    "expected Hello, got {}",
                    message_name(&other)
                )));
            }
        };
        if hello.protocol_version != BRIDGE_PROTOCOL_VERSION {
            return Err(BridgeError::Protocol(format!(
                "server speaks protocol {}, client speaks {}",
                hello.protocol_version, BRIDGE_PROTOCOL_VERSION
            )));
        }

        send_plain(
            &mut stream,
            &BridgeMessage::HelloAck(HelloAck {
                client_id: client_id.to_string(),
                ea_version: ea_version.to_string(),
            }),
        )
        .await?;

        let nonce = match recv_plain(&mut stream).await? {
            BridgeMessage::Challenge(challenge) => SessionNonce::from_bytes(challenge.nonce),
            other => {
                return Err(BridgeError::Protocol(format!(
                    "expected Challenge, got {}",
                    message_name(&other)
                )));
            }
        };
        send_plain(
            &mut stream,
            &BridgeMessage::ChallengeResponse(ChallengeResponse {
                mac: challenge_response(&keys.session_key, &nonce).0,
            }),
        )
        .await?;

        // `Ready` is authenticated: verifying it proves the server holds the
        // frame key before the client credits the connection.
        let mut connection = BridgeConnection::new(stream, keys.frame_key);
        match connection.recv().await? {
            BridgeMessage::Ready => Ok(connection),
            BridgeMessage::Reject(reject) => Err(BridgeError::Unauthorized(reject.reason)),
            BridgeMessage::Error(payload) => Err(BridgeError::Unauthorized(payload.message)),
            other => Err(BridgeError::Protocol(format!(
                "expected Ready, got {}",
                message_name(&other)
            ))),
        }
    })
    .await
    .map_err(|_| BridgeError::Timeout)?
}

/// Sends one unauthenticated handshake frame.
async fn send_plain<S>(stream: &mut S, message: &BridgeMessage) -> Result<(), BridgeError>
where
    S: AsyncWrite + Unpin,
{
    let payload = postcard::to_allocvec(message)
        .map_err(|e| BridgeError::Protocol(format!("cannot encode message: {e}")))?;
    let wire = FrameCodec::encode(&Frame {
        seq: 0,
        ts: now_ms(),
        payload,
    })
    .map_err(|e| BridgeError::Protocol(format!("cannot encode frame: {e}")))?;
    stream.write_all(&wire).await?;
    stream.flush().await?;
    Ok(())
}

/// Receives one unauthenticated handshake frame.
async fn recv_plain<S>(stream: &mut S) -> Result<BridgeMessage, BridgeError>
where
    S: AsyncRead + Unpin,
{
    let mut len_buf = [0u8; 4];
    stream.read_exact(&mut len_buf).await?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(BridgeError::Protocol(format!(
            "frame length {len} exceeds maximum {MAX_FRAME_BYTES}"
        )));
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).await?;
    let mut wire = Vec::with_capacity(4 + len);
    wire.extend_from_slice(&len_buf);
    wire.extend_from_slice(&body);
    let (frame, _) = FrameCodec::decode(&wire)?
        .ok_or_else(|| BridgeError::Protocol("truncated frame".into()))?;
    postcard::from_bytes(&frame.payload)
        .map_err(|e| BridgeError::Protocol(format!("cannot decode message: {e}")))
}

/// A stable name for a message, used in protocol errors.
fn message_name(message: &BridgeMessage) -> &'static str {
    match message {
        BridgeMessage::Hello(_) => "Hello",
        BridgeMessage::HelloAck(_) => "HelloAck",
        BridgeMessage::Challenge(_) => "Challenge",
        BridgeMessage::ChallengeResponse(_) => "ChallengeResponse",
        BridgeMessage::Ready => "Ready",
        BridgeMessage::Reject(_) => "Reject",
        BridgeMessage::Tick(_) => "Tick",
        BridgeMessage::Bar(_) => "Bar",
        BridgeMessage::OrderUpdate(_) => "OrderUpdate",
        BridgeMessage::Account(_) => "Account",
        BridgeMessage::Signal(_) => "Signal",
        BridgeMessage::Heartbeat => "Heartbeat",
        BridgeMessage::Error(_) => "Error",
        BridgeMessage::OrderRequest(_) => "OrderRequest",
        BridgeMessage::OrderResult(_) => "OrderResult",
    }
}

/// A fresh 16-byte nonce from the operating system.
fn random_nonce() -> Result<SessionNonce, BridgeError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| BridgeError::Protocol(format!("cannot generate a nonce: {e}")))?;
    Ok(SessionNonce::from_bytes(bytes))
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(now.as_millis()).unwrap_or(i64::MAX)
}

#[cfg(test)]
mod tests;
