# CyberFly HTTP & P2P API Reference (`src/api_v1.rs`)

All existing endpoints (`/`, `/health`, `/ready`, `/graphql`, `/ws`, `/playground`, `/schema.graphql`, `/blobs/upload`, `/blobs/{hash}`) remain completely unchanged.

When `security.require_auth = true`, pass either `Authorization: Bearer <key>` or `X-API-Key: <key>`, plus optional `X-Tenant-Id: <tenant>`.

## 1. Models & Cluster Discovery
- **`GET /v1/models`**: Returns OpenAI-style `{ "object": "list", "data": [...] }` merging local Sled manifests, loaded runtime backend status, capabilities, and hardware footprints.
- **`GET /v1/nodes`**: Returns validated live peer `NodeAdvertisement`s discovered on `cyberfly-compute-ads-v1-0000000!`.
- **`GET /v1/capacity`**: Returns host `HardwareProfile`, `LeaseAdmissionController` free RAM/slot headroom, loaded `BackendHealth[]`, and active MicroVM count.
- **`GET /v1/usage?tenant_id=...`**: Returns aggregated `UsageAggregateSummary` and Ed25519-signed `UsageRecord[]` receipts from Sled.

## 2. LLM & Multimodal Inference
- **`POST /v1/chat/completions`**:
  - Request: OpenAI-compatible JSON (`model`, `messages[]` supporting text, `image_url`/`image_base64`, `input_audio`/`audio_base64`, `temperature`, `top_p`, `top_k`, `repeat_penalty`, `max_tokens`, `seed`, `stop`, `stream`, `tools[]`, `response_format`).
  - Streaming (`stream: true`): Returns `text/event-stream` (`data: {...}\n\n` deltas ending in `data: [DONE]\n\n`). Disconnecting cancels backend token generation via `CancellationHandle`.
  - Non-streaming: Returns OpenAI chat completion JSON + `cyberfly_receipt_signature`.
- **`POST /v1/requests/{id}/cancel`**: Explicitly triggers cooperative cancellation for an active request ID.

## 3. Embeddings
- **`POST /v1/embeddings`**: Accepts `model`, `input` (string or `string[]`), `mode` (`query` | `document` | `clustering` | `classification` | `semantic_similarity`), optional `dimensions` (MRL truncation + L2 normalization), and `task_prefix`.
- **`POST /v1/embeddings/multimodal`**: Accepts `model`, `inputs[]`, `parts[]` (`ContentPart` media/text).

## 4. Document & Image OCR
- **`POST /v1/ocr`**:
  - Body: `{ "model": "pp-ocrv5-6-ncnn", "data_base64": "...", "mime_type": "image/png" | "application/pdf", "language": "en|ta|hi|ar|...", "profile": "mobile|v6_tiny|v6_small|v6_medium" }`.
  - Response: `{ "id", "model", "language", "pages", "text", "lines": [...], "latency_ms", "cyberfly_receipt_signature" }`.

## 5. Multilingual & Code-Mixed Speech (`POST /v1/audio/speech`)
- Body: `{ "model": "mithi-tiny" | "supertonic-3", "input": "...", "voice": "charvi" | "satvik" | "M1..F5", "language": "auto|ta|hi|en|...", "speed": 1.0, "response_format": "wav|pcm16|pcm_f32", "steps": 5, "seed": 42 }`.
- Response: Binary `audio/wav` or `audio/pcm` body with headers:
  - `x-cyberfly-sample-rate` (`24000` for Mithi Tiny, `44100` for Supertonic 3)
  - `x-cyberfly-duration-ms`
  - `x-cyberfly-request-id`
  - `x-cyberfly-normalized-text`

## 6. Isolated MicroVM Compute (`/v1/compute/instances`)
- **`POST /v1/compute/instances`**: Validates `vcpu_count`, `mem_size_mib`, `lease_duration_secs`, `kernel_path`, `kernel_sha256`, `rootfs_path`, `rootfs_sha256`, `boot_args`, `allow_outbound_network`. Atomically acquires capacity lease before launching Firecracker; releases lease on failure.
- **`GET /v1/compute/instances`**: Lists caller-owned VMs.
- **`GET /v1/compute/instances/{id}`**: Fetches VM state (`Provisioning | Running | Stopping | Stopped | Expired | Failed`).
- **`DELETE /v1/compute/instances/{id}`**: Stops MicroVM cleanly and deletes tenant overlay workspace.
