# CyberFly Decentralized Compute & AI Inference — Implementation Tracker

**Branch:** `feat/decentralized-compute-ai-inference`
**Base Commit:** `61087f9` (`main`)
**Last Updated:** 2026-12-03

## Environment & Toolchain Inventory (Phase 0 Observed)

| Component | Host Status | Notes |
|---|---|---|
| Rust / Cargo | Installed (`rustc` 1.x / toolchain `1.100.0-x86_64-pc-windows-msvc`) | Builds on Windows MSVC; MSVC `cl.exe` (`14.44.35207`) installed |
| `libclang.dll` / LLVM | NOT FOUND on Windows PATH | Baseline `cargo check` panicked inside `ocr-rs v2.4.1` `bindgen` build script; `ocr-rs` moved behind optional `legacy-mnn-ocr` feature |
| `cmake` | NOT FOUND on host PATH | Required when compiling bundled `llama.cpp` (`inference-llamacpp`) or `ncnn` SDK locally |
| `/dev/kvm` & `firecracker` | NOT FOUND on Windows or WSL2 `kiri` | Compute agent builds cross-platform control plane & Linux `/dev/kvm` execution path; KVM execution tests marked `SKIPPED/BLOCKED` on non-KVM hosts |
| Disk Free Space (`C:\`) | ~3.7–5.46 GB free | Full Gemma 4 E4B `UD-Q4_K_XL` weight is `4.22 GB`; large model weights must not exhaust `C:\` |
| Python | Python 3.12 | Available for upstream inspection, reference comparisons & test fixtures |
| Docker Engine | Linux `x86_64` (2 CPUs, ~3.7 GB RAM) | Available for Linux verification builds if needed |

## Upstream Assets Verified (Phase 0)

- **Gemma 4 E4B IT QAT (`unsloth/gemma-4-E4B-it-qat-GGUF`)**:
  - `gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf` (4,215,695,776 bytes)
  - `gemma-4-E4B-it-qat-UD-Q2_K_XL.gguf` (3,219,532,192 bytes)
  - `mmproj-BF16.gguf` (991,552,320 bytes), `mmproj-F16.gguf`, `mmproj-F32.gguf`
  - `mtp-gemma-4-E4B-it.gguf` (59,678,016 bytes)
- **EmbeddingGemma 2 (`unsloth/embeddinggemma-2-GGUF`)**:
  - `embeddinggemma-2-Q8_0.gguf` (309,855,520 bytes) — preferred initial default
  - `embeddinggemma-2-UD-Q4_K_XL.gguf` (175,673,856 bytes), `UD-Q5_K_XL`, `UD-Q6_K_XL`, `F16`, `BF16`
  - `mmproj-Q8_0.gguf` (554,821,120 bytes)
- **llama.cpp (`ggml-org/llama.cpp`)**:
  - Latest release `v1.1.0`, `master` commit `75d911fff3e880fda4d5eadb3bba22bcebbb7293` (2026-12-03)
- **PP-OCRv5 & PP-OCRv6 NCNN (`qefro/pp-OCRv5-6-ncnn`) & `Edwardssss/ncnn.rust` (`v0.4.1`)**:
  - `ncnn-rust` v0.4.1 (`crates/ncnn`, `crates/ncnn-sys`), pinned ncnn SDK `20261020`, `Apache-2.0` model weights
  - `PP_OCRv5_mobile_det.{param,bin}`, `PP_LCNet_x0_25_textline_ori.{param,bin}`
  - Language rec models: `arabic`, `cyrillic`, `devanagari`, `el`, `en`, `eslav`, `korean`, `latin`, `ta`, `te`, `th`
  - Bundled v6: `PP_OCRv6_tiny`, `PP_OCRv6_small`, `PP_OCRv6_medium`, dictionaries `ppocr_keys_*.txt`
  - Patched NCNN blob names: `input` -> `output`, recognition shapes `[1, 3, 48, 320]` / `[1, 3, 48, 640]`, config defaults `max_side_len=768`, `box_thres=0.45`, `bitmap_thres=0.2`, `unclip_ratio=1.4`
- **Mithi Tiny (`Oomni/mithi-tiny` & `Oomni/mithi-tiny-demo`)**:
  - License: `Apache-2.0`, 24 kHz mono, 11 languages (`hi, en, bn, gu, kn, ml, mr, or, pa, ta, te`), voices `satvik`, `charvi`
  - ONNX graphs: `word_encoder.onnx`, `reader.onnx`, `writer_mem.onnx`, `writer_kv.onnx`, `decoder.onnx` + quantized `depth.bin`/`depth.json` + `voices.json` + `mithi.json` + `spiece.model` + `old2new.npy`
- **Supertonic 3 (`Supertone/supertonic-3` & `supertone-inc/supertonic`)**:
  - Weights License: **BigScience Open RAIL-M** (`LICENSE` in `Supertone/supertonic-3` — distinct from MIT/Apache code license!)
  - 31 languages: `en, ko, ja, ar, bg, cs, da, de, el, es, et, fi, fr, hi, hr, hu, id, it, lt, lv, nl, pl, pt, ro, ru, sk, sl, sv, tr, uk, vi` (+ `"na"`)
  - Voices: `F1..F5`, `M1..M5` JSON styles (`style_ttl`, `style_dp`)
  - ONNX graphs: `duration_predictor.onnx`, `text_encoder.onnx`, `vector_estimator.onnx`, `vocoder.onnx`, `tts.json`, `unicode_indexer.json`

## Phase Checklist

| Phase | Scope | Status | Verification |
|---|---|---|---|
| **Phase 0** | Branch, repo audit, upstream inspection, baseline testability & docs | IN PROGRESS | Baseline `cargo check` identified `ocr-rs` `libclang` failure |
| **Phase 1** | Config (`cyberfly.toml` + env), hardware discovery, runtime traits, Sled+Iroh signed model registry, worker supervisor & IPC, metrics | PENDING | — |
| **Phase 2** | `cyberfly-llama-sys` C ABI wrapper, Gemma 4 IT QAT & EmbeddingGemma 2 backend, streaming, templates, KV/batching, pooling/L2 norm | PENDING | — |
| **Phase 3** | `ncnn-rust` thread-confined worker pool + full 14-step PP-OCRv5/v6 pipeline + sandboxed PDF OCR | PENDING | — |
| **Phase 4** | Mithi Tiny (code-mixed Indic+EN normalization + ONNX stages) & Supertonic 3 (ONNX flow+vocoder) + listening eval set | PENDING | — |
| **Phase 5** | Signed P2P capability/resource ads, atomic execution leases, resource-aware scheduler, P2P streaming & failover | PENDING | — |
| **Phase 6** | Firecracker + KVM MicroVM compute manager (Linux agent, Jailer, cgroups v2, network/storage isolation, cleanup) | PENDING | — |
| **Phase 7** | OpenAI-compatible + CyberFly HTTP REST endpoints, auth/quotas/rate limits, idempotent metering ledger & settlement | PENDING | — |
| **Phase 8** | End-to-end/failure/adversarial tests, benchmarks, all 12 architecture/operator/completion docs | PENDING | — |
