use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use ulid::{Generator, Ulid};

thread_local! {
    /// Monotonic generator: ULIDs minted in one thread are strictly increasing,
    /// which keeps audit rows in insertion order when sorted by trace id.
    static GENERATOR: RefCell<Generator> = const { RefCell::new(Generator::new()) };
}

/// Per-tick/bar correlation id flowing through every pipeline stage.
///
/// Every audit row carries one so decision provenance is reconstructable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TraceId(Ulid);

impl TraceId {
    /// Mints a fresh, monotonically increasing trace id.
    #[must_use]
    pub fn new() -> Self {
        let ulid = GENERATOR.with(|g| {
            let mut g = g.borrow_mut();
            match g.generate() {
                Ok(u) => u,
                Err(overflow) => overflow.commit_overflow_increment(),
            }
        });
        Self(ulid)
    }

    /// Parses the canonical 26-character Crockford base32 form.
    pub fn parse(s: &str) -> Result<Self, ulid::DecodeError> {
        Ulid::from_string(s).map(Self)
    }

    /// The underlying ULID.
    #[must_use]
    pub fn ulid(&self) -> Ulid {
        self.0
    }
}

impl Default for TraceId {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Display for TraceId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<Ulid> for TraceId {
    fn from(value: Ulid) -> Self {
        Self(value)
    }
}

#[cfg(test)]
mod tests {
    use super::TraceId;

    #[test]
    fn roundtrips_through_string() {
        let id = TraceId::new();
        let s = id.to_string();
        assert_eq!(TraceId::parse(&s).unwrap(), id);
    }

    #[test]
    fn ids_are_strictly_increasing() {
        let a = TraceId::new();
        let b = TraceId::new();
        assert!(a < b, "trace ids must be monotonic within a thread");
    }
}
