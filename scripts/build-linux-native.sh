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

LLAMA_CPP_DIR="${LLAMA_CPP_DIR:-${BUILD_DIR}/llama.cpp}"
JOBS="${JOBS:-2}"
export CARGO_BUILD_JOBS="$JOBS"
export CMAKE_BUILD_PARALLEL_LEVEL="$JOBS"

mkdir -p "$BUILD_DIR"

echo "[1/5] Verify storage-only baseline compatibility..."
cargo check --locked --no-default-features --lib --bins --tests

echo "[2/5] Verify pinned llama.cpp + mtmd FFI compilation..."
llama_commit=75d911fff3e880fda4d5eadb3bba22bcebbb7293
if [[ ! -d "$LLAMA_CPP_DIR" ]]; then
  git init -q "$LLAMA_CPP_DIR"
  git -C "$LLAMA_CPP_DIR" fetch --depth 1 https://github.com/ggml-org/llama.cpp.git "$llama_commit"
  git -C "$LLAMA_CPP_DIR" checkout --detach FETCH_HEAD
fi
[[ "$(git -C "$LLAMA_CPP_DIR" rev-parse HEAD)" == "$llama_commit" ]]
[[ -z "$(git -C "$LLAMA_CPP_DIR" status --porcelain)" ]]
export LLAMA_CPP_DIR

echo "[3/5] Build the NCNN SDK against the target system libc..."
ncnn_revision=7e36d25cb153092ba87a60530455c7376fedf452
ncnn_src="$BUILD_DIR/ncnn-20261020"
if [[ ! -d "$ncnn_src" ]]; then
  git clone --depth 1 --branch 20261020 https://github.com/Tencent/ncnn.git "$ncnn_src"
fi
[[ "$(git -C "$ncnn_src" rev-parse HEAD)" == "$ncnn_revision" ]]
[[ -z "$(git -C "$ncnn_src" status --porcelain)" ]]
NCNN_INSTALL_DIR="$BUILD_DIR/ncnn-install"
cmake -S "$ncnn_src" -B "$BUILD_DIR/ncnn-build" -G Ninja \
  -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$NCNN_INSTALL_DIR" \
  -DNCNN_VERSION=20261020 -DNCNN_SHARED_LIB=ON -DNCNN_VULKAN=OFF \
  -DNCNN_C_API=ON -DNCNN_STDIO=ON -DNCNN_STRING=ON -DNCNN_PIXEL=ON \
  -DNCNN_PIXEL_ROTATE=ON -DNCNN_PIXEL_AFFINE=ON -DNCNN_PIXEL_DRAWING=ON \
  -DNCNN_BATCH=ON -DNCNN_BF16=ON -DNCNN_INT8=ON -DNCNN_VALIDATION=ON \
  -DNCNN_BUILD_TOOLS=OFF -DNCNN_BUILD_EXAMPLES=OFF -DNCNN_BUILD_BENCHMARK=OFF \
  -DNCNN_BUILD_TESTS=OFF -DNCNN_OPENMP=OFF
cmake --build "$BUILD_DIR/ncnn-build" --parallel "$JOBS"
cmake --install "$BUILD_DIR/ncnn-build"
export NCNN_INSTALL_DIR
export CYBERFLY_LLAMA_STATIC=1
export CC=gcc CXX=g++
export CYBERFLY_LLAMA_GNU_OPENMP=1

echo "[4/5] Build full Linux native binary..."
cargo build --locked "${CARGO_FLAGS[@]}" \
  --features "inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf,compute-firecracker,jemalloc"

echo "[5/5] Build complete:"
ls -lh "target/${PROFILE}/cyberfly-rust-node"
echo "NCNN runtime libraries: $NCNN_INSTALL_DIR/lib (retain with the release)"

# Link the exact feature set used by each shipped deployment profile.
if [[ "$PROFILE" == release ]]; then
  for config in deploy/profiles/*.toml; do
    role=$(basename "$config" .toml)
    case "$role" in
      storage-only|gateway-scheduler) features="" ;;
      llm-worker) features=inference-llamacpp ;;
      ocr-tts-worker) features=inference-ncnn,inference-onnx,inference-pdf ;;
      full-ai-worker) features=inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf ;;
      firecracker-worker) features=compute-firecracker ;;
      hybrid-node) features=inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf,compute-firecracker,jemalloc ;;
      *) echo "Unknown deployment profile: $role" >&2; exit 1 ;;
    esac
    flags=(--no-default-features)
    if [[ -n "$features" ]]; then flags+=(--features "$features"); fi
    cargo build --locked --release --bin cyberfly-rust-node "${flags[@]}"
    test -x target/release/cyberfly-rust-node
    echo "Release linked: $role ($features)"
    sha256sum target/release/cyberfly-rust-node
  done
fi
