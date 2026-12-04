#!/usr/bin/env bash
set -euo pipefail

# Download and verify authentic upstream model assets for Phase 2 acceptance testing.
# Never substitutes mock or synthetic files.

MODEL_ROOT="${CYBERFLY_MODEL_DIR:-/opt/cyberfly-dev/models}"
mkdir -p "$MODEL_ROOT"/{gemma4,embeddinggemma2,ppocr,mithi-tiny,supertonic-3}

echo "[1/5] Downloading unsloth/gemma-4-E4B-it-qat-GGUF..."
huggingface-cli download unsloth/gemma-4-E4B-it-qat-GGUF --revision 8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265 \
  --include "gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf" "mmproj-F16.gguf" "config.json" "README.md" \
  --local-dir "${MODEL_ROOT}/gemma4"

echo "[2/5] Downloading unsloth/embeddinggemma-2-GGUF..."
huggingface-cli download unsloth/embeddinggemma-2-GGUF --revision 031f0d4b35536f69ab3509d4893c923264fcf253 \
  --include "embeddinggemma-2-Q8_0.gguf" "mmproj-Q8_0.gguf" "README.md" \
  --local-dir "${MODEL_ROOT}/embeddinggemma2"

echo "[3/5] Downloading qefro/pp-OCRv5-6-ncnn..."
huggingface-cli download qefro/pp-OCRv5-6-ncnn --revision aa770c1e01b22010522bfaebe3f9bc4d239984fc \
  --local-dir "${MODEL_ROOT}/ppocr"

echo "[4/5] Downloading Oomni/mithi-tiny..."
huggingface-cli download Oomni/mithi-tiny --revision b56ed156bbcbd059bc70985542c01c16ed1d06ef \
  --include "onnx/*" "LICENSE" "README.md" "chars.json" "config.json" \
  --local-dir "${MODEL_ROOT}/mithi-tiny"

echo "[5/5] Downloading Supertone/supertonic-3..."
huggingface-cli download Supertone/supertonic-3 --revision 3cadd1ee6394adea1bd021217a0e650ede09a323 \
  --local-dir "${MODEL_ROOT}/supertonic-3"

echo "Recording SHA-256 inventory..."
inventory=$(mktemp "$MODEL_ROOT/.inventory.XXXXXXXX")
trap 'rm -f "$inventory"' EXIT
(
  cd "$MODEL_ROOT"
  find gemma4 embeddinggemma2 ppocr mithi-tiny supertonic-3 -type d -name .cache -prune -o -type f -print0 |
    LC_ALL=C sort -z | xargs -0 -r sha256sum
) > "$inventory"
mv "$inventory" "$MODEL_ROOT/SHA256SUMS.txt"
echo "Saved checksums to ${MODEL_ROOT}/SHA256SUMS.txt"
