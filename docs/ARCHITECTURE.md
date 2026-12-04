# CyberFly Decentralized Compute & AI Inference — Architecture & Protocol

## 1. Preserved Core Infrastructure

CyberFly extends the existing Rust node (`cyberfly-rust-node`) in place without replacing any existing subsystem:

- **Core P2P Transport:** `iroh` (`1.6`) QUIC endpoint, mDNS + mainline DHT + relay discovery (`src/iroh_network.rs`).
- **Content-Addressed Storage:** `iroh-blobs` (`0.105`) `FsStore` + `BlobsProtocol` (`src/ipfs.rs`).
- **Persistent State:** `sled` (`0.34`) embedded KV + TTL + secondary indexes + CRDT `automerge` (`0.6`) sync (`src/storage.rs`, `src/crdt.rs`, `src/sync.rs`).
- **Interfaces:** Axum (`0.8`) + `async-graphql` (`7.0`) HTTP/WS server (`src/graphql.rs`), MQTT bridge (`src/mqtt_bridge.rs`), Kadena registry (`src/kadena.rs`).
- **Resource & Resilience Guards:** `ResourceManager` (`src/resource_manager.rs`), `AppState` (`src/state_manager.rs`), `NetworkResilience` (`src/network_resilience.rs`), Prometheus (`src/metrics.rs`).

## 2. Subsystem Topology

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

## 3. Cargo Feature Matrix

| Feature | Purpose | Default | External Toolchain Needed |
|---|---|---|---|
| `--no-default-features` | Pure P2P storage, CRDT sync, GraphQL, MQTT, P2P scheduler control plane | Yes (base) | None (pure Rust) |
| `inference-onnx` | ONNX Runtime (`ort` 2.0.0-rc.10) for Mithi Tiny & Supertonic 3 | **On in `default`** | Prebuilt ORT binaries via `ort` |
| `inference-llamacpp` | Native `llama.cpp` C ABI FFI (`cyberfly-llama-sys`) for Gemma 4 & EmbeddingGemma 2 | Optional | CMake + C/C++ compiler + bindgen/clang (or system libllama) |
| `inference-ncnn` | Thread-confined `ncnn-rust` (`v0.4.1`) for PP-OCRv5 & PP-OCRv6 | Optional | `NCNN_INSTALL_DIR` + `libclang` |
| `inference-ncnn-vulkan` | Vulkan GPU acceleration in `ncnn-rust` | Optional | Vulkan SDK + NCNN Vulkan SDK |
| `compute-firecracker` | Linux `/dev/kvm` Firecracker MicroVM launcher & cgroups v2 manager | Optional | Linux KVM host + `firecracker`/`jailer` |
| `legacy-mnn-ocr` | Backward-compatible MNN `ocr-rs` engine | Optional | `libclang` |
| `jemalloc` | `tikv-jemallocator` for Linux | Optional | Standard Linux build |

---

## 4. P2P Inference & Scheduling Protocol

- **Backward-Compatible Discovery (`cyberfly-discovery-v2-postcard!!`)**: Preserves the exact `DiscoveryNode` & `NodeCapabilities` wire format shared with `cyberfly-waft` (`cyberfly-waft/crates/cyberfly-node/src/discovery.rs`).
- **Compute & AI Capability Topic (`cyberfly-compute-ads-v1-0000000!`)**: Dedicated `iroh-gossip` topic carrying postcard-encoded `SignedAdvertisement` envelopes (`src/distributed_scheduler.rs`).
- **Signed Capability Advertisements (`NodeAdvertisement`)**: Broadcast every 15s (TTL 45s) bound to `EndpointId::from_bytes(&publisher_pubkey)`, with persistent anti-replay `sequence_no` tracking (`with_state_db`) and `[now - ttl, now + 300s]` timestamp bounds.
- **Atomic Leases (`LeaseAdmissionController`)**: Validates RAM & slot headroom under mutex, issues Ed25519-signed `ExecutionLease` objects, reaps expired leases every 15s, and rolls back failed launches.
- **Candidate Scoring & Failover (`rank_candidates`)**: Matches model ID, family, streaming, multimodal, language, KVM/RAM headroom, and price ceiling; ranks by free slots, queue depth, GPU presence, desktop/server platform, region locality, and price, retrying candidates before committing response bytes.
- **Direct QUIC Streaming (`/cyberfly/compute/1`)**: Multiplexed on `iroh::protocol::Router` alongside `iroh-blobs` and `iroh-gossip`, supporting `GetCapacity`, `ExecuteInference`, `CancelRequest`, `ProvisionVm`, `GetVmStatus`, and `StopVm` over 4-byte length-prefixed frames (`MAX_RPC_FRAME_BYTES = 32 MiB`).

---

## 5. Compute Network — Firecracker & KVM MicroVMs (`src/compute.rs`)

1. **Approved Image Catalog**: Tenants reference pre-registered `kernel_id` / `rootfs_id` entries validated by SHA-256 checksums before provisioning (no raw host filesystem paths accepted).
2. **Per-Tenant Ephemeral Overlay Rootfs**: Base rootfs images remain read-only; each VM operates on `<runtime_dir>/<vm_id>/rootfs.ext4`.
3. **Fail-Closed Jailer & Cgroups v2**: Compute workers enforce `jailer` sandboxing (chroot, unprivileged UID/GID, `memory.max`, `pids.max`, CPU quota).
4. **Network Isolation**: TAP networking (`tap-<vm_id_prefix>`) disables outbound traffic by default (`allow_outbound_network = false`).
5. **Lifecycle Reaper**: Startup `reap_orphan_workspaces()` removes stale sockets; background 15s reaper invokes `enforce_leases()` and updates `cyberfly_compute_vms_active`.
6. **Non-KVM Host Behavior**: Hosts lacking `/dev/kvm` fail cleanly with `HTTP 501 Not Implemented` and roll back acquired leases.
