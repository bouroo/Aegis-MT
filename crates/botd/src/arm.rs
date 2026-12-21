//! The arm-state machine.
//!
//! Live trading requires two independent things: the configuration says
//! `mode = "live"`, and an operator arms the daemon with a confirmation token
//! for a bounded TTL. Either one alone is not enough, and a restart clears the
//! arming — the daemon must be armed again.
//!
//! In live mode the armed state gates dispatch to the MT5 bridge; a disarmed
//! daemon can never send an order to `MetaTrader`. Dry-run and replay modes can
//! still be armed only as a mode check, but they never use the live venue.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::config::Mode;

/// The arm state of the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmState {
    /// Live trading is not permitted.
    Disarmed,
    /// Live trading is permitted until the TTL expires.
    Armed,
}

/// The result of an arming attempt.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ArmOutcome {
    pub state: ArmState,
    pub ttl_ms: i64,
    pub detail: String,
}

/// The arm-state machine.
#[derive(Debug)]
pub struct ArmStateMachine {
    mode: Mode,
    ttl: Duration,
    /// The wall-clock instant the current arming expires.
    expiry: Mutex<Option<Instant>>,
}

impl ArmStateMachine {
    /// Builds the machine for a mode and arming TTL.
    #[must_use]
    pub fn new(mode: Mode, ttl: Duration) -> Self {
        Self {
            mode,
            ttl,
            expiry: Mutex::new(None),
        }
    }

    /// The configured mode.
    #[must_use]
    pub fn mode(&self) -> Mode {
        self.mode
    }

    /// The current state, expiring the arming when its TTL has passed.
    #[must_use]
    pub fn state(&self) -> ArmState {
        let mut expiry = self.expiry.lock().expect("expiry poisoned");
        match *expiry {
            None => ArmState::Disarmed,
            Some(expires) if Instant::now() >= expires => {
                *expiry = None;
                ArmState::Disarmed
            }
            Some(_) => ArmState::Armed,
        }
    }

    /// Remaining TTL in milliseconds, zero when disarmed.
    #[must_use]
    pub fn remaining_ttl_ms(&self) -> i64 {
        let expiry = self.expiry.lock().expect("expiry poisoned");
        match *expiry {
            Some(expires) => {
                let remaining = expires.saturating_duration_since(Instant::now());
                i64::try_from(remaining.as_millis()).unwrap_or(i64::MAX)
            }
            None => 0,
        }
    }

    /// Attempts to arm live trading.
    ///
    /// Fails when the configuration is not `mode = "live"` or when the
    /// confirmation token does not match.
    pub fn arm(&self, confirm_token: &str, expected_token: &str) -> ArmOutcome {
        if self.mode != Mode::Live {
            return ArmOutcome {
                state: ArmState::Disarmed,
                ttl_ms: 0,
                detail: format!(
                    "configuration mode is {}, not live; live trading cannot be armed",
                    self.mode.as_str()
                ),
            };
        }
        if expected_token.is_empty() {
            return ArmOutcome {
                state: ArmState::Disarmed,
                ttl_ms: 0,
                detail: "no arm confirmation token is configured".to_string(),
            };
        }
        if !constant_time_eq(confirm_token.as_bytes(), expected_token.as_bytes()) {
            return ArmOutcome {
                state: ArmState::Disarmed,
                ttl_ms: 0,
                detail: "arm confirmation token does not match".to_string(),
            };
        }
        let expires = Instant::now() + self.ttl;
        *self.expiry.lock().expect("expiry poisoned") = Some(expires);
        ArmOutcome {
            state: ArmState::Armed,
            ttl_ms: i64::try_from(self.ttl.as_millis()).unwrap_or(i64::MAX),
            detail: "live trading armed".to_string(),
        }
    }

    /// Disarms live trading.
    pub fn disarm(&self) -> ArmOutcome {
        *self.expiry.lock().expect("expiry poisoned") = None;
        ArmOutcome {
            state: ArmState::Disarmed,
            ttl_ms: 0,
            detail: "live trading disarmed".to_string(),
        }
    }

    /// Whether the daemon may dispatch to a live venue.
    ///
    /// True only when the configuration is `mode = "live"` and the arming TTL
    /// has not expired. This is checked before every live dispatch.
    #[must_use]
    pub fn may_dispatch_live(&self) -> bool {
        self.mode == Mode::Live && self.state() == ArmState::Armed
    }
}

/// Compares two byte strings in constant time.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::{ArmState, ArmStateMachine};
    use crate::config::Mode;
    use std::time::Duration;

    #[test]
    fn dry_run_mode_can_never_be_armed() {
        let machine = ArmStateMachine::new(Mode::DryRun, Duration::from_secs(60));
        let outcome = machine.arm("token", "token");
        assert_eq!(outcome.state, ArmState::Disarmed);
        assert_eq!(machine.state(), ArmState::Disarmed);
    }

    #[test]
    fn live_mode_arms_with_the_right_token() {
        let machine = ArmStateMachine::new(Mode::Live, Duration::from_secs(60));
        let outcome = machine.arm("token", "token");
        assert_eq!(outcome.state, ArmState::Armed);
        assert_eq!(machine.state(), ArmState::Armed);
        assert!(outcome.ttl_ms > 0);
    }

    #[test]
    fn live_mode_rejects_the_wrong_token() {
        let machine = ArmStateMachine::new(Mode::Live, Duration::from_secs(60));
        let outcome = machine.arm("wrong", "token");
        assert_eq!(outcome.state, ArmState::Disarmed);
    }

    #[test]
    fn arming_expires_after_the_ttl() {
        let machine = ArmStateMachine::new(Mode::Live, Duration::from_millis(30));
        machine.arm("token", "token");
        assert_eq!(machine.state(), ArmState::Armed);
        std::thread::sleep(Duration::from_millis(60));
        assert_eq!(machine.state(), ArmState::Disarmed);
    }

    #[test]
    fn disarming_clears_the_state() {
        let machine = ArmStateMachine::new(Mode::Live, Duration::from_secs(60));
        machine.arm("token", "token");
        machine.disarm();
        assert_eq!(machine.state(), ArmState::Disarmed);
    }

    #[test]
    fn live_dispatch_requires_live_mode_and_armed_state() {
        let live = ArmStateMachine::new(Mode::Live, Duration::from_secs(60));
        assert!(!live.may_dispatch_live());
        live.arm("token", "token");
        assert!(live.may_dispatch_live());
        live.disarm();
        assert!(!live.may_dispatch_live());

        let dry = ArmStateMachine::new(Mode::DryRun, Duration::from_secs(60));
        dry.arm("token", "token");
        assert!(!dry.may_dispatch_live());
    }

    #[test]
    fn live_dispatch_stops_after_ttl_expiry() {
        let machine = ArmStateMachine::new(Mode::Live, Duration::from_millis(30));
        machine.arm("token", "token");
        assert!(machine.may_dispatch_live());
        std::thread::sleep(Duration::from_millis(60));
        assert!(!machine.may_dispatch_live());
    }
}
