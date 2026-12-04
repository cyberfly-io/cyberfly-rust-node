# CyberFly Build, Deployment & Node Operations Guide

## 1. Configuration Precedence (`src/config.rs`)

1. Built-in defaults (storage + ONNX runtime baseline)
2. `cyberfly.toml` (`CYBERFLY_CONFIG=/path/to/cyberfly.toml`)
3. Environment overlays (`API_PORT`, `CYBERFLY_NODE_ROLE`, `CYBERFLY_REGION`, `CYBERFLY_REQUIRE_AUTH`, `CYBERFLY_API_KEYS`, `CYBERFLY_RATE_LIMIT_RPM`, `CYBERFLY_COMPUTE_ENABLED`)

See [cyberfly.toml.example](../cyberfly.toml.example) and ready-to-use role profiles under [deploy/profiles/](../deploy/profiles/) (`storage-only.toml`, `gateway-scheduler.toml`, `llm-worker.toml`, `ocr-tts-worker.toml`, `full-ai-worker.toml`, `firecracker-worker.toml`, `hybrid-node.toml`) alongside systemd template [deploy/systemd/cyberfly-node@.service](../deploy/systemd/cyberfly-node@.service).

## 2. Build Profiles & Upstream Pinning

- **Storage-Only Node (Zero C++ Dependencies):**
  ```bash
  cargo build --release --no-default-features
  ```
- **Default Node (Control Plane + ONNX Runtime TTS):**
  ```bash
  cargo build --release
  ```
- **Full Native Linux AI + Firecracker Compute Node:**
  ```bash
  ./scripts/qefro-setup.sh
  ./scripts/build-linux-native.sh --release
  ./scripts/download-models.sh
  ```
  - `crates/cyberfly-llama-sys` pins `llama.cpp` (`75d911fff3e880fda4d5eadb3bba22bcebbb7293`, `llama.h` + `mtmd.h`) with RAII `Arc<LlamaModel>` -> `!Sync` `LlamaContext` drop ordering.
  - `ncnn-rust` builds against `NCNN_INSTALL_DIR` (`20241226` / `20261020`) + `libclang`.
  - When `inference.worker_isolation = true`, `SupervisedWorker` isolates native crashes in subprocesses via 64 MiB stdin/stdout IPC frames.

## 3. Node Roles & Resource Sizing

- `storage`: Iroh P2P Blobs, CRDT sync, GraphQL, MQTT (`--no-default-features` compatible).
- `inference`: Gemma 4 / EmbeddingGemma 2 / PP-OCR / Mithi / Supertonic workers. Reserve RAM via `resources.reserved_system_ram_bytes` plus KV-cache headroom (`gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf` ~4.22 GB + optional `mmproj` ~0.99 GB).
- `compute`: Bare-metal Linux host with `/dev/kvm`, pinned Firecracker/Jailer (`./scripts/setup-firecracker-host.sh`), and SHA-256 image catalog.
- `hybrid`: Combined gateway and worker roles.
- **Mobile & Desktop App (`cyberfly-waft`)**: Replaces the retired Flutter `mobile-node` app with a unified pure-Rust cross-platform client (`cyberfly-io/cyberfly-waft`, Waft 0.18.2 + `iroh 1.6`), selecting LiteRT-LM (`gemma-4-E2B-it-litert-lm` / `embeddinggemma-2-text-270m`) on mobile (Android/iOS) and **Gemma 4 E4B (`gemma-4-e4b-it-qat` / `embeddinggemma-2`)** on desktop targets (`crates/cyberfly-node/src/inference.rs`).

Expose UDP/QUIC port `31001` (`iroh-blobs`, `iroh-gossip`, `/cyberfly/compute/1`) and front HTTP `31003` with TLS + `security.require_auth = true`.
