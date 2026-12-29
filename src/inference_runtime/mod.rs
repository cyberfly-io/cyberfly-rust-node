//! Unified inference runtime abstraction across native backends.
//!
//! Covers model lifecycle (load/unload/warmup/health), capability & hardware requirement
//! metadata, request execution, streaming, cooperative cancellation, and token/resource accounting.

pub mod llama_backend;
pub mod mithi_tts;
pub mod ncnn_ocr;
pub mod supertonic_tts;
pub mod tts_normalize;
pub mod worker;

use crate::error::DbError;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{Notify, RwLock};

pub type RuntimeFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type InferenceStream = BoxStream<'static, Result<StreamChunk, DbError>>;

/// Logical model family served by the unified inference runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelFamily {
    Llm,
    Embedding,
    Ocr,
    Tts,
    Vision,
    Audio,
}

/// Native inference backend implementation identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendKind {
    LlamaCpp,
    NcnnOcr,
    MithiOnnx,
    SupertonicOnnx,
    GenericOnnx,
    LiteRtLm,
}

/// Model & backend functional capabilities exposed to scheduler and HTTP routers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelCapabilities {
    pub model_id: String,
    pub revision: String,
    pub family: ModelFamily,
    pub backend: BackendKind,
    pub supports_streaming: bool,
    pub supports_multimodal: bool,
    pub supports_structured_json: bool,
    pub supports_tool_calling: bool,
    pub max_context_tokens: Option<u32>,
    pub embedding_dimensions: Option<Vec<u32>>,
    pub languages: Vec<String>,
    pub voices: Vec<String>,
    pub sample_rate_hz: Option<u32>,
    pub license: String,
}

/// Declared hardware footprint for scheduling, placement, and admission control.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HardwareRequirements {
    pub min_ram_bytes: u64,
    pub estimated_kv_bytes: u64,
    pub min_vram_bytes: u64,
    pub disk_bytes: u64,
    pub min_cpu_cores: u32,
    pub supports_cpu: bool,
    pub supports_gpu: bool,
}

impl HardwareRequirements {
    pub fn fits_local_cpu(&self, config: &crate::config::Config) -> bool {
        let (_, available) = crate::hardware::detect_ram();
        let mut budget = available.saturating_sub(config.resources.reserved_system_ram_bytes);
        if config.resources.max_ram_bytes > 0 {
            budget = budget.min(config.resources.max_ram_bytes);
        }
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        self.supports_cpu && cores >= self.min_cpu_cores as usize
            && budget >= self.min_ram_bytes.saturating_add(self.estimated_kv_bytes)
    }

    /// Check whether total available memory meets minimum weight + KV requirements.
    pub fn fits_memory(&self, available_ram_bytes: u64, available_vram_bytes: u64) -> bool {
        let needed = self.min_ram_bytes.saturating_add(self.estimated_kv_bytes);
        if self.supports_gpu && available_vram_bytes >= needed {
            return true;
        }
        self.supports_cpu && available_ram_bytes >= needed
    }
}

/// Health status reported by a loaded backend instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackendHealthState {
    Healthy,
    Degraded,
    Unloaded,
    Unhealthy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackendHealth {
    pub model_id: String,
    pub backend: BackendKind,
    pub state: BackendHealthState,
    pub active_requests: u32,
    pub queued_requests: u32,
    pub total_completed: u64,
    pub total_failed: u64,
    pub last_error: Option<String>,
}

/// Cooperative cancellation handle shared between API handlers, P2P streams, and backends.
#[derive(Debug, Clone, Default)]
pub struct CancellationHandle {
    cancelled: Arc<AtomicBool>,
    notify: Arc<Notify>,
}

impl CancellationHandle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        self.notify.notified().await;
    }
}

/// Chat role for multi-turn LLM inference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatRole {
    System,
    User,
    Assistant,
    Tool,
}

/// Multimodal content part inside a chat message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentPart {
    Text { text: String },
    ImageBase64 { mime_type: String, data_base64: String },
    AudioBase64 { mime_type: String, data_base64: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
    #[serde(default)]
    pub parts: Vec<ContentPart>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: Option<String>,
    pub parameters_json_schema: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SamplingParams {
    pub temperature: f32,
    pub top_p: f32,
    pub top_k: i32,
    pub repeat_penalty: f32,
    pub max_tokens: u32,
    pub seed: Option<u64>,
    #[serde(default)]
    pub stop_sequences: Vec<String>,
    pub json_schema: Option<serde_json::Value>,
    pub json_object: bool,
}

impl Default for SamplingParams {
    fn default() -> Self {
        Self {
            temperature: 0.7,
            top_p: 0.95,
            top_k: 40,
            repeat_penalty: 1.05,
            max_tokens: 1024,
            seed: None,
            stop_sequences: Vec::new(),
            json_schema: None,
            json_object: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingMode {
    Query,
    Document,
    Clustering,
    Classification,
    SemanticSimilarity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioOutputFormat {
    Wav,
    Pcm16,
    PcmF32,
}

/// Request payload dispatched to a loaded inference backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InferenceInput {
    ChatCompletion {
        messages: Vec<ChatMessage>,
        sampling: SamplingParams,
        #[serde(default)]
        tools: Vec<ToolDefinition>,
        stream: bool,
    },
    Embeddings {
        inputs: Vec<String>,
        mode: EmbeddingMode,
        dimensions: Option<u32>,
        #[serde(default)]
        task_prefix: Option<String>,
        #[serde(default)]
        multimodal_parts: Vec<ContentPart>,
    },
    Ocr {
        data: Vec<u8>,
        mime_type: String,
        language: String,
        profile: String,
        is_pdf: bool,
    },
    Tts {
        text: String,
        language: String,
        voice: String,
        speed: f32,
        format: AudioOutputFormat,
        stream: bool,
        #[serde(default)]
        seed: Option<u64>,
        #[serde(default)]
        total_steps: Option<usize>,
    },
    GenericJson {
        payload: serde_json::Value,
    },
}

/// Resource accounting emitted for every completed or aborted request.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TokenAccounting {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub ocr_pages: u32,
    pub tts_chars: u64,
    pub audio_duration_ms: u64,
    pub compute_latency_ms: u64,
}

/// Structured tool invocation returned by an LLM.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallResult {
    pub id: String,
    pub name: String,
    pub arguments_json: String,
}

/// Unified output returned by a backend execution call.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InferenceOutput {
    ChatCompletion {
        text: String,
        finish_reason: String,
        #[serde(default)]
        tool_calls: Vec<ToolCallResult>,
    },
    Embeddings {
        vectors: Vec<Vec<f32>>,
        dimensions: u32,
    },
    Ocr {
        full_text: String,
        lines_json: serde_json::Value,
        pages: u32,
        language: String,
    },
    TtsAudio {
        audio_bytes: Vec<u8>,
        sample_rate_hz: u32,
        channels: u16,
        format: AudioOutputFormat,
        duration_ms: u64,
        #[serde(default)]
        normalized_text: String,
    },
    GenericJson {
        value: serde_json::Value,
    },
}

/// Incremental chunk emitted during streaming inference.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChunk {
    pub request_id: String,
    pub index: u64,
    pub text_delta: Option<String>,
    pub audio_pcm_bytes: Option<Vec<u8>>,
    pub finish_reason: Option<String>,
    pub accounting: Option<TokenAccounting>,
}

/// Execution request envelope passed into `InferenceBackend::execute*`.
#[derive(Debug, Clone)]
pub struct RuntimeRequest {
    pub request_id: String,
    pub model_id: String,
    pub input: InferenceInput,
    pub cancel: CancellationHandle,
}

/// Execution response envelope returned from a backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeResponse {
    pub request_id: String,
    pub model_id: String,
    pub output: InferenceOutput,
    pub accounting: TokenAccounting,
}

/// Specification passed when loading a verified model artifact directory into a backend.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelLoadSpec {
    pub model_id: String,
    pub revision: String,
    pub model_dir: PathBuf,
    pub primary_file: PathBuf,
    pub aux_files: HashMap<String, PathBuf>,
    pub context_length: u32,
    pub threads: u32,
    pub gpu_layers: i32,
    pub use_gpu: bool,
}

/// Common asynchronous interface implemented by every native inference backend.
pub trait InferenceBackend: Send + Sync {
    fn backend_kind(&self) -> BackendKind;
    fn capabilities(&self) -> &ModelCapabilities;
    fn hardware_requirements(&self) -> &HardwareRequirements;

    fn load_model<'a>(&'a self, spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>>;
    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>>;
    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>>;
    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth>;

    fn execute<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<RuntimeResponse, DbError>>;

    fn execute_stream<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<InferenceStream, DbError>>;

    fn cancel_request(&self, request_id: &str) -> bool;
}

struct QueueDepthGuard;

impl QueueDepthGuard {
    fn enter() -> Self {
        crate::metrics::RUNTIME_QUEUE_DEPTH.inc();
        Self
    }
}

impl Drop for QueueDepthGuard {
    fn drop(&mut self) {
        crate::metrics::RUNTIME_QUEUE_DEPTH.dec();
    }
}

struct TrackedStream {
    inner: InferenceStream,
    _guard: QueueDepthGuard,
}

impl futures::Stream for TrackedStream {
    type Item = Result<StreamChunk, DbError>;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.inner.as_mut().poll_next(cx)
    }
}

/// Registry coordinating loaded inference backends and active request cancellation.
pub struct InferenceRuntimeManager {
    backends: RwLock<HashMap<String, Arc<dyn InferenceBackend>>>,
    active_requests: RwLock<HashMap<String, CancellationHandle>>,
}

impl Default for InferenceRuntimeManager {
    fn default() -> Self {
        Self::new()
    }
}

impl InferenceRuntimeManager {
    pub fn new() -> Self {
        Self {
            backends: RwLock::new(HashMap::new()),
            active_requests: RwLock::new(HashMap::new()),
        }
    }

    pub async fn register_backend(&self, model_id: String, backend: Arc<dyn InferenceBackend>) {
        let mut map = self.backends.write().await;
        map.insert(model_id, backend);
        crate::metrics::RUNTIME_LOADED_MODELS.set(map.len() as i64);
    }

    pub async fn unload_backend(&self, model_id: &str) -> Result<(), DbError> {
        let (removed, remaining) = {
            let mut map = self.backends.write().await;
            let removed = map.remove(model_id);
            (removed, map.len() as i64)
        };
        crate::metrics::RUNTIME_LOADED_MODELS.set(remaining);
        if let Some(backend) = removed {
            backend.unload_model().await?;
        }
        Ok(())
    }

    pub async fn get_backend(&self, model_id: &str) -> Option<Arc<dyn InferenceBackend>> {
        self.backends.read().await.get(model_id).cloned()
    }

    pub async fn list_capabilities(&self) -> Vec<ModelCapabilities> {
        let map = self.backends.read().await;
        map.values().map(|b| b.capabilities().clone()).collect()
    }

    pub async fn health_snapshot(&self) -> Vec<BackendHealth> {
        let backends: Vec<_> = self.backends.read().await.values().cloned().collect();
        let mut results = Vec::with_capacity(backends.len());
        for backend in backends {
            results.push(backend.health_check().await);
        }
        results
    }

    /// Execute a single request while tracking cooperative cancellation handle.
    pub async fn execute(&self, request: RuntimeRequest) -> Result<RuntimeResponse, DbError> {
        let backend = self
            .get_backend(&request.model_id)
            .await
            .ok_or_else(|| DbError::NotFound(format!("Model '{}' not loaded", request.model_id)))?;

        let _queue_guard = QueueDepthGuard::enter();
        let req_id = request.request_id.clone();
        self.active_requests
            .write()
            .await
            .insert(req_id.clone(), request.cancel.clone());

        let result = backend.execute(request).await;
        self.active_requests.write().await.remove(&req_id);
        result
    }

    /// Execute a streaming inference request while registering its cooperative cancellation handle.
    pub async fn execute_stream(&self, request: RuntimeRequest) -> Result<InferenceStream, DbError> {
        let backend = self
            .get_backend(&request.model_id)
            .await
            .ok_or_else(|| DbError::NotFound(format!("Model '{}' not loaded", request.model_id)))?;

        let guard = QueueDepthGuard::enter();
        let req_id = request.request_id.clone();
        self.active_requests
            .write()
            .await
            .insert(req_id, request.cancel.clone());

        let stream = backend.execute_stream(request).await?;
        Ok(Box::pin(TrackedStream {
            inner: stream,
            _guard: guard,
        }))
    }

    /// Cancel an in-flight request by ID across registered handles and backends.
    pub async fn cancel(&self, request_id: &str) -> bool {
        let mut cancelled = false;
        if let Some(handle) = self.active_requests.read().await.get(request_id) {
            handle.cancel();
            cancelled = true;
        }
        for backend in self.backends.read().await.values() {
            if backend.cancel_request(request_id) {
                cancelled = true;
            }
        }
        cancelled
    }
}

/// Auto-register and load any verified installed models from `ModelRegistry` into `InferenceRuntimeManager`.
///
/// Missing weights or optional features compiled out do not abort node startup; each backend failure
/// is logged so storage-only and hybrid nodes degrade gracefully.
pub async fn bootstrap_installed_backends(
    registry: &crate::model_registry::ModelRegistry,
    runtime: &InferenceRuntimeManager,
    config: &crate::config::Config,
) -> usize {
    if !config.inference.enabled || config.node.role == crate::config::NodeRole::Storage {
        return 0;
    }
    let Ok(manifests) = registry.list_manifests() else {
        return 0;
    };
    let mut loaded_count = 0usize;

    for manifest in manifests {
        if !config.inference.allowed_models.is_empty()
            && !config
                .inference
                .allowed_models
                .iter()
                .any(|m| m == &manifest.model_id)
        {
            continue;
        }
        let Ok(Some(installed)) = registry.get_installed(&manifest.model_id) else {
            continue;
        };

        let manifest = if installed.active_revision == manifest.revision {
            manifest
        } else {
            let key = format!("{}:{}", manifest.model_id, installed.active_revision);
            match registry.get_manifest(&key) {
                Ok(Some(active)) if active.model_id == installed.model_id
                    && active.revision == installed.active_revision => active,
                _ => {
                    tracing::warn!(model = %manifest.model_id, "Installed revision manifest unavailable");
                    continue;
                }
            }
        };
        if let Err(error) = registry.check_publisher_policy(&manifest) {
            tracing::warn!(model = %manifest.model_id, %error, "Skipping model under current publisher policy");
            continue;
        }
        if !manifest.hardware.fits_local_cpu(config) {
            tracing::info!(model = %manifest.model_id, "Skipping CPU load outside the available resource budget");
            continue;
        }
        if manifest.model_id == "smollm2-135m-instruct" && runtime.get_backend("gemma-4-e4b-it-qat").await.is_some() {
            continue;
        }
        let mut primary_file = installed.install_dir.clone();
        let mut aux_files = HashMap::new();
        for asset in &manifest.files {
            let p = installed.install_dir.join(&asset.relative_path);
            if asset.role == "weights" || asset.role == "det" || asset.role == "det_param" {
                if primary_file == installed.install_dir && p.exists() {
                    primary_file = p.clone();
                }
            }
            if p.exists() {
                aux_files.insert(asset.role.clone(), p);
            }
        }
        if !config.inference.llama.enable_mmproj {
            aux_files.remove("mmproj");
        }
        if !config.inference.llama.enable_speculative {
            aux_files.remove("speculative");
        }

        let spec = ModelLoadSpec {
            model_id: manifest.model_id.clone(),
            revision: manifest.revision.clone(),
            model_dir: installed.install_dir.clone(),
            primary_file,
            aux_files,
            context_length: config.inference.llama.context_length.min(manifest.capabilities.max_context_tokens.unwrap_or(u32::MAX)),
            threads: if config.inference.llama.threads == 0 {
                std::thread::available_parallelism().map_or(1, |n| n.get().min(8) as u32)
            } else {
                config.inference.llama.threads
            },
            gpu_layers: config.inference.llama.gpu_layers,
            use_gpu: config.inference.llama.gpu_layers > 0 || config.inference.ocr.use_vulkan,
        };

        let backend: Option<Arc<dyn InferenceBackend>> = match manifest.capabilities.backend {
            BackendKind::LlamaCpp if config.inference.llama.enabled => Some(Arc::new(
                llama_backend::LlamaCppEngine::new(manifest.capabilities.clone(), manifest.hardware.clone()),
            )),
            BackendKind::NcnnOcr if config.inference.ocr.enabled => {
                let ocr_cfg = ncnn_ocr::OcrPipelineConfig {
                    profile: config.inference.ocr.default_profile.clone(),
                    max_side_len: config.inference.ocr.max_side_len,
                    box_thres: config.inference.ocr.box_threshold,
                    bitmap_thres: config.inference.ocr.bitmap_threshold,
                    unclip_ratio: config.inference.ocr.unclip_ratio,
                    enable_angle_cls: config.inference.ocr.enable_angle_cls,
                    use_vulkan: config.inference.ocr.use_vulkan,
                    pool_size: config.inference.ocr.worker_threads.max(1),
                    max_pdf_pages: config.inference.ocr.max_pdf_pages,
                    ..Default::default()
                };
                Some(Arc::new(ncnn_ocr::NcnnOcrEngine::new(
                    manifest.capabilities.clone(),
                    manifest.hardware.clone(),
                    ocr_cfg,
                )))
            }
            BackendKind::MithiOnnx if config.inference.tts.enabled && config.inference.tts.mithi_enabled => {
                Some(Arc::new(mithi_tts::MithiOnnxEngine::new(
                    manifest.capabilities.clone(),
                    manifest.hardware.clone(),
                )))
            }
            BackendKind::SupertonicOnnx
                if config.inference.tts.enabled && config.inference.tts.supertonic_enabled =>
            {
                Some(Arc::new(supertonic_tts::SupertonicOnnxEngine::new(
                    manifest.capabilities.clone(),
                    manifest.hardware.clone(),
                )))
            }
            _ => None,
        };

        if let Some(eng) = backend {
            match eng.load_model(spec).await {
                Ok(()) => {
                    let _ = eng.warmup().await;
                    runtime.register_backend(manifest.model_id.clone(), Arc::clone(&eng)).await;
                    if manifest.model_id == "pp-ocrv5" {
                        runtime
                            .register_backend("pp-ocrv5-6-ncnn".to_string(), Arc::clone(&eng))
                            .await;
                    }
                    loaded_count += 1;
                    tracing::info!(model_id = %manifest.model_id, "Registered verified local inference backend");
                }
                Err(e) => {
                    tracing::warn!(model_id = %manifest.model_id, error = %e, "Skipped loading installed model on startup");
                }
            }
        }
    }

    loaded_count
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hardware_requirements_fit_memory() {
        let req = HardwareRequirements {
            min_ram_bytes: 4_000_000_000,
            estimated_kv_bytes: 512_000_000,
            min_vram_bytes: 4_512_000_000,
            disk_bytes: 4_200_000_000,
            min_cpu_cores: 4,
            supports_cpu: true,
            supports_gpu: true,
        };
        assert!(!req.fits_memory(4_000_000_000, 0));
        assert!(req.fits_memory(5_000_000_000, 0));
        assert!(req.fits_memory(1_000_000_000, 5_000_000_000));
    }

    #[tokio::test]
    async fn test_cancellation_handle_notifies_waiters() {
        let handle = CancellationHandle::new();
        assert!(!handle.is_cancelled());
        let h2 = handle.clone();
        let waiter = tokio::spawn(async move {
            h2.cancelled().await;
            true
        });
        handle.cancel();
        assert!(handle.is_cancelled());
        assert!(waiter.await.unwrap());
    }
}
