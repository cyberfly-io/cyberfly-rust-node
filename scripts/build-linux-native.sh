#!/usr/bin/env bash
set -euo pipefail

# Reproducible Linux Native Build Script for cyberfly-rust-node
# Usage: ./scripts/build-linux-native.sh [--release]

PROFILE="debug"
CARGO_FLAGS=()
if [[ "${1:-}" == "--release" ]]; then
  PROFILE="release"
  CARGO_FLAGS+=(--release)
fi

DEV_ROOT="${CYBERFLY_DEV_ROOT:-/opt/cyberfly-dev}"
BUILD_DIR="${DEV_ROOT}/build"
NCNN_INSTALL_DIR="${NCNN_INSTALL_DIR:-${BUILD_DIR}/ncnn-install}"
LLAMA_CPP_DIR="${LLAMA_CPP_DIR:-${BUILD_DIR}/llama.cpp}"
JOBS="${JOBS:-$(nproc 2>/dev/null || echo 4)}"

mkdir -p "$BUILD_DIR"

echo "[1/5] Verify storage-only baseline compatibility..."
cargo check --no-default-features --lib --bins --tests

echo "[2/5] Verify pinned llama.cpp + mtmd FFI compilation..."
export LLAMA_BUILD_JOBS="$JOBS"
if [[ -d "$LLAMA_CPP_DIR" ]]; then
  echo "Using existing llama.cpp checkout at $LLAMA_CPP_DIR"
fi

echo "[3/5] Build pinned NCNN SDK into $NCNN_INSTALL_DIR if missing..."
if [[ ! -f "${NCNN_INSTALL_DIR}/lib/libncnn.a" && ! -f "${NCNN_INSTALL_DIR}/lib64/libncnn.a" ]]; then
  NCNN_SRC="${BUILD_DIR}/ncnn"
  if [[ ! -d "$NCNN_SRC" ]]; then
    git clone --depth 1 --branch 20241226 https://github.com/Tencent/ncnn.git "$NCNN_SRC"
  fi
  cmake -S "$NCNN_SRC" -B "${NCNN_SRC}/build" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_INSTALL_PREFIX="$NCNN_INSTALL_DIR" \
    -DNCNN_VULKAN=OFF \
    -DNCNN_BUILD_EXAMPLES=OFF \
    -DNCNN_BUILD_TOOLS=OFF \
    -DNCNN_BUILD_BENCHMARK=OFF
  cmake --build "${NCNN_SRC}/build" -j "$JOBS"
  cmake --install "${NCNN_SRC}/build"
fi
export NCNN_INSTALL_DIR

echo "[4/5] Build full Linux native binary..."
cargo build "${CARGO_FLAGS[@]}" \
  --features "inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf,compute-firecracker,jemalloc"

echo "[5/5] Build complete:"
ls -lh "target/${PROFILE}/cyberfly-rust-node"
