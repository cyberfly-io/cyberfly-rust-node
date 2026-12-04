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

echo "[3/5] Verify the NCNN SDK matched to ncnn-rust v0.4.1..."
[[ "$(uname -m)" == x86_64 ]] || { echo "This profile requires Linux x86_64" >&2; exit 1; }
sdk=ncnn-rust-sdk-20261020-linux-x64-cpu
archive="$BUILD_DIR/$sdk.tar.gz"
if [[ ! -f "$archive" ]]; then
  download=$(mktemp "$BUILD_DIR/.ncnn.XXXXXXXX")
  trap 'rm -f "$download"' EXIT
  curl --fail --location --retry 3 --output "$download" \
    "https://github.com/Edwardssss/ncnn.rust/releases/download/sdk-20261020/$sdk.tar.gz"
  echo "1c660be983b801ae83a524a6e89f10a21fe144a187828d661e5583b15a1c1728  $download" | sha256sum -c -
  mv "$download" "$archive"
fi
echo "1c660be983b801ae83a524a6e89f10a21fe144a187828d661e5583b15a1c1728  $archive" | sha256sum -c -
NCNN_INSTALL_DIR=$(mktemp -d "$BUILD_DIR/ncnn-sdk.XXXXXXXX")
tar -xzf "$archive" -C "$NCNN_INSTALL_DIR"
export NCNN_INSTALL_DIR
export CYBERFLY_LLAMA_STATIC=1

echo "[4/5] Build full Linux native binary..."
cargo build --locked "${CARGO_FLAGS[@]}" \
  --features "inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf,compute-firecracker,jemalloc"

echo "[5/5] Build complete:"
ls -lh "target/${PROFILE}/cyberfly-rust-node"
echo "NCNN runtime libraries: $NCNN_INSTALL_DIR/lib (retain with the release)"
