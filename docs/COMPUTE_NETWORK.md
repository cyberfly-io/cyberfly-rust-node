# CyberFly Compute Network — Firecracker & KVM MicroVMs (`src/compute.rs`)

## Security & Isolation Architecture
Customer workloads execute in hardware-virtualized Firecracker microVMs on Linux KVM hosts (`ComputeVmManager`).

1. **Image Digest Verification**: Both `kernel_path` (`vmlinux`) and `rootfs_path` (`rootfs.ext4`) undergo SHA-256 verification before any VM workspace is provisioned. Mismatched or missing digests fail admission immediately with `401/400` and release the acquired capacity lease.
2. **Per-Tenant Ephemeral Overlay Rootfs**: Base rootfs images are never modified in place; each VM receives a dedicated copy/overlay inside `<runtime_dir>/<vm_id>/rootfs.ext4`.
3. **Jailer & Cgroups v2 Enforcement**:
   - Invokes `jailer` (when `compute.use_jailer = true`) to chroot, drop privileges (`uid=1000`, `gid=1000`), and attach cgroups v2 limits (`memory.max`, `pids.max=256`, CPU quota).
   - Writes deterministic `firecracker_config.json` setting `vcpu_count`, `mem_size_mib`, read-write per-VM drive, and explicit boot args.
4. **Network Isolation**: Outbound TAP networking (`tap-<vm_id_prefix>`) defaults to strict isolation (`allow_outbound_network = false`), keeping guest traffic isolated from host loopback/internal admin endpoints.
5. **Quota & Lease Lifecycle**:
   - Enforces `max_vms`, `max_vcpu_per_vm`, `max_ram_mb_per_vm`, and lease TTL caps.
   - Startup `reap_orphan_workspaces()` purges stale socket directories from prior ungraceful exits.
   - Background 15s reaper calls `ComputeVmManager::enforce_leases()` and updates `cyberfly_compute_vms_active` Prometheus gauge.

## Cross-Platform Control Plane Behavior
On non-Linux hosts or Linux hosts lacking `/dev/kvm` (verified on Windows and non-nested WSL2), `ComputeVmManager`:
- Executes full quota validation, SHA-256 verification, overlay preparation, and cgroups/Firecracker machine spec generation cleanly;
- Refuses VM spawn cleanly with `DbError::ConfigError("`/dev/kvm` not available on this host")` (HTTP `501 Not Implemented`) and rolls back the lease without leaking RAM or slots.
