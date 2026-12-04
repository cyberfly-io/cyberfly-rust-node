# Phase 2 Security Audit & Hardening Report

**Verified Commit:** `35c364d`  
**Regression Suite:** `cargo test --test security_regression` (**4 passed; 0 failed**)

## Remediated Vulnerabilities & Controls Verified

1. **Tenant Authentication & Spoofing Prevention (`src/security.rs`, `src/api_v1.rs`)**:
   - Bound credentials strictly to tenant namespaces (`<tenant>:<secret>`, `<tenant>=<secret>`, `admin:<secret>`), eliminating arbitrary `X-Tenant-Id` spoofing. Bare keys derive salted SHA-256 tenant identifiers.
2. **Bounded Rate Limiting & Secret Redaction (`src/security.rs`)**:
   - Added bounded key tracking in `TenantRateLimiter` and case-insensitive multi-match secret scrubbing in `redact_secrets()`.
3. **SSRF, Image-Bomb & PDF Sandboxing (`src/inference_runtime/ncnn_ocr.rs`)**:
   - Added `fetch_remote_media_safely()` blocking loopback, private IPv4/IPv6, link-local, metadata endpoints, and unsafe redirects.
   - Added header-first dimension checks in `decode_image_bounded()` before allocating pixel buffers.
   - Hardened `pdftoppm` subprocess invocation (`-r 150 -scale-to 2048`, `env_clear()`, and Linux `setrlimit`).
4. **Prompt Injection Defense (`src/inference_runtime/llama_backend.rs`)**:
   - Escaped Gemma control delimiter tokens in untrusted chat payloads prior to template formatting.
5. **Idempotent Metering & Anti-Replay (`src/metering.rs`, `src/distributed_scheduler.rs`)**:
   - Enforced atomic `(tenant_id, request_id)` + payload-digest conflict checks and persistent scheduler sequence persistence via `with_state_db()`.
6. **Compute Sandbox (`src/compute.rs`) & Key Permissions (`src/main.rs`)**:
   - Removed raw path passthrough from VM API requests; enforced approved SHA-256 catalog entries and `0o600` key file permissions on Unix.
