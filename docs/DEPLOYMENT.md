# Self-hosted deployment

The repository ships an OCI `Containerfile` and a single-service `compose.yaml`
for running `botd` on a workstation or a small server.

## Build

From the repository root:

```sh
docker build -f Containerfile -t aegis-mt:local .
# or: podman build -f Containerfile -t aegis-mt:local .
```

The build is multi-stage:

- **Builder** (`rust:1-trixie`) installs `protoc`, `libssl-dev`, and
  `pkg-config`, compiles the workspace release binaries (`botd`, `botctl`), and
  lets `ort-sys` fetch and link the prebuilt ONNX Runtime archive.
- **Runtime** (`gcr.io/distroless/cc-debian13:nonroot`) carries the daemon and
  `botctl`, the non-secret `aegis.toml`, the sample strategies, and the
  versioned ONNX models. The built WebUI is compiled into `botd` via
  `rust-embed`. The final image has no shell, `curl`, or `tini`; the base image
  supplies glibc, libstdc++, libssl, zlib, and CA certificates.

The `webui/dist` assets are committed so the image build does not need Node;
rebuild them with `cd webui && npm install && npm run build` after changing the
UI.

## Run

```sh
cp .env.example .env
# edit .env: AEGIS_API_TOKEN is required; bridge keys are required only when
# AEGIS_BRIDGE_ENABLED=true (and for AEGIS_MODE=live); AEGIS_ARM_TOKEN for live
# arming; AEGIS_LLM_API_KEY when llm.enabled=true with provider=openai.
docker compose up --build -d
docker compose ps
curl -fsS http://127.0.0.1:8080/healthz
```

The Compose healthcheck runs `botd --healthcheck` inside the distroless image;
it performs a plain HTTP GET against `/healthz`. No shell or `curl` is present
in the container. The container runs as UID/GID `65532` and botd is PID 1, so
SIGTERM reaches its graceful shutdown handler directly.

The initial WebUI is at `http://127.0.0.1:8080/ui/` and asks for
`AEGIS_API_TOKEN`. `botctl` works against the same REST endpoint:

```sh
AEGIS_API_URL=http://127.0.0.1:8080 AEGIS_API_TOKEN=... \
  docker compose exec botd /app/botctl status --json
```

## What the stack exposes

| Port | Surface | Default host binding |
| --- | --- | --- |
| 8080 | REST + WebSocket + embedded WebUI | `127.0.0.1` |
| 8081 | gRPC control API | `127.0.0.1` |
| 8090 | MT5 bridge listener (starts only when `AEGIS__bridge__enabled=true`) | `127.0.0.1` |

The API is bearer-token guarded. The bridge is HMAC-authenticated but raw TCP;
never publish port 8090 directly — put WireGuard or stunnel between MetaTrader
and the container.

## State and secrets

- `/data/aegis.db` (plus `-wal`/`-shm` sidecars) is the audit store and replay
  source. It lives in the named `aegis-data` volume. Back it up with
  `docker compose exec botd ...` or by copying the volume while the daemon is
  stopped; the database is SQLite in WAL mode.
- Secrets are environment-only and never baked into the image: `AEGIS_API_TOKEN`,
  `AEGIS_ARM_TOKEN`, `AEGIS_LLM_API_KEY`, `AEGIS_BRIDGE_SESSION_KEY`,
  `AEGIS_BRIDGE_FRAME_KEY`. `.env` is ignored by git and excluded by
  `.containerignore`.
- The container runs as UID/GID `65532` (the distroless `nonroot` user). Mount
  anything writable with that ownership if you replace the named volume with a
  bind mount; `/data` is initialized with that ownership in the image.
- Live execution is bridge-backed. Set `AEGIS_MODE=live` in `.env`,
  `AEGIS_BRIDGE_ENABLED=true`, both bridge keys, and `AEGIS_ARM_TOKEN`; connect
  the protocol-v2 `mq5/AegisBridge.mq5` EA and arm with
  `botctl arm-live --confirm <token>`. Until armed, live signals are vetoed as
  `live_not_armed` and no order reaches MetaTrader. An EA exit or `flatten`
  sends an opposing close order; closes may proceed while paused, but the
  kill-switch and live-arm gates still apply. A live configuration without a
  connected bridge fails closed. The MQ5 executor currently supports market
  orders only; validate it on a demo account before live use.

## Overrides

All `aegis.toml` fields accept `AEGIS__section__key` overrides; top-level
`AEGIS__mode` and `AEGIS__arm_ttl_ms` are also accepted. The compose file uses
this for the container mode, bind addresses, audit path, strategy path,
decision models, and bridge enablement. Common switches:

- `AEGIS_MODE` — `dry_run` (default), `replay`, or `live`.
- `AEGIS_STRATEGY_PATH` — any file under `/app/strategies`, for example
  `/app/strategies/samples/rsi_reversion.ts`.
- `AEGIS_DECISION_MODELS=true` — loads `/app/models` and scores signals with
  the ONNX regime/setup models.
- `AEGIS_BRIDGE_ENABLED=true` plus both bridge keys — starts the authenticated
  listener on `0.0.0.0:8090`. Exchange the keys with `mq5/AegisBridge.mq5`
  inputs; confirm the broker's `SocketConnect` allowlist on a demo terminal.

One peer is served at a time; the listener serves only one MT5 client, so run
one container per bridge peer.

## Operations

```sh
docker compose logs -f botd
docker compose restart botd
docker compose down              # keeps the aegis-data volume
docker compose down -v           # deletes the audit store volume
```

The image has no shell. Run binaries directly, for example:

```sh
docker compose exec botd /app/botctl status --json
docker compose exec botd /app/botd --config /app/aegis.toml --healthcheck
```
