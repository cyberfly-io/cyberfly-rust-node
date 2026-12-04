# Real Model Acceptance Report

**Branch:** `feat/decentralized-compute-ai-inference`

## 1. Registry & Runtime Asset Alignment (Verified in Code)

Resolved manifest and runtime inconsistencies in `src/model_registry.rs`, `src/inference_runtime/mod.rs`, `src/inference_runtime/supertonic_tts.rs`, and `src/inference_runtime/ncnn_ocr.rs`:
- Added `BackendKind::LiteRtLm` (`license: "gemma"`) and guarded `bootstrap_installed_backends()` so storage-only nodes do not bootstrap AI engines.
- Standardized `"pp-ocrv5-6-ncnn"` registry alias and `"mobile"` OCR profile resolution.
- Eliminated legacy Supertonic 2 references; standardized `Supertone/supertonic-3` asset layout (`onnx/*.onnx`, `voice_styles/*.json`), `"auto"` language handling, and character-safe chunking alongside `Oomni/mithi-tiny`.
- Added automated asset downloader script `scripts/download-models.sh` targeting `unsloth/gemma-4-E4B-it-qat-GGUF`, `unsloth/embeddinggemma-2-GGUF`, `qefro/pp-OCRv5-6-ncnn`, `Oomni/mithi-tiny`, and `Supertone/supertonic-3` with SHA-256 verification.

## 2. Live Model Execution & Weight Verification Status

- Real model weight downloads and native GGUF / NCNN / ONNX inference acceptance runs on Qefro: **BLOCKED** pending explicit Qefro SSH authorization and native Linux build execution. Zero synthetic model outputs were substituted.
