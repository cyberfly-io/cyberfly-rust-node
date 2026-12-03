# CyberFly Model Registry (`src/model_registry.rs`)

## Overview
CyberFly manages model artifacts declaratively with Ed25519-signed manifests persisted in Sled (`runtime_state_sled`) and content-addressed distribution via Iroh Blobs (`BlobsProtocol` / `FsStore`).

## Built-In Catalog (`ModelRegistry::seed_builtin_catalog`)
1. **`gemma-4-e4b-it-qat`** (`unsloth/gemma-4-E4B-it-qat-GGUF`, default `UD-Q4_K_XL`)
   - **Weights**: `gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf` (`4,215,695,776` bytes; configurable to `UD-Q2_K_XL` or other quants)
   - **Optional Projector**: `mmproj-BF16.gguf` (`991,552,320` bytes) gated by compatibility check (`required_architecture: "gemma4"`)
   - **Optional Speculative Draft**: `mtp-gemma-4-E4B-it.gguf` (`59,678,016` bytes) gated by `required_architecture: "gemma4"`
   - **Platform**: `desktop_server` (`LlamaCpp`)
2. **`embeddinggemma-2`** (`unsloth/embeddinggemma-2-GGUF`, default `Q8_0`)
   - **Weights**: `embeddinggemma-2-Q8_0.gguf` (`309,855,520` bytes)
   - **Optional Multimodal**: `mmproj-Q8_0.gguf` (`554,821,120` bytes)
   - **Platform**: `desktop_server` (`LlamaCpp`), configurable Matryoshka dimensions (`768`, `512`, `256`, `128`)
3. **`pp-ocrv5-6-ncnn`** (`qefro/pp-OCRv5-6-ncnn`, `Apache-2.0`)
   - **Detection**: `PP_OCRv5_mobile_det.{param,bin}`
   - **Angle Classification**: `PP_LCNet_x0_25_textline_ori.{param,bin}`
   - **Recognition**: `en`, `ta`, `te`, `devanagari`, `arabic`, `cyrillic`, `el`, `eslav`, `korean`, `latin`, `th`, plus `PP_OCRv6_{tiny,small,medium}` and dictionaries `ppocr_keys_*.txt`
4. **`mithi-tiny`** (`Oomni/mithi-tiny`, `Apache-2.0`)
   - **Graphs & Assets**: `word_encoder.onnx`, `reader.onnx`, `writer_mem.onnx`, `writer_kv.onnx`, `decoder.onnx`, `depth.bin`, `depth.json`, `voices.json`, `mithi.json`, `spiece.model`
   - **Languages**: 11 Indic + English (`hi, en, bn, gu, kn, ml, mr, or, pa, ta, te`), voices `satvik`, `charvi`
5. **`supertonic-3`** (`Supertone/supertonic-3`, `BigScience Open RAIL-M` weights license)
   - **Graphs & Assets**: `duration_predictor.onnx`, `text_encoder.onnx`, `vector_estimator.onnx`, `vocoder.onnx`, `tts.json`, `unicode_indexer.json`, `voice_styles/{F1..F5,M1..M5}.json`
   - **Languages**: 31 verified languages (`en, ko, ja, ar, bg, cs, da, de, el, es, et, fi, fr, hi, hr, hu, id, it, lt, lv, nl, pl, pt, ro, ru, sk, sl, sv, tr, uk, vi`)
6. **Mobile Edge LiteRT-LM Catalog (`target_platform = "mobile"`)**:
   - **`gemma-4-e2b-it-litert-lm`**: `litert-community/gemma-4-E2B-it-litert-lm` (`Apache-2.0`, CPU `.litertlm` / GPU `-gpu.litertlm`)
   - **`embeddinggemma-2-text-270m-litert-lm`**: `litert-community/embeddinggemma-2-text-270m-litert-lm` (`Apache-2.0`, `128d..768d`)

## Security, Staging & Rollback
- **Ed25519 Verification (`ModelRegistry::verify_manifest_signature`)**: Canonicalizes JSON with `signature_hex = None` and checks signer pubkey against `inference.trusted_publishers` when non-empty.
- **Integrity (`verify_file_integrity`)**: Validates exact byte count, SHA-256 hex digest, and BLAKE3 hex digest in staging before activation.
- **Atomic Staging & Rollback**: Stages downloads inside `<models_root>/.staging/<model_id>-<revision>`, validates completeness, promotes atomically while retaining `previous_good_revision` for one-step `rollback(...)`.
- **Quota Enforcement**: Enforces `resources.max_disk_bytes` by evicting oldest LRU unpinned installed models (`touch_usage` tracks access timestamps).
