# CyberFly Security Model (`src/security.rs`, `src/metering.rs`, `src/compute.rs`, `src/model_registry.rs`)

## 1. Threat Model & Defenses

| Threat Surface | Mitigation Implemented | Module |
|---|---|---|
| Unauthorized API usage & timing side-channels | Constant-time `constant_time_eq` verification over `Authorization: Bearer` / `X-API-Key` | `src/security.rs`, `src/crypto.rs` |
| Tenant request / token floods | Sliding-window per-tenant `TenantRateLimiter` enforcing `max_rpm` and `max_tpm` | `src/security.rs` |
| Sensitive credential leaks in logs | `redact_secrets` strips `Bearer `, `api_key=`, `secret_key=`, `NODE_PRIV_KEY=` before writing to tracing or `AuditLogger` ring buffer | `src/security.rs` |
| Spoofed P2P compute capabilities | Ed25519 signature verification binding `NodeAdvertisement.node_id` strictly to `EndpointId::from_bytes(&publisher_pubkey)` | `src/distributed_scheduler.rs` |
| Gossip replay / timestamp skew | Monotonic `sequence_no` tracking + 5-minute clock-skew window + TTL expiry | `src/distributed_scheduler.rs` |
| Tampered or unverified AI weights | Ed25519 manifest verification + trusted publisher allowlist + SHA-256 & BLAKE3 verification in `.staging/` prior to atomic activation | `src/model_registry.rs` |
| Native C/C++ heap corruption / OOM crash | Subprocess worker isolation (`SupervisedWorker`) + bounded 64 MiB stdio IPC frames + strict FFI RAII teardown order (`LlamaContext` drops before `Arc<LlamaModel>`) | `src/inference_runtime/worker.rs`, `crates/cyberfly-llama-sys` |
| PDF parser RCE / bomb | PDF rendering runs only via isolated headless `pdftoppm` subprocess with per-request temp dir cleanup, timeout cap, and page limit | `src/inference_runtime/ncnn_ocr.rs` |
| Untrusted compute workload escape | Firecracker + KVM hardware virtualization, Jailer chroot + UID/GID drop, cgroups v2 memory/PID/CPU caps, per-VM overlay rootfs, SHA-256 kernel/rootfs check | `src/compute.rs` |
| Duplicate billing on HTTP/P2P retries | `MeteringLedger::record_idempotent` keyed by `request_id` in Sled + Ed25519-signed `UsageRecord` receipts | `src/metering.rs` |

## 2. Fail-Closed Guarantees
- If `security.require_auth = true`, empty `api_keys` rejects every request with `401 Unauthorized`.
- If `inference.trusted_publishers` is populated, unsigned manifests or unknown publisher keys are rejected cleanly.
- If `compute_vm.launch_vm` fails (digest mismatch, quota, or missing `/dev/kvm`), the previously acquired capacity lease is rolled back immediately.
