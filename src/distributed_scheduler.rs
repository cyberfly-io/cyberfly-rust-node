//! Decentralized capability advertisement, replay-protected gossip state,
//! atomic execution leases, and resource-aware P2P scheduler.

use crate::compute::{ApprovedVmLaunchRequest, ComputeVmManager, VmPublicInstanceView};
use crate::error::DbError;
use crate::hardware::GpuBackend;
use crate::inference_runtime::{
    BackendKind, CancellationHandle, InferenceInput, InferenceRuntimeManager, ModelFamily,
    RuntimeRequest, RuntimeResponse, StreamChunk,
};
use dashmap::DashMap;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use futures::StreamExt;
use iroh::endpoint::Connection;
use iroh::protocol::{AcceptError, ProtocolHandler};
use iroh::EndpointId;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Mutex, RwLock, Semaphore};
use tracing::{debug, info, warn};

const PEER_SEQ_TREE: &str = "scheduler_peer_seqs_v1";
const MAX_TRACKED_PEERS: usize = 4096;
const MAX_CONCURRENT_QUIC_STREAMS: usize = 256;

/// Dedicated Iroh Gossip topic for signed compute & AI capability advertisements.
pub const CYBERFLY_COMPUTE_ADS_TOPIC_BYTES: [u8; 32] = *b"cyberfly-compute-ads-v1-0000000!";

/// Dedicated Iroh QUIC ALPN protocol for direct streaming inference & compute RPCs.
pub const CYBERFLY_COMPUTE_ALPN: &[u8] = b"/cyberfly/compute/1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ComputeNodePlatform {
    DesktopServer,
    MobileEdge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdvertisedModelInfo {
    pub model_id: String,
    pub revision: String,
    pub family: ModelFamily,
    pub backend: BackendKind,
    pub quantization: String,
    pub max_context_tokens: Option<u32>,
    pub embedding_dimensions: Option<Vec<u32>>,
    pub languages: Vec<String>,
    pub supports_streaming: bool,
    pub supports_multimodal: bool,
    pub min_ram_bytes: u64,
    pub min_vram_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodePricingSchedule {
    pub price_per_1k_tokens: f64,
    pub price_per_ocr_page: f64,
    pub price_per_tts_1k_chars: f64,
    pub price_per_vcpu_hour: f64,
}

impl Default for NodePricingSchedule {
    fn default() -> Self {
        Self {
            price_per_1k_tokens: 1.0,
            price_per_ocr_page: 0.5,
            price_per_tts_1k_chars: 0.25,
            price_per_vcpu_hour: 10.0,
        }
    }
}

/// Signed resource and capability advertisement broadcast over P2P gossip.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeAdvertisement {
    pub node_id: String,
    pub region: String,
    pub platform: ComputeNodePlatform,
    pub timestamp_ms: u64,
    pub ttl_ms: u64,
    pub sequence_no: u64,
    pub cpu_cores: u32,
    pub free_ram_bytes: u64,
    pub free_vram_bytes: u64,
    pub gpu_backends: Vec<GpuBackend>,
    pub free_inference_slots: u32,
    pub queue_depth: u32,
    pub kvm_available: bool,
    pub free_vm_slots: u32,
    pub models: Vec<AdvertisedModelInfo>,
    pub pricing: NodePricingSchedule,
}

impl NodeAdvertisement {
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms > self.timestamp_ms.saturating_add(self.ttl_ms)
    }
}

/// Ed25519 envelope protecting advertisements from spoofing, tampering, and replay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedAdvertisement {
    pub publisher_pubkey: Vec<u8>,
    pub payload: Vec<u8>,
    pub signature: Vec<u8>,
}

impl SignedAdvertisement {
    pub fn sign(signing_key: &SigningKey, ad: &NodeAdvertisement) -> Result<Self, DbError> {
        let payload = postcard::to_stdvec(ad)
            .map_err(|e| DbError::InternalError(format!("Postcard encode ad failed: {}", e)))?;
        let sig = signing_key.sign(&payload);
        Ok(Self {
            publisher_pubkey: signing_key.verifying_key().to_bytes().to_vec(),
            payload,
            signature: sig.to_bytes().to_vec(),
        })
    }

    pub fn verify_and_decode(&self, now_ms: u64) -> Result<NodeAdvertisement, DbError> {
        let pk_bytes: [u8; 32] = self
            .publisher_pubkey
            .as_slice()
            .try_into()
            .map_err(|_| DbError::SignatureError("Invalid publisher pubkey length".into()))?;
        let sig_bytes: [u8; 64] = self
            .signature
            .as_slice()
            .try_into()
            .map_err(|_| DbError::SignatureError("Invalid ad signature length".into()))?;

        let vk = VerifyingKey::from_bytes(&pk_bytes)
            .map_err(|e| DbError::SignatureError(format!("Malformed verifying key: {}", e)))?;
        let sig = Signature::from_bytes(&sig_bytes);
        vk.verify(&self.payload, &sig)
            .map_err(|e| DbError::SignatureError(format!("Advertisement signature invalid: {}", e)))?;

        let ad: NodeAdvertisement = postcard::from_bytes(&self.payload)
            .map_err(|e| DbError::InvalidData(format!("Malformed advertisement payload: {}", e)))?;

        // Bind advertisement node_id strictly to Ed25519 public key identity
        let expected_id = EndpointId::from_bytes(&pk_bytes)
            .map_err(|e| DbError::SignatureError(format!("Invalid EndpointId bytes: {}", e)))?;
        if ad.node_id != expected_id.to_string() {
            return Err(DbError::SignatureError(
                "Advertisement node_id does not match signing key identity".into(),
            ));
        }

        if ad.is_expired(now_ms) {
            return Err(DbError::InvalidData("Advertisement already expired".into()));
        }
        // Reject future timestamps > 5 minutes ahead
        if ad.timestamp_ms > now_ms.saturating_add(300_000) {
            return Err(DbError::InvalidData(
                "Advertisement timestamp too far in the future".into(),
            ));
        }

        Ok(ad)
    }
}

/// Request constraints used by the scheduler to filter and score candidate nodes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SchedulingRequirements {
    pub model_id: Option<String>,
    pub family: Option<ModelFamily>,
    pub language: Option<String>,
    pub require_streaming: bool,
    pub require_multimodal: bool,
    pub require_kvm: bool,
    pub min_ram_bytes: u64,
    pub prefer_region: Option<String>,
    pub max_price: Option<f64>,
    pub allow_mobile_nodes: bool,
}

impl Default for SchedulingRequirements {
    fn default() -> Self {
        Self {
            model_id: None,
            family: None,
            language: None,
            require_streaming: false,
            require_multimodal: false,
            require_kvm: false,
            min_ram_bytes: 0,
            prefer_region: None,
            max_price: None,
            allow_mobile_nodes: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredCandidate {
    pub node_id: String,
    pub score: f64,
    pub advertisement: NodeAdvertisement,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    #[default]
    Inference,
    Vm,
}

/// Atomic reservation lease granted by a worker node before inference/compute starts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionLease {
    pub lease_id: String,
    pub request_id: String,
    pub worker_node_id: String,
    pub client_id: String,
    #[serde(default)]
    pub kind: LeaseKind,
    pub model_id: Option<String>,
    pub reserved_ram_bytes: u64,
    pub reserved_slots: u32,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
    pub signature_hex: Option<String>,
}

impl ExecutionLease {
    /// Verify Ed25519 signature and expiration timestamp of this lease.
    pub fn verify(&self, expected_worker_id: Option<&str>, now_ms: u64) -> Result<(), DbError> {
        if let Some(exp_worker) = expected_worker_id {
            if self.worker_node_id != exp_worker {
                return Err(DbError::AuthError(format!(
                    "Lease issued for '{}' cannot be used on '{}'",
                    self.worker_node_id, exp_worker
                )));
            }
        }
        if now_ms > self.expires_at_ms {
            return Err(DbError::TimeoutError("Execution lease expired".into()));
        }
        let sig_hex = self
            .signature_hex
            .as_deref()
            .ok_or_else(|| DbError::SignatureError("Execution lease missing signature".into()))?;
        let ep: EndpointId = self
            .worker_node_id
            .parse()
            .map_err(|_| DbError::SignatureError("Lease worker_node_id not valid EndpointId".into()))?;
        let vk = VerifyingKey::from_bytes(ep.as_bytes())
            .map_err(|e| DbError::SignatureError(e.to_string()))?;
        let sig_bytes: [u8; 64] = hex::decode(sig_hex)
            .map_err(|e| DbError::SignatureError(e.to_string()))?
            .try_into()
            .map_err(|_| DbError::SignatureError("Lease signature must be 64 bytes".into()))?;
        let sig = Signature::from_bytes(&sig_bytes);

        let mut canonical = self.clone();
        canonical.signature_hex = None;
        let payload = serde_json::to_vec(&canonical)?;
        vk.verify(&payload, &sig)
            .map_err(|e| DbError::SignatureError(format!("Invalid lease signature: {}", e)))
    }
}

/// Enforces atomic local resource capacity & lease expiration to prevent oversubscription.
pub struct LeaseAdmissionController {
    total_ram_budget: u64,
    total_inference_slots: u32,
    total_vm_slots: u32,
    reserved_ram: AtomicU64,
    reserved_slots: AtomicU32,
    reserved_vm_slots: AtomicU32,
    active_leases: Mutex<HashMap<String, ExecutionLease>>,
}

impl LeaseAdmissionController {
    pub fn new(total_ram_budget: u64, total_inference_slots: u32, total_vm_slots: u32) -> Self {
        Self {
            total_ram_budget,
            total_inference_slots: total_inference_slots.max(1),
            total_vm_slots,
            reserved_ram: AtomicU64::new(0),
            reserved_slots: AtomicU32::new(0),
            reserved_vm_slots: AtomicU32::new(0),
            active_leases: Mutex::new(HashMap::new()),
        }
    }

    pub fn free_ram_bytes(&self) -> u64 {
        self.total_ram_budget
            .saturating_sub(self.reserved_ram.load(Ordering::SeqCst))
    }

    pub fn free_inference_slots(&self) -> u32 {
        self.total_inference_slots
            .saturating_sub(self.reserved_slots.load(Ordering::SeqCst))
    }

    pub fn free_vm_slots(&self) -> u32 {
        self.total_vm_slots
            .saturating_sub(self.reserved_vm_slots.load(Ordering::SeqCst))
    }

    /// Atomically reserve resources and return signed `ExecutionLease` if headroom exists.
    pub async fn try_acquire_lease(
        &self,
        signing_key: &SigningKey,
        request_id: String,
        client_id: String,
        model_id: Option<String>,
        ram_bytes: u64,
        slots: u32,
        is_vm: bool,
        ttl_ms: u64,
        now_ms: u64,
    ) -> Result<ExecutionLease, DbError> {
        let mut leases = self.active_leases.lock().await;
        self.reap_locked(&mut leases, now_ms);

        let cur_ram = self.reserved_ram.load(Ordering::SeqCst);
        if cur_ram.saturating_add(ram_bytes) > self.total_ram_budget {
            return Err(DbError::ResourceExhausted(format!(
                "RAM budget exhausted (requested {}, free {})",
                ram_bytes,
                self.total_ram_budget.saturating_sub(cur_ram)
            )));
        }

        if is_vm {
            let cur_vm = self.reserved_vm_slots.load(Ordering::SeqCst);
            if cur_vm.saturating_add(slots) > self.total_vm_slots {
                return Err(DbError::ResourceExhausted("No free VM slots".into()));
            }
            self.reserved_vm_slots.fetch_add(slots, Ordering::SeqCst);
        } else {
            let cur_inf = self.reserved_slots.load(Ordering::SeqCst);
            if cur_inf.saturating_add(slots) > self.total_inference_slots {
                return Err(DbError::ResourceExhausted("No free inference slots".into()));
            }
            self.reserved_slots.fetch_add(slots, Ordering::SeqCst);
        }

        self.reserved_ram.fetch_add(ram_bytes, Ordering::SeqCst);

        let worker_id = EndpointId::from_bytes(&signing_key.verifying_key().to_bytes())
            .map(|id| id.to_string())
            .unwrap_or_else(|_| hex::encode(signing_key.verifying_key().to_bytes()));

        let mut lease = ExecutionLease {
            lease_id: uuid::Uuid::new_v4().to_string(),
            request_id,
            worker_node_id: worker_id,
            client_id,
            kind: if is_vm { LeaseKind::Vm } else { LeaseKind::Inference },
            model_id,
            reserved_ram_bytes: ram_bytes,
            reserved_slots: slots,
            issued_at_ms: now_ms,
            expires_at_ms: now_ms.saturating_add(ttl_ms.max(1000)),
            signature_hex: None,
        };
        let payload = serde_json::to_vec(&lease)?;
        let sig = signing_key.sign(&payload);
        lease.signature_hex = Some(hex::encode(sig.to_bytes()));
        leases.insert(lease.lease_id.clone(), lease.clone());
        Ok(lease)
    }

    pub async fn release_lease(&self, lease_id: &str) -> bool {
        let mut leases = self.active_leases.lock().await;
        if let Some(l) = leases.remove(lease_id) {
            self.reserved_ram
                .fetch_sub(l.reserved_ram_bytes, Ordering::SeqCst);
            match l.kind {
                LeaseKind::Vm => {
                    self.reserved_vm_slots
                        .fetch_sub(l.reserved_slots, Ordering::SeqCst);
                }
                LeaseKind::Inference => {
                    self.reserved_slots
                        .fetch_sub(l.reserved_slots, Ordering::SeqCst);
                }
            }
            return true;
        }
        false
    }

    pub async fn validate_active_lease(
        &self,
        lease_id: &str,
        request_id: &str,
        now_ms: u64,
    ) -> Result<ExecutionLease, DbError> {
        let leases = self.active_leases.lock().await;
        let lease = leases
            .get(lease_id)
            .ok_or_else(|| DbError::AuthError(format!("Unknown or released lease '{}'", lease_id)))?
            .clone();
        if lease.request_id != request_id {
            return Err(DbError::AuthError("Lease request_id mismatch".into()));
        }
        if now_ms > lease.expires_at_ms {
            return Err(DbError::TimeoutError("Execution lease expired".into()));
        }
        Ok(lease)
    }

    pub async fn reap_expired(&self, now_ms: u64) -> usize {
        let mut leases = self.active_leases.lock().await;
        self.reap_locked(&mut leases, now_ms)
    }

    fn reap_locked(&self, leases: &mut HashMap<String, ExecutionLease>, now_ms: u64) -> usize {
        let expired_ids: Vec<String> = leases
            .iter()
            .filter(|(_, l)| now_ms > l.expires_at_ms)
            .map(|(k, _)| k.clone())
            .collect();
        let count = expired_ids.len();
        for id in expired_ids {
            if let Some(l) = leases.remove(&id) {
                self.reserved_ram
                    .fetch_sub(l.reserved_ram_bytes, Ordering::SeqCst);
                match l.kind {
                    LeaseKind::Vm => {
                        self.reserved_vm_slots
                            .fetch_sub(l.reserved_slots, Ordering::SeqCst);
                    }
                    LeaseKind::Inference => {
                        self.reserved_slots
                            .fetch_sub(l.reserved_slots, Ordering::SeqCst);
                    }
                }
                warn!(lease_id = %id, "Reaped expired execution lease");
            }
        }
        count
    }
}

/// Decentralized cluster peer directory & candidate scorer with restart-persistent sequence tracking.
pub struct DistributedScheduler {
    peers: DashMap<String, NodeAdvertisement>,
    last_sequences: DashMap<String, u64>,
    quarantined: DashMap<String, u64>,
    state_db: Option<sled::Db>,
}

impl Default for DistributedScheduler {
    fn default() -> Self {
        Self::new()
    }
}

impl DistributedScheduler {
    pub fn new() -> Self {
        Self {
            peers: DashMap::new(),
            last_sequences: DashMap::new(),
            quarantined: DashMap::new(),
            state_db: None,
        }
    }

    /// Create a scheduler backed by Sled so monotonic sequence anti-replay persists across restarts.
    pub fn with_state_db(db: sled::Db) -> Self {
        let last_sequences = DashMap::new();
        if let Ok(tree) = db.open_tree(PEER_SEQ_TREE) {
            for item in tree.iter().flatten() {
                if let (Ok(node_id), Ok(seq_bytes)) =
                    (std::str::from_utf8(&item.0), item.1.as_ref().try_into())
                {
                    let seq = u64::from_be_bytes(seq_bytes);
                    last_sequences.insert(node_id.to_string(), seq);
                }
            }
        }
        Self {
            peers: DashMap::new(),
            last_sequences,
            quarantined: DashMap::new(),
            state_db: Some(db),
        }
    }

    pub fn persistent_state_ready(&self) -> bool {
        self.state_db.as_ref().is_some_and(|db| {
            db.open_tree(PEER_SEQ_TREE).and_then(|tree| tree.first()).is_ok()
        })
    }

    /// Verify and ingest a remote `SignedAdvertisement` with monotonic sequence replay protection.
    pub fn ingest_signed_advertisement(
        &self,
        signed: &SignedAdvertisement,
        now_ms: u64,
    ) -> Result<(), DbError> {
        let ad = signed.verify_and_decode(now_ms)?;
        self.ingest_verified_advertisement(ad)
    }

    /// Ingest already-verified advertisement (used for self-registration or tests).
    pub fn ingest_verified_advertisement(&self, mut ad: NodeAdvertisement) -> Result<(), DbError> {
        if let Some(prev_seq) = self.last_sequences.get(&ad.node_id) {
            if ad.sequence_no <= *prev_seq {
                return Err(DbError::InvalidData(format!(
                    "Replayed or stale advertisement sequence {} <= {} from {}",
                    ad.sequence_no, *prev_seq, ad.node_id
                )));
            }
        }
        // Sanitize untrusted self-reported pricing / slot metrics
        if !ad.pricing.price_per_1k_tokens.is_finite() || ad.pricing.price_per_1k_tokens < 0.0 {
            ad.pricing.price_per_1k_tokens = 1000.0;
        }
        if !ad.pricing.price_per_vcpu_hour.is_finite() || ad.pricing.price_per_vcpu_hour < 0.0 {
            ad.pricing.price_per_vcpu_hour = 1000.0;
        }
        ad.free_inference_slots = ad.free_inference_slots.min(1024);
        ad.free_vm_slots = ad.free_vm_slots.min(256);

        if self.peers.len() >= MAX_TRACKED_PEERS && !self.peers.contains_key(&ad.node_id) {
            let oldest = self.peers.iter().next().map(|e| e.key().clone());
            if let Some(k) = oldest {
                self.peers.remove(&k);
            }
        }
        if self.last_sequences.len() >= MAX_TRACKED_PEERS * 2
            && !self.last_sequences.contains_key(&ad.node_id)
        {
            let first = self.last_sequences.iter().next().map(|e| e.key().clone());
            if let Some(k) = first {
                self.last_sequences.remove(&k);
            }
        }

        self.last_sequences.insert(ad.node_id.clone(), ad.sequence_no);
        if let Some(ref db) = self.state_db {
            if let Ok(tree) = db.open_tree(PEER_SEQ_TREE) {
                let _ = tree.insert(ad.node_id.as_bytes(), &ad.sequence_no.to_be_bytes());
            }
        }
        debug!(node_id = %ad.node_id, models = ad.models.len(), "Updated peer compute advertisement");
        self.peers.insert(ad.node_id.clone(), ad);
        Ok(())
    }

    pub fn quarantine_peer(&self, node_id: &str, until_ms: u64) {
        self.quarantined.insert(node_id.to_string(), until_ms);
    }

    pub fn snapshot_peers(&self, now_ms: u64) -> Vec<NodeAdvertisement> {
        self.peers.retain(|_, ad| !ad.is_expired(now_ms));
        self.peers.iter().map(|e| e.value().clone()).collect()
    }

    /// Select and rank all eligible nodes for `reqs`, ordered best-first for pre-commit failover.
    pub fn rank_candidates(&self, reqs: &SchedulingRequirements, now_ms: u64) -> Vec<ScoredCandidate> {
        let mut out = Vec::new();
        for entry in self.peers.iter() {
            let ad = entry.value();
            if ad.is_expired(now_ms) {
                continue;
            }
            if let Some(q_until) = self.quarantined.get(&ad.node_id) {
                if now_ms < *q_until {
                    continue;
                }
            }
            if !reqs.allow_mobile_nodes && ad.platform == ComputeNodePlatform::MobileEdge {
                continue;
            }
            if reqs.require_kvm && (!ad.kvm_available || ad.free_vm_slots == 0) {
                continue;
            }
            if !reqs.require_kvm && ad.free_inference_slots == 0 {
                continue;
            }
            if ad.free_ram_bytes.saturating_add(ad.free_vram_bytes) < reqs.min_ram_bytes {
                continue;
            }
            if let Some(max_p) = reqs.max_price {
                if ad.pricing.price_per_1k_tokens > max_p {
                    continue;
                }
            }

            if reqs.model_id.is_some() || reqs.family.is_some() {
                let matched_model = ad.models.iter().find(|m| {
                    let id_ok = reqs
                        .model_id
                        .as_ref()
                        .map(|id| m.model_id == *id)
                        .unwrap_or(true);
                    let fam_ok = reqs.family.map(|f| m.family == f).unwrap_or(true);
                    let str_ok = !reqs.require_streaming || m.supports_streaming;
                    let mm_ok = !reqs.require_multimodal || m.supports_multimodal;
                    let lang_ok = reqs
                        .language
                        .as_ref()
                        .map(|l| {
                            m.languages.iter().any(|x| x == l || x == "multilingual")
                        })
                        .unwrap_or(true);
                    id_ok && fam_ok && str_ok && mm_ok && lang_ok
                });
                if matched_model.is_none() {
                    continue;
                }
            }

            // Composite score: headroom + GPU boost + region locality - queue penalty - price
            let mut score = 100.0;
            score += (ad.free_inference_slots as f64) * 5.0;
            score -= (ad.queue_depth as f64) * 8.0;
            if !ad.gpu_backends.is_empty() {
                score += 25.0;
            }
            if ad.platform == ComputeNodePlatform::DesktopServer {
                score += 10.0;
            }
            if reqs
                .prefer_region
                .as_ref()
                .map(|r| r == &ad.region)
                .unwrap_or(false)
            {
                score += 15.0;
            }
            score -= ad.pricing.price_per_1k_tokens * 2.0;

            out.push(ScoredCandidate {
                node_id: ad.node_id.clone(),
                score,
                advertisement: ad.clone(),
            });
        }

        out.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }
}

/// Maximum size for any single `/cyberfly/compute/1` QUIC control/inference frame (32 MiB).
pub const MAX_RPC_FRAME_BYTES: usize = 32 * 1024 * 1024;

/// Direct QUIC RPC request over `/cyberfly/compute/1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ComputeRpcRequest {
    GetCapacity,
    ExecuteInference {
        request_id: String,
        model_id: String,
        input: InferenceInput,
        stream: bool,
        #[serde(default)]
        lease: Option<ExecutionLease>,
    },
    CancelRequest {
        request_id: String,
    },
    ProvisionVm {
        request_id: String,
        request: ApprovedVmLaunchRequest,
        #[serde(default)]
        lease: Option<ExecutionLease>,
    },
    GetVmStatus {
        vm_id: String,
        tenant_id: String,
    },
    StopVm {
        vm_id: String,
        tenant_id: String,
    },
}

/// Direct QUIC RPC response frame over `/cyberfly/compute/1`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ComputeRpcResponse {
    Capacity {
        advertisement: Option<NodeAdvertisement>,
    },
    StreamChunk(StreamChunk),
    InferenceResult(RuntimeResponse),
    VmInstance {
        instance: VmPublicInstanceView,
        #[serde(default)]
        lease: Option<ExecutionLease>,
    },
    VmStatus {
        instance: Option<VmPublicInstanceView>,
    },
    Cancelled {
        request_id: String,
        accepted: bool,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Write a single length-prefixed JSON frame with strict upper bound enforcement.
pub async fn write_rpc_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), DbError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    let payload = serde_json::to_vec(msg)?;
    if payload.len() > MAX_RPC_FRAME_BYTES {
        return Err(DbError::InvalidData(format!(
            "RPC frame {} bytes exceeds limit {}",
            payload.len(),
            MAX_RPC_FRAME_BYTES
        )));
    }
    let len = payload.len() as u32;
    writer.write_all(&len.to_be_bytes()).await?;
    writer.write_all(&payload).await?;
    writer.flush().await?;
    Ok(())
}

/// Read a single length-prefixed JSON frame; returns `None` cleanly on EOF before header.
pub async fn read_rpc_frame<R, T>(reader: &mut R) -> Result<Option<T>, DbError>
where
    R: AsyncRead + Unpin,
    T: serde::de::DeserializeOwned,
{
    let mut header = [0u8; 4];
    match reader.read_exact(&mut header).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(DbError::NetworkError(format!("RPC read header failed: {}", e))),
    }
    let len = u32::from_be_bytes(header) as usize;
    if len == 0 || len > MAX_RPC_FRAME_BYTES {
        return Err(DbError::InvalidData(format!(
            "Invalid RPC frame length {} bytes (max {})",
            len, MAX_RPC_FRAME_BYTES
        )));
    }
    let mut buf = vec![0u8; len];
    reader
        .read_exact(&mut buf)
        .await
        .map_err(|e| DbError::NetworkError(format!("RPC read payload failed: {}", e)))?;
    let val = serde_json::from_slice(&buf)?;
    Ok(Some(val))
}

/// Iroh ALPN `/cyberfly/compute/1` handler serving direct QUIC inference, VM provisioning, & capacity queries.
#[derive(Clone)]
pub struct ComputeProtocolHandler {
    pub runtime: Arc<InferenceRuntimeManager>,
    pub admission: Arc<LeaseAdmissionController>,
    pub local_ad: Arc<RwLock<Option<NodeAdvertisement>>>,
    pub compute_vm: Option<Arc<ComputeVmManager>>,
    pub signing_key: Option<Arc<SigningKey>>,
    pub require_signed_p2p: bool,
    pub allowed_peers: Vec<String>,
    pub remote_requesters: Arc<DashMap<String, String>>,
    pub stream_semaphore: Arc<Semaphore>,
}

impl std::fmt::Debug for ComputeProtocolHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ComputeProtocolHandler").finish()
    }
}

impl ComputeProtocolHandler {
    pub fn new(
        runtime: Arc<InferenceRuntimeManager>,
        admission: Arc<LeaseAdmissionController>,
        local_ad: Arc<RwLock<Option<NodeAdvertisement>>>,
    ) -> Self {
        Self {
            runtime,
            admission,
            local_ad,
            compute_vm: None,
            signing_key: None,
            require_signed_p2p: false,
            allowed_peers: Vec::new(),
            remote_requesters: Arc::new(DashMap::new()),
            stream_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_QUIC_STREAMS)),
        }
    }

    pub fn with_security(
        mut self,
        compute_vm: Option<Arc<ComputeVmManager>>,
        signing_key: Option<Arc<SigningKey>>,
        require_signed_p2p: bool,
        allowed_peers: Vec<String>,
    ) -> Self {
        self.compute_vm = compute_vm;
        self.signing_key = signing_key;
        self.require_signed_p2p = require_signed_p2p;
        self.allowed_peers = allowed_peers;
        self
    }

    async fn handle_stream(
        &self,
        peer_id: EndpointId,
        mut send: iroh::endpoint::SendStream,
        mut recv: iroh::endpoint::RecvStream,
    ) -> Result<(), DbError> {
        let caller_str = peer_id.to_string();
        if !self.allowed_peers.is_empty() && !self.allowed_peers.iter().any(|p| p == &caller_str) {
            write_rpc_frame(
                &mut send,
                &ComputeRpcResponse::Error {
                    code: "peer_unauthorized".into(),
                    message: "Caller PeerId not in p2p_allowed_peers".into(),
                },
            )
            .await?;
            let _ = send.finish();
            return Ok(());
        }

        let Some(req): Option<ComputeRpcRequest> = read_rpc_frame(&mut recv).await? else {
            return Ok(());
        };
        let local_worker_id = self
            .local_ad
            .read()
            .await
            .as_ref()
            .map(|a| a.node_id.clone());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);

        match req {
            ComputeRpcRequest::GetCapacity => {
                let ad = self.local_ad.read().await.clone();
                write_rpc_frame(&mut send, &ComputeRpcResponse::Capacity { advertisement: ad }).await?;
            }
            ComputeRpcRequest::CancelRequest { request_id } => {
                if let Some(owner_peer) = self.remote_requesters.get(&request_id) {
                    if owner_peer.value() != &caller_str {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "unauthorized".into(),
                                message: "Only originating peer may cancel this request".into(),
                            },
                        )
                        .await?;
                        let _ = send.finish();
                        return Ok(());
                    }
                }
                let accepted = self.runtime.cancel(&request_id).await;
                write_rpc_frame(
                    &mut send,
                    &ComputeRpcResponse::Cancelled {
                        request_id,
                        accepted,
                    },
                )
                .await?;
            }
            ComputeRpcRequest::ExecuteInference {
                request_id,
                model_id,
                input,
                stream,
                lease,
            } => {
                if let Some(ref l) = lease {
                    if let Err(e) = l.verify(local_worker_id.as_deref(), now) {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "invalid_lease".into(),
                                message: e.to_string(),
                            },
                        )
                        .await?;
                        let _ = send.finish();
                        return Ok(());
                    }
                }

                // Atomically reserve worker slot if caller didn't pre-acquire one here
                let mut local_lease_id: Option<String> = None;
                if lease.is_none() {
                    if let Some(ref sk) = self.signing_key {
                        match self
                            .admission
                            .try_acquire_lease(
                                sk,
                                request_id.clone(),
                                caller_str.clone(),
                                Some(model_id.clone()),
                                0,
                                1,
                                false,
                                120_000,
                                now,
                            )
                            .await
                        {
                            Ok(l) => local_lease_id = Some(l.lease_id),
                            Err(e) => {
                                write_rpc_frame(
                                    &mut send,
                                    &ComputeRpcResponse::Error {
                                        code: "capacity_exhausted".into(),
                                        message: e.to_string(),
                                    },
                                )
                                .await?;
                                let _ = send.finish();
                                return Ok(());
                            }
                        }
                    }
                }

                self.remote_requesters.insert(request_id.clone(), caller_str);
                let cancel = CancellationHandle::new();
                let runtime_req = RuntimeRequest {
                    request_id: request_id.clone(),
                    model_id,
                    input,
                    cancel,
                };
                crate::metrics::RUNTIME_REQUESTS_TOTAL.inc();
                let t0 = std::time::Instant::now();
                if stream {
                    match self.runtime.execute_stream(runtime_req).await {
                        Ok(mut s) => {
                            while let Some(item) = s.next().await {
                                match item {
                                    Ok(chunk) => {
                                        if let Some(ref acc) = chunk.accounting {
                                            crate::metrics::RUNTIME_TOKENS_GENERATED_TOTAL
                                                .inc_by(acc.completion_tokens);
                                        }
                                        write_rpc_frame(
                                            &mut send,
                                            &ComputeRpcResponse::StreamChunk(chunk),
                                        )
                                        .await?;
                                    }
                                    Err(e) => {
                                        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
                                        write_rpc_frame(
                                            &mut send,
                                            &ComputeRpcResponse::Error {
                                                code: "inference_error".into(),
                                                message: e.to_string(),
                                            },
                                        )
                                        .await?;
                                        break;
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
                            write_rpc_frame(
                                &mut send,
                                &ComputeRpcResponse::Error {
                                    code: "backend_error".into(),
                                    message: e.to_string(),
                                },
                            )
                            .await?;
                        }
                    }
                } else {
                    match self.runtime.execute(runtime_req).await {
                        Ok(resp) => {
                            crate::metrics::RUNTIME_TOKENS_GENERATED_TOTAL
                                .inc_by(resp.accounting.completion_tokens);
                            write_rpc_frame(&mut send, &ComputeRpcResponse::InferenceResult(resp))
                                .await?;
                        }
                        Err(e) => {
                            crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
                            write_rpc_frame(
                                &mut send,
                                &ComputeRpcResponse::Error {
                                    code: "inference_error".into(),
                                    message: e.to_string(),
                                },
                            )
                            .await?;
                        }
                    }
                }
                self.remote_requesters.remove(&request_id);
                if let Some(lid) = local_lease_id {
                    let _ = self.admission.release_lease(&lid).await;
                }
                crate::metrics::RUNTIME_EXECUTION_LATENCY_MS
                    .observe(t0.elapsed().as_secs_f64() * 1000.0);
            }
            ComputeRpcRequest::ProvisionVm {
                request_id,
                request,
                lease,
            } => {
                if let Some(ref l) = lease {
                    if let Err(e) = l.verify(local_worker_id.as_deref(), now) {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "invalid_lease".into(),
                                message: e.to_string(),
                            },
                        )
                        .await?;
                        let _ = send.finish();
                        return Ok(());
                    }
                }
                let Some(ref vm_mgr) = self.compute_vm else {
                    write_rpc_frame(
                        &mut send,
                        &ComputeRpcResponse::Error {
                            code: "compute_disabled".into(),
                            message: "Firecracker compute not enabled on peer".into(),
                        },
                    )
                    .await?;
                    let _ = send.finish();
                    return Ok(());
                };
                let ram_bytes = (request.mem_size_mib as u64) * 1024 * 1024;
                let mut acquired_lease: Option<ExecutionLease> = lease;
                if acquired_lease.is_none() {
                    if let Some(ref sk) = self.signing_key {
                        match self
                            .admission
                            .try_acquire_lease(
                                sk,
                                request_id.clone(),
                                request.tenant_id.clone(),
                                None,
                                ram_bytes,
                                1,
                                true,
                                request.lease_duration_secs.saturating_mul(1000),
                                now,
                            )
                            .await
                        {
                            Ok(l) => acquired_lease = Some(l),
                            Err(e) => {
                                write_rpc_frame(
                                    &mut send,
                                    &ComputeRpcResponse::Error {
                                        code: "capacity_exhausted".into(),
                                        message: e.to_string(),
                                    },
                                )
                                .await?;
                                let _ = send.finish();
                                return Ok(());
                            }
                        }
                    }
                }
                let lid = acquired_lease.as_ref().map(|l| l.lease_id.clone());
                match vm_mgr
                    .launch_vm_approved(request, lid.clone(), local_worker_id)
                    .await
                {
                    Ok(rec) => {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::VmInstance {
                                instance: VmPublicInstanceView::from(&rec),
                                lease: acquired_lease,
                            },
                        )
                        .await?;
                    }
                    Err(e) => {
                        if let Some(id) = lid {
                            let _ = self.admission.release_lease(&id).await;
                        }
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "vm_launch_failed".into(),
                                message: e.to_string(),
                            },
                        )
                        .await?;
                    }
                }
            }
            ComputeRpcRequest::GetVmStatus { vm_id, tenant_id } => {
                let Some(ref vm_mgr) = self.compute_vm else {
                    write_rpc_frame(&mut send, &ComputeRpcResponse::VmStatus { instance: None })
                        .await?;
                    let _ = send.finish();
                    return Ok(());
                };
                match vm_mgr.get_instance(&vm_id) {
                    Some(rec) if rec.tenant_id == tenant_id => {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::VmStatus {
                                instance: Some(VmPublicInstanceView::from(&rec)),
                            },
                        )
                        .await?;
                    }
                    Some(_) => {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "unauthorized".into(),
                                message: "Tenant does not own VM instance".into(),
                            },
                        )
                        .await?;
                    }
                    None => {
                        write_rpc_frame(&mut send, &ComputeRpcResponse::VmStatus { instance: None })
                            .await?;
                    }
                }
            }
            ComputeRpcRequest::StopVm { vm_id, tenant_id } => {
                let Some(ref vm_mgr) = self.compute_vm else {
                    write_rpc_frame(
                        &mut send,
                        &ComputeRpcResponse::Error {
                            code: "compute_disabled".into(),
                            message: "Firecracker compute not enabled on peer".into(),
                        },
                    )
                    .await?;
                    let _ = send.finish();
                    return Ok(());
                };
                let Some(existing) = vm_mgr.get_instance(&vm_id) else {
                    write_rpc_frame(
                        &mut send,
                        &ComputeRpcResponse::Error {
                            code: "not_found".into(),
                            message: format!("VM '{}' not found", vm_id),
                        },
                    )
                    .await?;
                    let _ = send.finish();
                    return Ok(());
                };
                if existing.tenant_id != tenant_id {
                    write_rpc_frame(
                        &mut send,
                        &ComputeRpcResponse::Error {
                            code: "unauthorized".into(),
                            message: "Tenant does not own VM instance".into(),
                        },
                    )
                    .await?;
                    let _ = send.finish();
                    return Ok(());
                }
                match vm_mgr.stop_vm(&vm_id).await {
                    Ok(rec) => {
                        if let Some(ref lid) = rec.lease_id {
                            let _ = self.admission.release_lease(lid).await;
                        }
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::VmInstance {
                                instance: VmPublicInstanceView::from(&rec),
                                lease: None,
                            },
                        )
                        .await?;
                    }
                    Err(e) => {
                        write_rpc_frame(
                            &mut send,
                            &ComputeRpcResponse::Error {
                                code: "vm_stop_failed".into(),
                                message: e.to_string(),
                            },
                        )
                        .await?;
                    }
                }
            }
        }
        let _ = send.finish();
        Ok(())
    }
}

impl ProtocolHandler for ComputeProtocolHandler {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let peer = connection.remote_id();
        info!(%peer, "Accepted /cyberfly/compute/1 QUIC connection");
        loop {
            match connection.accept_bi().await {
                Ok((send, recv)) => {
                    let Ok(permit) = self.stream_semaphore.clone().try_acquire_owned() else {
                        warn!(%peer, "Dropped QUIC stream: max concurrent compute streams reached");
                        continue;
                    };
                    let handler = self.clone();
                    tokio::spawn(async move {
                        let _permit = permit;
                        if let Err(e) = handler.handle_stream(peer, send, recv).await {
                            warn!(error = %e, "Compute QUIC stream failed");
                        }
                    });
                }
                Err(_) => break,
            }
        }
        Ok(())
    }
}

/// Client helper: connect to a peer over `/cyberfly/compute/1` and execute a non-streaming RPC.
pub async fn call_remote_compute_unary(
    endpoint: &iroh::Endpoint,
    peer_id: EndpointId,
    request: &ComputeRpcRequest,
) -> Result<ComputeRpcResponse, DbError> {
    let conn = endpoint
        .connect(peer_id, CYBERFLY_COMPUTE_ALPN)
        .await
        .map_err(|e| DbError::NetworkError(format!("QUIC connect to {} failed: {}", peer_id, e)))?;
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| DbError::NetworkError(format!("QUIC open_bi failed: {}", e)))?;
    write_rpc_frame(&mut send, request).await?;
    let _ = send.finish();
    let resp: Option<ComputeRpcResponse> = read_rpc_frame(&mut recv).await?;
    resp.ok_or_else(|| DbError::NetworkError("Remote peer closed QUIC stream without response".into()))
}

/// Client helper: connect over `/cyberfly/compute/1` and open a pre-commit validated `InferenceStream`.
///
/// Reads the first chunk/error frame before returning the stream so callers can perform pre-commit
/// failover across multiple candidate peers before emitting any response tokens to clients.
pub async fn call_remote_compute_stream(
    endpoint: &iroh::Endpoint,
    peer_id: EndpointId,
    request: &ComputeRpcRequest,
) -> Result<crate::inference_runtime::InferenceStream, DbError> {
    let conn = endpoint
        .connect(peer_id, CYBERFLY_COMPUTE_ALPN)
        .await
        .map_err(|e| DbError::NetworkError(format!("QUIC connect to {} failed: {}", peer_id, e)))?;
    let (mut send, mut recv) = conn
        .open_bi()
        .await
        .map_err(|e| DbError::NetworkError(format!("QUIC open_bi failed: {}", e)))?;
    write_rpc_frame(&mut send, request).await?;
    let _ = send.finish();

    let first: ComputeRpcResponse = read_rpc_frame(&mut recv)
        .await?
        .ok_or_else(|| DbError::NetworkError("Remote peer closed stream before first chunk".into()))?;

    let first_item = match first {
        ComputeRpcResponse::StreamChunk(c) => Ok(c),
        ComputeRpcResponse::InferenceResult(resp) => Ok(StreamChunk {
            request_id: resp.request_id,
            index: 0,
            text_delta: match resp.output {
                crate::inference_runtime::InferenceOutput::ChatCompletion { text, .. } => Some(text),
                other => serde_json::to_string(&other).ok(),
            },
            audio_pcm_bytes: None,
            finish_reason: Some("stop".to_string()),
            accounting: Some(resp.accounting),
        }),
        ComputeRpcResponse::Error { message, .. } => {
            return Err(DbError::InternalError(message));
        }
        other => {
            return Err(DbError::NetworkError(format!(
                "Unexpected initial QUIC stream frame: {:?}",
                other
            )));
        }
    };

    let (tx, rx) = tokio::sync::mpsc::channel::<Result<StreamChunk, DbError>>(32);
    tokio::spawn(async move {
        if tx.send(first_item).await.is_err() {
            return;
        }
        loop {
            match read_rpc_frame::<_, ComputeRpcResponse>(&mut recv).await {
                Ok(Some(ComputeRpcResponse::StreamChunk(chunk))) => {
                    let done = chunk.finish_reason.is_some();
                    if tx.send(Ok(chunk)).await.is_err() || done {
                        break;
                    }
                }
                Ok(Some(ComputeRpcResponse::Error { message, .. })) => {
                    let _ = tx.send(Err(DbError::InternalError(message))).await;
                    break;
                }
                Ok(None) => break,
                Ok(Some(_)) => {}
                Err(e) => {
                    let _ = tx.send(Err(e)).await;
                    break;
                }
            }
        }
    });

    Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_key_and_id() -> (SigningKey, String) {
        let mut b = [0u8; 32];
        rand::fill(&mut b);
        let sk = SigningKey::from_bytes(&b);
        let eid = EndpointId::from_bytes(&sk.verifying_key().to_bytes()).unwrap();
        (sk, eid.to_string())
    }

    #[test]
    fn test_signed_advertisement_verification_and_replay_rejection() {
        let (sk, nid) = mk_key_and_id();
        let now = 1_700_000_000_000u64;
        let ad = NodeAdvertisement {
            node_id: nid.clone(),
            region: "in-south".into(),
            platform: ComputeNodePlatform::DesktopServer,
            timestamp_ms: now,
            ttl_ms: 30_000,
            sequence_no: 1,
            cpu_cores: 8,
            free_ram_bytes: 16 * 1024 * 1024 * 1024,
            free_vram_bytes: 8 * 1024 * 1024 * 1024,
            gpu_backends: vec![GpuBackend::Cuda],
            free_inference_slots: 4,
            queue_depth: 0,
            kvm_available: true,
            free_vm_slots: 2,
            models: vec![AdvertisedModelInfo {
                model_id: "gemma-4-e4b-it-qat".into(),
                revision: "unsloth-ud-q4_k_xl".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LlamaCpp,
                quantization: "UD-Q4_K_XL".into(),
                max_context_tokens: Some(32768),
                embedding_dimensions: None,
                languages: vec!["multilingual".into()],
                supports_streaming: true,
                supports_multimodal: true,
                min_ram_bytes: 4_215_695_776,
                min_vram_bytes: 4_500_000_000,
            }],
            pricing: NodePricingSchedule::default(),
        };

        let signed = SignedAdvertisement::sign(&sk, &ad).unwrap();
        let sched = DistributedScheduler::new();
        sched.ingest_signed_advertisement(&signed, now + 1000).unwrap();
        // Replay with same sequence must be rejected
        assert!(sched.ingest_signed_advertisement(&signed, now + 2000).is_err());

        // Candidate scoring matches
        let cands = sched.rank_candidates(
            &SchedulingRequirements {
                model_id: Some("gemma-4-e4b-it-qat".into()),
                require_streaming: true,
                ..Default::default()
            },
            now + 2000,
        );
        assert_eq!(cands.len(), 1);
        assert_eq!(cands[0].node_id, nid);
    }

    #[tokio::test]
    async fn test_lease_admission_atomic_capacity_and_expiry() {
        let (sk, _) = mk_key_and_id();
        let ctrl = LeaseAdmissionController::new(1024, 2, 1);
        let now = 10_000u64;

        let l1 = ctrl
            .try_acquire_lease(&sk, "r1".into(), "c1".into(), Some("m".into()), 600, 1, false, 5000, now)
            .await
            .unwrap();
        assert_eq!(ctrl.free_ram_bytes(), 424);

        // 2nd lease exceeding RAM fails cleanly
        assert!(ctrl
            .try_acquire_lease(&sk, "r2".into(), "c1".into(), Some("m".into()), 600, 1, false, 5000, now)
            .await
            .is_err());

        // Advance time past expiry -> reaps and frees RAM
        let reaped = ctrl.reap_expired(now + 6000).await;
        assert_eq!(reaped, 1);
        assert_eq!(ctrl.free_ram_bytes(), 1024);
        let _ = l1;
    }
}
