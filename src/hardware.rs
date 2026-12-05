//! Cross-platform hardware capability discovery and model memory estimation.
//!
//! Discovers CPU cores, ISA features, system RAM, disk availability, GPU adapters
//! (CUDA / Vulkan), and Linux KVM / Firecracker compute readiness.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::{Command, Stdio};

/// GPU compute backend kind detected on the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GpuBackend {
    Cuda,
    Vulkan,
    Metal,
    Rocm,
    Unknown,
}

/// Discovered GPU device descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuDeviceInfo {
    pub index: u32,
    pub name: String,
    pub backend: GpuBackend,
    pub vram_total_bytes: u64,
    pub vram_free_bytes: u64,
    pub driver_version: Option<String>,
}

/// CPU architecture and instruction-set extension profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CpuProfile {
    pub arch: String,
    pub logical_cores: u32,
    pub features: Vec<String>,
}

/// Virtualization / Firecracker microVM capability status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualizationProfile {
    pub kvm_available: bool,
    pub firecracker_path: Option<String>,
    pub jailer_path: Option<String>,
    pub cgroups_v2: bool,
}

/// Complete host hardware snapshot used for scheduler capability advertisements and admission checks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareProfile {
    pub os: String,
    pub cpu: CpuProfile,
    pub total_ram_bytes: u64,
    pub available_ram_bytes: u64,
    pub disk_total_bytes: u64,
    pub disk_free_bytes: u64,
    pub gpus: Vec<GpuDeviceInfo>,
    pub virtualization: VirtualizationProfile,
}

impl HardwareProfile {
    /// Discover local hardware capabilities rooted at `data_dir` for disk accounting.
    pub fn discover(data_dir: &Path) -> Self {
        let cpu = detect_cpu();
        let (total_ram_bytes, available_ram_bytes) = detect_ram();
        let (disk_total_bytes, disk_free_bytes) = detect_disk(data_dir);
        let gpus = detect_gpus();
        let virtualization = detect_virtualization();

        Self {
            os: std::env::consts::OS.to_string(),
            cpu,
            total_ram_bytes,
            available_ram_bytes,
            disk_total_bytes,
            disk_free_bytes,
            gpus,
            virtualization,
        }
    }

    /// Total aggregate VRAM across detected GPUs.
    pub fn total_vram_bytes(&self) -> u64 {
        self.gpus.iter().map(|g| g.vram_total_bytes).sum()
    }

    /// Free aggregate VRAM across detected GPUs.
    pub fn free_vram_bytes(&self) -> u64 {
        self.gpus.iter().map(|g| g.vram_free_bytes).sum()
    }

    /// Whether any GPU supporting `backend` is present.
    pub fn supports_gpu_backend(&self, backend: GpuBackend) -> bool {
        self.gpus.iter().any(|g| g.backend == backend)
    }
}

/// Estimate total runtime memory bytes required for a GGUF / quantized LLM.
///
/// Accounts for full resident model weights (never just active MoE/per-layer parameters),
/// optional multimodal projector, KV cache (`2 * n_layers * n_kv_heads * head_dim * ctx * batch * elem_bytes`),
/// and workspace/activation overhead margin.
pub fn estimate_llm_memory_bytes(
    weights_file_bytes: u64,
    mmproj_bytes: u64,
    n_layers: u32,
    n_kv_heads: u32,
    head_dim: u32,
    context_length: u32,
    concurrent_slots: u32,
    kv_bytes_per_elem: u64,
) -> u64 {
    let kv_per_slot = 2u64
        .saturating_mul(n_layers as u64)
        .saturating_mul(n_kv_heads as u64)
        .saturating_mul(head_dim as u64)
        .saturating_mul(context_length as u64)
        .saturating_mul(kv_bytes_per_elem.max(1));
    let total_kv = kv_per_slot.saturating_mul(concurrent_slots.max(1) as u64);
    let base = weights_file_bytes
        .saturating_add(mmproj_bytes)
        .saturating_add(total_kv);
    // Add 15% runtime compute buffer & scratch overhead + minimum 256 MiB workspace floor
    base.saturating_add((base / 7).max(256 * 1024 * 1024))
}

fn detect_cpu() -> CpuProfile {
    let logical_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1);

    let mut features = Vec::new();
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if std::arch::is_x86_feature_detected!("avx") {
            features.push("avx".to_string());
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            features.push("avx2".to_string());
        }
        if std::arch::is_x86_feature_detected!("fma") {
            features.push("fma".to_string());
        }
        if std::arch::is_x86_feature_detected!("avx512f") {
            features.push("avx512f".to_string());
        }
        if std::arch::is_x86_feature_detected!("f16c") {
            features.push("f16c".to_string());
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        features.push("neon".to_string());
    }

    CpuProfile {
        arch: std::env::consts::ARCH.to_string(),
        logical_cores,
        features,
    }
}

pub(crate) fn detect_ram() -> (u64, u64) {
    #[cfg(target_os = "linux")]
    {
        if let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") {
            let mut total_kb = 0u64;
            let mut avail_kb = 0u64;
            for line in meminfo.lines() {
                if let Some(rest) = line.strip_prefix("MemTotal:") {
                    total_kb = parse_meminfo_kb(rest);
                } else if let Some(rest) = line.strip_prefix("MemAvailable:") {
                    avail_kb = parse_meminfo_kb(rest);
                }
            }
            if total_kb > 0 {
                let mut available = avail_kb.saturating_mul(1024);
                for (limit_path, used_path) in [
                    ("/sys/fs/cgroup/memory.max", "/sys/fs/cgroup/memory.current"),
                    ("/sys/fs/cgroup/memory/memory.limit_in_bytes", "/sys/fs/cgroup/memory/memory.usage_in_bytes"),
                ] {
                    let read = |path| std::fs::read_to_string(path).ok()?.trim().parse::<u64>().ok();
                    if let (Some(limit), Some(used)) = (read(limit_path), read(used_path)) {
                        available = available.min(limit.saturating_sub(used));
                    }
                }
                return (total_kb.saturating_mul(1024), available);
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status as *mut MemoryStatusEx) };
        if ok != 0 && status.ull_total_phys > 0 {
            return (status.ull_total_phys, status.ull_avail_phys);
        }
    }

    (8 * 1024 * 1024 * 1024, 4 * 1024 * 1024 * 1024)
}

#[cfg(target_os = "linux")]
fn parse_meminfo_kb(s: &str) -> u64 {
    s.split_whitespace()
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

fn detect_disk(path: &Path) -> (u64, u64) {
    let target = if path.exists() {
        path
    } else {
        path.parent().filter(|p| p.exists()).unwrap_or_else(|| Path::new("."))
    };

    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(target.as_os_str().as_bytes()) {
            let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) };
            if rc == 0 {
                let frsize = stat.f_frsize as u64;
                return (
                    (stat.f_blocks as u64).saturating_mul(frsize),
                    (stat.f_bavail as u64).saturating_mul(frsize),
                );
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                lp_directory_name: *const u16,
                lp_free_bytes_available_to_caller: *mut u64,
                lp_total_number_of_bytes: *mut u64,
                lp_total_number_of_free_bytes: *mut u64,
            ) -> i32;
        }
        let wide: Vec<u16> = target
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let (mut avail, mut total, mut _free) = (0u64, 0u64, 0u64);
        let ok = unsafe {
            GetDiskFreeSpaceExW(wide.as_ptr(), &mut avail, &mut total, &mut _free)
        };
        if ok != 0 {
            return (total, avail);
        }
    }

    (0, 0)
}

fn detect_gpus() -> Vec<GpuDeviceInfo> {
    let mut gpus = detect_nvidia_gpus();
    if gpus.is_empty() {
        gpus.extend(detect_vulkan_gpus());
    }
    gpus
}

fn detect_nvidia_gpus() -> Vec<GpuDeviceInfo> {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total,memory.free,driver_version",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();

    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    stdout
        .lines()
        .filter_map(|line| {
            let cols: Vec<&str> = line.split(',').map(|s| s.trim()).collect();
            if cols.len() < 4 {
                return None;
            }
            let index = cols[0].parse::<u32>().ok()?;
            let name = cols[1].to_string();
            let total_mib = cols[2].parse::<u64>().unwrap_or(0);
            let free_mib = cols[3].parse::<u64>().unwrap_or(0);
            let driver_version = cols.get(4).map(|s| (*s).to_string()).filter(|s| !s.is_empty());
            Some(GpuDeviceInfo {
                index,
                name,
                backend: GpuBackend::Cuda,
                vram_total_bytes: total_mib.saturating_mul(1024 * 1024),
                vram_free_bytes: free_mib.saturating_mul(1024 * 1024),
                driver_version,
            })
        })
        .collect()
}

fn detect_vulkan_gpus() -> Vec<GpuDeviceInfo> {
    let output = Command::new("vulkaninfo")
        .arg("--summary")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();

    let Ok(out) = output else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("deviceName") {
            let clean = name.trim_start_matches([' ', '=', '\t']).trim();
            if !clean.is_empty() && !clean.to_ascii_lowercase().contains("llvmpipe") {
                devices.push(GpuDeviceInfo {
                    index: devices.len() as u32,
                    name: clean.to_string(),
                    backend: GpuBackend::Vulkan,
                    vram_total_bytes: 0,
                    vram_free_bytes: 0,
                    driver_version: None,
                });
            }
        }
    }
    devices
}

fn detect_virtualization() -> VirtualizationProfile {
    #[cfg(target_os = "linux")]
    {
        let kvm_available = Path::new("/dev/kvm").exists()
            && std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open("/dev/kvm")
                .is_ok();
        let cgroups_v2 = Path::new("/sys/fs/cgroup/cgroup.controllers").exists();
        VirtualizationProfile {
            kvm_available,
            firecracker_path: find_binary_on_path("firecracker"),
            jailer_path: find_binary_on_path("jailer"),
            cgroups_v2,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        VirtualizationProfile {
            kvm_available: false,
            firecracker_path: None,
            jailer_path: None,
            cgroups_v2: false,
        }
    }
}

#[cfg(target_os = "linux")]
fn find_binary_on_path(bin: &str) -> Option<String> {
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hardware_discover_smoke() {
        let profile = HardwareProfile::discover(Path::new("."));
        assert!(profile.cpu.logical_cores >= 1);
        assert!(!profile.cpu.arch.is_empty());
        assert!(profile.total_ram_bytes > 0);
    }

    #[test]
    fn test_estimate_llm_memory_accounts_for_full_weights_and_kv() {
        // 4.2 GB weights + 0.99 GB mmproj + KV cache
        let weights = 4_215_695_776u64;
        let mmproj = 991_552_320u64;
        let total = estimate_llm_memory_bytes(weights, mmproj, 34, 4, 256, 8192, 2, 2);
        assert!(total > weights + mmproj);
    }
}
