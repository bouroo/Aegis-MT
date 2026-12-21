//! Backend abstraction over execution venues.
//!
//! Three implementations share the [`Backend`] trait: [`DryRunBackend`],
//! [`ReplayBackend`], and [`LiveMt5Backend`] (orders over the authenticated MT5
//! bridge).

pub mod auth;
pub mod backend;
pub mod bridge;
pub mod clock;
pub mod codec;
pub mod dry_run;
pub mod live;
pub mod replay;

pub use auth::{
    FrameMac, SessionNonce, challenge_response, frame_mac, key_to_hex, macs_equal, parse_key,
    verify_challenge_response, verify_frame_mac,
};
pub use backend::{Backend, BackendError, BackendKind, FillReport, HealthStatus};
pub use bridge::{
    AcceptedPeer, BridgeAccount, BridgeBar, BridgeConnection, BridgeError, BridgeErrorPayload,
    BridgeKeys, BridgeListener, BridgeMessage, BridgeOrderRequest, BridgeOrderResult,
    BridgeOrderStatus, BridgeOrderType, BridgeOrderUpdate, BridgeSide, BridgeSignal,
    BridgeSignalKind, BridgeTick, CAP_LIVE_ORDERS, Challenge, ChallengeResponse, ClientIdentity,
    DEFAULT_CAPABILITIES, Hello, HelloAck, Reject, dial, server_handshake_with_nonce,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use codec::{Frame, FrameCodec, FrameDecodeError, FrameEncodeError};
pub use dry_run::{DryRunBackend, SeededRng, SlippageModel};
pub use live::{
    DetachedExecutor, LiveExecutor, LiveExecutorHealth, LiveMt5Backend, StaticExecutor,
};
pub use replay::ReplayBackend;

#[cfg(test)]
mod tests;
