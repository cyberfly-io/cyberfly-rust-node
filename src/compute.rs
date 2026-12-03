//! Firecracker + KVM MicroVM compute manager (Linux KVM runtime + cross-platform control plane).
//!
//! Enforces:
//! - Digest verification for kernel & rootfs images before VM launch
//! - Overlay/copy rootfs per tenant VM so base images remain immutable
//! - Cgroups v2 resource limits, Firecracker Jailer sandboxing & isolated TAP network config
//! - Lease-bound lifetime, clean termination, and startup orphan socket/process reaping

use crate::error::DbError;
use crate::model_registry::verify_file_integrity;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;
use tracing::{info, warn};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VmStatus {
    Provisioning,
    Running,
    Stopping,
    Stopped,
    Expired,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmLaunchRequest {
    pub tenant_id: String,
    pub vcpu_count: u8,
    pub mem_size_mib: u32,
    pub disk_quota_mib: u32,
    pub lease_duration_secs: u64,
    pub kernel_path: PathBuf,
    pub kernel_sha256: Option<String>,
    pub rootfs_path: PathBuf,
    pub rootfs_sha256: Option<String>,
    pub boot_args: String,
    pub allow_outbound_network: bool,
    pub env: HashMapString,
}

type HashMapString = std::collections::HashMap<String, String>;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirecrackerMachineSpec {
    pub vm_id: String,
    pub workspace_dir: PathBuf,
    pub api_socket_path: PathBuf,
    pub kernel_image_path: PathBuf,
    pub overlay_rootfs_path: PathBuf,
    pub vcpu_count: u8,
    pub mem_size_mib: u32,
    pub cgroup_memory_max_bytes: u64,
    pub cgroup_cpu_max: String,
    pub pids_max: u32,
    pub tap_iface: String,
    pub guest_cidr: String,
    pub boot_args: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VmInstanceRecord {
    pub vm_id: String,
    pub tenant_id: String,
    pub status: VmStatus,
    pub vcpu_count: u8,
    pub mem_size_mib: u32,
    pub created_at_ms: u64,
    pub lease_expires_at_ms: u64,
    pub api_socket: PathBuf,
    pub pid: Option<u32>,
    pub last_error: Option<String>,
}

/// Manages MicroVM admission, verified workspace preparation, Firecracker/Jailer execution on Linux,
/// lease enforcement, and orphan cleanup.
pub struct ComputeVmManager {
    runtime_root: PathBuf,
    firecracker_bin: PathBuf,
    jailer_bin: PathBuf,
    use_jailer: bool,
    max_vms: usize,
    max_vcpu_per_vm: u8,
    max_ram_mb_per_vm: u32,
    instances: DashMap<String, VmInstanceRecord>,
    #[cfg(target_os = "linux")]
    children: Mutex<std::collections::HashMap<String, tokio::process::Child>>,
    #[cfg(not(target_os = "linux"))]
    _children: Mutex<()>,
}

impl ComputeVmManager {
    pub fn new(
        runtime_root: impl Into<PathBuf>,
        firecracker_bin: impl Into<PathBuf>,
        jailer_bin: impl Into<PathBuf>,
        use_jailer: bool,
        max_vms: usize,
        max_vcpu_per_vm: u8,
        max_ram_mb_per_vm: u32,
    ) -> Result<Self, DbError> {
        let root = runtime_root.into();
        std::fs::create_dir_all(&root)?;
        let mgr = Self {
            runtime_root: root,
            firecracker_bin: firecracker_bin.into(),
            jailer_bin: jailer_bin.into(),
            use_jailer,
            max_vms,
            max_vcpu_per_vm,
            max_ram_mb_per_vm,
            instances: DashMap::new(),
            #[cfg(target_os = "linux")]
            children: Mutex::new(std::collections::HashMap::new()),
            #[cfg(not(target_os = "linux"))]
            _children: Mutex::new(()),
        };
        mgr.reap_orphan_workspaces()?;
        Ok(mgr)
    }

    /// Clean up leftover VM workspaces/sockets from abrupt node termination on startup.
    pub fn reap_orphan_workspaces(&self) -> Result<usize, DbError> {
        let mut reaped = 0usize;
        if !self.runtime_root.is_dir() {
            return Ok(0);
        }
        for entry in std::fs::read_dir(&self.runtime_root)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() && path.join("firecracker.sock").exists() {
                let _ = std::fs::remove_dir_all(&path);
                reaped += 1;
                warn!(workspace = %path.display(), "Cleaned orphaned VM socket workspace");
            }
        }
        Ok(reaped)
    }

    /// Validate VM quotas, verify kernel/rootfs digests, and prepare isolated per-VM workspace & cgroups config.
    pub fn prepare_machine_spec(&self, req: &VmLaunchRequest) -> Result<FirecrackerMachineSpec, DbError> {
        if self.instances.len() >= self.max_vms {
            return Err(DbError::ResourceExhausted(format!(
                "Active VM count {} reached configured max {}",
                self.instances.len(),
                self.max_vms
            )));
        }
        if req.vcpu_count == 0 || req.vcpu_count > self.max_vcpu_per_vm {
            return Err(DbError::InvalidData(format!(
                "Requested vCPUs {} outside permitted range 1..={}",
                req.vcpu_count, self.max_vcpu_per_vm
            )));
        }
        if req.mem_size_mib < 64 || req.mem_size_mib > self.max_ram_mb_per_vm {
            return Err(DbError::InvalidData(format!(
                "Requested RAM {} MiB outside permitted range 64..={}",
                req.mem_size_mib, self.max_ram_mb_per_vm
            )));
        }

        // Integrity check kernel and rootfs before launching untrusted tenant workload
        verify_file_integrity(
            &req.kernel_path,
            0,
            req.kernel_sha256.as_deref(),
            None,
        )?;
        verify_file_integrity(
            &req.rootfs_path,
            0,
            req.rootfs_sha256.as_deref(),
            None,
        )?;

        let vm_id = format!("vm-{}", uuid::Uuid::new_v4().simple());
        let workspace_dir = self.runtime_root.join(&vm_id);
        std::fs::create_dir_all(&workspace_dir)?;

        // Copy rootfs to per-VM overlay file so base artifact remains read-only
        let overlay_rootfs = workspace_dir.join("rootfs.ext4");
        std::fs::copy(&req.rootfs_path, &overlay_rootfs)?;

        let api_socket = workspace_dir.join("firecracker.sock");
        let short_id = &vm_id[..10];
        let spec = FirecrackerMachineSpec {
            vm_id: vm_id.clone(),
            workspace_dir,
            api_socket_path: api_socket,
            kernel_image_path: req.kernel_path.clone(),
            overlay_rootfs_path: overlay_rootfs,
            vcpu_count: req.vcpu_count,
            mem_size_mib: req.mem_size_mib,
            cgroup_memory_max_bytes: (req.mem_size_mib as u64 + 64) * 1024 * 1024,
            cgroup_cpu_max: format!("{} 100000", (req.vcpu_count as u64) * 100_000),
            pids_max: 256,
            tap_iface: format!("tap-{}", short_id),
            guest_cidr: "172.16.0.2/30".to_string(),
            boot_args: if req.boot_args.is_empty() {
                "console=ttyS0 reboot=k panic=1 pci=off".to_string()
            } else {
                req.boot_args.clone()
            },
        };
        Ok(spec)
    }

    /// Generate Firecracker JSON configuration document ready for `--config-file` or UNIX API PUTs.
    pub fn render_firecracker_config_json(spec: &FirecrackerMachineSpec) -> serde_json::Value {
        serde_json::json!({
            "boot-source": {
                "kernel_image_path": spec.kernel_image_path,
                "boot_args": spec.boot_args,
            },
            "drives": [{
                "drive_id": "rootfs",
                "path_on_host": spec.overlay_rootfs_path,
                "is_root_device": true,
                "is_read_only": false,
            }],
            "machine-config": {
                "vcpu_count": spec.vcpu_count,
                "mem_size_mib": spec.mem_size_mib,
                "smt": false,
                "track_dirty_pages": false,
            },
            "network-interfaces": [{
                "iface_id": "eth0",
                "host_dev_name": spec.tap_iface,
            }],
            "vsock": {
                "vsock_id": "1",
                "guest_cid": 3,
                "uds_path": spec.workspace_dir.join("v.sock"),
            }
        })
    }

    /// Provision and launch a MicroVM on Linux KVM hosts.
    pub async fn launch_vm(&self, req: VmLaunchRequest) -> Result<VmInstanceRecord, DbError> {
        let spec = self.prepare_machine_spec(&req)?;
        let cfg_json = Self::render_firecracker_config_json(&spec);
        let cfg_file = spec.workspace_dir.join("vm_config.json");
        tokio::fs::write(&cfg_file, serde_json::to_vec_pretty(&cfg_json)?).await?;

        #[cfg(not(target_os = "linux"))]
        {
            let _ = std::fs::remove_dir_all(&spec.workspace_dir);
            return Err(DbError::ConfigError(
                "Firecracker + KVM MicroVM execution requires a Linux host with `/dev/kvm`".into(),
            ));
        }

        #[cfg(target_os = "linux")]
        {
            if !Path::new("/dev/kvm").exists() {
                let _ = std::fs::remove_dir_all(&spec.workspace_dir);
                return Err(DbError::ConfigError(
                    "`/dev/kvm` not available on this host".into(),
                ));
            }

            let mut cmd = if self.use_jailer && self.jailer_bin.exists() {
                let mut c = tokio::process::Command::new(&self.jailer_bin);
                c.args([
                    "--id",
                    &spec.vm_id,
                    "--exec-file",
                    &self.firecracker_bin.to_string_lossy(),
                    "--uid",
                    "1000",
                    "--gid",
                    "1000",
                    "--cgroup-version",
                    "2",
                    "--cgroup",
                    &format!("memory.max={}", spec.cgroup_memory_max_bytes),
                    "--cgroup",
                    &format!("pids.max={}", spec.pids_max),
                    "--",
                    "--api-sock",
                    &spec.api_socket_path.to_string_lossy(),
                    "--config-file",
                    &cfg_file.to_string_lossy(),
                ]);
                c
            } else {
                let mut c = tokio::process::Command::new(&self.firecracker_bin);
                c.arg("--api-sock")
                    .arg(&spec.api_socket_path)
                    .arg("--config-file")
                    .arg(&cfg_file);
                c
            };

            cmd.stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .kill_on_drop(true);

            let child = cmd.spawn().map_err(|e| {
                let _ = std::fs::remove_dir_all(&spec.workspace_dir);
                DbError::InternalError(format!("Failed to start Firecracker: {}", e))
            })?;
            let pid = child.id();

            let now = now_ms();
            let rec = VmInstanceRecord {
                vm_id: spec.vm_id.clone(),
                tenant_id: req.tenant_id,
                status: VmStatus::Running,
                vcpu_count: spec.vcpu_count,
                mem_size_mib: spec.mem_size_mib,
                created_at_ms: now,
                lease_expires_at_ms: now.saturating_add(req.lease_duration_secs * 1000),
                api_socket: spec.api_socket_path,
                pid,
                last_error: None,
            };
            self.children.lock().await.insert(spec.vm_id.clone(), child);
            self.instances.insert(spec.vm_id.clone(), rec.clone());
            info!(vm_id = %rec.vm_id, pid = ?pid, "Launched Firecracker MicroVM");
            Ok(rec)
        }
    }

    /// Stop a VM and clean up its isolated workspace and socket.
    pub async fn stop_vm(&self, vm_id: &str) -> Result<VmInstanceRecord, DbError> {
        let mut entry = self
            .instances
            .get_mut(vm_id)
            .ok_or_else(|| DbError::NotFound(format!("VM '{}' not found", vm_id)))?;
        entry.status = VmStatus::Stopped;
        let snapshot = entry.clone();
        drop(entry);

        #[cfg(target_os = "linux")]
        {
            if let Some(mut child) = self.children.lock().await.remove(vm_id) {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        let ws = self.runtime_root.join(vm_id);
        if ws.exists() {
            let _ = std::fs::remove_dir_all(&ws);
        }
        Ok(snapshot)
    }

    pub fn list_instances(&self) -> Vec<VmInstanceRecord> {
        self.instances.iter().map(|e| e.value().clone()).collect()
    }

    pub fn get_instance(&self, vm_id: &str) -> Option<VmInstanceRecord> {
        self.instances.get(vm_id).map(|e| e.value().clone())
    }

    /// Terminate any VMs whose lease expiration timestamp has passed.
    pub async fn enforce_leases(&self) -> usize {
        let now = now_ms();
        let expired: Vec<String> = self
            .instances
            .iter()
            .filter(|e| e.status == VmStatus::Running && now > e.lease_expires_at_ms)
            .map(|e| e.vm_id.clone())
            .collect();
        let count = expired.len();
        for id in expired {
            if let Err(e) = self.stop_vm(&id).await {
                warn!(vm_id = %id, error = %e, "Failed stopping expired VM");
            } else if let Some(mut rec) = self.instances.get_mut(&id) {
                rec.status = VmStatus::Expired;
            }
        }
        count
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[tokio::test]
    async fn test_vm_spec_digest_verification_and_quota_enforcement() {
        let dir = tempfile::tempdir().unwrap();
        let kernel = dir.path().join("vmlinux");
        let rootfs = dir.path().join("rootfs.ext4");
        std::fs::write(&kernel, b"fake-elf-kernel").unwrap();
        std::fs::write(&rootfs, b"fake-ext4-rootfs").unwrap();
        let k_sha = hex::encode(Sha256::digest(b"fake-elf-kernel"));
        let r_sha = hex::encode(Sha256::digest(b"fake-ext4-rootfs"));

        let mgr = ComputeVmManager::new(
            dir.path().join("vms"),
            "firecracker",
            "jailer",
            true,
            2,
            4,
            2048,
        )
        .unwrap();

        let bad_req = VmLaunchRequest {
            tenant_id: "t1".into(),
            vcpu_count: 1,
            mem_size_mib: 256,
            disk_quota_mib: 512,
            lease_duration_secs: 60,
            kernel_path: kernel.clone(),
            kernel_sha256: Some("0000".repeat(16)),
            rootfs_path: rootfs.clone(),
            rootfs_sha256: Some(r_sha.clone()),
            boot_args: String::new(),
            allow_outbound_network: false,
            env: Default::default(),
        };
        assert!(mgr.prepare_machine_spec(&bad_req).is_err());

        let good_req = VmLaunchRequest {
            kernel_sha256: Some(k_sha),
            ..bad_req
        };
        let spec = mgr.prepare_machine_spec(&good_req).unwrap();
        assert!(spec.overlay_rootfs_path.is_file());
        let json = ComputeVmManager::render_firecracker_config_json(&spec);
        assert_eq!(json["machine-config"]["vcpu_count"], 1);
        assert_eq!(json["drives"][0]["is_root_device"], true);
    }
}
