//! Authentication primitives for the MT5 bridge.
//!
//! MQL5 sockets are raw TCP without TLS, so the bridge relies on
//! HMAC-SHA256 for authenticity and integrity:
//!
//! 1. The server sends a random challenge nonce.
//! 2. The client answers with `HMAC-SHA256(session_key, nonce)`.
//! 3. Every subsequent frame carries `HMAC-SHA256(frame_key, seq || ts || payload)`.
//!
//! This gives authentication and integrity but **not** confidentiality — the
//! payload is readable by an on-path observer. M2 requires a tunnel
//! (`WireGuard` or `stunnel`) for confidentiality; see `docs/BRIDGE_PROTOCOL.md`.

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use thiserror::Error;

type HmacSha256 = Hmac<Sha256>;

/// Builds an HMAC-SHA256 instance from a 32-byte key.
fn hmac256(key: &[u8; 32]) -> HmacSha256 {
    HmacSha256::new_from_slice(key).expect("HMAC-SHA256 accepts a 32-byte key")
}

/// A random challenge nonce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionNonce([u8; 16]);

impl SessionNonce {
    /// Builds a nonce from raw bytes.
    #[must_use]
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    /// The raw bytes.
    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    /// Hex encoding of the nonce.
    #[must_use]
    pub fn to_hex(self) -> String {
        hex::encode(self.0)
    }
}

/// Failure when a MAC does not match.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("MAC mismatch: expected {expected}, computed {computed}")]
pub struct MacMismatch {
    pub expected: String,
    pub computed: String,
}

/// A keyed MAC over frame bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameMac(pub [u8; 32]);

impl FrameMac {
    /// Hex encoding of the MAC.
    #[must_use]
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// Parses a MAC from hex.
    ///
    /// # Errors
    /// Returns a description of the hex decoding failure.
    pub fn from_hex(s: &str) -> Result<Self, String> {
        let bytes = hex::decode(s).map_err(|e| e.to_string())?;
        let arr: [u8; 32] = bytes
            .try_into()
            .map_err(|_| "MAC must be 32 bytes".to_string())?;
        Ok(Self(arr))
    }
}

/// Constant-time comparison of two MACs.
#[must_use]
pub fn macs_equal(a: &FrameMac, b: &FrameMac) -> bool {
    // `subtle`-style constant-time compare over equal-length arrays.
    let mut diff = 0u8;
    for (x, y) in a.0.iter().zip(b.0.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Computes a per-frame MAC over `seq || ts || payload`.
#[must_use]
pub fn frame_mac(key: &[u8; 32], seq: u64, ts: i64, payload: &[u8]) -> FrameMac {
    let mut mac = hmac256(key);
    mac.update(&seq.to_be_bytes());
    mac.update(&ts.to_be_bytes());
    mac.update(payload);
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    FrameMac(arr)
}

/// Computes the challenge response for a session nonce.
#[must_use]
pub fn challenge_response(key: &[u8; 32], nonce: &SessionNonce) -> FrameMac {
    let mut mac = hmac256(key);
    mac.update(nonce.as_bytes());
    let out = mac.finalize().into_bytes();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    FrameMac(arr)
}

/// Verifies a per-frame MAC in constant time.
#[must_use]
pub fn verify_frame_mac(
    key: &[u8; 32],
    seq: u64,
    ts: i64,
    payload: &[u8],
    presented: &FrameMac,
) -> bool {
    macs_equal(&frame_mac(key, seq, ts, payload), presented)
}

/// Verifies a challenge response in constant time.
#[must_use]
pub fn verify_challenge_response(
    key: &[u8; 32],
    nonce: &SessionNonce,
    presented: &FrameMac,
) -> bool {
    macs_equal(&challenge_response(key, nonce), presented)
}

/// Parses a hex-encoded 32-byte key.
pub fn parse_key(hex_str: &str) -> Result<[u8; 32], String> {
    let bytes = hex::decode(hex_str).map_err(|e| e.to_string())?;
    bytes
        .try_into()
        .map_err(|_| "key must be 32 bytes (64 hex chars)".to_string())
}

/// Renders a key as hex.
#[must_use]
pub fn key_to_hex(key: &[u8; 32]) -> String {
    hex::encode(key)
}
