# Implementation Tracker: Decentralized Compute & AI Inference Runtime

**Branch**: `feat/decentralized-compute-ai-inference`  
**Latest Verified Commit Before Phase 2 Docs**: `35c364d`  
**Status**: Security hardening (`security_regression`), idempotent metering, P2P Firecracker VM RPC, reproducible Linux native build/benchmark scripts, CI profile matrix, 7 deployment role profiles, and mobile edge opt-in policy/UI complete; live Linux Qefro native builds, real model downloads, and `/dev/kvm` acceptance runs remain **BLOCKED** pending explicit Qefro SSH authorization.

## Phase Matrix

| Phase | Scope | Status | Key Modules / Artifacts | Verification |
| :--- | :--- | :--- | :--- | :--- |
| **Phase 0** | Architecture baseline, GraphQL/P2P compatibility contract | **DONE** | `docs/ARCHITECTURE.md`, `src/graphql.rs`, `src/config.rs` | Legacy & GraphQL suites pass |
| **Phase 1** | Hardware probe, model registry (`supertonic-3`, `mithi-tiny`, `pp-ocrv5-6-ncnn`, `LiteRT-LM`), security & metering | **DONE** | `src/security.rs`, `src/metering.rs`, `src/model_registry.rs` | `cargo test --lib` (**62/62**), `security_regression` (**4/4**) |
| **Phase 2A** | Security audit fixes (tenant key binding, SSRF guard, image-bomb bounds, `pdftoppm` sandbox, prompt escaping, `0o600` keys) | **DONE** | `src/security.rs`, `src/inference_runtime/ncnn_ocr.rs`, `src/inference_runtime/llama_backend.rs` | `security_regression` (**4/4**) + `compute_ai_e2e` (**6/6**) |
| **Phase 2B** | Reproducible Linux build, model downloader, KVM setup, 3-node harness, benchmark runner, CI profiles, 7 TOML profiles | **DONE** *(automation)* / **BLOCKED** *(Qefro SSH)* | `scripts/*.sh`, `.github/workflows/ci-profiles.yml`, `deploy/profiles/*.toml`, `deploy/systemd/cyberfly-node@.service` | Scripts syntax-verified; live Qefro execution pending SSH auth |
| **Phase 2C** | Mobile edge opt-in LiteRT-LM policy & Android telemetry channel | **DONE** *(policy & UI)* / **PENDING** *(device AAR)* | `mobile-node/rust/src/inference.rs`, `mobile-node/lib/screens/settings_screen.dart`, `MainActivity.kt` | Rust `inference` unit tests |
| **Phase 2D** | Phase 2 engineering & acceptance reports | **DONE** | `docs/NATIVE_BUILD_REPORT.md` .. `docs/PRODUCTION_READINESS_REPORT.md` | Cross-checked strictly against observed test results |
