#!/usr/bin/env bash
# End-to-end smoke test: start botd, drive it with botctl, verify the results.
#
# Exits 0 when every command succeeded.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

API_PORT="${AEGIS_SMOKE_PORT:-18080}"
GRPC_PORT="${AEGIS_SMOKE_GRPC_PORT:-18081}"
BRIDGE_PORT="${AEGIS_SMOKE_BRIDGE_PORT:-18090}"
API_URL="http://127.0.0.1:${API_PORT}"
TOKEN="smoke-token-$$"
DB="$(mktemp -d)/aegis-smoke.db"
LOG="$(mktemp)"

export AEGIS_API_TOKEN="$TOKEN"
export AEGIS_BRIDGE_SESSION_KEY="$(printf '11%.0s' $(seq 1 32))"
export AEGIS_BRIDGE_FRAME_KEY="$(printf '22%.0s' $(seq 1 32))"

cleanup() {
  if [[ -n "${BOTD_PID:-}" ]] && kill -0 "$BOTD_PID" 2>/dev/null; then
    kill "$BOTD_PID" 2>/dev/null || true
    wait "$BOTD_PID" 2>/dev/null || true
  fi
  rm -rf "$(dirname "$DB")" "$LOG"
}
trap cleanup EXIT

echo "==> building"
cargo build --workspace --quiet

cat > aegis-smoke.toml <<EOF
mode = "dry_run"

[server]
bind = "127.0.0.1:${API_PORT}"
grpc_bind = "127.0.0.1:${GRPC_PORT}"

[audit]
path = "${DB}"

[strategy]
path = "strategies/samples/ema_cross.ts"

[bridge]
enabled = true
bind = "127.0.0.1:${BRIDGE_PORT}"
EOF

echo "==> starting botd"
cargo run --quiet -p botd -- --config aegis-smoke.toml > "$LOG" 2>&1 &
BOTD_PID=$!

# Wait for the API to accept requests.
for _ in $(seq 1 60); do
  if curl -sf "${API_URL}/healthz" > /dev/null 2>&1; then
    break
  fi
  if ! kill -0 "$BOTD_PID" 2>/dev/null; then
    echo "botd exited during startup:" >&2
    cat "$LOG" >&2
    exit 1
  fi
  sleep 0.5
done

if ! curl -sf "${API_URL}/healthz" > /dev/null 2>&1; then
  echo "botd did not become ready:" >&2
  cat "$LOG" >&2
  exit 1
fi

botctl() {
  cargo run --quiet -p botctl -- --url "$API_URL" --token "$TOKEN" "$@"
}

echo "==> status --json"
botctl status --json > /dev/null

echo "==> pause --json"
botctl pause --json > /dev/null

echo "==> resume --json"
botctl resume --json > /dev/null

echo "==> flatten --json"
botctl flatten --json > /dev/null

echo "==> config --json"
botctl config --json > /dev/null

echo "==> validate --json"
botctl validate --strategy strategies/samples/ema_cross.ts --json > /dev/null

echo "==> audit --json"
botctl audit --limit 5 --json > /dev/null

echo "==> status must show the daemon running"
status_json="$(botctl status --json)"
echo "$status_json" | grep -q '"backend"' || {
  echo "status output has no backend field: $status_json" >&2
  exit 1
}

echo "==> bridge port must be listening"
# The bridge listener is bound only when [bridge].enabled = true.
if ! nc -z 127.0.0.1 "$BRIDGE_PORT" > /dev/null 2>&1; then
  if ! (echo > "/dev/tcp/127.0.0.1/${BRIDGE_PORT}") > /dev/null 2>&1; then
    echo "bridge listener is not accepting on 127.0.0.1:${BRIDGE_PORT}" >&2
    cat "$LOG" >&2
    exit 1
  fi
fi

echo "==> config must expose the bridge settings"
config_json="$(botctl config --json)"
echo "$config_json" | grep -q 'bridge' || {
  echo "config output has no bridge section: $config_json" >&2
  exit 1
}

rm -f aegis-smoke.toml

echo "==> smoke test passed"
