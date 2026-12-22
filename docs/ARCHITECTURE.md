# Architecture

This document describes the current Aegis-MT system, including the M2 live MT5
bridge path.

## The pipeline

```
backend stream
    ↓
normalizer
    ↓ fan-out (bounded, per-EA task)
EA instances (QuickJS sandbox)
    ↓
Signal candidates
    ↓
arbiter (confidence gate + dedup)      ← the only component that creates orders
    ↓
OrderRequest
    ↓
risk engine (pure function)             ← absolute vetoes, nothing overrides them
    ↓ Allow | ReduceTo
Backend::submit_order
    ↓
Fill → position tracker
```

Every stage writes an audit row under one `TraceId`. A `Veto` is recorded and
the order is dropped; it never reaches dispatch.

### Backpressure

Ticks arrive on a bounded channel. When the channel is full, the oldest tick
is dropped and the drop is audited — the pipeline prefers fresh data over
complete data. The risk and dispatch stages never block on a slow consumer: a
veto is recorded and the order is dropped rather than queued.

## The crates

### `domain`

Shared types with no dependencies beyond `serde`: `Tick`, `Bar`, `Signal`,
`OrderRequest`, `Order`, `Fill`, `Position`, `RiskDecision`, `LlmAdvisory`, and
`TraceId` (a ULID). The crate exists so the runtime, the risk engine, the
gateway, and the control API can share types without depending on each other.

### `risk-engine`

A pure function, `evaluate(ctx, request, config, quote) -> RiskDecision`:

```rust
pub enum RiskDecision {
    Allow,
    ReduceTo(f64),
    Veto { rule: String, detail: String },
}
```

No I/O, no clock, no async — which is what makes the absolute-veto property
testable with `proptest`. `crates/risk-engine/src/tests.rs` asserts that a
paused or locked pipeline never dispatches, for any request, configuration, or
context shape.

### `mt5-gateway`

The `Backend` trait and its three implementations:

- **`DryRunBackend`** — simulated fills from the latest quote, with a seeded
  xorshift RNG for slippage. The same input sequence always produces identical
  fills.
- **`ReplayBackend`** — replays a recorded tick series and advances a
  `ManualClock` to each recorded timestamp, so every downstream timestamp is
  reproducible.
- **`LiveMt5Backend`** — sends only arbiter- and risk-approved orders over the
  authenticated MT5 bridge. It fails closed when no peer is attached or the
  live arm gate is disarmed; `OrderResult` frames supply the fill or rejection.

The crate also holds the M2 bridge transport (`bridge/`): message payloads,
the frame codec, HMAC challenge-response, per-frame MACs, and the
authenticated listener/handshake (client and server halves). It has the
injectable `Clock` trait and a `Backend::publish_tick` hook so bridge ticks
price orders. Protocol v2 appends `OrderRequest`/`OrderResult` variants for
live execution; the live backend's transport is the daemon's authenticated
bridge session.

### `js-ea-runtime`

One QuickJS runtime per EA instance.

- **TypeScript** is transpiled at load with swc. Type annotations and
  interfaces are stripped; no type checker runs.
- **CPU quota** — the QuickJS interrupt handler polls a per-call deadline.
  Exceeding it aborts the script.
- **Memory quota** — the QuickJS runtime has a hard memory limit.
- **No I/O** — the host registers exactly `aegis.subscribe`, `aegis.emit`, and
  `aegis.log`, plus a `console.*` alias. There is no `require`, no `fs`, no
  socket, no `setTimeout`, so referencing them raises a `ReferenceError`
  rather than being blocked by a policy check.
- **Hot reload** — when a strategy file changes, a new runtime is built and
  swapped in atomically. The old runtime is dropped only after the swap, so an
  in-flight tick never sees a half-loaded EA.

`unsafe` is confined to this crate's rquickjs interop. Every other crate in
the workspace inherits `unsafe_code = "forbid"`.

### `control-api`

A transport-agnostic `ControlService` trait, with two adapters:

- **gRPC** — `tonic`, generated from `proto/aegis/v1/control.proto`, with the
  same bearer-token interceptor (`authorization: Bearer <token>`).
- **REST + WebSocket** — `axum`, with the same bearer-token middleware.

The conformance suite (`crates/control-api/tests/conformance.rs`) runs the same
commands over all three and asserts they produce the same observable result.
That is what keeps the adapters from drifting apart.

| Command | REST | gRPC |
| --- | --- | --- |
| `GetStatus` | `GET /api/v1/status` | `GetStatus` |
| `Pause` | `POST /api/v1/pause` | `Pause` |
| `Resume` | `POST /api/v1/resume` | `Resume` |
| `FlattenAll` | `POST /api/v1/flatten` | `FlattenAll` |
| `GetConfig` | `GET /api/v1/config` | `GetConfig` |
| `PatchRiskConfig` | `PATCH /api/v1/config/risk` | `PatchRiskConfig` |
| `RunBacktest` | `POST /api/v1/backtest` | `RunBacktest` |
| `ValidateStrategy` | `POST /api/v1/validate` | `ValidateStrategy` |
| `ArmLive` | `POST /api/v1/arm-live` | `ArmLive` |
| `DisarmLive` | `POST /api/v1/disarm-live` | `DisarmLive` |
| `GetAudit` | `GET /api/v1/audit` | `GetAudit` |
| `StreamEvents` | `WS /api/v1/events` | `StreamEvents` |
| `StreamLogs` | `WS /api/v1/logs` | `StreamLogs` |

### `botd`

The daemon. It owns:

- the **config loader** (`aegis.toml` plus `AEGIS__section__key` overrides),
- the **audit store** (SQLite in WAL mode, one writer thread fed by a channel,
  separate reader connections so writes never block reads),
- the **orchestrator** (the pipeline above),
- the **arm state machine**,
- the **backend factory** (dry-run, replay, or live over the authenticated bridge),
- the **bridge runtime** (`bridge.rs`): listener, peer session, tick/signal
  ingestion and replay recording.

## Definitions

- **Signal** — an EA-emitted candidate intent (`enter_long` | `enter_short` |
  `exit`, symbol, confidence `0..1`, optional SL/TP, rationale). Never an order.
- **OrderRequest** — an arbiter-approved, risk-approved concrete order. Only
  the arbiter creates these; EAs and LLMs cannot.
- **RiskDecision** — `Allow | ReduceTo(lots) | Veto { rule, detail }`.
- **pause** — stop opening new positions; existing SL/TP stay terminal-managed.
- **flatten** — close every tracked position with an opposing market order,
  then pause.
- **kill-switch (lock)** — flatten, then require an explicit `resume`.
- **TraceId** — a ULID per tick/bar flowing through all stages; every audit
  row carries it.

## The arm state machine

```
       config mode = "live"        token matches        TTL expires
Disarmed ───────────────────▶ Armed ───────────────▶ Disarmed
                                ▲                       │
                                └───── botctl arm-live ─┘
                                        (within TTL)
```

Three conditions gate live trading: the configuration must say `mode = "live"`,
the bridge must have an authenticated MT5 peer, and an operator must arm with
the confirmation token. The arming is valid for a bounded TTL and is cleared
by a restart. Every arm, disarm, pause, resume, and flatten is audited. A
disarmed live dispatch is vetoed as `live_not_armed`; it never reaches the
backend. `Exit` signals and `flatten` submit opposing market orders for tracked
positions and use `evaluate_close`, which permits closes while paused while
keeping the kill-switch veto absolute.

## The audit schema

| Table | Columns |
| --- | --- |
| `arm_events` | `ts, action, actor, ttl_ms, json` |
| `signals` | `trace_id, ts, ea, symbol, kind, confidence, json` |
| `risk_decisions` | `trace_id, ts, rule, decision, detail, json` |
| `orders` | `trace_id, ts, order_id, json` |
| `fills` | `trace_id, ts, order_id, json` |
| `ticks` | `ts, symbol, bid, ask, volume, json` |
| `events` | `trace_id, ts, stage, json` |

The `ticks` table doubles as the replay source: a later session reads it back
through the `ReplayBackend` and replays the exact same series.

## Determinism

Replay results must be reproducible, so no component reads the wall clock
directly. The `Clock` trait is injected: `ManualClock` for replay and tests,
`SystemClock` for the live daemon. `DryRunBackend` uses a seeded xorshift RNG,
and `ReplayBackend` derives every timestamp from the recorded tick series.

The end-to-end test asserts determinism by running the replay twice and
diffing the audit output.

## Later milestones

- **M2 — MT5 bridge (done).** The daemon hosts an authenticated listener and
  the MQ5 EA (`mq5/AegisBridge.mq5`) dials out (MQL5 has client sockets only).
  HMAC challenge-response plus a per-frame MAC gives authenticity and
  integrity; confidentiality needs a tunnel. Bridge ticks are recorded into the
  `ticks` replay source and bridge signals run through the arbiter and risk
  engine. Protocol v2 adds approved open or close `OrderRequest` frames to the
  EA and terminal `OrderResult` frames back; the EA executes market orders with
  `OrderSend`. See `docs/BRIDGE_PROTOCOL.md`.
- **M3 — Decision models and the LLM router (done).** `decision-models` runs a
  shared eight-feature pipeline and two versioned ONNX models (softmax regime
  classifier, sigmoid setup scorer) via ONNX Runtime. `llm-router` calls an
  Ollama or OpenAI-compatible endpoint with a latency budget, lifetime call
  budget, JSON-schema output validation, and a circuit breaker; the prompt is
  grounded in recent trade memory from the audit store. The arbiter scores each
  signal with configured weights (EA confidence + model + advisory, renormalized
  over present inputs) and records full provenance on the signal row, a
  `decision_model` event, and an `advisories` row. The LLM stays advisory only
  and the risk engine stays absolute.
- **M4 — WebUI (done).** React + Vite + TypeScript in `webui/`, built into
  `webui/dist` and embedded into `control-api` with `rust-embed`. Served under
  `/ui` (shell public; data API behind the same bearer token). Pages cover the
  dashboard/controls, configuration and risk limits, backtest, audit trail,
  and log/event streams; the price chart uses `lightweight-charts`.
- **M5 — GPUI client (done).** `crates/gpui-app` builds `aegis-desktop` with
  one `AegisClient` trait and two modes: an in-process daemon and a remote
  `--connect` REST client. The window renders status, positions, a tick chart,
  decision traces joined by trace id, and kill-switch controls (pause, resume,
  flatten, arm/disarm, risk configuration).
