use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::env;
use std::path::Path;

/// TTL tiers for user plans (in seconds)
/// These will be fetched from smart contract in the future
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct TtlTiers {
    pub free: u64,       // 24 hours
    pub basic: u64,      // 7 days
    pub pro: u64,        // 30 days
    pub enterprise: u64, // 365 days (effectively unlimited for most use cases)
}

impl Default for TtlTiers {
    fn default() -> Self {
        Self {
            free: 86_400,           // 24 hours
            basic: 604_800,         // 7 days
            pro: 2_592_000,         // 30 days
            enterprise: 31_536_000, // 365 days
        }
    }
}

impl TtlTiers {
    /// Get TTL for a given plan tier
    pub fn get_ttl_for_plan(&self, _plan: &str) -> u64 {
        self.free
    }

    /// Get the default TTL (free tier)
    pub fn default_ttl(&self) -> u64 {
        self.free
    }
}

/// Operator role in the CyberFly decentralized network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeRole {
    Storage,
    Inference,
    Compute,
    Hybrid,
}

impl Default for NodeRole {
    fn default() -> Self {
        Self::Hybrid
    }
}

/// Node identity and general directory settings (`[node]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NodeSettings {
    pub name: String,
    pub region: String,
    pub role: NodeRole,
    pub data_dir: String,
}

impl Default for NodeSettings {
    fn default() -> Self {
        Self {
            name: "cyberfly-node".to_string(),
            region: "auto".to_string(),
            role: NodeRole::Hybrid,
            data_dir: "./data/iroh".to_string(),
        }
    }
}

/// Host resource budgets (`[resources]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourceSettings {
    pub max_ram_bytes: u64,
    pub max_vram_bytes: u64,
    pub max_disk_bytes: u64,
    pub reserved_system_ram_bytes: u64,
    pub max_concurrent_inference: usize,
    pub max_concurrent_vms: usize,
    pub operation_timeout_secs: u64,
}

impl Default for ResourceSettings {
    fn default() -> Self {
        Self {
            max_ram_bytes: 0, // 0 = auto-detect available host RAM minus reserve
            max_vram_bytes: 0,
            max_disk_bytes: 64 * 1024 * 1024 * 1024, // 64 GiB model & VM cache cap
            reserved_system_ram_bytes: (crate::hardware::detect_ram().0 / 4).min(1024 * 1024 * 1024), // Keep 25% for the system, up to 1 GiB
            max_concurrent_inference: 4,
            max_concurrent_vms: 2,
            operation_timeout_secs: 120,
        }
    }
}

/// Llama.cpp configuration (`[inference.llama]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LlamaSettings {
    pub enabled: bool,
    pub default_chat_model: String,
    pub default_embedding_model: String,
    pub context_length: u32,
    pub n_batch: u32,
    pub threads: u32,
    pub gpu_layers: i32,
    pub enable_mmproj: bool,
    pub enable_speculative: bool,
}

impl Default for LlamaSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_chat_model: "gemma-4-e4b-it-qat".to_string(),
            default_embedding_model: "embeddinggemma-2".to_string(),
            context_length: 8192,
            n_batch: 512,
            threads: 0, // 0 = auto
            gpu_layers: 0,
            enable_mmproj: false,
            enable_speculative: false,
        }
    }
}

/// PP-OCRv5/v6 NCNN configuration (`[inference.ocr]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct OcrSettings {
    pub enabled: bool,
    pub default_profile: String,
    pub default_language: String,
    pub worker_threads: usize,
    pub use_vulkan: bool,
    pub max_side_len: u32,
    pub box_threshold: f32,
    pub bitmap_threshold: f32,
    pub unclip_ratio: f32,
    pub enable_angle_cls: bool,
    pub max_image_bytes: usize,
    pub max_pdf_pages: u32,
}

impl Default for OcrSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            default_profile: "v5".to_string(),
            default_language: "en".to_string(),
            worker_threads: 2,
            use_vulkan: false,
            max_side_len: 768,
            box_threshold: 0.45,
            bitmap_threshold: 0.2,
            unclip_ratio: 1.4,
            enable_angle_cls: true,
            max_image_bytes: 32 * 1024 * 1024,
            max_pdf_pages: 50,
        }
    }
}

/// TTS ONNX configuration (`[inference.tts]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsSettings {
    pub enabled: bool,
    pub mithi_enabled: bool,
    pub supertonic_enabled: bool,
    pub default_mithi_voice: String,
    pub default_supertonic_voice: String,
    pub max_input_chars: usize,
    pub streaming_enabled: bool,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            mithi_enabled: true,
            supertonic_enabled: true,
            default_mithi_voice: "charvi".to_string(),
            default_supertonic_voice: "M1".to_string(),
            max_input_chars: 10_000,
            streaming_enabled: true,
        }
    }
}

/// Unified inference runtime configuration (`[inference]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct InferenceSettings {
    pub enabled: bool,
    pub worker_isolation: bool,
    pub max_worker_restarts: u32,
    pub request_queue_depth: usize,
    pub max_input_bytes: usize,
    pub max_output_bytes: usize,
    pub default_timeout_secs: u64,
    pub allowed_models: Vec<String>,
    pub trusted_publishers: Vec<String>,
    pub llama: LlamaSettings,
    pub ocr: OcrSettings,
    pub tts: TtsSettings,
}

impl Default for InferenceSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            worker_isolation: false,
            max_worker_restarts: 5,
            request_queue_depth: 64,
            max_input_bytes: 16 * 1024 * 1024,
            max_output_bytes: 32 * 1024 * 1024,
            default_timeout_secs: 120,
            allowed_models: vec![
                "gemma-4-e4b-it-qat".to_string(),
                "smollm2-135m-instruct".to_string(),
                "embeddinggemma-2".to_string(),
                "pp-ocrv5".to_string(),
                "pp-ocrv6".to_string(),
                "mithi-tiny".to_string(),
                "supertonic-3".to_string(),
                "gemma-4-e2b-it-litert-lm".to_string(),
                "embeddinggemma-2-text-270m-litert-lm".to_string(),
            ],
            trusted_publishers: Vec::new(),
            llama: LlamaSettings::default(),
            ocr: OcrSettings::default(),
            tts: TtsSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovedVmImageConfig {
    pub id: String,
    pub kind: String,
    pub path: String,
    pub sha256: String,
}

/// Firecracker KVM microVM settings (`[compute]` in `cyberfly.toml`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ComputeSettings {
    pub enabled: bool,
    pub firecracker_bin: String,
    pub jailer_bin: String,
    pub use_jailer: bool,
    pub runtime_dir: String,
    pub default_vcpu: u8,
    pub default_ram_mb: u32,
    pub max_vcpu_per_vm: u8,
    pub max_ram_mb_per_vm: u32,
    pub max_vms: usize,
    pub default_lease_secs: u64,
    pub max_lease_secs: u64,
    pub network_cidr: String,
    pub approved_images: Vec<ApprovedVmImageConfig>,
}

impl Default for ComputeSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            firecracker_bin: "firecracker".to_string(),
            jailer_bin: "jailer".to_string(),
            use_jailer: true,
            runtime_dir: "./data/compute".to_string(),
            default_vcpu: 1,
            default_ram_mb: 512,
            max_vcpu_per_vm: 8,
            max_ram_mb_per_vm: 16_384,
            max_vms: 4,
            default_lease_secs: 3600,
            max_lease_secs: 86_400,
            network_cidr: "172.16.0.0/24".to_string(),
            approved_images: Vec::new(),
        }
    }
}

/// Security, authentication, rate limiting, and audit settings (`[security]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SecuritySettings {
    pub require_auth: bool,
    pub api_keys: Vec<String>,
    pub rate_limit_rpm: u32,
    pub max_tokens_per_minute: u64,
    pub audit_log_enabled: bool,
    pub cors_allowed_origins: Vec<String>,
    pub p2p_allowed_peers: Vec<String>,
    pub require_signed_p2p: bool,
    pub require_signed_models: bool,
}

impl Default for SecuritySettings {
    fn default() -> Self {
        Self {
            require_auth: false,
            api_keys: Vec::new(),
            rate_limit_rpm: 120,
            max_tokens_per_minute: 250_000,
            audit_log_enabled: true,
            cors_allowed_origins: Vec::new(),
            p2p_allowed_peers: Vec::new(),
            require_signed_p2p: true,
            require_signed_models: false,
        }
    }
}

impl SecuritySettings {
    /// Validate fail-closed security invariants for production deployments.
    pub fn validate_production(&self) -> Result<(), String> {
        if !self.require_auth {
            return Err("security.require_auth must be true in production".into());
        }
        if self.api_keys.is_empty() {
            return Err("security.api_keys must define at least one credential in production".into());
        }
        if !self.require_signed_p2p {
            return Err("security.require_signed_p2p must be true in production".into());
        }
        if self.cors_allowed_origins.iter().any(|o| o.trim() == "*") {
            return Err("security.cors_allowed_origins must not contain '*' in production".into());
        }
        Ok(())
    }
}

/// Metering & pricing configuration (`[metering]`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MeteringSettings {
    pub enabled: bool,
    pub currency_unit: String,
    pub price_per_1k_tokens: f64,
    pub price_per_ocr_page: f64,
    pub price_per_tts_1k_chars: f64,
    pub price_per_vcpu_hour: f64,
}

impl Default for MeteringSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            currency_unit: "CFLY-u".to_string(),
            price_per_1k_tokens: 1.0,
            price_per_ocr_page: 0.5,
            price_per_tts_1k_chars: 0.25,
            price_per_vcpu_hour: 10.0,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
struct TomlFileConfig {
    node: NodeSettings,
    resources: ResourceSettings,
    inference: InferenceSettings,
    compute: ComputeSettings,
    security: SecuritySettings,
    metering: MeteringSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub api_host: String,
    pub api_port: u16,
    pub iroh_config: IrohConfig,
    pub mqtt_config: MqttConfig,
    pub relay_config: RelayConfig,
    pub kadena_config: Option<KadenaConfig>,
    pub ttl_tiers: TtlTiers,
    pub node: NodeSettings,
    pub resources: ResourceSettings,
    pub inference: InferenceSettings,
    pub compute: ComputeSettings,
    pub security: SecuritySettings,
    pub metering: MeteringSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IrohConfig {
    pub bootstrap_peers: Vec<String>, // NodeId@ip:port format
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayConfig {
    pub enabled: bool,
    pub http_bind_addr: String,
    pub stun_port: u16,
    pub relay_url: Option<String>, // Full relay URL for clients to use
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttConfig {
    pub enabled: bool,
    pub broker_host: String,
    pub broker_port: u16,
    pub client_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KadenaConfig {
    pub account: String,
    pub secret_key: String,
    pub network_id: String, // "mainnet01" or "testnet04"
    pub chain_id: String,   // "1"
    pub api_host: String,   // API endpoint URL
}

impl KadenaConfig {
    /// Derive the Ed25519 public key from the private key (hex format)
    pub fn public_key(&self) -> Result<String> {
        use ed25519_dalek::SigningKey;

        let secret_bytes = hex::decode(&self.secret_key)
            .map_err(|e| anyhow::anyhow!("Failed to decode secret key: {}", e))?;

        if secret_bytes.len() != 32 {
            return Err(anyhow::anyhow!(
                "Invalid secret key length: expected 32 bytes, got {}",
                secret_bytes.len()
            ));
        }

        let signing_key = SigningKey::from_bytes(&secret_bytes.try_into().unwrap());
        let verifying_key = signing_key.verifying_key();
        Ok(hex::encode(verifying_key.as_bytes()))
    }

    /// Extract the public key from the account (removes "k:" prefix if present)
    pub fn account_pubkey(&self) -> String {
        if self.account.starts_with("k:") {
            self.account[2..].to_string()
        } else {
            self.account.clone()
        }
    }
}

impl Config {
    /// Load configuration from `CYBERFLY_CONFIG` / `./cyberfly.toml` (if present) and overlay env vars.
    pub fn load() -> Result<Self> {
        let toml_path = env::var("CYBERFLY_CONFIG").unwrap_or_else(|_| "cyberfly.toml".to_string());
        Self::load_from_toml_path(Path::new(&toml_path))
    }

    /// Load configuration starting from an explicit optional TOML path plus environment overrides.
    pub fn load_from_toml_path(path: &Path) -> Result<Self> {
        let mut toml_cfg = if path.is_file() {
            let content = std::fs::read_to_string(path)?;
            toml::from_str::<TomlFileConfig>(&content)
                .map_err(|e| anyhow::anyhow!("Invalid TOML config {}: {}", path.display(), e))?
        } else {
            TomlFileConfig::default()
        };

        // Environment variable overlays for new sections
        if let Ok(v) = env::var("NODE_NAME") {
            toml_cfg.node.name = v;
        }
        if let Ok(v) = env::var("NODE_REGION") {
            toml_cfg.node.region = v;
        }
        if let Ok(v) = env::var("DATA_DIR") {
            toml_cfg.node.data_dir = v;
        }
        if let Ok(v) = env::var("CYBERFLY_INFERENCE_ENABLED") {
            if let Ok(b) = v.parse() {
                toml_cfg.inference.enabled = b;
            }
        }
        if let Ok(v) = env::var("CYBERFLY_COMPUTE_ENABLED") {
            if let Ok(b) = v.parse() {
                toml_cfg.compute.enabled = b;
            }
        }
        if let Ok(v) = env::var("CYBERFLY_API_KEYS") {
            let keys: Vec<String> = v
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !keys.is_empty() {
                toml_cfg.security.api_keys = keys;
                toml_cfg.security.require_auth = true;
            }
        }
        if let Ok(v) = env::var("CYBERFLY_REQUIRE_AUTH") {
            if let Ok(b) = v.parse() {
                toml_cfg.security.require_auth = b;
            }
        }
        if let Ok(v) = env::var("CYBERFLY_WORKER_ISOLATION") {
            if let Ok(b) = v.parse() {
                toml_cfg.inference.worker_isolation = b;
            }
        }

        let api_host = env::var("API_HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
        let api_port = env::var("API_PORT")
            .unwrap_or_else(|_| "31003".to_string())
            .parse()
            .unwrap_or(31003);

        let bootstrap_peers = env::var("BOOTSTRAP_PEERS")
            .unwrap_or_else(|_| String::new())
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().to_string())
            .collect();

        let mqtt_enabled = env::var("MQTT_ENABLED")
            .unwrap_or_else(|_| "true".to_string())
            .parse()
            .unwrap_or(true);

        let mqtt_broker_host = env::var("MQTT_HOST")
            .unwrap_or_else(|_| "localhost".to_string())
            .trim_start_matches("mqtt://")
            .trim_start_matches("mqtts://")
            .to_string();

        let mqtt_broker_port = env::var("MQTT_BROKER_PORT")
            .unwrap_or_else(|_| "1883".to_string())
            .parse()
            .unwrap_or(1883);

        let mqtt_client_id =
            env::var("MQTT_CLIENT_ID").unwrap_or_else(|_| "cyberfly-node".to_string());

        let relay_enabled = env::var("RELAY_ENABLED")
            .unwrap_or_else(|_| "true".to_string())
            .parse()
            .unwrap_or(true);

        let relay_http_bind =
            env::var("RELAY_HTTP_BIND").unwrap_or_else(|_| "0.0.0.0:31002".to_string());

        let relay_stun_port = env::var("RELAY_STUN_PORT")
            .unwrap_or_else(|_| "31006".to_string())
            .parse()
            .unwrap_or(31006);

        let relay_url = if relay_enabled {
            let host = env::var("RELAY_PUBLIC_HOST").unwrap_or_else(|_| api_host.clone());
            Some(format!("iroh-relay://{}:{}", host, relay_stun_port))
        } else {
            None
        };

        let kadena_config = if let Ok(account) = env::var("KADENA_ACCOUNT") {
            let network_id =
                env::var("KADENA_NETWORK").unwrap_or_else(|_| "mainnet01".to_string());
            let chain_id = env::var("KADENA_CHAIN_ID").unwrap_or_else(|_| "1".to_string());
            let api_host = env::var("KADENA_API_HOST").unwrap_or_else(|_| {
                format!(
                    "https://chainweb.ecko.finance/chainweb/0.0/{}/chain/{}/pact",
                    network_id, chain_id
                )
            });

            Some(KadenaConfig {
                account,
                secret_key: env::var("NODE_PRIV_KEY")
                    .expect("NODE_PRIV_KEY must be set when KADENA_ACCOUNT is provided"),
                network_id,
                chain_id,
                api_host,
            })
        } else {
            None
        };

        let ttl_free = env::var("TTL_FREE_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(86_400);
        let ttl_basic = env::var("TTL_BASIC_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(604_800);
        let ttl_pro = env::var("TTL_PRO_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(2_592_000);
        let ttl_enterprise = env::var("TTL_ENTERPRISE_SECONDS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(31_536_000);

        Ok(Self {
            api_host,
            api_port,
            iroh_config: IrohConfig { bootstrap_peers },
            mqtt_config: MqttConfig {
                enabled: mqtt_enabled,
                broker_host: mqtt_broker_host,
                broker_port: mqtt_broker_port,
                client_id: mqtt_client_id,
            },
            relay_config: RelayConfig {
                enabled: relay_enabled,
                http_bind_addr: relay_http_bind,
                stun_port: relay_stun_port,
                relay_url,
            },
            kadena_config,
            ttl_tiers: TtlTiers {
                free: ttl_free,
                basic: ttl_basic,
                pro: ttl_pro,
                enterprise: ttl_enterprise,
            },
            node: toml_cfg.node,
            resources: toml_cfg.resources,
            inference: toml_cfg.inference,
            compute: toml_cfg.compute,
            security: toml_cfg.security,
            metering: toml_cfg.metering,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_toml_config_load_and_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_path = dir.path().join("cyberfly.toml");
        std::fs::write(
            &cfg_path,
            r#"
[node]
name = "gpu-worker-01"
region = "in-south"
role = "inference"

[resources]
max_concurrent_inference = 8

[inference.llama]
context_length = 16384
default_chat_model = "gemma-4-e4b-it-qat"

[compute]
enabled = true
max_vms = 6
"#,
        )
        .unwrap();

        let cfg = Config::load_from_toml_path(&cfg_path).unwrap();
        assert_eq!(cfg.node.name, "gpu-worker-01");
        assert_eq!(cfg.node.role, NodeRole::Inference);
        assert_eq!(cfg.resources.max_concurrent_inference, 8);
        assert_eq!(cfg.inference.llama.context_length, 16384);
        assert!(cfg.compute.enabled);
        assert_eq!(cfg.compute.max_vms, 6);
    }
}
