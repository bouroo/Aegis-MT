//! The host API exposed to EA code.
//!
//! Exactly three functions are reachable from a strategy:
//!
//! - `aegis.subscribe(symbols)` — declare which symbols the EA wants ticks for
//! - `aegis.emit(signal)` — emit a signal candidate
//! - `aegis.log(level, message)` — write to the daemon log
//!
//! `console.*` is aliased onto `aegis.log`. Nothing else is registered, so
//! filesystem, network, process, and timer APIs are simply absent — accessing
//! them raises a `ReferenceError` rather than being blocked by a policy check.

use std::sync::{Arc, Mutex};

use domain::{Signal, SignalKind};

/// Severity of an EA log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    /// Parses the level name emitted by EA code.
    #[must_use]
    pub fn parse(s: &str) -> Self {
        match s.to_ascii_lowercase().as_str() {
            "debug" => Self::Debug,
            "warn" | "warning" => Self::Warn,
            "error" => Self::Error,
            _ => Self::Info,
        }
    }

    /// Stable lowercase name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// An event produced by EA code.
#[derive(Debug, Clone, PartialEq)]
pub enum HostEvent {
    /// The EA declared interest in a symbol.
    Subscribed { symbol: String },
    /// The EA emitted a signal candidate.
    Signal(Signal),
    /// The EA logged a line.
    Log { level: LogLevel, message: String },
}

/// Collects the events an EA produces during a call.
///
/// The host owns this; EA code reaches it only through the registered
/// `aegis.*` functions.
#[derive(Debug, Clone, Default)]
pub struct EaHost {
    inner: Arc<HostInner>,
}

#[derive(Debug, Default)]
struct HostInner {
    subscriptions: Mutex<Vec<String>>,
    events: Mutex<Vec<HostEvent>>,
    ea_name: String,
}

impl EaHost {
    /// Creates a host for the named EA.
    #[must_use]
    pub fn new(ea_name: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(HostInner {
                subscriptions: Mutex::new(Vec::new()),
                events: Mutex::new(Vec::new()),
                ea_name: ea_name.into(),
            }),
        }
    }

    /// The EA this host belongs to.
    #[must_use]
    pub fn ea_name(&self) -> &str {
        &self.inner.ea_name
    }

    /// Records a subscription.
    pub fn subscribe(&self, symbols: Vec<String>) {
        let mut subs = self
            .inner
            .subscriptions
            .lock()
            .expect("subscriptions poisoned");
        for s in symbols {
            if !subs.contains(&s) {
                subs.push(s);
            }
        }
    }

    /// Records an emitted signal.
    pub fn emit(&self, signal: Signal) {
        self.inner
            .events
            .lock()
            .expect("events poisoned")
            .push(HostEvent::Signal(signal));
    }

    /// Records a log line.
    pub fn log(&self, level: LogLevel, message: String) {
        self.inner
            .events
            .lock()
            .expect("events poisoned")
            .push(HostEvent::Log { level, message });
    }

    /// Symbols the EA subscribed to.
    #[must_use]
    pub fn subscriptions(&self) -> Vec<String> {
        self.inner
            .subscriptions
            .lock()
            .expect("subscriptions poisoned")
            .clone()
    }

    /// Takes the events produced since the last call.
    #[must_use]
    pub fn take_events(&self) -> Vec<HostEvent> {
        let mut events = self.inner.events.lock().expect("events poisoned");
        std::mem::take(&mut *events)
    }
}

/// Parses the object EA code passes to `aegis.emit`.
///
/// Accepts `{ kind, symbol, confidence, sl?, tp?, rationale? }` where `kind` is
/// one of `enter_long`, `enter_short`, `exit`.
pub fn parse_signal(ea: &str, value: &serde_json::Value) -> Result<Signal, String> {
    let obj = value
        .as_object()
        .ok_or_else(|| "signal must be an object".to_string())?;

    let kind_str = obj
        .get("kind")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "signal.kind is required".to_string())?;
    let kind = match kind_str {
        "enter_long" => SignalKind::EnterLong,
        "enter_short" => SignalKind::EnterShort,
        "exit" => SignalKind::Exit,
        other => return Err(format!("unknown signal kind {other:?}")),
    };

    let symbol = obj
        .get("symbol")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| "signal.symbol is required".to_string())?
        .to_string();

    let confidence = obj
        .get("confidence")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or(0.0);

    Ok(Signal {
        ea: ea.to_string(),
        symbol,
        kind,
        confidence,
        sl: obj.get("sl").and_then(serde_json::Value::as_f64),
        tp: obj.get("tp").and_then(serde_json::Value::as_f64),
        rationale: obj
            .get("rationale")
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string),
    })
}

#[cfg(test)]
mod tests {
    use super::{EaHost, HostEvent, LogLevel, parse_signal};
    use serde_json::json;

    #[test]
    fn parses_a_enter_long_signal() {
        let v = json!({
            "kind": "enter_long",
            "symbol": "EURUSD",
            "confidence": 0.8,
            "sl": 1.09,
        });
        let signal = parse_signal("ema_cross", &v).unwrap();
        assert_eq!(signal.symbol, "EURUSD");
        assert_eq!(signal.ea, "ema_cross");
        assert!((signal.confidence - 0.8).abs() < f64::EPSILON);
        assert_eq!(signal.sl, Some(1.09));
    }

    #[test]
    fn rejects_unknown_kind() {
        let v = json!({"kind": "moon", "symbol": "EURUSD"});
        assert!(parse_signal("x", &v).is_err());
    }

    #[test]
    fn rejects_missing_symbol() {
        let v = json!({"kind": "enter_long"});
        assert!(parse_signal("x", &v).is_err());
    }

    #[test]
    fn host_records_subscriptions_and_events() {
        let host = EaHost::new("test");
        host.subscribe(vec!["EURUSD".into()]);
        host.subscribe(vec!["EURUSD".into(), "GBPUSD".into()]);
        assert_eq!(host.subscriptions(), vec!["EURUSD", "GBPUSD"]);

        host.log(LogLevel::Warn, "careful".into());
        let events = host.take_events();
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0],
            HostEvent::Log {
                level: LogLevel::Warn,
                ..
            }
        ));
        assert_eq!(host.take_events().len(), 0);
    }
}
