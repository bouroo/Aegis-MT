# syntax=docker/dockerfile:1

# syntax: OCI image for the Aegis-MT daemon (botd).
#
# Build from the repository root:
#   docker build -f Containerfile -t aegis-mt:latest .
# or with Podman:
#   podman build -f Containerfile -t aegis-mt:latest .
#
# The daemon serves REST/WS, gRPC, and the embedded WebUI. No live trading
# backend exists (mode=live falls back to dry-run); configuration defaults to
# dry-run, and arm-live is an extra operator gate.

FROM rust:1-trixie AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates \
       pkg-config \
       libssl-dev \
       protobuf-compiler \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY webui/dist ./webui/dist

# Build the daemon. The release build also embeds webui/dist via rust-embed.
# ort-sys downloads the ONNX Runtime prebuilt archive at build time and links
# it into the binary; the downloaded archive is cached in the cargo registry
# cache on the builder stage only.
RUN cargo build --release --locked -p botd -p botctl --bin botd --bin botctl

# ---------------------------------------------------------------------------

FROM debian:trixie-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
       ca-certificates \
       curl \
       libssl3t64 \
       libstdc++6 \
       tini \
    && rm -rf /var/lib/apt/lists/*

# Run as an unprivileged user. /data is the only writable path and holds the
# SQLite audit store (and its WAL sidecars).
RUN groupadd --system --gid 10001 aegis \
    && useradd --system --uid 10001 --gid 10001 --create-home --home-dir /nonexistent aegis \
    && mkdir -p /data /app/config /app/strategies /app/models \
    && chown -R aegis:aegis /data

WORKDIR /app

COPY --from=builder /build/target/release/botd /usr/local/bin/botd
COPY --from=builder /build/target/release/botctl /usr/local/bin/botctl
COPY aegis.toml /app/aegis.toml
COPY strategies /app/strategies
COPY models /app/models
COPY README.md /app/README.md

# The image ships non-secret defaults. Deployment overrides bind addresses and
# the audit path so the daemon is reachable from the compose network and
# writes inside the mounted volume.
ENV AEGIS__server__bind="0.0.0.0:8080" \
    AEGIS__server__grpc_bind="0.0.0.0:8081" \
    AEGIS__audit__path="/data/aegis.db" \
    AEGIS__strategy__path="/app/strategies/samples/ema_cross.ts" \
    AEGIS__decision__models_dir="/app/models" \
    RUST_LOG=info

USER 10001:10001

EXPOSE 8080 8081 8090

VOLUME ["/data"]

# tini reaps zombies and forwards SIGTERM so botd's graceful shutdown runs.
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/botd", "--config", "/app/aegis.toml"]
