# Distributed Inference & Control-Plane Acceptance Report

## 1. Local Multi-Node Control Plane Verification (Verified)

- Executed `cargo test --test compute_ai_e2e` (**6 passed; 0 failed**) and `cargo test --test security_regression` (**4 passed; 0 failed**).
- Verified over local test harnesses and persistent Sled state:
  - Signed capability advertisements, peer anti-replay sequence counters (`with_state_db`), and `ExecutionLease::verify`.
  - Atomic idempotent request deduplication (`(tenant_id, request_id)` + payload hash check).
  - Pre-response failover, QUIC framing over `/cyberfly/compute/1` (including `ProvisionVm` / `GetVmStatus` / `StopVm`), and storage-only role isolation.

## 2. 3-Node Native Acceptance & Cross-Host Runs (Prepared / Blocked Live Run)

- Created `scripts/run-3node-acceptance.sh` + deployment configs (`deploy/profiles/gateway-scheduler.toml`, `llm-worker.toml`, `ocr-tts-worker.toml`).
- Multi-process native model inference acceptance on Qefro (`Node A`, `Node B`, `Node C`) and cross-host WAN tests: **BLOCKED** pending explicit Qefro SSH authorization.
