# CyberFly Phase 2 & Production Readiness Acceptance Report

**Branch:** `feat/decentralized-compute-ai-inference`  
**Verified Baseline:** `35c364d` / `144689a` (`cyberfly-rust-node`), `cyberfly-io/cyberfly-waft` (replacing retired `mobile-node`)

## 1. Local Verification Matrix (Observed)

| Check / Suite | Scope | Result |
|---|---|---|
| `cargo test --lib --jobs 2` | Unit & module suites (`inference-onnx`, includes `test_json_value_bincode_roundtrip`) | **PASS** — **63 passed; 0 failed** (1 ignored) |
| `cargo test --test compute_ai_e2e --jobs 1` | OCR geometry/CTC, Mithi dataset, HTTP `/v1/*`, QUIC RPC, rate limiter | **PASS** — **6 passed; 0 failed** (`0.37s`) |
| `cargo test --test security_regression --jobs 2` | SSRF, image-bomb, Gemma escaping, tenant auth, legacy admin guard, idempotent metering, anti-replay | **PASS** — **5 passed; 0 failed** |
| `examples/acceptance_storage` (`seed -> upgrade -> verify`) | Cold-restart Iroh `FsStore` + Sled + CRDT + JSON + stream + sorted set + time series restore | **PASS** (after `JsonValue` `bincode` round-trip fix in `src/storage.rs`) |
| TOML syntax validation (`deploy/profiles/*.toml`) | All 7 deployment role configs | **PASS** (`7/7` valid) |
| `cyberfly-waft` (`cyberfly-node`, `cyberfly-app`) | Opt-in LiteRT-LM edge policy, `AppSettings`, Waft UI settings, wire compatibility | **DONE** *(host Rust build/tests verified; mobile device AAR runtime pending)* |

## 2. Subsystem Acceptance Breakdown

- **Native Runtime Builds:** Windows control-plane & ONNX default profiles compile and pass. Linux native automation (`scripts/qefro-setup.sh`, `scripts/build-linux-native.sh`, `.github/workflows/ci-profiles.yml`) is ready; Qefro native `llama.cpp` + `mtmd` + `NCNN` builds are **BLOCKED** pending explicit Qefro SSH authorization.
- **Real Model Execution:** Eliminated inconsistent `supertonic-2` / `supertonic-3` references, aligned `pp-ocrv5-6-ncnn` and `mithi-tiny` manifests, and added `scripts/download-models.sh` (`unsloth/gemma-4-E4B-it-qat-GGUF`, `unsloth/embeddinggemma-2-GGUF`, `qefro/pp-OCRv5-6-ncnn`, `Oomni/mithi-tiny`, `Supertone/supertonic-3`). Live weight execution is **BLOCKED** pending Qefro SSH authorization.
- **Distributed Inference & Failover:** Verified local signed capability routing, QUIC framing (`/cyberfly/compute/1`), and idempotent metering in `compute_ai_e2e` and `security_regression`; added `scripts/run-3node-acceptance.sh`. Multi-host Linux acceptance is **BLOCKED** pending Qefro SSH authorization.
- **Firecracker MicroVM Compute:** Implemented SHA-256 approved catalog (`kernel_id`, `rootfs_id`), fail-closed `jailer`, remote P2P VM RPCs, `deploy/profiles/firecracker-worker.toml`, and `scripts/setup-firecracker-host.sh`. Live `/dev/kvm` concurrency testing is **BLOCKED** pending Qefro SSH authorization.
- **Client App (`cyberfly-waft` — replaces retired `mobile-node`):** Implemented opt-in `MobileAiPolicy`, `EdgeTelemetrySnapshot`, platform-aware `EdgeModelProfile` (`gemma-4-e4b-it-qat` + `embeddinggemma-2` on desktop; `gemma-4-E2B-it-litert-lm` + `embeddinggemma-2-text-270m` on mobile), fail-closed `evaluate_edge_readiness()`, persisted `AppSettings` (`edge_ai_opt_in`, `edge_ai_require_charging`, `edge_ai_wifi_only`), and Settings UI toggles in `cyberfly-waft` (`crates/cyberfly-node/src/inference.rs`, `crates/cyberfly-app/src/screens/settings.rs`). Bundling native runtime bindings and on-device thermal/battery acceptance remain pending target hardware runs.
