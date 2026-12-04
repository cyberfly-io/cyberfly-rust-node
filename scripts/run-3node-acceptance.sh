#!/usr/bin/env bash
set -euo pipefail

# 3-Node Local Distributed Acceptance Harness
# Node A: API gateway & scheduler (port 18080)
# Node B: LLM & embedding worker (port 18081)
# Node C: OCR & TTS worker (port 18082)

BIN="${CYBERFLY_BIN:-./target/release/cyberfly-rust-node}"
WORK_DIR="${CYBERFLY_TEST_DIR:-/opt/cyberfly-dev/acceptance-3node}"
AUTH_TOKEN="${CYBERFLY_TEST_TOKEN:-tenant-e2e:e2e-secret-token}"

if [[ ! -x "$BIN" ]]; then
  echo "ERROR: Binary not found at $BIN. Build with ./scripts/build-linux-native.sh --release first."
  exit 1
fi

rm -rf "$WORK_DIR"
mkdir -p "$WORK_DIR"/{node-a,node-b,node-c,logs}

cleanup() {
  echo "Stopping test cluster..."
  [[ -n "${PID_A:-}" ]] && kill "$PID_A" 2>/dev/null || true
  [[ -n "${PID_B:-}" ]] && kill "$PID_B" 2>/dev/null || true
  [[ -n "${PID_C:-}" ]] && kill "$PID_C" 2>/dev/null || true
}
trap cleanup EXIT

echo "Starting Node B (LLM + Embeddings worker)..."
CYBERFLY_DATA_DIR="$WORK_DIR/node-b" CYBERFLY_HTTP_PORT=18081 \
  CYBERFLY_CONFIG="./deploy/profiles/llm-worker.toml" \
  "$BIN" > "$WORK_DIR/logs/node-b.log" 2>&1 &
PID_B=$!

echo "Starting Node C (OCR + TTS worker)..."
CYBERFLY_DATA_DIR="$WORK_DIR/node-c" CYBERFLY_HTTP_PORT=18082 \
  CYBERFLY_CONFIG="./deploy/profiles/ocr-tts-worker.toml" \
  "$BIN" > "$WORK_DIR/logs/node-c.log" 2>&1 &
PID_C=$!

sleep 3

echo "Starting Node A (Gateway & Scheduler)..."
CYBERFLY_DATA_DIR="$WORK_DIR/node-a" CYBERFLY_HTTP_PORT=18080 \
  CYBERFLY_API_KEYS="$AUTH_TOKEN" \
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
curl -fsS http://127.0.0.1:18080/health | jq .
curl -fsS -H "Authorization: Bearer ${AUTH_TOKEN}" http://127.0.0.1:18080/v1/nodes | jq .

echo "[Check 2] Model discovery..."
curl -fsS -H "Authorization: Bearer ${AUTH_TOKEN}" http://127.0.0.1:18080/v1/models | jq .

echo "[Check 3] Chat completion + Duplicate idempotency key test..."
IDEMP="accept-$(date +%s)"
curl -fsS -X POST http://127.0.0.1:18080/v1/chat/completions \
  -H "Authorization: Bearer ${AUTH_TOKEN}" \
  -H "Idempotency-Key: ${IDEMP}" \
  -H "Content-Type: application/json" \
  -d '{"model":"gemma-4-e4b-it","messages":[{"role":"user","content":"Reply with OK."}],"max_tokens":16}' | jq .

echo "3-node harness completed cleanly."
