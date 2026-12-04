# Implementation Tracker: Decentralized Compute & AI Inference Runtime

**Branch**: `feat/decentralized-compute-ai-inference`  
**Status**: Security hardening (`security_regression`), idempotent metering, P2P Firecracker VM RPC, Linux build/benchmark scripts, CI profile matrix, 7 deployment role profiles, and mobile edge opt-in policy/UI complete; live Linux Qefro native builds, real model downloads, and `/dev/kvm` acceptance runs remain **BLOCKED** pending explicit Qefro SSH authorization.

## Phase Matrix

| Phase | Scope | Status | Key Docs / Modules | Verification |
| :--- | :--- | :--- | :--- | :--- |
| **Phase 0–1** | Control plane, Iroh P2P, CRDT, model registry (`supertonic-3`, `mithi-tiny`, `pp-ocrv5-6-ncnn`, `LiteRT-LM`) | **DONE** | [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md), [`docs/API_REFERENCE.md`](./API_REFERENCE.md) | `cargo test --lib` (**62/62**) |
| **Phase 2A** | Security audit fixes (tenant auth binding, SSRF/image-bomb/PDF sandbox, prompt escaping, `0o600` keys) | **DONE** | [`docs/SECURITY.md`](./SECURITY.md) | `security_regression` (**4/4**) + `compute_ai_e2e` (**6/6**) |
| **Phase 2B** | Reproducible Linux scripts, CI profile matrix, 7 TOML profiles, systemd unit | **DONE** *(automation)* / **BLOCKED** *(Qefro SSH)* | [`docs/DEPLOYMENT_AND_OPERATIONS.md`](./DEPLOYMENT_AND_OPERATIONS.md), `scripts/*.sh`, `deploy/profiles/*.toml` | 7/7 TOMLs validated; Qefro live run pending SSH |
| **Phase 2C** | Mobile edge opt-in LiteRT-LM policy & settings in `cyberfly-waft` (replacing retired `mobile-node`) | **DONE** *(policy & Waft UI)* / **PENDING** *(device runtime)* | [`docs/PHASE2_ACCEPTANCE_REPORT.md`](./PHASE2_ACCEPTANCE_REPORT.md), [`cyberfly-io/cyberfly-waft`](https://github.com/cyberfly-io/cyberfly-waft) | `cargo test -p cyberfly-node` + `cargo check -p cyberfly-app`; physical device runtime pending |
| **Phase 2D** | Consolidated benchmarks & readiness reports | **DONE** | [`docs/BENCHMARKS.md`](./BENCHMARKS.md), [`docs/PHASE2_ACCEPTANCE_REPORT.md`](./PHASE2_ACCEPTANCE_REPORT.md) | Cross-checked strictly against observed results |

## 2026-12-04 release verification

See [production readiness tracker](PRODUCTION_READINESS_TRACKER.md) for the current evidence and [release decision](FINAL_PRODUCTION_READINESS_REPORT.md) for product-specific gates.
