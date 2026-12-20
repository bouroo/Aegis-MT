use std::time::Duration;

use domain::{SignalKind, Tick};
use js_ea_runtime::host::{EaHost, HostEvent, LogLevel};
use js_ea_runtime::quota::{MemoryQuota, TimeQuota};
use js_ea_runtime::runtime::{EaRuntime, RuntimeError, RuntimeLimits};
use js_ea_runtime::transpile::transpile_typescript;

fn limits() -> RuntimeLimits {
    RuntimeLimits::default()
}

fn tick() -> Tick {
    Tick {
        ts: 1_700_000_000_000,
        symbol: "EURUSD".into(),
        bid: 1.1000,
        ask: 1.1002,
        volume: 1.0,
    }
}

#[test]
fn loads_a_strategy_and_reads_subscriptions() {
    let src = r#"
        aegis.subscribe(["EURUSD"]);
        function onTick(tick) {}
    "#;
    let rt = EaRuntime::new("ema", src, limits()).unwrap();
    assert_eq!(rt.subscriptions(), vec!["EURUSD"]);
}

#[test]
fn emits_signals_from_on_tick() {
    let src = r#"
        aegis.subscribe(["EURUSD"]);
        function onTick(tick) {
            aegis.emit({
                kind: "enter_long",
                symbol: tick.symbol,
                confidence: 0.75,
                sl: tick.bid - 0.01
            });
        }
    "#;
    let rt = EaRuntime::new("ema", src, limits()).unwrap();
    let events = rt.call_on_tick(&tick()).unwrap();
    let signal = events
        .iter()
        .find_map(|e| match e {
            HostEvent::Signal(s) => Some(s),
            _ => None,
        })
        .expect("a signal should have been emitted");
    assert_eq!(signal.kind, SignalKind::EnterLong);
    assert_eq!(signal.symbol, "EURUSD");
    assert_eq!(signal.ea, "ema");
    assert!((signal.confidence - 0.75).abs() < f64::EPSILON);
    assert_eq!(signal.sl, Some(1.09));
}

#[test]
fn logs_through_aegis_and_console() {
    let src = r#"
        function onTick(tick) {
            aegis.log("warn", "from aegis");
            console.error("from console");
        }
    "#;
    let rt = EaRuntime::new("logger", src, limits()).unwrap();
    let events = rt.call_on_tick(&tick()).unwrap();
    let logs: Vec<&HostEvent> = events
        .iter()
        .filter(|e| matches!(e, HostEvent::Log { .. }))
        .collect();
    assert_eq!(logs.len(), 2);
    assert!(matches!(
        logs[0],
        HostEvent::Log {
            level: LogLevel::Warn,
            ..
        }
    ));
    assert!(matches!(
        logs[1],
        HostEvent::Log {
            level: LogLevel::Error,
            ..
        }
    ));
}

/// The core isolation property: EA code has no filesystem access. Attempting it
/// must raise a runtime error, not silently succeed.
#[test]
fn filesystem_is_absent() {
    let src = r#"
        function onTick(tick) {
            const fs = require("fs");
        }
    "#;
    let rt = EaRuntime::new("fs", src, limits()).unwrap();
    let err = rt.call_on_tick(&tick()).unwrap_err();
    assert!(
        matches!(err, RuntimeError::CallbackFailed { .. }),
        "expected the require call to fail, got {err:?}"
    );
}

/// The core isolation property: no network access.
#[test]
fn network_is_absent() {
    let src = r#"
        function onTick(tick) {
            const socket = require("net");
        }
    "#;
    let rt = EaRuntime::new("net", src, limits()).unwrap();
    assert!(rt.call_on_tick(&tick()).is_err());
}

/// Timers are not registered either, so EA code cannot outlive its call.
#[test]
fn timers_are_absent() {
    let src = r"
        function onTick(tick) {
            setTimeout(function () {}, 1000);
        }
    ";
    let rt = EaRuntime::new("timer", src, limits()).unwrap();
    assert!(rt.call_on_tick(&tick()).is_err());
}

/// A CPU quota kill: an infinite loop must be interrupted by the deadline.
#[test]
fn cpu_quota_kills_an_infinite_loop() {
    let src = r"
        function onTick(tick) {
            let x = 0;
            while (true) { x = x + 1; }
        }
    ";
    let tight = RuntimeLimits {
        time: TimeQuota {
            per_call: Duration::from_millis(100),
        },
        ..RuntimeLimits::default()
    };
    let rt = EaRuntime::new("spin", src, tight).unwrap();
    let err = rt.call_on_tick(&tick()).unwrap_err();
    assert!(
        matches!(err, RuntimeError::Timeout),
        "expected a timeout, got {err:?}"
    );
}

/// A memory quota kill: an unbounded allocation must abort the script.
#[test]
fn memory_quota_kills_an_unbounded_allocation() {
    let src = r"
        function onTick(tick) {
            let chunks = [];
            for (let i = 0; i < 100000000; i++) {
                chunks.push(new Array(10000).fill(i));
            }
        }
    ";
    let tight = RuntimeLimits {
        memory: MemoryQuota { bytes: 1024 * 1024 },
        time: TimeQuota {
            per_call: Duration::from_secs(10),
        },
        ..RuntimeLimits::default()
    };
    let rt = EaRuntime::new("hog", src, tight).unwrap();
    let err = rt.call_on_tick(&tick()).unwrap_err();
    assert!(
        matches!(err, RuntimeError::OutOfMemory),
        "expected an out-of-memory error, got {err:?}"
    );
}

#[test]
fn missing_callback_is_reported() {
    let src = "const x = 1;";
    let rt = EaRuntime::new("empty", src, limits()).unwrap();
    let err = rt.call_on_tick(&tick()).unwrap_err();
    let name = match &err {
        RuntimeError::MissingCallback(name) => name.clone(),
        other => panic!("expected a missing-callback error, got {other:?}"),
    };
    assert_eq!(name, "onTick");
}

#[test]
fn a_throwing_callback_is_reported() {
    let src = r#"
        function onTick(tick) { throw new Error("boom"); }
    "#;
    let rt = EaRuntime::new("thrower", src, limits()).unwrap();
    let err = rt.call_on_tick(&tick()).unwrap_err();
    assert!(
        matches!(err, RuntimeError::CallbackFailed { .. }),
        "got {err:?}"
    );
}

#[test]
fn a_throwing_script_fails_to_load() {
    let Err(err) = EaRuntime::new("bad", "function ( {", limits()) else {
        panic!("a broken script must fail to load");
    };
    assert!(matches!(err, RuntimeError::Exception(_)), "got {err:?}");
}

#[test]
fn events_do_not_leak_between_calls() {
    let src = r#"
        let count = 0;
        function onTick(tick) {
            count = count + 1;
            if (count === 1) { aegis.log("info", "first"); }
        }
    "#;
    let rt = EaRuntime::new("counter", src, limits()).unwrap();
    let first = rt.call_on_tick(&tick()).unwrap();
    assert_eq!(first.len(), 1);
    let second = rt.call_on_tick(&tick()).unwrap();
    assert!(
        second.is_empty(),
        "second call must not repeat the first call's events"
    );
}

#[test]
fn typescript_source_is_transpiled_before_running() {
    let ts = r#"
        interface Params { symbol: string }
        aegis.subscribe(["EURUSD"]);
        function onTick(tick: Params): void {
            aegis.emit({ kind: "enter_long", symbol: tick.symbol, confidence: 0.6 });
        }
    "#;
    let js = transpile_typescript(ts, "ema.ts").unwrap();
    let rt = EaRuntime::new("ema", &js, limits()).unwrap();
    assert_eq!(rt.subscriptions(), vec!["EURUSD"]);
    let events = rt.call_on_tick(&tick()).unwrap();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, HostEvent::Signal(s) if s.kind == SignalKind::EnterLong))
    );
}

#[test]
fn host_records_emitted_signals_with_the_ea_name() {
    let host = EaHost::new("named");
    host.emit(domain::Signal {
        ea: "named".into(),
        symbol: "EURUSD".into(),
        kind: SignalKind::EnterShort,
        confidence: 0.4,
        sl: None,
        tp: None,
        rationale: None,
    });
    let events = host.take_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        HostEvent::Signal(s) => assert_eq!(s.ea, "named"),
        other => panic!("unexpected event {other:?}"),
    }
}
