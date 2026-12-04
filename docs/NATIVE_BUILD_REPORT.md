# Phase 2 Native Build Report

**Branch:** `feat/decentralized-compute-ai-inference`  
**Verified Checkpoint:** `35c364d` (Windows x86_64 host + Linux CI/script preparation)

## 1. Windows Host Compilation Verification (Observed)

- `cargo test --lib`: **62 passed; 0 failed** (`inference-onnx` default profile)
- `cargo test --test compute_ai_e2e`: **6 passed; 0 failed** (`0.36s`)
- `cargo test --test security_regression`: **4 passed; 0 failed** (`0.12s`)
- `cargo check --all-targets`: **exit 0** (including `examples/batch_writer_usage.rs`)
- `cargo check --bin cyberfly-rust-node`: **exit 0**

## 2. Linux Native Build Tooling & CI (Prepared)

- Added `scripts/qefro-setup.sh` for isolated `/opt/cyberfly-dev` provisioning under unprivileged user `cyberfly-dev`.
- Added `scripts/build-linux-native.sh` validating storage-only (`--no-default-features`), building pinned NCNN `20241226`, configuring `llama.cpp` + `mtmd`, and compiling `--features "inference-llamacpp,inference-ncnn,inference-onnx,inference-pdf,compute-firecracker,jemalloc"`.
- Added `.github/workflows/ci-profiles.yml` with profile matrix (`storage-only`, `default-onnx`, `firecracker-control`, `native-linux-full`).

## 3. Blocked Environment Scope

- Live Qefro server compilation (`llama.cpp` + `mtmd`, NCNN SDK, Firecracker Linux runtime): **BLOCKED** pending explicit Qefro SSH authorization and access.
