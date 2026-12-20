//! Wire framing for the MT5 bridge (M2 contract, implemented and tested in M1).
//!
//! A frame is a 4-byte big-endian length prefix followed by a postcard-encoded
//! envelope `{seq, ts, payload}`. The length prefix covers the encoded envelope
//! only, never itself.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Maximum encoded envelope size accepted by the decoder. Guards against a
/// hostile or corrupt peer announcing an enormous frame.
pub const MAX_FRAME_BYTES: usize = 1 << 20;

/// One protocol envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Monotonic per-connection sequence number.
    pub seq: u64,
    /// Sender timestamp, milliseconds since the Unix epoch.
    pub ts: i64,
    /// Inner payload, already encoded by the message layer.
    pub payload: Vec<u8>,
}

/// Failure while decoding a frame.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameDecodeError {
    #[error("incomplete frame: need {needed} bytes, have {have}")]
    Incomplete { needed: usize, have: usize },
    #[error("frame length {len} exceeds maximum {max}")]
    TooLarge { len: usize, max: usize },
    #[error("invalid postcard payload: {0}")]
    Payload(String),
}

/// Failure while encoding a frame.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameEncodeError {
    #[error("encoded frame length {len} exceeds maximum {max}")]
    TooLarge { len: usize, max: usize },
}

/// Stateless encoder/decoder for the frame format.
#[derive(Debug, Clone, Copy, Default)]
pub struct FrameCodec;

impl FrameCodec {
    /// Encodes a frame into the wire representation.
    ///
    /// # Errors
    /// Returns [`FrameEncodeError::TooLarge`] when the encoded envelope exceeds
    /// [`MAX_FRAME_BYTES`].
    pub fn encode(frame: &Frame) -> Result<Vec<u8>, FrameEncodeError> {
        let body = postcard::to_allocvec(frame).expect("postcard encoding of a frame cannot fail");
        if body.len() > MAX_FRAME_BYTES {
            return Err(FrameEncodeError::TooLarge {
                len: body.len(),
                max: MAX_FRAME_BYTES,
            });
        }
        let len = u32::try_from(body.len()).expect("frame length fits in u32");
        let mut out = Vec::with_capacity(4 + body.len());
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&body);
        Ok(out)
    }

    /// Decodes one frame from the start of `buf`.
    ///
    /// Returns `Ok(None)` when `buf` does not yet hold a complete frame.
    ///
    /// # Errors
    /// Returns [`FrameDecodeError`] when the length prefix is invalid or the
    /// postcard payload is malformed.
    pub fn decode(buf: &[u8]) -> Result<Option<(Frame, usize)>, FrameDecodeError> {
        if buf.len() < 4 {
            return Ok(None);
        }
        let len = u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        if len > MAX_FRAME_BYTES {
            return Err(FrameDecodeError::TooLarge {
                len,
                max: MAX_FRAME_BYTES,
            });
        }
        if buf.len() < 4 + len {
            return Ok(None);
        }
        let frame: Frame = postcard::from_bytes(&buf[4..4 + len])
            .map_err(|e| FrameDecodeError::Payload(e.to_string()))?;
        Ok(Some((frame, 4 + len)))
    }
}
