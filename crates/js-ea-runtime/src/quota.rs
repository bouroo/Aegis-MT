//! Resource quotas enforced on every EA runtime.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

/// Wall-clock budget for a single EA call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeQuota {
    /// Maximum duration of one host call into the runtime.
    pub per_call: Duration,
}

impl Default for TimeQuota {
    fn default() -> Self {
        Self {
            per_call: Duration::from_millis(250),
        }
    }
}

/// Memory ceiling for one EA runtime, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryQuota {
    /// Maximum heap size the `QuickJS` runtime may use.
    pub bytes: usize,
}

impl Default for MemoryQuota {
    fn default() -> Self {
        // 16 MiB is generous for a strategy that emits signals and nothing else.
        Self {
            bytes: 16 * 1024 * 1024,
        }
    }
}

/// Tracks the deadline of the call currently in flight.
///
/// The `QuickJS` interrupt handler polls this: when the deadline passes, the
/// handler returns `true` and `QuickJS` unwinds the running script.
#[derive(Debug, Clone, Default)]
pub struct Deadline {
    inner: Arc<DeadlineInner>,
}

#[derive(Debug, Default)]
struct DeadlineInner {
    /// Nanoseconds from the process origin at which the call expires.
    deadline_ns: AtomicU64,
    /// Whether a deadline is currently armed.
    armed: AtomicBool,
}

impl Deadline {
    /// Arms the deadline for the next call.
    pub fn arm(&self, budget: Duration) {
        self.inner.deadline_ns.store(
            process_origin_ns().saturating_add(duration_to_ns(budget)),
            Ordering::SeqCst,
        );
        self.inner.armed.store(true, Ordering::SeqCst);
    }

    /// Disarms the deadline, so the interrupt handler never fires.
    pub fn disarm(&self) {
        self.inner.armed.store(false, Ordering::SeqCst);
    }

    /// Whether a deadline is armed.
    #[must_use]
    pub fn is_armed(&self) -> bool {
        self.inner.armed.load(Ordering::Relaxed)
    }

    /// Whether the current call has exceeded its budget.
    #[must_use]
    pub fn is_expired(&self) -> bool {
        if !self.is_armed() {
            return false;
        }
        process_origin_ns() >= self.inner.deadline_ns.load(Ordering::Relaxed)
    }
}

/// Process-wide monotonic nanosecond origin.
fn process_origin_ns() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = ORIGIN.get_or_init(Instant::now);
    u64::try_from(origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn duration_to_ns(d: Duration) -> u64 {
    u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::Deadline;
    use std::time::Duration;

    #[test]
    fn deadline_expires_after_budget() {
        let deadline = Deadline::default();
        deadline.arm(Duration::from_millis(20));
        assert!(deadline.is_armed());
        assert!(!deadline.is_expired());
        std::thread::sleep(Duration::from_millis(40));
        assert!(deadline.is_expired());
    }

    #[test]
    fn disarmed_deadline_never_expires() {
        let deadline = Deadline::default();
        deadline.arm(Duration::from_secs(60));
        deadline.disarm();
        assert!(!deadline.is_armed());
        assert!(!deadline.is_expired());
    }
}
