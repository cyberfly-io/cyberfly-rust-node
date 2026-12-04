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
