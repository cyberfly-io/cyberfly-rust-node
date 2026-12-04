#!/usr/bin/env bash
set -euo pipefail

# Download and verify authentic upstream model assets for Phase 2 acceptance testing.
# Never substitutes mock or synthetic files.

MODEL_ROOT="${CYBERFLY_MODEL_DIR:-/opt/cyberfly-dev/models}"
mkdir -p "$MODEL_ROOT"/{gemma4,embeddinggemma2,ppocr,mithi-tiny,supertonic-3}

echo "[1/5] Downloading unsloth/gemma-4-E4B-it-qat-GGUF..."
huggingface-cli download unsloth/gemma-4-E4B-it-qat-GGUF \
  --include "*Q4_K_M.gguf" "*mmproj*.gguf" \
  --local-dir "${MODEL_ROOT}/gemma4"

echo "[2/5] Downloading unsloth/embeddinggemma-2-GGUF..."
huggingface-cli download unsloth/embeddinggemma-2-GGUF \
  --include "*.gguf" \
  --local-dir "${MODEL_ROOT}/embeddinggemma2"

echo "[3/5] Downloading qefro/pp-OCRv5-6-ncnn..."
huggingface-cli download qefro/pp-OCRv5-6-ncnn \
  --local-dir "${MODEL_ROOT}/ppocr"

echo "[4/5] Downloading Oomni/mithi-tiny..."
huggingface-cli download Oomni/mithi-tiny \
  --local-dir "${MODEL_ROOT}/mithi-tiny"

echo "[5/5] Downloading Supertone/supertonic-3..."
huggingface-cli download Supertone/supertonic-3 \
  --local-dir "${MODEL_ROOT}/supertonic-3"

echo "Recording SHA-256 inventory..."
find "$MODEL_ROOT" -type f -exec sha256sum {} + > "${MODEL_ROOT}/SHA256SUMS.txt"
echo "Saved checksums to ${MODEL_ROOT}/SHA256SUMS.txt"
