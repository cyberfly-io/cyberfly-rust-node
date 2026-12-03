# CyberFly Node Operator Guide

## Configuration Precedence (`src/config.rs`)
1. Defaults (safe, backward-compatible pure P2P + ONNX runtime)
2. `cyberfly.toml` (override path via `CYBERFLY_CONFIG=/path/to/cyberfly.toml`)
3. Environment variable overlays (`API_PORT`, `CYBERFLY_NODE_ROLE`, `CYBERFLY_REGION`, `CYBERFLY_REQUIRE_AUTH`, `CYBERFLY_API_KEYS`, `CYBERFLY_RATE_LIMIT_RPM`, `CYBERFLY_COMPUTE_ENABLED`, etc.)

See `cyberfly.toml.example` at repository root for a full documented configuration template.

## Node Roles (`[node].role`)
- `storage`: P2P storage, CRDT sync, blobs, GraphQL, MQTT only
- `inference`: Serves Gemma 4 / EmbeddingGemma 2 / PP-OCR / Mithi / Supertonic over QUIC & HTTP
- `compute`: Serves Firecracker KVM MicroVMs on Linux
- `hybrid`: Combined storage + AI + compute (default)

## Storage & Resource Planning
Do **NOT** size Gemma 4 inference RAM strictly by active MoE/per-layer parameter count:
- `gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf` disk footprint is `~4.22 GB` (plus `0.99 GB` if `mmproj-BF16.gguf` is enabled).
- Reserve sufficient system RAM/VRAM (`resources.reserved_system_ram_bytes`, default `1 GiB`) plus KV-cache headroom computed by `hardware::estimate_llm_memory_bytes`.

## Mobile Node Compatibility (`mobile-node`)
Mobile nodes running Flutter/Rust (`mobile-node/rust`) share the exact `cyberfly-discovery-v2-postcard!!` wire format and should configure lightweight mobile LiteRT-LM models (`gemma-4-e2b-it-litert-lm` and `embeddinggemma-2-text-270m-litert-lm`).

## License Compliance
- Preserve distinct upstream license attribution:
  - `gemma-4-E4B-it-qat-GGUF` & `embeddinggemma-2-GGUF`: Gemma Terms of Use
  - `pp-OCRv5-6-ncnn`, `mithi-tiny`, LiteRT-LM mobile weights: `Apache-2.0`
  - `Supertone/supertonic-3`: **BigScience Open RAIL-M** weights license (distinct from `supertone-inc/supertonic` MIT reference code)
