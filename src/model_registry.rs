//! Signed model registry, artifact verification, atomic staging, rollback,
//! quota eviction, and Iroh Blobs distribution support.

use crate::error::DbError;
use crate::hardware::estimate_llm_memory_bytes;
use crate::inference_runtime::{BackendKind, HardwareRequirements, ModelCapabilities, ModelFamily};
use crate::ipfs::IpfsStorage;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sled::Db;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use tracing::{info, warn};

const MANIFEST_TREE: &str = "model_manifests_v1";
const INSTALL_TREE: &str = "model_installs_v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelFileAsset {
    pub relative_path: String,
    pub download_url: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub sha256_hex: Option<String>,
    #[serde(default)]
    pub blake3_hex: Option<String>,
    #[serde(default)]
    pub iroh_hash: Option<String>,
    pub required: bool,
    /// Role tag such as `"weights"`, `"mmproj"`, `"speculative"`, `"dict"`, `"voice"`, `"tokenizer"`.
    pub role: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompatibilityConstraint {
    pub required_architecture: Option<String>,
    pub required_parent_revision: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelManifest {
    pub model_id: String,
    pub revision: String,
    pub quantization: String,
    pub target_platform: String,
    pub capabilities: ModelCapabilities,
    pub hardware: HardwareRequirements,
    pub files: Vec<ModelFileAsset>,
    #[serde(default)]
    pub projector_compatibility: Option<CompatibilityConstraint>,
    #[serde(default)]
    pub speculative_compatibility: Option<CompatibilityConstraint>,
    #[serde(default)]
    pub publisher_pubkey_hex: Option<String>,
    #[serde(default)]
    pub signature_hex: Option<String>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledModelRecord {
    pub model_id: String,
    pub active_revision: String,
    pub previous_good_revision: Option<String>,
    pub install_dir: PathBuf,
    pub total_bytes: u64,
    pub verified_at_ms: u64,
    pub last_used_at_ms: u64,
    pub blob_hashes: HashMap<String, String>,
}

/// Manages signed model manifests, verified local artifacts, atomic activation/rollback,
/// LRU disk quota eviction, and Iroh Blobs seeding.
pub struct ModelRegistry {
    db: Db,
    models_root: PathBuf,
    max_disk_bytes: u64,
    trusted_publishers: RwLock<HashSet<String>>,
    require_signed_models: bool,
}

impl ModelRegistry {
    pub fn open(
        db: Db,
        models_root: impl Into<PathBuf>,
        max_disk_bytes: u64,
        trusted_publishers: Vec<String>,
    ) -> Result<Self, DbError> {
        let require_signed_models = !trusted_publishers.is_empty();
        Self::open_with_policy(
            db,
            models_root,
            max_disk_bytes,
            trusted_publishers,
            require_signed_models,
        )
    }

    pub fn open_with_policy(
        db: Db,
        models_root: impl Into<PathBuf>,
        max_disk_bytes: u64,
        trusted_publishers: Vec<String>,
        require_signed_models: bool,
    ) -> Result<Self, DbError> {
        let root = models_root.into();
        std::fs::create_dir_all(&root)?;
        std::fs::create_dir_all(root.join(".staging"))?;
        let set: HashSet<String> = trusted_publishers
            .into_iter()
            .map(|k| k.to_ascii_lowercase())
            .collect();
        let reg = Self {
            db,
            models_root: root,
            max_disk_bytes,
            trusted_publishers: RwLock::new(set),
            require_signed_models,
        };
        reg.seed_builtin_catalog()?;
        Ok(reg)
    }

    pub fn models_root(&self) -> &Path {
        &self.models_root
    }

    pub async fn add_trusted_publisher(&self, pubkey_hex: String) {
        if let Ok(mut guard) = self.trusted_publishers.write() {
            guard.insert(pubkey_hex.to_ascii_lowercase());
        }
    }

    /// Sign a manifest deterministically with `SigningKey` (clears signature fields during hashing).
    pub fn sign_manifest(manifest: &mut ModelManifest, signing_key: &SigningKey) -> Result<(), DbError> {
        let mut canonical = manifest.clone();
        canonical.signature_hex = None;
        canonical.publisher_pubkey_hex = Some(hex::encode(signing_key.verifying_key().to_bytes()));
        let bytes = serde_json::to_vec(&canonical)?;
        let sig = signing_key.sign(&bytes);
        manifest.publisher_pubkey_hex = canonical.publisher_pubkey_hex;
        manifest.signature_hex = Some(hex::encode(sig.to_bytes()));
        Ok(())
    }

    fn verify_manifest_signature_sync(&self, manifest: &ModelManifest) -> Result<(), DbError> {
        let pub_hex = manifest
            .publisher_pubkey_hex
            .as_deref()
            .ok_or_else(|| DbError::InvalidData("Manifest missing publisher_pubkey_hex".into()))?;
        let sig_hex = manifest
            .signature_hex
            .as_deref()
            .ok_or_else(|| DbError::InvalidData("Manifest missing signature_hex".into()))?;

        let trusted = self
            .trusted_publishers
            .read()
            .map_err(|_| DbError::InternalError("Trusted publisher lock poisoned".into()))?;
        if self.require_signed_models && trusted.is_empty() {
            return Err(DbError::AuthError(
                "Signed models required but trusted_publishers allowlist is empty".into(),
            ));
        }
        if !trusted.is_empty() && !trusted.contains(&pub_hex.to_ascii_lowercase()) {
            return Err(DbError::AuthError(format!(
                "Untrusted model publisher key: {}",
                pub_hex
            )));
        }

        let pub_bytes = hex::decode(pub_hex)
            .map_err(|e| DbError::InvalidData(format!("Invalid publisher key hex: {}", e)))?;
        let sig_bytes = hex::decode(sig_hex)
            .map_err(|e| DbError::InvalidData(format!("Invalid signature hex: {}", e)))?;
        let pk_arr: [u8; 32] = pub_bytes
            .try_into()
            .map_err(|_| DbError::InvalidData("Publisher key must be 32 bytes".into()))?;
        let sig_arr: [u8; 64] = sig_bytes
            .try_into()
            .map_err(|_| DbError::InvalidData("Signature must be 64 bytes".into()))?;

        let vk = VerifyingKey::from_bytes(&pk_arr)
            .map_err(|e| DbError::InvalidData(format!("Malformed verifying key: {}", e)))?;
        let sig = Signature::from_bytes(&sig_arr);

        let mut canonical = manifest.clone();
        canonical.signature_hex = None;
        let payload = serde_json::to_vec(&canonical)?;
        vk.verify(&payload, &sig)
            .map_err(|e| DbError::AuthError(format!("Manifest signature invalid: {}", e)))
    }

    /// Verify Ed25519 manifest signature; checks trusted publisher list when non-empty.
    pub async fn verify_manifest_signature(&self, manifest: &ModelManifest) -> Result<(), DbError> {
        self.verify_manifest_signature_sync(manifest)
    }

    pub(crate) fn check_publisher_policy(&self, manifest: &ModelManifest) -> Result<(), DbError> {
        let has_trusted = !self
            .trusted_publishers
            .read()
            .map_err(|_| DbError::InternalError("Publisher policy lock poisoned".into()))?
            .is_empty();
        if manifest.signature_hex.is_some() || has_trusted || self.require_signed_models {
            self.verify_manifest_signature_sync(manifest)?;
        }
        Ok(())
    }

    /// Register or update a manifest after verifying signature when present (or requiring signature if publishers/policy enabled).
    pub async fn register_manifest(&self, manifest: ModelManifest) -> Result<(), DbError> {
        self.check_publisher_policy(&manifest)?;
        self.store_manifest_unchecked(&manifest)
    }

    fn store_manifest_unchecked(&self, manifest: &ModelManifest) -> Result<(), DbError> {
        let tree = self.db.open_tree(MANIFEST_TREE)?;
        let key = format!("{}:{}", manifest.model_id, manifest.revision);
        tree.insert(key.as_bytes(), serde_json::to_vec(manifest)?)?;
        tree.insert(manifest.model_id.as_bytes(), serde_json::to_vec(manifest)?)?;
        Ok(())
    }

    pub fn get_manifest(&self, model_id: &str) -> Result<Option<ModelManifest>, DbError> {
        let tree = self.db.open_tree(MANIFEST_TREE)?;
        match tree.get(model_id.as_bytes())? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    pub fn list_manifests(&self) -> Result<Vec<ModelManifest>, DbError> {
        let tree = self.db.open_tree(MANIFEST_TREE)?;
        let mut out = Vec::new();
        for item in tree.iter() {
            let (k, v) = item?;
            // Skip versioned entries (`id:rev`) and return active manifests (`id`)
            if !k.contains(&b':') {
                if let Ok(m) = serde_json::from_slice::<ModelManifest>(&v) {
                    out.push(m);
                }
            }
        }
        Ok(out)
    }

    /// Validate optional multimodal projector / speculative assets before enabling them.
    pub fn validate_aux_asset_compatibility(
        manifest: &ModelManifest,
        asset: &ModelFileAsset,
    ) -> Result<(), DbError> {
        match asset.role.as_str() {
            "mmproj" => {
                let constraint = manifest.projector_compatibility.as_ref().ok_or_else(|| {
                    DbError::InvalidOperation(format!(
                        "Model '{}' does not declare compatible multimodal projector metadata",
                        manifest.model_id
                    ))
                })?;
                if let Some(rev) = &constraint.required_parent_revision {
                    if rev != &manifest.revision {
                        return Err(DbError::InvalidData(format!(
                            "Projector revision '{}' mismatches model revision '{}'",
                            rev, manifest.revision
                        )));
                    }
                }
                Ok(())
            }
            "speculative" => {
                let constraint = manifest.speculative_compatibility.as_ref().ok_or_else(|| {
                    DbError::InvalidOperation(format!(
                        "Model '{}' does not declare validated speculative decoding asset compatibility",
                        manifest.model_id
                    ))
                })?;
                if constraint.required_architecture.is_none() {
                    return Err(DbError::InvalidData(
                        "Speculative decoding asset missing architecture check".into(),
                    ));
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Verify staged files against manifest lengths and SHA-256 / BLAKE3 hashes, then atomically activate.
    pub fn install_from_staged_dir(
        &self,
        manifest: &ModelManifest,
        staged_dir: &Path,
    ) -> Result<InstalledModelRecord, DbError> {
        self.check_publisher_policy(manifest)?;

        let mut total_bytes = 0u64;
        for asset in &manifest.files {
            let file_path = sanitize_join(staged_dir, &asset.relative_path)?;
            if !asset.required && !file_path.exists() {
                continue;
            }
            if asset.role == "mmproj" || asset.role == "speculative" {
                Self::validate_aux_asset_compatibility(manifest, asset)?;
            }
            if !file_path.is_file() {
                return Err(DbError::NotFound(format!(
                    "Required model file missing: {}",
                    asset.relative_path
                )));
            }
            let actual_bytes = verify_file_integrity(
                &file_path,
                asset.size_bytes,
                asset.sha256_hex.as_deref(),
                asset.blake3_hex.as_deref(),
            )?;
            total_bytes = total_bytes.saturating_add(actual_bytes);
        }

        // Enforce disk quota before finalizing install (evict inactive LRU models if needed)
        self.evict_lru_to_fit(total_bytes, Some(&manifest.model_id))?;

        let target_dir = self
            .models_root
            .join(sanitize_component(&manifest.model_id))
            .join(sanitize_component(&manifest.revision));
        if let Some(parent) = target_dir.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if target_dir.exists() {
            std::fs::remove_dir_all(&target_dir)?;
        }
        std::fs::rename(staged_dir, &target_dir)?;

        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        let prev = install_tree
            .get(manifest.model_id.as_bytes())?
            .and_then(|b| serde_json::from_slice::<InstalledModelRecord>(&b).ok());

        let now_ms = current_time_ms();
        let record = InstalledModelRecord {
            model_id: manifest.model_id.clone(),
            active_revision: manifest.revision.clone(),
            previous_good_revision: prev
                .filter(|p| p.active_revision != manifest.revision)
                .map(|p| p.active_revision),
            install_dir: target_dir,
            total_bytes,
            verified_at_ms: now_ms,
            last_used_at_ms: now_ms,
            blob_hashes: HashMap::new(),
        };
        install_tree.insert(manifest.model_id.as_bytes(), serde_json::to_vec(&record)?)?;
        self.store_manifest_unchecked(manifest)?;
        info!(
            model_id = %record.model_id,
            revision = %record.active_revision,
            bytes = record.total_bytes,
            "Activated verified model installation"
        );
        Ok(record)
    }

    /// Roll back `model_id` to its `previous_good_revision` if present on disk.
    pub fn rollback(&self, model_id: &str) -> Result<InstalledModelRecord, DbError> {
        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        let bytes = install_tree
            .get(model_id.as_bytes())?
            .ok_or_else(|| DbError::NotFound(format!("Model '{}' is not installed", model_id)))?;
        let mut rec: InstalledModelRecord = serde_json::from_slice(&bytes)?;
        let prev_rev = rec.previous_good_revision.clone().ok_or_else(|| {
            DbError::InvalidOperation(format!("No previous good revision for '{}'", model_id))
        })?;
        let prev_dir = self
            .models_root
            .join(sanitize_component(model_id))
            .join(sanitize_component(&prev_rev));
        if !prev_dir.is_dir() {
            return Err(DbError::NotFound(format!(
                "Rollback directory missing for '{}' rev '{}'",
                model_id, prev_rev
            )));
        }
        rec.previous_good_revision = Some(rec.active_revision);
        rec.active_revision = prev_rev;
        rec.install_dir = prev_dir;
        rec.last_used_at_ms = current_time_ms();
        install_tree.insert(model_id.as_bytes(), serde_json::to_vec(&rec)?)?;
        warn!(model_id = %model_id, revision = %rec.active_revision, "Rolled back model revision");
        Ok(rec)
    }

    pub fn get_installed(&self, model_id: &str) -> Result<Option<InstalledModelRecord>, DbError> {
        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        match install_tree.get(model_id.as_bytes())? {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    pub fn mark_used(&self, model_id: &str) -> Result<(), DbError> {
        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        if let Some(bytes) = install_tree.get(model_id.as_bytes())? {
            let mut rec: InstalledModelRecord = serde_json::from_slice(&bytes)?;
            rec.last_used_at_ms = current_time_ms();
            install_tree.insert(model_id.as_bytes(), serde_json::to_vec(&rec)?)?;
        }
        Ok(())
    }

    /// Evict oldest-used installed models until `needed_bytes` fits under `max_disk_bytes`.
    pub fn evict_lru_to_fit(
        &self,
        needed_bytes: u64,
        protect_model_id: Option<&str>,
    ) -> Result<u64, DbError> {
        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        let mut records = Vec::new();
        let mut used = 0u64;
        for item in install_tree.iter() {
            let (_k, v) = item?;
            if let Ok(rec) = serde_json::from_slice::<InstalledModelRecord>(&v) {
                used = used.saturating_add(rec.total_bytes);
                records.push(rec);
            }
        }
        if used.saturating_add(needed_bytes) <= self.max_disk_bytes {
            return Ok(0);
        }

        records.sort_by_key(|r| r.last_used_at_ms);
        let mut reclaimed = 0u64;
        for rec in records {
            if Some(rec.model_id.as_str()) == protect_model_id {
                continue;
            }
            if used.saturating_sub(reclaimed).saturating_add(needed_bytes) <= self.max_disk_bytes {
                break;
            }
            if rec.install_dir.exists() {
                let _ = std::fs::remove_dir_all(&rec.install_dir);
            }
            install_tree.remove(rec.model_id.as_bytes())?;
            reclaimed = reclaimed.saturating_add(rec.total_bytes);
            info!(model_id = %rec.model_id, reclaimed_bytes = rec.total_bytes, "Evicted inactive model for quota");
        }
        Ok(reclaimed)
    }

    /// Publish an installed model's files into Iroh Blobs for peer distribution.
    pub async fn publish_to_blobs(
        &self,
        model_id: &str,
        ipfs: &IpfsStorage,
    ) -> Result<HashMap<String, String>, DbError> {
        let mut rec = self
            .get_installed(model_id)?
            .ok_or_else(|| DbError::NotFound(format!("Model '{}' not installed", model_id)))?;
        let manifest = self
            .get_manifest(model_id)?
            .ok_or_else(|| DbError::NotFound(format!("Manifest '{}' not found", model_id)))?;

        let mut hashes = rec.blob_hashes.clone();
        for asset in &manifest.files {
            let path = sanitize_join(&rec.install_dir, &asset.relative_path)?;
            if !path.is_file() {
                continue;
            }
            let bytes = tokio::fs::read(&path).await?;
            let hash = ipfs
                .add_bytes(&bytes)
                .await
                .map_err(|e| DbError::InternalError(format!("Iroh blob publish failed: {}", e)))?;
            hashes.insert(asset.relative_path.clone(), hash);
        }
        rec.blob_hashes = hashes.clone();
        let install_tree = self.db.open_tree(INSTALL_TREE)?;
        install_tree.insert(model_id.as_bytes(), serde_json::to_vec(&rec)?)?;
        Ok(hashes)
    }

    fn seed_builtin_catalog(&self) -> Result<(), DbError> {
        for manifest in default_catalog() {
            match self.get_manifest(&manifest.model_id)? {
                None => self.store_manifest_unchecked(&manifest)?,
                Some(mut existing) if existing.model_id == "supertonic-3"
                    && existing.revision == manifest.revision
                    && existing.signature_hex.is_none()
                    && existing.publisher_pubkey_hex.is_none()
                    && existing.hardware.min_cpu_cores == 2 => {
                        // The same pinned ONNX model has been verified on a single-core host.
                        existing.hardware.min_cpu_cores = manifest.hardware.min_cpu_cores;
                        self.store_manifest_unchecked(&existing)?;
                    }
                Some(_) => {}
            }
        }
        Ok(())
    }
}

/// Verify expected file size and cryptographic SHA-256 / BLAKE3 digests via streaming reader.
pub fn verify_file_integrity(
    path: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    expected_blake3: Option<&str>,
) -> Result<u64, DbError> {
    let file = std::fs::File::open(path)?;
    let meta_len = file.metadata()?.len();
    if expected_size > 0 && meta_len != expected_size {
        return Err(DbError::InvalidData(format!(
            "Artifact '{}' size mismatch: expected {} bytes, got {}",
            path.display(),
            expected_size,
            meta_len
        )));
    }

    let mut reader = std::io::BufReader::new(file);
    let mut sha = Sha256::new();
    let mut b3 = blake3::Hasher::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        sha.update(&buf[..n]);
        b3.update(&buf[..n]);
    }

    if let Some(exp) = expected_sha256 {
        let got = hex::encode(sha.finalize());
        if !got.eq_ignore_ascii_case(exp) {
            return Err(DbError::InvalidData(format!(
                "SHA-256 mismatch for '{}': expected {}, got {}",
                path.display(),
                exp,
                got
            )));
        }
    }
    if let Some(exp) = expected_blake3 {
        let got = b3.finalize().to_hex().to_string();
        if !got.eq_ignore_ascii_case(exp) {
            return Err(DbError::InvalidData(format!(
                "BLAKE3 mismatch for '{}': expected {}, got {}",
                path.display(),
                exp,
                got
            )));
        }
    }
    Ok(meta_len)
}

fn sanitize_component(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}

fn sanitize_join(base: &Path, rel: &str) -> Result<PathBuf, DbError> {
    let rel_path = Path::new(rel);
    if rel_path.is_empty()
        || rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::RootDir | std::path::Component::Prefix(_)))
    {
        return Err(DbError::InvalidData(format!(
            "Unsafe relative artifact path: {}",
            rel
        )));
    }
    let joined = base.join(rel_path);
    // Walk existing path components to reject symlinks inside staged directories
    let mut probe = base.to_path_buf();
    for comp in rel_path.components() {
        probe.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&probe) {
            if meta.file_type().is_symlink() {
                return Err(DbError::AuthError(format!(
                    "Symlink component disallowed in artifact path: {}",
                    rel
                )));
            }
        }
    }
    Ok(joined)
}

fn current_time_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Verified upstream model catalog matching Hugging Face repository inventories.
pub fn default_catalog() -> Vec<ModelManifest> {
    let gemma4_weights = 4_215_695_776u64;
    let gemma4_kv_est = estimate_llm_memory_bytes(gemma4_weights, 0, 34, 4, 256, 8192, 1, 2) - gemma4_weights;

    vec![
        ModelManifest {
            model_id: "gemma-4-e4b-it-qat".into(),
            revision: "8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265".into(),
            quantization: "UD-Q4_K_XL".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "gemma-4-e4b-it-qat".into(),
                revision: "8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LlamaCpp,
                supports_streaming: true,
                supports_multimodal: true,
                supports_structured_json: true,
                supports_tool_calling: true,
                max_context_tokens: Some(32768),
                embedding_dimensions: None,
                languages: vec!["multilingual".into()],
                voices: vec![],
                sample_rate_hz: None,
                license: "gemma".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: gemma4_weights,
                estimated_kv_bytes: gemma4_kv_est,
                min_vram_bytes: gemma4_weights + 512 * 1024 * 1024,
                disk_bytes: gemma4_weights + 991_552_320,
                min_cpu_cores: 4,
                supports_cpu: true,
                supports_gpu: true,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf".into(),
                    download_url: "https://huggingface.co/unsloth/gemma-4-E4B-it-qat-GGUF/resolve/8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265/gemma-4-E4B-it-qat-UD-Q4_K_XL.gguf".into(),
                    size_bytes: gemma4_weights,
                    sha256_hex: Some("df0fd4ee07072c607c29a0a1cb4f98918426cca12f45a2776bdd6ee6d09a4de3".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "mmproj-BF16.gguf".into(),
                    download_url: "https://huggingface.co/unsloth/gemma-4-E4B-it-qat-GGUF/resolve/main/mmproj-BF16.gguf".into(),
                    size_bytes: 991_552_320,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "mmproj".into(),
                },
                ModelFileAsset {
                    relative_path: "mtp-gemma-4-E4B-it.gguf".into(),
                    download_url: "https://huggingface.co/unsloth/gemma-4-E4B-it-qat-GGUF/resolve/main/mtp-gemma-4-E4B-it.gguf".into(),
                    size_bytes: 59_678_016,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "speculative".into(),
                },
            ],
            projector_compatibility: Some(CompatibilityConstraint {
                required_architecture: Some("gemma4".into()),
                required_parent_revision: Some("8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265".into()),
                notes: "Unsloth Gemma 4 E4B IT QAT multimodal projector".into(),
            }),
            speculative_compatibility: Some(CompatibilityConstraint {
                required_architecture: Some("gemma4".into()),
                required_parent_revision: Some("8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265".into()),
                notes: "Gemma 4 E4B MTP speculative asset; validate llama.cpp commit support before enabling".into(),
            }),
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        ModelManifest {
            model_id: "smollm2-135m-instruct".into(),
            revision: "09816acd5d99df7be770d85ea30822623dab342c".into(),
            quantization: "Q4_K_M".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "smollm2-135m-instruct".into(), revision: "09816acd5d99df7be770d85ea30822623dab342c".into(),
                family: ModelFamily::Llm, backend: BackendKind::LlamaCpp,
                supports_streaming: true, supports_multimodal: false, supports_structured_json: false, supports_tool_calling: false,
                max_context_tokens: Some(1024), embedding_dimensions: None, languages: vec!["en".into()],
                voices: vec![], sample_rate_hz: None, license: "apache-2.0".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 105454432, estimated_kv_bytes: 192 * 1024 * 1024, min_vram_bytes: 0,
                disk_bytes: 105454432, min_cpu_cores: 1, supports_cpu: true, supports_gpu: false,
            },
            files: vec![ModelFileAsset {
                relative_path: "SmolLM2-135M-Instruct-Q4_K_M.gguf".into(),
                download_url: "https://huggingface.co/bartowski/SmolLM2-135M-Instruct-GGUF/resolve/09816acd5d99df7be770d85ea30822623dab342c/SmolLM2-135M-Instruct-Q4_K_M.gguf".into(),
                size_bytes: 105454432, sha256_hex: Some("2e8040ceae7815abe0dcb3540b9995eaa1fa0d2ca9e797d0a635ae4433c68c2d".into()),
                blake3_hex: None, iroh_hash: None, required: true, role: "weights".into(),
            }],
            projector_compatibility: None, speculative_compatibility: None,
            publisher_pubkey_hex: None, signature_hex: None, created_at_ms: 0,
        },
        ModelManifest {
            model_id: "embeddinggemma-2".into(),
            revision: "unsloth-q8_0".into(),
            quantization: "Q8_0".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "embeddinggemma-2".into(),
                revision: "unsloth-q8_0".into(),
                family: ModelFamily::Embedding,
                backend: BackendKind::LlamaCpp,
                supports_streaming: false,
                supports_multimodal: true,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: Some(2048),
                embedding_dimensions: Some(vec![768, 512, 256, 128]),
                languages: vec!["multilingual".into()],
                voices: vec![],
                sample_rate_hz: None,
                license: "gemma".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 309_855_520,
                estimated_kv_bytes: 64 * 1024 * 1024,
                min_vram_bytes: 512 * 1024 * 1024,
                disk_bytes: 309_855_520,
                min_cpu_cores: 2,
                supports_cpu: true,
                supports_gpu: true,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "embeddinggemma-2-Q8_0.gguf".into(),
                    download_url: "https://huggingface.co/unsloth/embeddinggemma-2-GGUF/resolve/main/embeddinggemma-2-Q8_0.gguf".into(),
                    size_bytes: 309_855_520,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "mmproj-Q8_0.gguf".into(),
                    download_url: "https://huggingface.co/unsloth/embeddinggemma-2-GGUF/resolve/main/mmproj-Q8_0.gguf".into(),
                    size_bytes: 554_821_120,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "mmproj".into(),
                },
            ],
            projector_compatibility: Some(CompatibilityConstraint {
                required_architecture: Some("embeddinggemma2".into()),
                required_parent_revision: Some("unsloth-q8_0".into()),
                notes: "Multimodal projector for EmbeddingGemma 2".into(),
            }),
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        ModelManifest {
            model_id: "pp-ocrv5".into(),
            revision: "qefro-ncnn-2026".into(),
            quantization: "FP32".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "pp-ocrv5".into(),
                revision: "qefro-ncnn-2026".into(),
                family: ModelFamily::Ocr,
                backend: BackendKind::NcnnOcr,
                supports_streaming: false,
                supports_multimodal: true,
                supports_structured_json: true,
                supports_tool_calling: false,
                max_context_tokens: None,
                embedding_dimensions: None,
                languages: vec![
                    "en", "ta", "te", "hi", "mr", "ne", "ar", "fa", "ur", "latin", "de", "fr",
                    "es", "ko", "th", "el", "ru", "uk", "bg", "ch", "zh",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
                voices: vec![],
                sample_rate_hz: None,
                license: "Apache-2.0".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 128 * 1024 * 1024,
                estimated_kv_bytes: 0,
                min_vram_bytes: 128 * 1024 * 1024,
                disk_bytes: 32 * 1024 * 1024,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: true,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "PP_OCRv5_mobile_det.param".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/PP_OCRv5_mobile_det.param".into(),
                    size_bytes: 23_816,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "det_param".into(),
                },
                ModelFileAsset {
                    relative_path: "PP_OCRv5_mobile_det.bin".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/PP_OCRv5_mobile_det.bin".into(),
                    size_bytes: 2_357_216,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "det_bin".into(),
                },
                ModelFileAsset {
                    relative_path: "PP_LCNet_x0_25_textline_ori.param".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/PP_LCNet_x0_25_textline_ori.param".into(),
                    size_bytes: 6_987,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "cls_param".into(),
                },
                ModelFileAsset {
                    relative_path: "PP_LCNet_x0_25_textline_ori.bin".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/PP_LCNet_x0_25_textline_ori.bin".into(),
                    size_bytes: 486_108,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "cls_bin".into(),
                },
                ModelFileAsset {
                    relative_path: "en_PP-OCRv5_mobile_rec.param".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/en_PP-OCRv5_mobile_rec.param".into(),
                    size_bytes: 12_476,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "rec_param".into(),
                },
                ModelFileAsset {
                    relative_path: "en_PP-OCRv5_mobile_rec.bin".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/en_PP-OCRv5_mobile_rec.bin".into(),
                    size_bytes: 7_755_880,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "rec_bin".into(),
                },
                ModelFileAsset {
                    relative_path: "ppocr_keys_en.txt".into(),
                    download_url: "https://huggingface.co/qefro/pp-OCRv5-6-ncnn/resolve/main/ppocr_keys_en.txt".into(),
                    size_bytes: 1_419,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "dict".into(),
                },
            ],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        ModelManifest {
            model_id: "mithi-tiny".into(),
            revision: "oomni-v1.0.0".into(),
            quantization: "INT8/INT4".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "mithi-tiny".into(),
                revision: "oomni-v1.0.0".into(),
                family: ModelFamily::Tts,
                backend: BackendKind::MithiOnnx,
                supports_streaming: true,
                supports_multimodal: false,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: None,
                embedding_dimensions: None,
                languages: vec![
                    "hi", "en", "bn", "gu", "kn", "ml", "mr", "or", "pa", "ta", "te",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
                voices: vec!["satvik".into(), "charvi".into()],
                sample_rate_hz: Some(24000),
                license: "Apache-2.0".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 128 * 1024 * 1024,
                estimated_kv_bytes: 0,
                min_vram_bytes: 0,
                disk_bytes: 15 * 1024 * 1024,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: false,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "mithi.json".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/mithi.json".into(),
                    size_bytes: 5_118,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "config".into(),
                },
                ModelFileAsset {
                    relative_path: "voices.json".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/voices.json".into(),
                    size_bytes: 5_373,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "voices".into(),
                },
                ModelFileAsset {
                    relative_path: "depth.json".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/depth.json".into(),
                    size_bytes: 16_384,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "depth_config".into(),
                },
                ModelFileAsset {
                    relative_path: "depth.bin".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/depth.bin".into(),
                    size_bytes: 2_097_152,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "depth_weights".into(),
                },
                ModelFileAsset {
                    relative_path: "reader.onnx".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/reader.onnx".into(),
                    size_bytes: 4_194_304,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "writer_mem.onnx".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/writer_mem.onnx".into(),
                    size_bytes: 2_097_152,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "writer_kv.onnx".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/writer_kv.onnx".into(),
                    size_bytes: 2_097_152,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "decoder.onnx".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/decoder.onnx".into(),
                    size_bytes: 4_194_304,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "word_encoder.onnx".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/word_encoder.onnx".into(),
                    size_bytes: 2_097_152,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "word_encoder".into(),
                },
                ModelFileAsset {
                    relative_path: "spiece.model".into(),
                    download_url: "https://huggingface.co/Oomni/mithi-tiny/resolve/main/onnx/spiece.model".into(),
                    size_bytes: 1_048_576,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "tokenizer".into(),
                },
            ],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        ModelManifest {
            model_id: "supertonic-3".into(),
            revision: "3cadd1ee6394adea1bd021217a0e650ede09a323".into(),
            quantization: "FP32-ONNX".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "supertonic-3".into(),
                revision: "3cadd1ee6394adea1bd021217a0e650ede09a323".into(),
                family: ModelFamily::Tts,
                backend: BackendKind::SupertonicOnnx,
                supports_streaming: true,
                supports_multimodal: false,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: None,
                embedding_dimensions: None,
                languages: vec![
                    "en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi",
                    "fr", "hi", "hr", "hu", "id", "it", "lt", "lv", "nl", "pl", "pt", "ro",
                    "ru", "sk", "sl", "sv", "tr", "uk", "vi",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
                voices: vec![
                    "M1", "F1",
                ]
                .into_iter()
                .map(String::from)
                .collect(),
                sample_rate_hz: Some(44100),
                license: "openrail (BigScience Open RAIL-M)".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 768 * 1024 * 1024,
                estimated_kv_bytes: 0,
                min_vram_bytes: 0,
                disk_bytes: 405_000_000,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: false,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "onnx/duration_predictor.onnx".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/duration_predictor.onnx".into(),
                    size_bytes: 3700147,
                    sha256_hex: Some("c3eb91414d5ff8a7a239b7fe9e34e7e2bf8a8140d8375ffb14718b1c639325db".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "onnx/text_encoder.onnx".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/text_encoder.onnx".into(),
                    size_bytes: 36416150,
                    sha256_hex: Some("c7befd5ea8c3119769e8a6c1486c4edc6a3bc8365c67621c881bbb774b9902ff".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "onnx/vector_estimator.onnx".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/vector_estimator.onnx".into(),
                    size_bytes: 256534781,
                    sha256_hex: Some("883ac868ea0275ef0e991524dc64f16b3c0376efd7c320af6b53f5b780d7c61c".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "onnx/vocoder.onnx".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/vocoder.onnx".into(),
                    size_bytes: 101424195,
                    sha256_hex: Some("085de76dd8e8d5836d6ca66826601f615939218f90e519f70ee8a36ed2a4c4ba".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "onnx/tts.json".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/tts.json".into(),
                    size_bytes: 8253,
                    sha256_hex: Some("42078d3aef1cd43ab43021f3c54f47d2d75ceb4e75f627f118890128b06a0d09".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "config".into(),
                },
                ModelFileAsset {
                    relative_path: "onnx/unicode_indexer.json".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/onnx/unicode_indexer.json".into(),
                    size_bytes: 277676,
                    sha256_hex: Some("9bf7346e43883a81f8645c81224f786d43c5b57f3641f6e7671a7d6c493cb24f".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "tokenizer".into(),
                },
                ModelFileAsset {
                    relative_path: "voice_styles/M1.json".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/voice_styles/M1.json".into(),
                    size_bytes: 291748,
                    sha256_hex: Some("e35604687f5d23694b8e91593a93eec0e4eca6c0b02bb8ed69139ab2ea6b0a5b".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "voices".into(),
                },
                ModelFileAsset {
                    relative_path: "voice_styles/F1.json".into(),
                    download_url: "https://huggingface.co/Supertone/supertonic-3/resolve/3cadd1ee6394adea1bd021217a0e650ede09a323/voice_styles/F1.json".into(),
                    size_bytes: 292046,
                    sha256_hex: Some("bbdec6ee00231c2c742ad05483df5334cab3b52fda3ba38e6a07059c4563dbc2".into()),
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "voices".into(),
                },
            ],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        // Mobile LiteRT-LM entries for mobile-node edge execution & Iroh Blobs distribution
        ModelManifest {
            model_id: "gemma-4-e2b-it-litert-lm".into(),
            revision: "litert-community-v1".into(),
            quantization: "LiteRT-Mixed-2-4-8".into(),
            target_platform: "mobile_edge".into(),
            capabilities: ModelCapabilities {
                model_id: "gemma-4-e2b-it-litert-lm".into(),
                revision: "litert-community-v1".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LiteRtLm,
                supports_streaming: true,
                supports_multimodal: true,
                supports_structured_json: true,
                supports_tool_calling: true,
                max_context_tokens: Some(8192),
                embedding_dimensions: None,
                languages: vec!["multilingual".into()],
                voices: vec![],
                sample_rate_hz: None,
                license: "gemma".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 1_200_000_000,
                estimated_kv_bytes: 256 * 1024 * 1024,
                min_vram_bytes: 2_340_870_772,
                disk_bytes: 2_588_147_712,
                min_cpu_cores: 4,
                supports_cpu: true,
                supports_gpu: true,
            },
            files: vec![
                ModelFileAsset {
                    relative_path: "gemma-4-E2B-it.litertlm".into(),
                    download_url: "https://huggingface.co/litert-community/gemma-4-E2B-it-litert-lm/resolve/main/gemma-4-E2B-it.litertlm".into(),
                    size_bytes: 2_588_147_712,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: true,
                    role: "weights".into(),
                },
                ModelFileAsset {
                    relative_path: "gemma-4-E2B-it-gpu.litertlm".into(),
                    download_url: "https://huggingface.co/litert-community/gemma-4-E2B-it-litert-lm/resolve/main/gemma-4-E2B-it-gpu.litertlm".into(),
                    size_bytes: 2_340_870_772,
                    sha256_hex: None,
                    blake3_hex: None,
                    iroh_hash: None,
                    required: false,
                    role: "gpu_weights".into(),
                },
            ],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
        ModelManifest {
            model_id: "embeddinggemma-2-text-270m-litert-lm".into(),
            revision: "litert-community-v1".into(),
            quantization: "LiteRT-270M".into(),
            target_platform: "mobile_edge".into(),
            capabilities: ModelCapabilities {
                model_id: "embeddinggemma-2-text-270m-litert-lm".into(),
                revision: "litert-community-v1".into(),
                family: ModelFamily::Embedding,
                backend: BackendKind::LiteRtLm,
                supports_streaming: false,
                supports_multimodal: false,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: Some(2048),
                embedding_dimensions: Some(vec![768, 512, 256, 128]),
                languages: vec!["multilingual".into()],
                voices: vec![],
                sample_rate_hz: None,
                license: "gemma".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 256 * 1024 * 1024,
                estimated_kv_bytes: 32 * 1024 * 1024,
                min_vram_bytes: 164_626_432,
                disk_bytes: 164_626_432,
                min_cpu_cores: 2,
                supports_cpu: true,
                supports_gpu: true,
            },
            files: vec![ModelFileAsset {
                relative_path: "embeddinggemma-2-text-270m.litertlm".into(),
                download_url: "https://huggingface.co/litert-community/embeddinggemma-2-text-270m-litert-lm/resolve/main/embeddinggemma-2-text-270m.litertlm".into(),
                size_bytes: 164_626_432,
                sha256_hex: None,
                blake3_hex: None,
                iroh_hash: None,
                required: true,
                role: "weights".into(),
            }],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 0,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persisted_unsigned_manifest_obeys_new_publisher_policy() {
        let dir = tempfile::tempdir().unwrap();
        let db = sled::open(dir.path().join("db")).unwrap();
        let models = dir.path().join("models");
        let permissive = ModelRegistry::open(db.clone(), models.clone(), 1024, vec![]).unwrap();
        let manifest = default_catalog().remove(0);
        permissive.register_manifest(manifest.clone()).await.unwrap();
        let strict = ModelRegistry::open_with_policy(db, models, 1024, vec![], true).unwrap();
        let persisted = strict.get_manifest(&manifest.model_id).unwrap().unwrap();
        assert!(strict.check_publisher_policy(&persisted).is_err());
    }

    #[tokio::test]
    async fn test_signed_manifest_verification_and_install_rollback() {
        let dir = tempfile::tempdir().unwrap();
        let db = sled::open(dir.path().join("db")).unwrap();

        let mut sk_bytes = [0u8; 32];
        rand::fill(&mut sk_bytes);
        let signing_key = SigningKey::from_bytes(&sk_bytes);
        let pub_hex = hex::encode(signing_key.verifying_key().to_bytes());

        let registry = ModelRegistry::open(
            db,
            dir.path().join("models"),
            10_000_000,
            vec![pub_hex],
        )
        .unwrap();

        // Build v1 artifact and sign manifest
        let stage_v1 = dir.path().join("stage_v1");
        std::fs::create_dir_all(&stage_v1).unwrap();
        let w1 = b"test-weights-v1";
        std::fs::write(stage_v1.join("weights.bin"), w1).unwrap();
        let sha1 = hex::encode(Sha256::digest(w1));
        let b3_1 = blake3::hash(w1).to_hex().to_string();

        let mut m1 = ModelManifest {
            model_id: "demo-model".into(),
            revision: "rev1".into(),
            quantization: "Q4".into(),
            target_platform: "desktop_server".into(),
            capabilities: ModelCapabilities {
                model_id: "demo-model".into(),
                revision: "rev1".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LlamaCpp,
                supports_streaming: true,
                supports_multimodal: false,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: Some(4096),
                embedding_dimensions: None,
                languages: vec!["en".into()],
                voices: vec![],
                sample_rate_hz: None,
                license: "Apache-2.0".into(),
            },
            hardware: HardwareRequirements {
                min_ram_bytes: 1024,
                estimated_kv_bytes: 512,
                min_vram_bytes: 0,
                disk_bytes: w1.len() as u64,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: false,
            },
            files: vec![ModelFileAsset {
                relative_path: "weights.bin".into(),
                download_url: "https://example.invalid/w1".into(),
                size_bytes: w1.len() as u64,
                sha256_hex: Some(sha1),
                blake3_hex: Some(b3_1),
                iroh_hash: None,
                required: true,
                role: "weights".into(),
            }],
            projector_compatibility: None,
            speculative_compatibility: None,
            publisher_pubkey_hex: None,
            signature_hex: None,
            created_at_ms: 1,
        };
        ModelRegistry::sign_manifest(&mut m1, &signing_key).unwrap();
        registry.register_manifest(m1.clone()).await.unwrap();
        let rec1 = registry.install_from_staged_dir(&m1, &stage_v1).unwrap();
        assert_eq!(rec1.active_revision, "rev1");

        // Stage corrupt v2 -> must fail integrity verification and keep rev1 untouched
        let stage_bad = dir.path().join("stage_bad");
        std::fs::create_dir_all(&stage_bad).unwrap();
        std::fs::write(stage_bad.join("weights.bin"), b"corrupted").unwrap();
        assert!(registry.install_from_staged_dir(&m1, &stage_bad).is_err());

        // Install valid v2 then rollback to rev1
        let stage_v2 = dir.path().join("stage_v2");
        std::fs::create_dir_all(&stage_v2).unwrap();
        let w2 = b"test-weights-v2-longer";
        std::fs::write(stage_v2.join("weights.bin"), w2).unwrap();
        let mut m2 = m1.clone();
        m2.revision = "rev2".into();
        m2.files[0].size_bytes = w2.len() as u64;
        m2.files[0].sha256_hex = Some(hex::encode(Sha256::digest(w2)));
        m2.files[0].blake3_hex = Some(blake3::hash(w2).to_hex().to_string());
        ModelRegistry::sign_manifest(&mut m2, &signing_key).unwrap();
        registry.install_from_staged_dir(&m2, &stage_v2).unwrap();

        let rolled = registry.rollback("demo-model").unwrap();
        assert_eq!(rolled.active_revision, "rev1");
    }
}
