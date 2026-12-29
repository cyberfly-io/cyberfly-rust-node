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

## Deployment preflight

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Candidate target topology: cyberfly.io marketing, docs.cyberfly.io documentation, console.cyberfly.io console, api.cyberfly.io gateway and network.cyberfly.io explorer. Workers, VM sockets, metrics and databases stay private. A resolver check returned addresses for the apex, docs and api. Console and network did not resolve from this workstation. Preserve existing API routing.

Build candidate: `JOBS=2 CYBERFLY_DEV_ROOT=$PWD/build-area bash scripts/build-linux-native.sh --release`. Require an isolated Linux account and an approved artifact inventory. Confirm the effective data path before upgrade: earlier binaries used ./data/iroh even when DATA_DIR or TOML selected another path. Set DATA_DIR to the absolute existing store before the first restart. Verify identity and inventory from a snapshot, keep per-release binaries separate from state.

The template `deploy/systemd/cyberfly-node@.service` targets standard FHS paths (`/usr/local/bin/cyberfly-rust-node`, `/etc/cyberfly/profiles/%i.toml`, `/etc/cyberfly/cyberfly.env`, `/var/lib/cyberfly`). Stage A requires an authorized staging destination, private credentials and measured limits. Stages B–E remain gated. No DNS, firewall, service restart, privileged operation or production command is approved by this report.

## Operations runbook

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Review the service account, effective unit and paths with `systemctl cat cyberfly-node@PROFILE` and `systemctl show cyberfly-node@PROFILE -p User -p MemoryMax -p CPUQuotaPerSecUSec`. Inspect listeners with `ss -lntu`, available storage with `df -h` and retention with `journalctl --disk-usage`.

The `/health` and `/ready` handlers actively probe Iroh endpoint liveness, `BlobStorage::probe()`, persistent scheduler trees, compute host readiness, and runtime backend health (`503 NOT READY` when unready). Before admitting traffic, verify a signed test request, known blob download and database read after restart. Track queue depth, model health, VM count, storage growth, memory pressure and repeated worker exits privately. Dashboard provisioning and alert delivery are unverified.
Import deploy/monitoring/dashboard.json with the private Prometheus datasource selected as default. Load deploy/monitoring/alerts.yml into Prometheus. Use job names cyberfly and cyberfly-host for the node and node_exporter. Verify scrape reachability and notification routing in staging. Current metrics are served on the relay HTTP listener. Bind RELAY_HTTP_BIND privately and verify reverse proxy path restrictions. `cyberfly_runtime_queue_depth` (`QueueDepthGuard`) and `cyberfly_runtime_loaded_models` (`register_backend` / `unload_backend`) Prometheus gauges are instrumented in `src/metrics.rs` and `src/inference_runtime/mod.rs`.

## Rollback and state compatibility

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Record active release, configuration, model revisions, image digests, identity and data paths before staging. Retain the previous binary, assets and proxy configuration. Test rollback in an isolated copy of a consistent snapshot. Confirm the old binary can reopen the post-upgrade schema, find the same identity, read existing blobs and verify signed CRDT and usage records. If schema compatibility fails, retain the live data and reconcile writes before any snapshot restoration.

Keep previous model directories and guest images until their leases drain. Revert website assets as a versioned set and test legacy routes. Plane-specific recovery times and rollback with existing user data remain unmeasured.

## Offline backup and recovery

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Tested scripts/backup-offline.sh and scripts/restore-offline.sh with a fresh GnuPG recipient, temporary private keyring and isolated configuration fixture. The command sequence encrypted the snapshot, decrypted to a fresh directory and ran cmp. Output: `Encrypted offline archive restore: byte comparison passed`.

The source must be a quiesced snapshot. Include identity, Iroh store, Sled, CRDT metadata, model registry, usage ledger, configuration and VM workspaces from the same recovery point. The GPG private key belongs outside the backup. Full service reopen and replay on restored application data, off-host retention, RTO and RPO are unverified.

## Automatic speech model

ONNX-enabled hybrid and inference nodes download Supertonic 3 in the background on first startup when inference, TTS and that model are enabled. Allow approximately 400 MB of disk budget and outbound HTTPS to Hugging Face and its download CDN. Each asset is pinned to a revision, length and SHA-256 digest. The registry persists the verified installation for subsequent starts. Set CYBERFLY_AUTO_MODEL=off to disable automatic provisioning. Nodes requiring publisher signatures skip this unsigned built-in model.

In the dashboard, choose AI Inference, load the catalog, and select supertonic-3 once it reports Loaded. Enter a short sentence, select M1 or F1 and generate speech.

## Automatic chat model

The Docker image includes the CPU llama.cpp backend for AMD64 and ARM64. Eligible inference and hybrid nodes provision Gemma 4 E4B IT QAT after speech, using the pinned 4,215,695,776-byte UD-Q4_K_XL GGUF. Text chat needs only the weights. The download shares the startup provisioning controls and configured disk budget with speech. Select gemma-4-e4b-it-qat under AI Inference once the catalog reports Loaded.

Automatic startup checks CPU parallelism, available RAM after the system reserve, the configured RAM cap, model disk quota, free space, enabled runtimes and the model allowlist. The default system reserve is one quarter of RAM up to 1 GiB. An explicit reserve still takes precedence. Gemma is preferred on a CPU host with four available cores and enough memory for its weights and context. When Gemma is unavailable, an eligible node can provision the separately named SmolLM2 135M Instruct Q4_K_M for English text chat, with a 1,024-token context. Select the loaded model by its own ID in the dashboard. A request naming Gemma is never redirected to SmolLM2.
