# CyberFly Phase 2 & Production Readiness Acceptance Report

**Branch:** `feat/decentralized-compute-ai-inference`  
**Verified Baseline:** `35c364d` / `59d28d6` (`cyberfly-rust-node`), `76ed358` (`mobile-node` on `feat/edge-litert-lm-opt-in`)

## 1. Local Verification Matrix (Observed)

| Check / Suite | Scope | Result |
|---|---|---|
| `cargo test --lib --jobs 1` | Unit & module suites (`inference-onnx`) | **PASS** — **62 passed; 0 failed** (`0.41s`) |
| `cargo test --test compute_ai_e2e --jobs 1` | OCR geometry/CTC, Mithi dataset, HTTP `/v1/*`, QUIC RPC, rate limiter | **PASS** — **6 passed; 0 failed** (`0.37s`) |
| `cargo test --test security_regression --jobs 1` | SSRF, image-bomb, Gemma escaping, tenant auth, idempotent metering, anti-replay | **PASS** — **4 passed; 0 failed** (`0.12s`) |
| `cargo check --all-targets --jobs 1` & `examples/batch_writer_usage.rs` | All binaries, tests, and examples | **PASS** (`12,279.36 writes/sec`) |
| TOML syntax validation (`deploy/profiles/*.toml`) | All 7 deployment role configs | **PASS** (`7/7` valid) |
| `mobile-node/rust` (`cargo check --lib`) | Opt-in edge AI policy & wire compatibility | **PASS** (full `cargo test` blocked on 5 pre-existing errors in `src/sync.rs`) |

## 2. Subsystem Acceptance Breakdown

- **Native Runtime Builds:** Windows control-plane & ONNX default profiles compile and pass. Linux native automation (`scripts/qefro-setup.sh`, `scripts/build-linux-native.sh`, `.github/workflows/ci-profiles.yml`) is ready; Qefro native `llama.cpp` + `mtmd` + `NCNN` builds are **BLOCKED** pending explicit Qefro SSH authorization.
- **Real Model Execution:** Eliminated inconsistent `supertonic-2` / `supertonic-3` references, aligned `pp-ocrv5-6-ncnn` and `mithi-tiny` manifests, and added `scripts/download-models.sh` (`unsloth/gemma-4-E4B-it-qat-GGUF`, `unsloth/embeddinggemma-2-GGUF`, `qefro/pp-OCRv5-6-ncnn`, `Oomni/mithi-tiny`, `Supertone/supertonic-3`). Live weight execution is **BLOCKED** pending Qefro SSH authorization.
- **Distributed Inference & Failover:** Verified local signed capability routing, QUIC framing (`/cyberfly/compute/1`), and idempotent metering in `compute_ai_e2e` and `security_regression`; added `scripts/run-3node-acceptance.sh`. Multi-host Linux acceptance is **BLOCKED** pending Qefro SSH authorization.
- **Firecracker MicroVM Compute:** Implemented SHA-256 approved catalog (`kernel_id`, `rootfs_id`), fail-closed `jailer`, remote P2P VM RPCs, `deploy/profiles/firecracker-worker.toml`, and `scripts/setup-firecracker-host.sh`. Live `/dev/kvm` concurrency testing is **BLOCKED** pending Qefro SSH authorization.
- **Mobile Edge (`mobile-node`):** Implemented opt-in `MobileAiPolicy`, `EdgeTelemetrySnapshot`, Android MethodChannel `io.cyberfly.mobile/edge_ai`, and Settings UI controls. Bundling the LiteRT-LM Android AAR and physical device thermal/battery testing remain pending device execution.
