# CyberFly Deployment Guide

## 1. Preserving Existing Docker Workflows
Existing Docker builds (`Dockerfile`, `.github/workflows/docker-build-push.yml`) remain valid out of the box with zero mandatory external Python/PyTorch/Paddle runtime dependencies.

## 2. Running a Storage-Only Node (Zero Native C/C++ Toolchains)
```bash
cargo build --release --no-default-features
./target/release/cyberfly-rust-node
```

## 3. Running a Standard Inference Node (ONNX Runtime TTS + Control Plane)
```bash
cargo build --release
./target/release/cyberfly-rust-node
```
Set `ORT_DYLIB_PATH` if using a system-provided `onnxruntime` shared library instead of `download-binaries`.

## 4. Full Production AI + Compute Linux Server
Install system dependencies (`build-essential cmake clang libclang-dev poppler-utils`), build with Firecracker + `llama.cpp` + `ncnn-rust`, ensure `/dev/kvm` permissions, and enable TLS / reverse proxy in front of `API_PORT` (`31003`) with:
```toml
[security]
require_auth = true
api_keys = ["replace-with-strong-random-key"]
audit_log_enabled = true

[compute]
enabled = true
use_jailer = true
```
Expose UDP/QUIC port `31001` for Iroh P2P (`iroh-blobs`, `iroh-gossip`, `/cyberfly/compute/1`) and HTTP/GraphQL port `31003` only through authenticated ingress.
