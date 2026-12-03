# CyberFly Decentralized Compute & AI Inference — Architecture

## 1. Preserved Core Infrastructure

CyberFly extends the existing Rust node (`cyberfly-rust-node`) in place without replacing any existing subsystem:

- **Core P2P Transport:** `iroh` (`1.6`) QUIC endpoint, mDNS + mainline DHT + relay discovery (`src/iroh_network.rs`).
- **Content-Addressed Storage:** `iroh-blobs` (`0.105`) `FsStore` + `BlobsProtocol` (`src/ipfs.rs`).
- **Persistent State:** `sled` (`0.34`) embedded KV + TTL + secondary indexes + CRDT `automerge` (`0.6`) sync (`src/storage.rs`, `src/crdt.rs`, `src/sync.rs`).
- **Interfaces:** Axum (`0.8`) + `async-graphql` (`7.0`) HTTP/WS server (`src/graphql.rs`), MQTT bridge (`src/mqtt_bridge.rs`), Kadena registry (`src/kadena.rs`).
- **Resource & Resilience Guards:** `ResourceManager` (`src/resource_manager.rs`), `AppState` (`src/state_manager.rs`), `NetworkResilience` (`src/network_resilience.rs`), Prometheus (`src/metrics.rs`).

## 2. Target Subsystem Topology

```
                     ┌──────────────────────────────────────┐
                     │        Axum HTTP / GraphQL / WS      │
                     │  /v1/chat/completions  /v1/embeddings│
                     │  /v1/audio/speech      /v1/ocr       │
                     │  /v1/compute/instances /v1/nodes     │
                     └──────────────────┬───────────────────┘
                                        │
        ┌───────────────────────────────┼───────────────────────────────┐
        ▼                               ▼                               ▼
┌───────────────┐             ┌───────────────────┐           ┌───────────────────┐
│ Security,     │             │ P2P Coordinator   │           │ Usage & Metering  │
│ Auth, Quotas, │             │ & Lease Scheduler │           │ Ledger (Sled)     │
│ Audit Log     │             │ (Iroh + Ed25519)  │           │ Signed Receipts   │
└───────────────┘             └─────────┬─────────┘           └───────────────────┘
                                        │
                 ┌──────────────────────┼──────────────────────┐
                 ▼                                             ▼
   ┌───────────────────────────┐                 ┌───────────────────────────┐
   │ Unified Inference Runtime │                 │ Firecracker Compute Agent │
   │  & Supervised Worker Pool │                 │ (Linux /dev/kvm + Jailer) │
   │ ┌───────────────────────┐ │                 │  • Kernel/Rootfs in Blobs │
   │ │ LlamaCppBackend (FFI) │ │                 │  • Cgroups v2 + TAP NetNS │
   │ │ NcnnOcrBackend (Pool) │ │                 │  • Lease Expiry & Reap    │
   │ │ MithiOnnxBackend(ort) │ │                 └───────────────────────────┘
   │ │ SupertonicBackend(ort)│ │
   │ └───────────────────────┘ │
   └─────────────┬─────────────┘
                 ▼
   ┌───────────────────────────┐
   │ Signed Model Registry     │
   │ (Sled + Iroh Blobs Cache) │
   └───────────────────────────┘
```

## 3. Cargo Feature Matrix (Storage-Only Compatibility Preserved)

| Feature | Purpose | Default | External Toolchain Needed |
|---|---|---|---|
| `--no-default-features` | Pure P2P storage, CRDT sync, GraphQL, MQTT, P2P scheduler control plane | Yes (base) | None (pure Rust) |
| `inference-onnx` | ONNX Runtime (`ort` 2.0.0-rc.10) for Mithi Tiny, Supertonic 3, CV/audio models | **On in `default`** | Prebuilt ORT binaries via `ort` |
| `inference-llamacpp` | Native `llama.cpp` C ABI FFI (`cyberfly-llama-sys`) for Gemma 4 & EmbeddingGemma 2 | Optional | CMake + C/C++ compiler + bindgen/clang (or system libllama) |
| `inference-ncnn` | Thread-confined `ncnn-rust` (`v0.4.1`) for PP-OCRv5 & PP-OCRv6 | Optional | `NCNN_INSTALL_DIR` (NCNN SDK `20261020`) + `libclang` |
| `inference-ncnn-vulkan` | Enables Vulkan GPU acceleration in `ncnn-rust` | Optional | Vulkan SDK + NCNN Vulkan SDK |
| `compute-firecracker` | Enables Linux `/dev/kvm` Firecracker MicroVM launcher & cgroups v2 manager | Optional | Linux KVM host + `firecracker`/`jailer` |
| `legacy-mnn-ocr` | Backward-compatible MNN `ocr-rs` engine | Optional | `libclang` |
| `jemalloc` | `tikv-jemallocator` for Linux | Optional | Standard Linux build |

All backend control-plane abstractions, pure-Rust pre/post-processing pipelines (GGUF metadata inspection, DB/CTC/homography OCR geometry, Indic+EN TTS text normalization, P2P leases, Firecracker specs/APIs, metering) compile and run unit/integration tests under `default` features on both Windows and Linux.
