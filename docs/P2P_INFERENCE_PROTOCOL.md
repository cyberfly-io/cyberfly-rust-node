# CyberFly P2P Inference & Compute Protocol

## Backward-Compatible Discovery Separation
- **Legacy / Mobile Discovery (`cyberfly-discovery-v2-postcard!!`)**: Preserves the exact `DiscoveryNode` & `NodeCapabilities` schema shared verbatim with `mobile-node` (`mobile-node/rust/src/discovery.rs`). No fields were modified.
- **Compute & AI Capability Topic (`cyberfly-compute-ads-v1-0000000!`)**: Dedicated `iroh-gossip` topic carrying postcard-encoded `SignedAdvertisement` envelopes (`src/distributed_scheduler.rs`, wired in `src/iroh_network.rs`).

## Signed Capability Advertisements (`NodeAdvertisement`)
Every node publishes every 15s (TTL 45s):
- Cryptographic binding: `ad.node_id == EndpointId::from_bytes(&publisher_pubkey)?.to_string()` verified under Ed25519 before decoding.
- Replay protection: `DistributedScheduler` tracks strictly increasing `sequence_no` per peer and rejects timestamps outside `[now - ttl, now + 300s]`.
- Resource telemetry: `platform` (`desktop_server` vs `mobile_edge`), `region`, `cpu_cores`, `free_ram_bytes`, `free_vram_bytes`, `gpu_backends`, `free_inference_slots`, `queue_depth`, `kvm_available`, `free_vm_slots`, loaded `models[]`, and `pricing`.

## Atomic Leases (`LeaseAdmissionController`)
- `try_acquire_lease` atomically validates RAM & slot headroom under a mutex, issues an Ed25519-signed `ExecutionLease` with strict TTL, and updates reserved counters.
- `reap_expired` runs every 15s (and before every acquisition) to prevent orphaned capacity locks.
- If downstream VM provisioning or inference setup fails, the HTTP handler immediately calls `release_lease`.

## Candidate Scoring & Pre-Commit Failover (`rank_candidates`)
Filters peers matching model ID, family, streaming, multimodal, language, KVM/RAM headroom, and price ceiling, then ranks candidates by:
- Free inference slots (`+5.0` per slot) and queue penalty (`-8.0` per queued item)
- GPU accelerator presence (`+25.0`), desktop/server class (`+10.0`), region locality (`+15.0`), and price penalty (`-2.0 * price_per_1k_tokens`).
The coordinator attempts candidates in ranked order and fails over before committing results to the client.

## Direct QUIC Streaming Protocol (`/cyberfly/compute/1`)
- Registered on `iroh::protocol::Router` alongside `iroh-blobs` and `iroh-gossip`.
- Framed over bi-directional QUIC streams using 4-byte big-endian length prefix capped at `MAX_RPC_FRAME_BYTES = 32 MiB`.
- Supports `GetCapacity`, `ExecuteInference { request_id, model_id, input, stream }`, and `CancelRequest { request_id }`.
