# Firecracker MicroVM Acceptance Report

## 1. Control-Plane & Security Hardening (Verified in Code)

Updated `src/compute.rs`, `src/distributed_scheduler.rs`, and `src/api_v1.rs`:
- Replaced raw host filesystem path inputs with approved SHA-256 catalog IDs (`kernel_id`, `rootfs_id`).
- Enforced fail-closed Jailer sandbox validation on compute nodes when `use_jailer = true`.
- Enforced bounded vCPU, MiB RAM, disk quota, lease duration, and explicit outbound network flags (`allow_outbound_network` false by default).
- Added remote VM provisioning RPCs (`ProvisionVm`, `GetVmStatus`, `StopVm`) over `/cyberfly/compute/1`.
- Added role deployment config `deploy/profiles/firecracker-worker.toml` and KVM setup script `scripts/setup-firecracker-host.sh`.

## 2. Live Linux `/dev/kvm` Acceptance (Blocked)

- Actual `/dev/kvm` availability verification, multi-MicroVM concurrency, guest readiness, cgroup/network enforcement, and cleanup on Linux hardware: **BLOCKED** pending explicit Qefro Linux SSH authorization.
