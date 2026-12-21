# syntax=docker/dockerfile:1

# syntax: OCI image for the Aegis-MT daemon (botd).
#
# Build from the repository root:
#   docker build -f Containerfile -t aegis-mt:latest .
# or with Podman:
#   podman build -f Containerfile -t aegis-mt:latest .
#
# The daemon serves REST/WS, gRPC, the embedded WebUI, and the authenticated
# MT5 bridge. It runs on distroless nonroot: there is no shell, curl, or tini in
# the final image. The healthcheck is a botd mode (`--healthcheck`) and the
# daemon handles SIGTERM itself as PID 1.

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

# Prepare the exact filesystem tree the distroless stage needs. The numeric
# UID/GID 65532 is the distroless `nonroot` user. /data is the only writable
# path; it holds the SQLite audit store and must be writable by nonroot.
RUN mkdir -p /rootfs/app/strategies/samples /rootfs/app/models /rootfs/data
COPY aegis.toml /rootfs/app/aegis.toml
COPY strategies /rootfs/app/strategies
COPY models /rootfs/app/models
COPY README.md /rootfs/app/README.md
RUN cp target/release/botd target/release/botctl /rootfs/app/ \
    && chmod 0755 /rootfs/app/botd /rootfs/app/botctl \
    && chown -R 65532:65532 /rootfs/app /rootfs/data

# ---------------------------------------------------------------------------

FROM gcr.io/distroless/cc-debian13:nonroot AS runtime

WORKDIR /app
COPY --from=builder --chown=65532:65532 /rootfs/ /

# Distroless already includes glibc, libstdc++, libgcc, libssl, zlib, and CA
# certificates. Keep the binary and shipped config read-only for nonroot.
ENV PATH="/app:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin" \
    AEGIS__server__bind="0.0.0.0:8080" \
    AEGIS__server__grpc_bind="0.0.0.0:8081" \
    AEGIS__audit__path="/data/aegis.db" \
    AEGIS__strategy__path="/app/strategies/samples/ema_cross.ts" \
    AEGIS__decision__models_dir="/app/models" \
    RUST_LOG=info

USER 65532:65532

EXPOSE 8080 8081 8090

VOLUME ["/data"]

HEALTHCHECK --interval=15s --timeout=5s --start-period=20s --retries=5 \
    CMD ["/app/botd", "--config", "/app/aegis.toml", "--healthcheck"]

ENTRYPOINT ["/app/botd", "--config", "/app/aegis.toml"]
