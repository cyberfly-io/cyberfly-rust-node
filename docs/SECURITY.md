# CyberFly Security Model & Phase 2 Hardening Report

**Verified Suite:** `cargo test --test security_regression` (**4 passed; 0 failed** at `35c364d` & `59d28d6`)

## 1. Threat Model & Fail-Closed Architecture

| Threat Surface | Mitigation Implemented | Module |
|---|---|---|
| Tenant impersonation & auth timing attacks | Tenant-bound keys (`<tenant>:<secret>`, `<tenant>=<secret>`, `admin:<secret>`, salted SHA-256 bare keys) verified via `constant_time_eq` | `src/security.rs`, `src/api_v1.rs` |
| Floods & unbounded rate tables | Bounded `TenantRateLimiter` enforcing `max_rpm` and `max_tpm` | `src/security.rs` |
| Credential leakage in logs | Case-insensitive multi-match `redact_secrets()` before tracing/`AuditLogger` persistence | `src/security.rs` |
| SSRF, image-bombs & unsafe PDF parsing | `fetch_remote_media_safely()` (blocks loopback/private/link-local/metadata + redirects), header-first `decode_image_bounded()`, sandboxed `pdftoppm` (`-r 150 -scale-to 2048`, `env_clear()`, Linux `setrlimit`) | `src/inference_runtime/ncnn_ocr.rs` |
| Prompt template delimiter injection | Escapes Gemma control delimiters in untrusted user prompts | `src/inference_runtime/llama_backend.rs` |
| Spoofed ads, replay & duplicate billing | Ed25519-bound `EndpointId`, persistent anti-replay `sequence_no` (`with_state_db`), canonical signed `UsageRecord`, atomic `(tenant_id, request_id)` + payload digest idempotency | `src/distributed_scheduler.rs`, `src/metering.rs` |
| Unverified weights & native crashes | `.staging/` SHA-256/BLAKE3 + Ed25519 manifest checks, RAII FFI wrappers, worker subprocess isolation | `src/model_registry.rs`, `src/inference_runtime/worker.rs` |
| Untrusted compute workload escape | Firecracker + KVM, fail-closed `jailer`, approved image SHA-256 catalog (no raw caller paths), lease rollback on failure | `src/compute.rs` |
| Keypair file exposure | Writes persistent Ed25519 node secret key files with `0o600` permissions on Unix | `src/main.rs` |

## Security audit findings

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

The staging harness previously reused state, advertised broad default listeners, deleted configured paths and used a predictable test credential. The revised harness generates a secret, uses per-run directories and binds HTTP and the requested Iroh IPv4 address to loopback. Additional Iroh discovery and relay behavior still needs network isolation. Firecracker now requires Jailer on the launch path.

Resolved local blockers from prior review:
- All shipped worker and storage profiles (`deploy/profiles/*.toml`) now default to `security.require_auth = true`.
- Legacy shared GraphQL/WebSocket/blob routes enforce `guard_legacy_routes` admin authentication when `require_auth = true` (`tests/security_regression.rs`: `legacy_shared_namespace_requires_admin_when_auth_is_enabled`).
- `/health` and `/ready` in `src/main.rs` actively probe endpoint liveness, `BlobStorage::probe()`, persistent scheduler state, compute host readiness, and loaded inference backend health.
- Remaining operational scope: node-reported usage reconciliation across untrusted WAN peers, OS-level worker isolation verification on Linux servers, and dependency advisory remediation.
Windows default profile: `cargo test --locked --offline --test compute_ai_e2e --test security_regression` passed (6/6 and 5/5). The amended `test_vm_spec_digest_verification_and_quota_enforcement` also passed on the storage profile, verifying rejection before launch when Jailer is disabled.
