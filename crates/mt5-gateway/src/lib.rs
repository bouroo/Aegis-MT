//! Backend abstraction over execution venues.
//!
//! M1 ships exactly two implementations — [`DryRunBackend`] and [`ReplayBackend`].
//! There is deliberately no live backend type in this crate: dispatch to real
//! money is a milestone-2 concern and the absence is enforced by test.

pub mod auth;
pub mod backend;
pub mod bridge;
pub mod clock;
pub mod codec;
pub mod dry_run;
pub mod replay;

pub use auth::{
    FrameMac, SessionNonce, challenge_response, frame_mac, key_to_hex, macs_equal, parse_key,
    verify_challenge_response, verify_frame_mac,
};
pub use backend::{Backend, BackendError, BackendKind, FillReport, HealthStatus};
pub use bridge::{
    AcceptedPeer, BridgeAccount, BridgeBar, BridgeConnection, BridgeError, BridgeErrorPayload,
    BridgeKeys, BridgeListener, BridgeMessage, BridgeOrderUpdate, BridgeSide, BridgeSignal,
    BridgeSignalKind, BridgeTick, Challenge, ChallengeResponse, ClientIdentity,
    DEFAULT_CAPABILITIES, Hello, HelloAck, Reject, dial, server_handshake_with_nonce,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use codec::{Frame, FrameCodec, FrameDecodeError, FrameEncodeError};
pub use dry_run::{DryRunBackend, SeededRng, SlippageModel};
pub use replay::ReplayBackend;

#[cfg(test)]
mod tests;
