#!/usr/bin/env bash
set -euo pipefail

# 3-Node Local Distributed Acceptance Harness
# Node A: API gateway & scheduler (port 18080)
# Node B: LLM & embedding worker (port 18081)
# Node C: OCR & TTS worker (port 18082)

BIN="${CYBERFLY_BIN:-./target/release/cyberfly-rust-node}"
WORK_DIR="${CYBERFLY_TEST_DIR:-/opt/cyberfly-dev/acceptance-3node}"
umask 077
AUTH_TOKEN="${CYBERFLY_TEST_TOKEN:-$(openssl rand -hex 32)}"

if [[ ! -x "$BIN" ]]; then
  echo "ERROR: Binary not found at $BIN. Build with ./scripts/build-linux-native.sh --release first."
  exit 1
fi

mkdir -p "$WORK_DIR"
WORK_DIR=$(mktemp -d "$WORK_DIR/run.XXXXXXXX")
echo "Run directory: $WORK_DIR"
export API_HOST=127.0.0.1 MQTT_ENABLED=false RELAY_ENABLED=false
export CYBERFLY_API_KEYS="tenant-e2e:$AUTH_TOKEN"
mkdir -p "$WORK_DIR"/{node-a,node-b,node-c,logs}

cleanup() {
  echo "Stopping test cluster..."
  [[ -n "${PID_A:-}" ]] && kill "$PID_A" 2>/dev/null || true
  [[ -n "${PID_B:-}" ]] && kill "$PID_B" 2>/dev/null || true
  [[ -n "${PID_C:-}" ]] && kill "$PID_C" 2>/dev/null || true
}
trap cleanup EXIT

echo "Starting Node B (LLM + Embeddings worker)..."
DATA_DIR="$WORK_DIR/node-b" IROH_BIND_ADDR=127.0.0.1:18181 API_PORT=18081 \
  CYBERFLY_CONFIG="./deploy/profiles/llm-worker.toml" \
  "$BIN" > "$WORK_DIR/logs/node-b.log" 2>&1 &
PID_B=$!

echo "Starting Node C (OCR + TTS worker)..."
DATA_DIR="$WORK_DIR/node-c" IROH_BIND_ADDR=127.0.0.1:18182 API_PORT=18082 \
  CYBERFLY_CONFIG="./deploy/profiles/ocr-tts-worker.toml" \
  "$BIN" > "$WORK_DIR/logs/node-c.log" 2>&1 &
PID_C=$!

sleep 3

echo "Starting Node A (Gateway & Scheduler)..."
DATA_DIR="$WORK_DIR/node-a" IROH_BIND_ADDR=127.0.0.1:18180 API_PORT=18080 \
  CYBERFLY_CONFIG="./deploy/profiles/gateway-scheduler.toml" \
  "$BIN" > "$WORK_DIR/logs/node-a.log" 2>&1 &
PID_A=$!

for i in $(seq 1 20); do
  if curl -fsS http://127.0.0.1:18080/health >/dev/null 2>&1; then
    break
  fi
  sleep 1
done

echo "[Check 1] Gateway /health & /v1/nodes..."
[[ "$(curl -fsS http://127.0.0.1:18080/health)" == OK ]]
curl -fsS -H "Authorization: Bearer ${AUTH_TOKEN}" http://127.0.0.1:18080/v1/nodes | jq .

echo "[Check 2] Model discovery..."
curl -fsS -H "Authorization: Bearer ${AUTH_TOKEN}" http://127.0.0.1:18080/v1/models | jq .

echo "[Check 3] Chat completion with idempotency key..."
IDEMP="accept-$(date +%s)"
curl -fsS -X POST http://127.0.0.1:18080/v1/chat/completions \
  -H "Authorization: Bearer ${AUTH_TOKEN}" \
  -H "Idempotency-Key: ${IDEMP}" \
  -H "Content-Type: application/json" \
  -d '{"model":"gemma-4-e4b-it-qat","messages":[{"role":"user","content":"Reply with OK."}],"max_tokens":16}' | jq .

echo "Gateway smoke requests completed. Remote execution and deduplication require separate evidence."
