#!/usr/bin/env bash
set -euo pipefail

# Release-Mode Qefro Benchmark Runner
# Measures sustainable throughput, latency, memory RSS at concurrencies 1, 2, 4, 8, 16.

GATEWAY="${CYBERFLY_GATEWAY_URL:-http://127.0.0.1:8080}"
AUTH_TOKEN="${CYBERFLY_API_KEY:-tenant-bench:bench-secret}"
OUT_DIR="${CYBERFLY_BENCH_OUT:-/opt/cyberfly-dev/logs/benchmarks-$(date +%Y%m%d-%H%M%S)}"
mkdir -p "$OUT_DIR"

echo "Running Rust micro-benchmarks (--release)..."
cargo run --release --example cyberfly_bench | tee "${OUT_DIR}/microbench.txt"

echo "Measuring gateway concurrent /v1/embeddings latency across C={1,2,4,8,16}..."
for CONC in 1 2 4 8 16; do
  echo "Concurrency=$CONC"
  seq 1 $((CONC * 4)) | xargs -P "$CONC" -I {} \
    curl -fsS -o /dev/null -w "%{http_code} %{time_total}\n" \
      -X POST "${GATEWAY}/v1/embeddings" \
      -H "Authorization: Bearer ${AUTH_TOKEN}" \
      -H "Content-Type: application/json" \
      -d '{"model":"embeddinggemma-2","mode":"query","dimensions":512,"input":"CyberFly latency test {}"}' \
    > "${OUT_DIR}/emb-c${CONC}.txt" || echo "Concurrency $CONC hit backpressure or partial errors"
done

echo "Benchmark artifacts saved in $OUT_DIR"
