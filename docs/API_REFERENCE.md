# CyberFly HTTP API & Model Registry Reference

All core endpoints (`/`, `/health`, `/ready`, `/graphql`, `/ws`, `/playground`, `/schema.graphql`, `/blobs/upload`, `/blobs/{hash}`) remain backward compatible.

When `security.require_auth = true`, requests must authenticate via `Authorization: Bearer <tenant>:<secret>` or `X-API-Key: <tenant>:<secret>`. Supply optional `Idempotency-Key` headers for deterministic deduplication across retries.

---

## 1. Discovery & Metering Endpoints

- **`GET /v1/models`**: OpenAI-compatible list combining local Sled manifests, loaded backends, capabilities, and memory estimates.
- **`GET /v1/nodes`**: Verified live `NodeAdvertisement` descriptors discovered via gossip.
- **`GET /v1/capacity`**: Host `HardwareProfile`, `LeaseAdmissionController` headroom, backend health, and active MicroVM slots.
- **`GET /v1/usage`**: Aggregated `UsageAggregateSummary` and Ed25519-signed `UsageRecord` receipts scoped to the caller tenant.

## 2. Inference Endpoints

- **`POST /v1/chat/completions`**: OpenAI-compatible JSON + SSE streaming (`stream: true`) supporting text and vision (`image_url`/`image_base64`) on `gemma-4-e4b-it`, with sampling controls (`temperature`, `top_p`, `top_k`, `repeat_penalty`, `max_tokens` `1..=8192`, `seed`, `stop`, `tools`, `response_format`).
- **`POST /v1/requests/{id}/cancel`**: Cooperative cancellation across local and remote QUIC workers.
- **`POST /v1/embeddings` & `/v1/embeddings/multimodal`**: Dense vectors with query/document task modes and Matryoshka dimensions (`768`, `512`, `256`, `128`).
- **`POST /v1/ocr`**: Accepts `model` (`pp-ocrv5` | `pp-ocrv5-6-ncnn`), `data_base64`, `mime_type` (`image/*` or `application/pdf`), `language`, and `profile` (`v5`, `v6_tiny`, `v6_small`, `v6_medium`, `mobile`).
- **`POST /v1/audio/speech`**: Generates `wav`, `pcm16`, or `pcm_f32` audio on `mithi-tiny` (`24000 Hz`) or `supertonic-3` (`44100 Hz`) returning `x-cyberfly-sample-rate`, `x-cyberfly-duration-ms`, `x-cyberfly-request-id`, and `x-cyberfly-normalized-text`.

## 3. Isolated MicroVM Compute (`/v1/compute/instances`)

- **`POST /v1/compute/instances`**: Requests approved `kernel_id`, `rootfs_id`, optional checksums, `vcpu_count`, `mem_size_mib`, `disk_quota_mib`, `lease_duration_secs`, and `allow_outbound_network`.
- **`GET /v1/compute/instances` / `/{id}`**: List caller-owned MicroVMs or inspect VM state (`Provisioning | Running | Stopping | Stopped | Expired | Failed`).
- **`DELETE /v1/compute/instances/{id}`**: Tear down VM and ephemeral overlay disk.

---

## 4. Built-In Model Registry (`src/model_registry.rs`)

1. **`gemma-4-e4b-it-qat`** (`unsloth/gemma-4-E4B-it-qat-GGUF`, `LlamaCpp` + optional `mmproj-BF16.gguf`) — Gemma Terms of Use.
2. **`embeddinggemma-2`** (`unsloth/embeddinggemma-2-GGUF`, `LlamaCpp`, Matryoshka `128..768`) — Gemma Terms of Use.
3. **`pp-ocrv5-6-ncnn`** (`qefro/pp-OCRv5-6-ncnn`, detection + orientation + `v5`/`v6` recognition across Tamil, Telugu, Hindi, Arabic, English, etc.) — `Apache-2.0`.
4. **`mithi-tiny`** (`Oomni/mithi-tiny`, ONNX Runtime, 11 Indic + English languages, voices `satvik`, `charvi`) — `Apache-2.0`.
5. **`supertonic-3`** (`Supertone/supertonic-3`, 4-stage ONNX Runtime pipeline, voices `M1..F5`, `auto` language routing) — `BigScience Open RAIL-M`.
6. **Mobile Edge (`LiteRT-LM`)**: `gemma-4-e2b-it-litert-lm` and `embeddinggemma-2-text-270m-litert-lm` (`Apache-2.0` / Gemma Terms).

Staging downloads verify exact byte sizes, SHA-256, BLAKE3, and optional Ed25519 manifest signatures inside `.staging/` with atomic promotion, rollback (`previous_good_revision`), and LRU disk quota eviction.
