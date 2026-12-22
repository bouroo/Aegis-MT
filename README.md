# Aegis-MT

An automated trading system for MetaTrader 5: a Rust daemon (`botd`) that runs
sandboxed JavaScript/TypeScript strategies, gates every order through a
deterministic risk engine, and records every decision in an auditable SQLite
trail.

**Milestones 1 through 5 are complete. This is the current beta release (v0.1.0-beta.3).** The daemon is headless and fully testable. Dry-run and replay remain the defaults. Live trading is an explicit opt-in: it requires `mode = "live"`, an enabled authenticated MT5 bridge peer, and an operator arming with a bounded TTL. Approved orders cross that bridge as `OrderRequest` frames; the MQ5 EA executes market orders and returns an `OrderResult`. A disarmed daemon fails closed and never sends a live order.

## Layout

```
crates/
  domain/          shared types (Tick, Bar, Signal, OrderRequest, RiskDecision, ...)
  risk-engine/     pure `evaluate(ctx, req, config) -> RiskDecision`
  mt5-gateway/     Backend trait, DryRun/Replay/Live backends, frame codec, HMAC
  js-ea-runtime/   QuickJS sandbox, swc TypeScript transpile, quotas, hot reload
  control-api/     proto/ + ControlService + gRPC and REST/WS adapters
  botd/            orchestrator, config, audit store, arm state, binaries
  botctl/          the command-line client
mq5/AegisBridge.mq5               the M2 MT5 bridge client (outbound dial)
webui/                            the M4 React + Vite + TypeScript UI (dist embedded)
crates/gpui-app/                  the M5 GPUI desktop client (aegis-desktop)
models/                           the M3 ONNX decision models and manifest
strategies/samples/               sample strategies (EMA cross, RSI reversion, Bollinger breakout, momentum)
Containerfile                     self-hosted OCI image for the daemon
compose.yaml                      self-hosted single-service Compose stack
docs/ARCHITECTURE.md               the pipeline, stage by stage
docs/DEPLOYMENT.md                 self-hosted container deployment notes
docs/BRIDGE_PROTOCOL.md            the M2 MT5 bridge contract
```

## Build and test

Requires a stable Rust toolchain and `protoc` (for the gRPC service).

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

The end-to-end smoke test starts the daemon and drives it with the CLI:

```sh
./scripts/e2e_smoke.sh
```

## Running the daemon

```sh
export AEGIS_API_TOKEN=your-token
cargo run -p botd -- --config aegis.toml
```

The daemon serves the same command set over three transports:

- gRPC on `127.0.0.1:8081`
- REST + WebSocket on `127.0.0.1:8080`

```sh
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" status
botctl --url http://127.0.0.1:8080 --token "$AEGIS_API_TOKEN" status --json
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

Secrets are environment-only: `AEGIS_API_TOKEN` (API bearer token),
`AEGIS_ARM_TOKEN` (live-arming confirmation), and the bridge's
`AEGIS_BRIDGE_SESSION_KEY` / `AEGIS_BRIDGE_FRAME_KEY` (32-byte HMAC keys,
64 hex chars each). Every setting also has an
environment override in the form `AEGIS__section__key`, for example
`AEGIS__risk__max_order_lots=2.5`.

## Writing a strategy

A strategy is a TypeScript file. The sandbox exposes exactly three host
functions and nothing else — no filesystem, no network, no timers.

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

`console.log` is aliased onto `aegis.log`. A strategy that exceeds its CPU
quota (250 ms per call) or its memory quota (16 MiB) is aborted and the call is
dropped; the daemon keeps running.

Strategies emit **signals**, never orders. The arbiter gates them on
confidence and removes duplicates, the risk engine has the final say, and only
the orchestrator creates an order request.

### Sample strategies

`strategies/samples/` contains four self-contained examples, each loadable via
`botctl validate --strategy <path>` and selected with `[strategy].path`:

| File | Logic |
| --- | --- |
| `ema_cross.ts` | EMA(5)/EMA(20) crossover, long-only |
| `rsi_reversion.ts` | RSI(14) mean reversion: long below 30, exit above 70 |
| `bollinger_breakout.ts` | 20-period, 2σ Bollinger breakout with middle-band reversion exit |
| `momentum_breakout.ts` | 30-tick high/low breakout with a minimum percentage move |

All samples use the `EURUSD`/`GBPUSD` symbols named at the top of the file;
change the `SYMBOL` constant and the `aegis.subscribe` call to run them on
another symbol.

## The risk engine

The engine is a pure function — no I/O, no clock, no async — so it can be
property-tested. Its vetoes are absolute: no client, configuration, or model
can override one. The core checks are:

| Check | Rule name |
| --- | --- |
| Kill-switch engaged | `kill_switch` |
| Pipeline paused | `paused` |
| Spread above the per-symbol limit | `spread` |
| Order rate above the window limit | `order_rate` |
| Daily loss at the cap | `daily_loss` |
| Drawdown above the high-water mark | `max_drawdown` |
| Invalid lot size | `invalid_lots` |
| Per-symbol or account-wide lot limit | `max_symbol_lots`, `max_total_lots` |

An order that fits but exceeds a ceiling is *reduced*, not vetoed.

## MT5 bridge (M2)

MQL5 supports outbound `SocketConnect` only, so `botd` listens and the MQ5 EA
dials out. Enable the listener in `aegis.toml`:

```toml
[bridge]
enabled = true
bind = "127.0.0.1:8090"
```

Export the two keys, then attach `mq5/AegisBridge.mq5` to a demo chart with the
same keys as inputs:

```sh
export AEGIS_BRIDGE_SESSION_KEY=$(openssl rand -hex 32)
export AEGIS_BRIDGE_FRAME_KEY=$(openssl rand -hex 32)
```

The EA sends ticks (recorded into `ticks` for later replay) and candidate
signals (gated by the arbiter and risk engine like any EA signal). In live mode
the daemon also sends approved `OrderRequest` frames over the same authenticated
connection; the EA executes market orders with MQL5 `OrderSend` and returns an
`OrderResult`. The bridge provides authentication and integrity via HMAC-SHA256,
not confidentiality; run it over WireGuard/stunnel, since `SocketConnect` is raw
TCP without TLS. See `docs/BRIDGE_PROTOCOL.md` for the v2 wire format and
validation checklist.

## Live trading

Live trading requires all of the following:

1. the configuration says `mode = "live"`,
2. `[bridge].enabled = true` and an authenticated MQ5 EA is connected, **and**
3. an operator arms the daemon with `botctl arm-live --confirm <token>`, valid
   for a bounded TTL.

Either gate alone is not enough, a restart clears the arming, and every arm,
disarm, pause, and flatten is audited. While disarmed, live signals are vetoed
with `live_not_armed` and no order leaves the daemon. Once armed, the arbiter
and risk engine still run; only their approved `OrderRequest` frames are sent to
the EA. An EA `exit` signal closes the tracked position with an opposing market
order, and `flatten` sends one opposing market order per tracked position. Close
orders use `evaluate_close`, so they remain permitted while the pipeline is
paused, while kill-switch vetoes and the live-arm gate still apply. If a close
cannot be dispatched, the position stays visible and `flatten` does not report
it as closed. A live configuration with no bridge peer fails closed rather than
falling back to the simulator.

## The audit trail

Every stage writes to SQLite (`data/aegis.db` by default) under one `TraceId`:

| Table | Contents |
| --- | --- |
| `arm_events` | arm, disarm, pause, resume, flatten |
| `signals` | every signal that passed the arbiter |
| `risk_decisions` | every risk verdict, including vetoes |
| `orders` | every dispatched order |
| `fills` | every execution |
| `ticks` | the recorded tick series, the replay source |
| `events` | per-stage pipeline events |

```sh
botctl audit --table signals --limit 10
botctl audit --trace-id 01J...
```

## Self-hosted deployment

Build and run the daemon with Podman or Docker:

```sh
cp .env.example .env
# edit .env: at minimum set AEGIS_API_TOKEN (and bridge keys when enabled)
docker compose up --build -d
curl -fsS http://127.0.0.1:8080/healthz
```

The image runs `botd` as the distroless nonroot user (UID/GID `65532`), stores
the audit SQLite database in the `/data` volume, embeds the WebUI, and exposes
REST/WS (`8080`), gRPC (`8081`), and the bridge port (`8090`) on localhost by
default. The final image has no shell, `curl`, or `tini`; Docker/Compose
healthchecks use `/app/botd --healthcheck`, and botd handles SIGTERM itself as
PID 1. Set `AEGIS_BIND_ADDR`, `AEGIS_GRPC_BIND_ADDR`, or
`AEGIS_BRIDGE_BIND_ADDR` to change host exposure; put a TLS reverse proxy or
WireGuard in front for remote access. `AEGIS__*` overrides in compose configure
the mode, strategy, decision models, and bridge inside the container.

See `docs/DEPLOYMENT.md` for build details, secrets, backups, and bridge tunnel
notes.

## WebUI (M4)

`botd` embeds the built React/Vite UI and serves it at `/ui` on the REST
listener. The shell and static assets are public; every API call the UI makes
is still bearer-token guarded. Open `http://127.0.0.1:8080/ui/`, enter
`AEGIS_API_TOKEN`, and use the dashboard (status, positions, pause/resume/
flatten, live arming, chart), configuration (risk limits), backtest
(validate + run), audit trail, and log/event streams.

Rebuild the embedded assets after changing the UI:

```sh
cd webui
npm install
npm run build   # tsc --noEmit && vite build into webui/dist
```

## Decision models and the LLM router (M3)

Set `[decision].enabled = true` to score signals with the two ONNX models in
`models/` (`regime_v1.onnx`, `setup_v1.onnx`, manifest version `1.0.0`). The
models share an eight-feature pipeline over each symbol's last 40 ticks; the
test suite asserts a rising market classifies as `trending_up` and a flat one
as `ranging`. Regenerate the committed models with
`python3 scripts/generate_onnx_models.py` (requires `onnx` and `numpy`).

Set `[llm].enabled = true` and choose `provider = "ollama"` or `"openai"`
(`base_url`, `model`, and for OpenAI the `AEGIS_LLM_API_KEY` environment
variable). Calls are bounded by a timeout, a lifetime call budget, and a
circuit breaker; output is parsed strictly as an advisory JSON object and
rejected otherwise. The prompt includes recent signals, risk decisions, orders,
and fills for the symbol from the audit store.

The arbiter combines EA confidence, model score, and advisory confidence with
`[scoring]` weights, renormalized over the inputs present for each signal. The
weighted confidence is gated against `min_confidence`, and every input, weight,
model version, regime, and advisory lands on the signal's audit row (plus a
`decision_model` event and an `advisories` row).

## Desktop client (M5)

`aegis-desktop` is the GPUI client. With no flags it starts a dry-run daemon
in-process and opens the window with status, chart, decision traces, and
kill-switch controls (pause, resume, flatten, arm/disarm, risk configuration).
`--connect http://127.0.0.1:8080` drives a running daemon instead; the bearer
token comes from `AEGIS_API_TOKEN`.

```sh
cargo run -p gpui-app --bin aegis-desktop -- --config aegis.toml
AEGIS_API_TOKEN="$AEGIS_API_TOKEN" cargo run -p gpui-app --bin aegis-desktop -- \
  --connect http://127.0.0.1:8080
```

The client library (`crates/gpui-app/src/client.rs`) is headless-testable; the
test suite covers both connection modes against real daemons and REST fixtures.

## Milestones

| Milestone | Status |
| --- | --- |
| M1 — core vertical slice | done |
| M2 — MT5 bridge (MQ5 EA, HMAC auth, replay recording) | done |
| M3 — ONNX decision models and the LLM router | done |
| M4 — embedded React WebUI | done |
| M5 — GPUI desktop client | done |

See `docs/ARCHITECTURE.md` for the full design and `docs/BRIDGE_PROTOCOL.md`
for the M2 bridge contract.
