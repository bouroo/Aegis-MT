# Aegis-MT

An automated trading system for MetaTrader 5: a Rust daemon (`botd`) that runs
sandboxed JavaScript/TypeScript strategies, gates every order through a
deterministic risk engine, and records every decision in an auditable SQLite
trail.

![Aegis-MT WebUI Dashboard](docs/screenshots/webui-dashboard.png)

**Current pre-release: `v0.1.0-beta.3`.** Milestones 1 through 5 are complete
and production-hardened across control-plane auth, event streaming, isolated
backtests, config validation, SQLite durability, bridge liveness, and the
embedded WebUI. Dry-run and replay remain the defaults. Live trading is an
explicit opt-in: it requires `mode = "live"`, an enabled authenticated MT5
bridge peer, and an operator arming with a bounded TTL. A disarmed daemon
fails closed and never sends a live order.

> **Live-trading notice:** Automated tests cover the full wire protocol,
> round-trip execution, and fail-closed gates. Before running against a real
> funded account, complete the broker/demo-terminal validation checklist in
> [docs/BRIDGE_PROTOCOL.md](docs/BRIDGE_PROTOCOL.md).

## Key Capabilities

- **Sandboxed TypeScript/JavaScript EAs** — QuickJS runtime with swc
  transpilation, strict CPU (250 ms) and memory (16 MiB) quotas, hot reload,
  and zero filesystem, network, or timer access.
- **Deterministic Risk Engine** — pure, property-tested pre-trade gate whose
  vetoes (`kill_switch`, `paused`, `spread`, `order_rate`, `daily_loss`,
  `max_drawdown`, `invalid_lots`, lot caps) cannot be overridden.
- **Unified Authenticated Control Plane** — REST, WebSocket, and gRPC serve
  the same `ControlService` command set behind constant-time bearer-token
  authentication (`AEGIS_API_TOKEN`).
- **Authenticated MT5 Bridge (v2)** — outbound MQL5 EA (`mq5/AegisBridge.mq5`)
  with HMAC-SHA256 challenge-response, per-frame MACs, 30 s peer idle eviction,
  3× heartbeat reconnect, and automatic `OrderSend` filling-mode detection.
- **Isolated Replay Backtests** — validate strategies and run deterministic
  replays over recorded ticks via REST, gRPC, `botctl`, or the WebUI without
  mutating live daemon positions or counters.
- **Decision Models & Advisory LLM Router** — optional ONNX regime/setup
  scoring (`models/`) and budgeted, circuit-broken Ollama/OpenAI advisory
  context with full scoring provenance persisted in SQLite.
- **Embedded Dark WebUI & GPUI Desktop Client** — React + Vite + TypeScript
  UI compiled into `botd` at `/ui/` (live area chart, controls, risk config,
  backtest runner, audit viewer, logs/events), plus native `aegis-desktop`.
- **Distroless Self-Hosted Container** — nonroot UID/GID `65532` OCI image
  with shell-free `botd --healthcheck` and persistent `/data` SQLite volume.

## Repository Layout

```text
crates/
  domain/            shared types (Tick, Bar, Signal, OrderRequest, RiskDecision, ...)
  risk-engine/       pure evaluate(ctx, req, config, quote) -> RiskDecision
  mt5-gateway/       Backend trait, DryRun/Replay/Live backends, frame codec, HMAC
  js-ea-runtime/     QuickJS sandbox, swc TypeScript transpile, quotas, hot reload
  control-api/       proto/ + ControlService + authenticated gRPC and REST/WS adapters
  decision-models/   ONNX Runtime feature pipeline, regime classifier, setup scorer
  llm-router/        Ollama/OpenAI advisory client with budget and circuit breaker
  botd/              orchestrator, config, SQLite audit store, arm gate, bridge, daemon
  botctl/            command-line client
  gpui-app/          M5 GPUI desktop client (aegis-desktop)
mq5/AegisBridge.mq5  M2 MT5 bridge client (outbound SocketConnect, protocol v2)
webui/               M4 React + Vite + TypeScript UI (dist embedded via rust-embed)
models/              M3 ONNX decision models and manifest
strategies/samples/  sample strategies (EMA cross, RSI, Bollinger, momentum)
docs/                architecture, bridge protocol, deployment guide, screenshots
Containerfile        distroless nonroot OCI image for botd + botctl
compose.yaml         self-hosted single-service Compose stack
scripts/             e2e_smoke.sh and ONNX model generator
```

## Build & Test

Requires a stable Rust toolchain, `protoc` (for gRPC codegen), Node.js 22
(when rebuilding the embedded WebUI), and on Linux `libxkbcommon-dev`,
`libxkbcommon-x11-dev`, `libfontconfig1-dev`, and `libfreetype-dev` (for the
GPUI X11/Wayland desktop client).

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Rebuild and verify the embedded WebUI after editing `webui/src`:

```sh
cd webui
npm ci
npm run build   # tsc --noEmit && vite build into webui/dist
```

Run the end-to-end daemon + CLI + bridge listener smoke test:

```sh
./scripts/e2e_smoke.sh
```

CI runs `build` and `test` on Ubuntu, macOS, and Windows, plus `lint`
(`rustfmt` + `clippy -D warnings`) and `webui` (`npm ci && npm run build`).

## Running the Daemon

```sh
export AEGIS_API_TOKEN=$(openssl rand -hex 32)
cargo run -p botd -- --config aegis.toml
```

The daemon serves the same authenticated command surface across three
transports:

- **REST + WebSocket + WebUI:** `http://127.0.0.1:8080` (UI at `/ui/`)
- **gRPC:** `127.0.0.1:8081` (`authorization: Bearer <AEGIS_API_TOKEN>`)
- **MT5 Bridge (optional):** `127.0.0.1:8090` when `[bridge].enabled = true`

`GET /healthz` is intentionally public for supervisors and container
healthchecks. Every `/api/v1/*` route, WebSocket stream, and gRPC RPC requires
`AEGIS_API_TOKEN`.

```sh
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" status
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" status --json
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" risk \
  --max-order-lots 1.0 --max-drawdown-pct 0.15 --max-orders-per-window 20
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" backtest \
  --strategy strategies/samples/ema_cross.ts --symbol EURUSD --seed 42
```

### Configuration

`aegis.toml` holds non-secret settings:

```toml
mode = "dry_run"

[server]
bind = "127.0.0.1:8080"
grpc_bind = "127.0.0.1:8081"

[strategy]
path = "strategies/samples/ema_cross.ts"

[audit]
path = "data/aegis.db"

[backend]
seed = 42

[bridge]
enabled = false
bind = "127.0.0.1:8090"
```

Secrets are environment-only: `AEGIS_API_TOKEN` (control API bearer token),
`AEGIS_ARM_TOKEN` (live-arming confirmation), `AEGIS_LLM_API_KEY` (OpenAI
provider), and `AEGIS_BRIDGE_SESSION_KEY` / `AEGIS_BRIDGE_FRAME_KEY` (32-byte
HMAC keys, 64 hex chars each). Leading/trailing whitespace is trimmed and
empty/whitespace-only tokens are rejected.

Every setting accepts an environment override of the form
`AEGIS__section__key`, for example `AEGIS__risk__max_order_lots=2.5` or
`AEGIS__risk__max_orders_per_window=20`. Startup validation rejects non-finite
numbers, out-of-range limits, and malformed socket bind addresses.

## WebUI (M4)

`botd` embeds the built React/Vite UI and serves it at `/ui/`. Static assets
are public; every API call and WebSocket stream is bearer-token guarded.
Open `http://127.0.0.1:8080/ui/`, enter `AEGIS_API_TOKEN`, and press Enter.

- **Dashboard:** live equity (from `RiskContext`), throughput KPIs, real-time
  `lightweight-charts` mid-price area chart with bid/ask/spread header and
  symbol selector, pause/resume/flatten/arm controls, open positions, loaded
  strategies, and arbiter scoring weight breakdown.
- **Configuration:** runtime mode/arm/bridge/ONNX/LLM status and live risk
  limit editor (validated server-side and audited).
- **Backtest:** validate strategies and run isolated deterministic replays over
  recorded ticks without mutating live daemon state.
- **Audit trail:** filterable SQLite viewer across all 8 audit tables with UTC
  timestamps, colored table badges, and trace ID search.
- **Logs & events:** real-time daemon logs and structured pipeline/control
  event streams over WebSocket.

| Configuration & Risk Limits | Isolated Replay Backtest |
| --- | --- |
| ![WebUI Configuration](docs/screenshots/webui-config.png) | ![WebUI Backtest](docs/screenshots/webui-backtest.png) |

| SQLite Audit Trail | Live Logs & Pipeline Events |
| --- | --- |
| ![WebUI Audit Trail](docs/screenshots/webui-audit.png) | ![WebUI Logs & Events](docs/screenshots/webui-logs.png) |

## Writing a Strategy

A strategy is a TypeScript file. The sandbox exposes three host functions and
nothing else — no filesystem, no network, no timers.

```ts
aegis.subscribe(["EURUSD"]);

function onTick(tick: Tick): void {
  aegis.emit({
    kind: "enter_long",      // enter_long | enter_short | exit
    symbol: tick.symbol,
    confidence: 0.8,         // 0..1
    sl: tick.bid - 0.001,    // optional
    tp: tick.bid + 0.002,    // optional
    rationale: "why",
  });
}
```

`console.log` aliases onto `aegis.log`. Strategies emit **signals**, never
orders; the arbiter gates them on confidence and removes duplicates, the risk
engine has final say, and only the orchestrator constructs an `OrderRequest`.

For IDE autocomplete and type checking without red underlines on `aegis.*` or
`Tick`/`Bar`, place strategies under `strategies/` (which ships
`strategies/aegis.d.ts`, `strategies/sandbox-globals.d.ts`, and
`strategies/tsconfig.json`). For files outside `strategies/`, copy `aegis.d.ts`
next to your script or add `/// <reference path="./aegis.d.ts" />` at the top.

### Sample strategies

`strategies/samples/` contains four self-contained examples, each loadable via
`botctl validate --strategy <path>` and selected with `[strategy].path`:

| File | Logic |
| --- | --- |
| `ema_cross.ts` | EMA(5)/EMA(20) crossover, long-only |
| `rsi_reversion.ts` | RSI(14) mean reversion: long below 30, exit above 70 |
| `bollinger_breakout.ts` | 20-period, 2σ Bollinger breakout with middle-band reversion exit |
| `momentum_breakout.ts` | 30-tick high/low breakout with a minimum percentage move |

## The Risk Engine

The engine is a pure function — no I/O, no clock, no async — property-tested
with `proptest`. Its vetoes are absolute:

| Check | Rule name |
| --- | --- |
| Kill-switch engaged | `kill_switch` |
| Pipeline paused | `paused` |
| Spread above per-symbol limit | `spread` |
| Order rate above window limit | `order_rate` |
| Daily loss at cap | `daily_loss` |
| Drawdown above high-water mark | `max_drawdown` |
| Invalid lot size | `invalid_lots` |
| Per-symbol or account-wide lot limit | `max_symbol_lots`, `max_total_lots` |

An order that fits but exceeds a ceiling is *reduced*, not vetoed. Close orders
use `evaluate_close`, allowing exposure reduction while paused while keeping
the kill-switch and live-arm gates enforced.

## MT5 Bridge & Live Trading

MQL5 supports outbound `SocketConnect` only, so `botd` listens and
`mq5/AegisBridge.mq5` dials out:

```toml
[bridge]
enabled = true
bind = "127.0.0.1:8090"
```

```sh
export AEGIS_BRIDGE_SESSION_KEY=$(openssl rand -hex 32)
export AEGIS_BRIDGE_FRAME_KEY=$(openssl rand -hex 32)
```

Live trading requires all three gates simultaneously:

1. `mode = "live"` in configuration,
2. `[bridge].enabled = true` with an authenticated protocol-v2 MQ5 EA attached,
3. operator arming via `botctl arm-live --confirm <AEGIS_ARM_TOKEN>` (bounded TTL, cleared on restart).

While disarmed, live signals are vetoed with `live_not_armed` and no order
leaves the daemon. An EA `exit` signal or `flatten` sends an opposing market
close order. The daemon drops silent/half-open peers after 30 s so a
reconnecting EA is never blocked; the EA detects dead links after 3× its
heartbeat interval and auto-detects the broker's `OrderSend` filling mode
(`FOK`/`IOC`/`RETURN`).

> The bridge provides HMAC-SHA256 authentication and integrity, **not**
> confidentiality. Always tunnel port `8090` over WireGuard or stunnel. See
> [docs/BRIDGE_PROTOCOL.md](docs/BRIDGE_PROTOCOL.md) for the wire contract.

## The Audit Trail

Every stage writes to SQLite (`data/aegis.db`, WAL mode, `busy_timeout = 5000ms`)
under one `TraceId`. Tick reads tie-break deterministically (`ORDER BY ts ASC, id ASC`),
and operator control/arm actions record wall-clock UTC timestamps.

| Table | Contents |
| --- | --- |
| `arm_events` | arm, arm_rejected, disarm, pause, resume, flatten, patch_risk_config |
| `signals` | signals with scoring provenance and effective confidence |
| `risk_decisions` | every risk verdict, including vetoes and reductions |
| `orders` | every dispatched order |
| `fills` | every execution |
| `ticks` | recorded tick series (replay and backtest source) |
| `events` | per-stage pipeline events |
| `advisories` | LLM advisory responses |

```sh
botctl audit --table signals --limit 10
botctl audit --trace-id 01J...
```

## Decision Models & LLM Router (M3)

Set `[decision].enabled = true` to score signals with the committed ONNX models
in `models/` (`regime_v1.onnx`, `setup_v1.onnx`, manifest `1.0.0`) over each
symbol's last 40 ticks. Regenerate with
`python3 scripts/generate_onnx_models.py` (requires `onnx` and `numpy`).

Set `[llm].enabled = true` with `provider = "ollama"` or `"openai"`
(`base_url`, `model`, and `AEGIS_LLM_API_KEY` for OpenAI). Calls are strictly
schema-validated as advisory JSON and bounded by timeout, lifetime budget, and
circuit breaker. The arbiter combines EA, model, and advisory confidence using
renormalized `[scoring]` weights.

## Self-Hosted Deployment

```sh
cp .env.example .env
# edit .env: set AEGIS_API_TOKEN (and bridge/arm keys when enabling live mode)
docker compose up --build -d
curl -fsS http://127.0.0.1:8080/healthz
```

The distroless image runs `botd` as UID/GID `65532` (no shell, `curl`, or
`tini`), handles SIGTERM as PID 1, stores SQLite state in `/data`, embeds the
WebUI, and uses `/app/botd --config /app/aegis.toml --healthcheck` for health
probes. Put a TLS reverse proxy or WireGuard in front for remote access. See
[docs/DEPLOYMENT.md](docs/DEPLOYMENT.md).

## Desktop Client (M5)

`aegis-desktop` is the native cross-platform GPUI client (Linux X11/Wayland,
macOS, and Windows). It runs on a dedicated Tokio background runtime with 2 s
auto-refresh, a live vector mid-price area chart, decision-trace provenance
pills, a masked live-arm token input (typing and `Ctrl`/`Cmd+V` paste),
interactive risk-limit steppers, and an effective runtime configuration view.

![Aegis-MT Desktop Client Status](docs/screenshots/desktop-status.png)

| Price Chart | Decision Traces | Controls & Risk Limits |
| --- | --- | --- |
| ![Price chart](docs/screenshots/desktop-chart.png) | ![Decision traces](docs/screenshots/desktop-traces.png) | ![Controls and risk limits](docs/screenshots/desktop-controls.png) |

Run in-process (dry-run daemon) or connect remotely via `--connect`:

```sh
# Linux build dependency (Ubuntu/Debian)
sudo apt-get install -y libxkbcommon-dev libxkbcommon-x11-dev libfontconfig1-dev libfreetype-dev

# In-process dry-run mode
cargo run -p gpui-app --bin aegis-desktop -- --config aegis.toml

# Remote mode against a running botd daemon
AEGIS_API_TOKEN="$AEGIS_API_TOKEN" cargo run -p gpui-app --bin aegis-desktop -- \
  --connect http://127.0.0.1:8080
```

## Milestones

| Milestone | Status |
| --- | --- |
| M1 — core vertical slice | done |
| M2 — MT5 bridge (MQ5 EA, HMAC auth, live v2 execution, replay recording) | done |
| M3 — ONNX decision models and LLM router | done |
| M4 — embedded dark React WebUI | done |
| M5 — GPUI desktop client | done |

## Documentation

- [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) — pipeline, crates, arm state machine, determinism
- [docs/BRIDGE_PROTOCOL.md](docs/BRIDGE_PROTOCOL.md) — protocol v2 wire format and demo-terminal checklist
- [docs/DEPLOYMENT.md](docs/DEPLOYMENT.md) — distroless container, secrets, backups, operations
