# Implementation Tracker: Decentralized Compute & AI Inference Runtime

**Branch**: `feat/decentralized-compute-ai-inference`  
**Status**: Core implementation, E2E integration tests, host micro-benchmarks, and documentation complete; optional native C++ SDKs (`cmake`, `libclang`, `NCNN_INSTALL_DIR`), Linux KVM Firecracker runtime, and model weight downloads remain environment-dependent.

## Phase Matrix

| Phase | Scope | Status | Key Modules / Artifacts | Verification |
| :--- | :--- | :--- | :--- | :--- |
| **Phase 0** | Architecture baseline, GraphQL/P2P compatibility contract, docs skeleton | **DONE** | [`docs/ARCHITECTURE.md`](./ARCHITECTURE.md), [`src/graphql.rs`](../src/graphql.rs), [`src/config.rs`](../src/config.rs) | Existing GraphQL + legacy test suites pass (`48/48`) |
| **Phase 1** | Hardware probe, model registry (including Gemma-4 E2B & EmbeddingGemma LiteRT mobile manifests), security & metering | **DONE** | [`src/hardware.rs`](../src/hardware.rs), [`src/model_registry.rs`](../src/model_registry.rs), [`src/security.rs`](../src/security.rs), [`src/metering.rs`](../src/metering.rs) | Unit tests (`61/61`) + canonical Ed25519 Sled receipt roundtrip verified |
| **Phase 2** | Native `llama.cpp` + `mtmd` FFI sys crate, KV-slot allocator, true UTF-8 token streaming, isolated `--inference-worker` IPC | **DONE** *(code)* / **BLOCKED** *(native build on Windows host)* | [`crates/cyberfly-llama-sys/src/lib.rs`](../crates/cyberfly-llama-sys/src/lib.rs), [`src/inference_runtime/llama_backend.rs`](../src/inference_runtime/llama_backend.rs), [`src/inference_runtime/worker.rs`](../src/inference_runtime/worker.rs), [`src/inference_runtime/mod.rs`](../src/inference_runtime/mod.rs) | Default & `--no-default-features` pass (`61/61`); `--features inference-llamacpp` requires `cmake` + C++ toolchain (`libclang`) |
| **Phase 3** | Native NCNN PP-OCRv5/v6 geometry, DB box extraction, CTC greedy decoder, reading-order pipeline | **DONE** *(code + geometry/CTC)* / **BLOCKED** *(native NCNN C++ on host)* | [`src/inference_runtime/ncnn_ocr.rs`](../src/inference_runtime/ncnn_ocr.rs) | `test_ppocr_geometry_ctc_and_reading_order_pipeline` passes; `--features inference-ncnn` requires `NCNN_INSTALL_DIR` + `libclang` |
| **Phase 4** | Indian/code-mixed TTS normalizer, Mithi ONNX (`24 kHz`) & Supertonic 3 ONNX (`44.1 kHz`) TTS backends, WAV encoder | **IMPLEMENTED / UNIT TESTED** *(live `.onnx` weights absent on host)* | [`src/inference_runtime/tts_normalize.rs`](../src/inference_runtime/tts_normalize.rs), [`src/inference_runtime/mithi_tts.rs`](../src/inference_runtime/mithi_tts.rs), [`src/inference_runtime/supertonic_tts.rs`](../src/inference_runtime/supertonic_tts.rs) | `test_mithi_indic_cod_mixed_evaluation_dataset_coverage` & `cyberfly_bench` pass; header percent-encoding verified |
| **Phase 5** | Firecracker KVM microVM manager, jailer config, vCPU/memory metering & cleanup | **DONE** *(Linux control plane)* / **BLOCKED** *(Windows host)* | [`src/compute.rs`](../src/compute.rs) | Builds cleanly across profiles; execution requires Linux `/dev/kvm`, `firecracker`, and `jailer` |
| **Phase 6** | Distributed P2P scheduler, Ed25519 gossip compute ads, atomic leases, `/cyberfly/compute/1` QUIC RPC + pre-commit stream failover | **DONE** | [`src/distributed_scheduler.rs`](../src/distributed_scheduler.rs), [`src/iroh_network.rs`](../src/iroh_network.rs) | `test_quic_compute_rpc_framing_and_multinode_scheduler_failover` passes; live QUIC stream failover tested |
| **Phase 7** | OpenAI-compatible HTTP `/v1/*` API (`chat/completions`, `embeddings`, `ocr`, `audio/speech`, `compute/jobs`, `models`), SSE streaming, rate limiter, startup auto-loader | **DONE** | [`src/api_v1.rs`](../src/api_v1.rs), [`src/main.rs`](../src/main.rs), [`src/metrics.rs`](../src/metrics.rs) | `test_http_v1_end_to_end_chat_sse_embeddings_ocr_tts_auth_metering`, `test_bootstrap_installed_backends_skips_uninstalled_gracefully`, and `test_rate_limiter_returns_429_via_http` pass |
| **Phase 8** | Verification suites, host micro-benchmarks, operator/deployment docs | **DONE** | [`tests/compute_ai_e2e.rs`](../tests/compute_ai_e2e.rs), [`examples/cyberfly_bench.rs`](../examples/cyberfly_bench.rs), [`docs/`](./) | `compute_ai_e2e` (`6/6`), lib (`61/61` x2 profiles), legacy integration suites (`48/48`), `cyberfly_bench` (`8/8` kernels) |

## Verified Test Summary

| Command | Result |
| :--- | :--- |
| `cargo check --no-default-features --lib --bins --tests --example cyberfly_bench --jobs 1` | **PASS** (exit `0`) |
| `cargo test --no-default-features --lib --jobs 1` | **61 passed; 0 failed; 0 ignored** (`0.44s`) |
| `cargo test --lib --jobs 1` (`inference-onnx`) | **61 passed; 0 failed; 0 ignored** (`0.14s`) |
| `cargo test --test compute_ai_e2e --jobs 1` | **6 passed; 0 failed; 0 ignored** (`0.47s`) |
| `cargo test --test crypto_tests --test crdt_tests --test integration_tests --test ocr_tests --test sync_tests --jobs 1` | **48 passed; 0 failed; 0 ignored** (`8 + 19 + 8 + 1 + 12`) |
| `cargo run --example cyberfly_bench` | **8/8** micro-benchmarks measured on host (`dev` profile) |

## Host / Feature Prerequisites Not Present on Current Workstation

1. **`--features inference-llamacpp`**: Requires `cmake`, `libclang.dll`/LLVM, and native C++ compiler toolchain plus downloaded `.gguf` & multimodal projector weights.
2. **`--features inference-ncnn`**: Requires `NCNN_INSTALL_DIR` and `libclang` plus PP-OCRv5/v6 `.param`/`.bin` weight files.
3. **`--features compute-firecracker`**: Linux-only KVM microVM execution (`/dev/kvm`, `firecracker`, `jailer`).
4. **ONNX TTS Live Audio Synthesis**: `inference-onnx` feature builds on Windows, but actual `.onnx` model weights must be fetched into the local registry before live inference.
