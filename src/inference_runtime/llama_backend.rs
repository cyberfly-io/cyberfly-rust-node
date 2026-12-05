//! Native `llama.cpp` inference backend for Gemma 4 E4B IT QAT & EmbeddingGemma 2.
//!
//! Provides:
//! - Safe GGUF v2/v3 header & metadata inspection for pre-flight compatibility/memory checks
//! - Gemma 4 turn-based chat template formatting, system prompt injection, & tool-call parsing
//! - EmbeddingGemma 2 task-prefix formatting, pooling, Matryoshka dimension slicing & L2 normalization
//! - KV slot management & cooperative cancellation
//! - Native `cyberfly-llama-sys` FFI execution when compiled with `--features inference-llamacpp`

use crate::error::DbError;
use crate::hardware::estimate_llm_memory_bytes;
use crate::inference_runtime::{
    BackendHealth, BackendHealthState, BackendKind, ChatMessage, ChatRole, ContentPart,
    EmbeddingMode, HardwareRequirements, InferenceBackend, InferenceInput, InferenceOutput,
    InferenceStream, ModelCapabilities, ModelLoadSpec, RuntimeFuture, RuntimeRequest,
    RuntimeResponse, SamplingParams, StreamChunk, TokenAccounting, ToolCallResult, ToolDefinition,
};
use futures::stream;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::{BufReader, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use tracing::{info, warn};

/// Metadata extracted safely from a GGUF v2/v3 file header without loading tensor weights.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GgufHeaderSummary {
    pub version: u32,
    pub tensor_count: u64,
    pub kv_count: u64,
    pub architecture: Option<String>,
    pub model_name: Option<String>,
    pub context_length: Option<u32>,
    pub embedding_length: Option<u32>,
    pub block_count: Option<u32>,
    pub head_count_kv: Option<u32>,
    pub file_type: Option<u32>,
    pub has_chat_template: bool,
}

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const MAX_GGUF_STR_BYTES: usize = 2 * 1024 * 1024;
const MAX_GGUF_KV_PARSE: u64 = 4096;

/// Inspect a GGUF file header cleanly, bounded against malformed allocations.
pub fn inspect_gguf_header(path: &Path) -> Result<GgufHeaderSummary, DbError> {
    let f = std::fs::File::open(path)?;
    let mut r = BufReader::new(f);

    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if &magic != GGUF_MAGIC {
        return Err(DbError::InvalidData(format!(
            "File '{}' is not a valid GGUF binary (bad magic)",
            path.display()
        )));
    }

    let version = read_u32_le(&mut r)?;
    if version < 2 || version > 3 {
        return Err(DbError::InvalidData(format!(
            "Unsupported GGUF version {} in '{}'",
            version,
            path.display()
        )));
    }
    let tensor_count = read_u64_le(&mut r)?;
    let kv_count = read_u64_le(&mut r)?;

    let mut summary = GgufHeaderSummary {
        version,
        tensor_count,
        kv_count,
        architecture: None,
        model_name: None,
        context_length: None,
        embedding_length: None,
        block_count: None,
        head_count_kv: None,
        file_type: None,
        has_chat_template: false,
    };

    let limit = kv_count.min(MAX_GGUF_KV_PARSE);
    for _ in 0..limit {
        let key = read_gguf_string(&mut r)?;
        let val_type = read_u32_le(&mut r)?;
        match val_type {
            8 => {
                // STRING
                let s = read_gguf_string(&mut r)?;
                if key == "general.architecture" {
                    summary.architecture = Some(s);
                } else if key == "general.name" {
                    summary.model_name = Some(s);
                } else if key == "tokenizer.chat_template" {
                    summary.has_chat_template = !s.is_empty();
                }
            }
            4 => {
                // UINT32
                let v = read_u32_le(&mut r)?;
                if key.ends_with(".context_length") {
                    summary.context_length = Some(v);
                } else if key.ends_with(".embedding_length") {
                    summary.embedding_length = Some(v);
                } else if key.ends_with(".block_count") {
                    summary.block_count = Some(v);
                } else if key.ends_with(".attention.head_count_kv") {
                    summary.head_count_kv = Some(v);
                } else if key == "general.file_type" {
                    summary.file_type = Some(v);
                }
            }
            9 => {
                // ARRAY: cannot skip cheaply if huge; stop header scan safely once core keys read
                let elem_type = read_u32_le(&mut r)?;
                let len = read_u64_le(&mut r)?;
                if !skip_gguf_array(&mut r, elem_type, len)? {
                    break;
                }
            }
            other => {
                if !skip_gguf_scalar(&mut r, other)? {
                    break;
                }
            }
        }
    }

    Ok(summary)
}

fn read_u32_le<R: Read>(r: &mut R) -> Result<u32, DbError> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64_le<R: Read>(r: &mut R) -> Result<u64, DbError> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_gguf_string<R: Read>(r: &mut R) -> Result<String, DbError> {
    let len = read_u64_le(r)? as usize;
    if len > MAX_GGUF_STR_BYTES {
        return Err(DbError::InvalidData(format!(
            "GGUF string length {} exceeds bound",
            len
        )));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn scalar_byte_width(val_type: u32) -> Option<usize> {
    match val_type {
        0 | 1 | 7 => Some(1),  // u8, i8, bool
        2 | 3 => Some(2),      // u16, i16
        4 | 5 | 6 => Some(4),  // u32, i32, f32
        10 | 11 | 12 => Some(8), // u64, i64, f64
        _ => None,
    }
}

fn skip_gguf_scalar<R: Read>(r: &mut R, val_type: u32) -> Result<bool, DbError> {
    let Some(w) = scalar_byte_width(val_type) else {
        return Ok(false);
    };
    let mut buf = [0u8; 8];
    r.read_exact(&mut buf[..w])?;
    Ok(true)
}

fn skip_gguf_array<R: Read>(r: &mut R, elem_type: u32, len: u64) -> Result<bool, DbError> {
    if len > 262_144 {
        return Ok(false);
    }
    if elem_type == 8 {
        for _ in 0..len {
            let _ = read_gguf_string(r)?;
        }
        return Ok(true);
    }
    let Some(w) = scalar_byte_width(elem_type) else {
        return Ok(false);
    };
    let total = (len as usize).saturating_mul(w);
    let mut remaining = total;
    let mut sink = [0u8; 4096];
    while remaining > 0 {
        let chunk = remaining.min(sink.len());
        r.read_exact(&mut sink[..chunk])?;
        remaining -= chunk;
    }
    Ok(true)
}

/// Escape Gemma 4 control / turn / multimodal marker tokens in untrusted text payloads
/// to prevent turn injection or multimodal marker desync.
pub fn sanitize_gemma4_user_text(input: &str) -> String {
    input
        .replace("<bos>", "")
        .replace("<eos>", "")
        .replace("<|turn>", "<\\|turn>")
        .replace("<turn|>", "<turn\\|>")
        .replace("<|image|>", "<\\|image|>")
        .replace("<|audio|>", "<\\|audio|>")
        .replace("<tool_response>", "<\\tool_response>")
        .replace("</tool_response>", "<\\/tool_response>")
}

/// Format multi-turn messages using Gemma 4 turn tokens (`<|turn>` / `<turn|>`)
/// with optional system instructions, tool declarations, and multimodal `<|image|>` / `<|audio|>` markers.
pub fn format_gemma4_prompt(
    messages: &[ChatMessage],
    tools: &[ToolDefinition],
    force_json: bool,
) -> String {
    let mut out = String::from("<bos>");
    let mut system_blocks: Vec<String> = Vec::new();
    for msg in messages {
        if msg.role == ChatRole::System && !msg.content.trim().is_empty() {
            system_blocks.push(sanitize_gemma4_user_text(msg.content.trim()));
        }
    }
    if !tools.is_empty() {
        let tools_json = serde_json::to_string(tools).unwrap_or_else(|_| "[]".to_string());
        system_blocks.push(format!(
            "You may call functions using JSON blocks wrapped in <tool_call>{{\"name\":...,\"arguments\":{{...}}}}</tool_call>. Available tools: {}",
            tools_json
        ));
    }
    if force_json {
        system_blocks.push("Respond strictly with valid JSON matching the requested schema.".to_string());
    }

    let mut injected_system = system_blocks.is_empty();
    let merged_system = system_blocks.join("\n\n");

    for msg in messages {
        if msg.role == ChatRole::System {
            continue;
        }
        let role_tag = match msg.role {
            ChatRole::User | ChatRole::Tool => "user",
            ChatRole::Assistant => "model",
            ChatRole::System => unreachable!(),
        };
        out.push_str("<|turn>");
        out.push_str(role_tag);
        out.push('\n');

        if role_tag == "user" && !injected_system {
            out.push_str(&merged_system);
            out.push_str("\n\n");
            injected_system = true;
        }

        if msg.role == ChatRole::Tool {
            out.push_str("<tool_response>");
        }
        if msg.parts.is_empty() {
            out.push_str(&sanitize_gemma4_user_text(&msg.content));
        } else {
            for part in &msg.parts {
                match part {
                    ContentPart::Text { text } => out.push_str(&sanitize_gemma4_user_text(text)),
                    ContentPart::ImageBase64 { .. } => out.push_str("<|image|>"),
                    ContentPart::AudioBase64 { .. } => out.push_str("<|audio|>"),
                }
            }
            if !msg.content.is_empty() {
                out.push_str(&sanitize_gemma4_user_text(&msg.content));
            }
        }
        if msg.role == ChatRole::Tool {
            out.push_str("</tool_response>");
        }
        out.push_str("<turn|>\n");
    }

    if !injected_system {
        out.push_str("<|turn>user\n");
        out.push_str(&merged_system);
        out.push_str("<turn|>\n");
    }

    out.push_str("<|turn>model\n");
    out
}

/// Extract structured `<tool_call>...</tool_call>` invocations emitted by an LLM response.
pub fn parse_tool_calls(text: &str) -> (String, Vec<ToolCallResult>) {
    let mut calls = Vec::new();
    let mut clean = String::new();
    let mut rest = text;
    let mut idx = 0usize;

    while let Some(start) = rest.find("<tool_call>") {
        clean.push_str(&rest[..start]);
        let after_start = &rest[start + "<tool_call>".len()..];
        if let Some(end) = after_start.find("</tool_call>") {
            let raw_json = after_start[..end].trim();
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw_json) {
                if let Some(name) = val.get("name").and_then(|v| v.as_str()) {
                    let args = val
                        .get("arguments")
                        .map(|a| a.to_string())
                        .unwrap_or_else(|| "{}".to_string());
                    idx += 1;
                    calls.push(ToolCallResult {
                        id: format!("call_{}", idx),
                        name: name.to_string(),
                        arguments_json: args,
                    });
                }
            }
            rest = &after_start[end + "</tool_call>".len()..];
        } else {
            clean.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    clean.push_str(rest);
    (clean.trim().to_string(), calls)
}

/// Format input text with EmbeddingGemma 2 task-specific prefixes.
pub fn format_embeddinggemma_input(
    text: &str,
    mode: EmbeddingMode,
    custom_prefix: Option<&str>,
) -> Result<String, DbError> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(DbError::InvalidData("Embedding input text cannot be empty".into()));
    }
    if trimmed.len() > 64 * 1024 {
        return Err(DbError::InvalidData(
            "Embedding input text exceeds 64 KiB character limit".into(),
        ));
    }
    if let Some(prefix) = custom_prefix {
        return Ok(format!("{}{}", prefix, trimmed));
    }
    let prefix = match mode {
        EmbeddingMode::Query => "task: search result | query: ",
        EmbeddingMode::Document => "title: none | text: ",
        EmbeddingMode::Clustering => "task: clustering | query: ",
        EmbeddingMode::Classification => "task: classification | query: ",
        EmbeddingMode::SemanticSimilarity => "task: sentence similarity | query: ",
    };
    Ok(format!("{}{}", prefix, trimmed))
}

/// Truncate an embedding vector to optional Matryoshka dimension `target_dim` and apply L2 normalization.
pub fn l2_normalize_and_truncate(
    mut vec: Vec<f32>,
    target_dim: Option<u32>,
) -> Result<Vec<f32>, DbError> {
    if vec.is_empty() {
        return Err(DbError::InvalidData("Empty embedding vector".into()));
    }
    if let Some(dim) = target_dim {
        let d = dim as usize;
        if d == 0 || d > vec.len() {
            return Err(DbError::InvalidData(format!(
                "Requested embedding dimension {} out of range (1..={})",
                d,
                vec.len()
            )));
        }
        vec.truncate(d);
    }
    let norm_sq: f64 = vec.iter().map(|&v| (v as f64) * (v as f64)).sum();
    let norm = norm_sq.sqrt();
    if norm > 1e-12 {
        for v in &mut vec {
            *v = ((*v as f64) / norm) as f32;
        }
    }
    Ok(vec)
}

/// Mean-pool token embeddings `[n_tokens * dim]` into a single `dim`-length vector.
pub fn mean_pool_embeddings(token_vectors: &[f32], dim: usize) -> Result<Vec<f32>, DbError> {
    if dim == 0 || token_vectors.is_empty() || token_vectors.len() % dim != 0 {
        return Err(DbError::InvalidData(
            "Invalid token embedding buffer dimensions for mean pooling".into(),
        ));
    }
    let n_tokens = token_vectors.len() / dim;
    let mut pooled = vec![0.0f64; dim];
    for t in 0..n_tokens {
        let row = &token_vectors[t * dim..(t + 1) * dim];
        for (i, &val) in row.iter().enumerate() {
            pooled[i] += val as f64;
        }
    }
    let denom = n_tokens as f64;
    Ok(pooled.into_iter().map(|v| (v / denom) as f32).collect())
}

/// Manages KV sequence slots for continuous batching and clean sequence cleanup.
pub struct KvSlotAllocator {
    free_slots: Mutex<VecDeque<i32>>,
    max_slots: u32,
}

impl KvSlotAllocator {
    pub fn new(max_slots: u32) -> Self {
        let max_slots = max_slots.max(1);
        let free_slots = (0..max_slots as i32).collect();
        Self {
            free_slots: Mutex::new(free_slots),
            max_slots,
        }
    }

    pub async fn acquire(&self) -> Result<i32, DbError> {
        self.free_slots
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| DbError::ResourceExhausted("All KV sequence slots busy".into()))
    }

    pub async fn release(&self, slot: i32) {
        if slot >= 0 && (slot as u32) < self.max_slots {
            self.free_slots.lock().await.push_back(slot);
        }
    }
}

struct LoadedLlamaState {
    spec: ModelLoadSpec,
    gguf: GgufHeaderSummary,
    #[cfg(feature = "inference-llamacpp")]
    model: Arc<cyberfly_llama_sys::LlamaModel>,
    #[cfg(feature = "inference-llamacpp")]
    mmproj: Option<Arc<std::sync::Mutex<cyberfly_llama_sys::MtmdContext>>>,
}

/// Native `llama.cpp` inference backend covering Gemma 4 IT QAT & EmbeddingGemma 2.
pub struct LlamaCppBackend {
    static_capabilities: ModelCapabilities,
    static_hardware: HardwareRequirements,
    capabilities: RwLock<ModelCapabilities>,
    hardware: RwLock<HardwareRequirements>,
    state: RwLock<Option<LoadedLlamaState>>,
    kv_slots: Arc<KvSlotAllocator>,
    active_requests: Arc<AtomicU32>,
    total_completed: Arc<AtomicU64>,
    total_failed: Arc<AtomicU64>,
    last_error: RwLock<Option<String>>,
    cancel_flags: Arc<RwLock<HashMap<String, Arc<AtomicBool>>>>,
    warmup_done: AtomicBool,
}

impl LlamaCppBackend {
    pub fn new(capabilities: ModelCapabilities, hardware: HardwareRequirements) -> Self {
        let slots = if capabilities.model_id == "smollm2-135m-instruct" { 1 } else { 4 };
        Self {
            static_capabilities: capabilities.clone(),
            static_hardware: hardware.clone(),
            capabilities: RwLock::new(capabilities),
            hardware: RwLock::new(hardware),
            state: RwLock::new(None),
            kv_slots: Arc::new(KvSlotAllocator::new(slots)),
            active_requests: Arc::new(AtomicU32::new(0)),
            total_completed: Arc::new(AtomicU64::new(0)),
            total_failed: Arc::new(AtomicU64::new(0)),
            last_error: RwLock::new(None),
            cancel_flags: Arc::new(RwLock::new(HashMap::new())),
            warmup_done: AtomicBool::new(false),
        }
    }

    pub async fn dynamic_hardware(&self) -> HardwareRequirements {
        self.hardware.read().await.clone()
    }

    async fn record_failure(&self, msg: &str) {
        self.total_failed.fetch_add(1, Ordering::Relaxed);
        *self.last_error.write().await = Some(msg.to_string());
    }
}

impl InferenceBackend for LlamaCppBackend {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::LlamaCpp
    }

    fn capabilities(&self) -> &ModelCapabilities {
        &self.static_capabilities
    }

    fn hardware_requirements(&self) -> &HardwareRequirements {
        &self.static_hardware
    }

    fn load_model<'a>(&'a self, spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            let gguf = inspect_gguf_header(&spec.primary_file)?;
            let weight_bytes = std::fs::metadata(&spec.primary_file)?.len();
            let mmproj_bytes = spec
                .aux_files
                .get("mmproj")
                .and_then(|p| std::fs::metadata(p).ok())
                .map(|m| m.len())
                .unwrap_or(0);

            let layers = gguf.block_count.unwrap_or(32);
            let kv_heads = gguf.head_count_kv.unwrap_or(4);
            let est_total = estimate_llm_memory_bytes(
                weight_bytes,
                mmproj_bytes,
                layers,
                kv_heads,
                256,
                spec.context_length.max(2048),
                4,
                2,
            );
            {
                let mut hw = self.hardware.write().await;
                hw.min_ram_bytes = weight_bytes.saturating_add(mmproj_bytes);
                hw.estimated_kv_bytes = est_total.saturating_sub(hw.min_ram_bytes);
            }

            #[cfg(feature = "inference-llamacpp")]
            {
                let model = cyberfly_llama_sys::LlamaModel::load_from_file(
                    &spec.primary_file,
                    spec.gpu_layers,
                )
                .map_err(|e| DbError::InternalError(e.to_string()))?;

                let mmproj = if let Some(mm_path) = spec.aux_files.get("mmproj") {
                    Some(Arc::new(std::sync::Mutex::new(
                        cyberfly_llama_sys::MtmdContext::load(
                            mm_path,
                            model.clone(),
                            spec.threads.max(1) as i32,
                            spec.use_gpu,
                        )
                        .map_err(|e| DbError::InternalError(e.to_string()))?,
                    )))
                } else {
                    None
                };

                info!(
                    model_id = %spec.model_id,
                    arch = ?gguf.architecture,
                    n_ctx_train = model.n_ctx_train(),
                    "Loaded native llama.cpp model via FFI"
                );
                *self.state.write().await = Some(LoadedLlamaState {
                    spec,
                    gguf,
                    model,
                    mmproj,
                });
            }

            #[cfg(not(feature = "inference-llamacpp"))]
            {
                info!(
                    model_id = %spec.model_id,
                    arch = ?gguf.architecture,
                    "Inspected GGUF header (native FFI execution requires `--features inference-llamacpp`)"
                );
                *self.state.write().await = Some(LoadedLlamaState { spec, gguf });
            }

            Ok(())
        })
    }

    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            *self.state.write().await = None;
            self.warmup_done.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            let guard = self.state.read().await;
            if guard.is_none() {
                return Err(DbError::InvalidOperation("Model must be loaded before warmup".into()));
            }
            self.warmup_done.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth> {
        Box::pin(async move {
            let cap = self.capabilities.read().await;
            let loaded = self.state.read().await.is_some();
            BackendHealth {
                model_id: cap.model_id.clone(),
                backend: BackendKind::LlamaCpp,
                state: if loaded {
                    BackendHealthState::Healthy
                } else {
                    BackendHealthState::Unloaded
                },
                active_requests: self.active_requests.load(Ordering::Relaxed),
                queued_requests: 0,
                total_completed: self.total_completed.load(Ordering::Relaxed),
                total_failed: self.total_failed.load(Ordering::Relaxed),
                last_error: self.last_error.read().await.clone(),
            }
        })
    }

    fn execute<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<RuntimeResponse, DbError>> {
        Box::pin(async move {
            self.active_requests.fetch_add(1, Ordering::Relaxed);
            let _slot = match self.kv_slots.acquire().await {
                Ok(s) => s,
                Err(e) => {
                    self.active_requests.fetch_sub(1, Ordering::Relaxed);
                    self.record_failure(&e.to_string()).await;
                    return Err(e);
                }
            };

            let res = self.execute_inner(request).await;
            self.kv_slots.release(_slot).await;
            self.active_requests.fetch_sub(1, Ordering::Relaxed);

            match &res {
                Ok(_) => {
                    self.total_completed.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    self.record_failure(&e.to_string()).await;
                }
            }
            res
        })
    }

    fn execute_stream<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<InferenceStream, DbError>> {
        Box::pin(async move {
            #[cfg(feature = "inference-llamacpp")]
            if let InferenceInput::ChatCompletion {
                messages,
                sampling,
                tools,
                ..
            } = request.input.clone()
            {
                let req_id = request.request_id.clone();
                let (tx, rx) = mpsc::channel::<Result<StreamChunk, DbError>>(32);
                let slot = self.kv_slots.acquire().await?;
                let guard = self.state.read().await;
                let state = match guard.as_ref() {
                    Some(s) => s,
                    None => {
                        drop(guard);
                        self.kv_slots.release(slot).await;
                        return Err(DbError::NotFound(format!(
                            "Model '{}' is not loaded",
                            request.model_id
                        )));
                    }
                };
                let model = state.model.clone();
                let mmproj = state.mmproj.clone();
                let ctx_len = state.spec.context_length.max(512);
                let n_threads = state.spec.threads.max(1) as i32;
                let cancel = request.cancel.clone();
                drop(guard);

                self.active_requests.fetch_add(1, Ordering::Relaxed);
                let cancel_flag = Arc::new(AtomicBool::new(false));
                self.cancel_flags
                    .write()
                    .await
                    .insert(req_id.clone(), Arc::clone(&cancel_flag));

                // Propagate external per-flag cancellation into CancellationHandle
                let poll_cancel = cancel.clone();
                let poll_flag = Arc::clone(&cancel_flag);
                tokio::spawn(async move {
                    while !poll_cancel.is_cancelled() {
                        if poll_flag.load(Ordering::SeqCst) {
                            poll_cancel.cancel();
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
                    }
                });

                let kv_slots = Arc::clone(&self.kv_slots);
                let active_ctr = Arc::clone(&self.active_requests);
                let completed_ctr = Arc::clone(&self.total_completed);
                let failed_ctr = Arc::clone(&self.total_failed);
                let cancel_flags_map = Arc::clone(&self.cancel_flags);
                let cleanup_req_id = req_id.clone();

                tokio::spawn(async move {
                    let t0 = std::time::Instant::now();
                    let run_res = run_llama_chat_blocking(
                        req_id,
                        model,
                        mmproj,
                        messages,
                        tools,
                        sampling,
                        ctx_len,
                        n_threads,
                        cancel,
                        Some(tx),
                        t0,
                    )
                    .await;
                    match run_res {
                        Ok(_) => {
                            completed_ctr.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {
                            failed_ctr.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    cancel_flags_map.write().await.remove(&cleanup_req_id);
                    active_ctr.fetch_sub(1, Ordering::Relaxed);
                    kv_slots.release(slot).await;
                });

                return Ok(Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx)) as InferenceStream);
            }

            let req_id = request.request_id.clone();
            let resp = self.execute(request).await?;
            let text = match resp.output {
                InferenceOutput::ChatCompletion { text, .. } => text,
                other => serde_json::to_string(&other)?,
            };
            let chunk = StreamChunk {
                request_id: req_id,
                index: 0,
                text_delta: Some(text),
                audio_pcm_bytes: None,
                finish_reason: Some("stop".to_string()),
                accounting: Some(resp.accounting),
            };
            Ok(Box::pin(stream::once(async move { Ok(chunk) })) as InferenceStream)
        })
    }

    fn cancel_request(&self, request_id: &str) -> bool {
        if let Ok(flags) = self.cancel_flags.try_read() {
            if let Some(flag) = flags.get(request_id) {
                flag.store(true, Ordering::SeqCst);
                return true;
            }
        }
        false
    }
}

/// Ergonomic concrete backend wrapper storing immutable `ModelCapabilities` & `HardwareRequirements`
/// directly at initialization while keeping dynamic runtime state interior-mutable.
pub struct LlamaCppEngine {
    capabilities: ModelCapabilities,
    hardware: HardwareRequirements,
    inner: LlamaCppBackend,
}

impl LlamaCppEngine {
    pub fn new(capabilities: ModelCapabilities, hardware: HardwareRequirements) -> Self {
        Self {
            capabilities: capabilities.clone(),
            hardware: hardware.clone(),
            inner: LlamaCppBackend::new(capabilities, hardware),
        }
    }
}

impl InferenceBackend for LlamaCppEngine {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::LlamaCpp
    }

    fn capabilities(&self) -> &ModelCapabilities {
        &self.capabilities
    }

    fn hardware_requirements(&self) -> &HardwareRequirements {
        &self.hardware
    }

    fn load_model<'a>(&'a self, spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>> {
        self.inner.load_model(spec)
    }

    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        self.inner.unload_model()
    }

    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        self.inner.warmup()
    }

    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth> {
        self.inner.health_check()
    }

    fn execute<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<RuntimeResponse, DbError>> {
        self.inner.execute(request)
    }

    fn execute_stream<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<InferenceStream, DbError>> {
        self.inner.execute_stream(request)
    }

    fn cancel_request(&self, request_id: &str) -> bool {
        self.inner.cancel_request(request_id)
    }
}

impl LlamaCppBackend {
    async fn execute_inner(&self, request: RuntimeRequest) -> Result<RuntimeResponse, DbError> {
        if request.cancel.is_cancelled() {
            return Err(DbError::InvalidOperation("Request cancelled before execution".into()));
        }

        let start = std::time::Instant::now();
        let guard = self.state.read().await;
        let state = guard.as_ref().ok_or_else(|| {
            DbError::NotFound(format!("Model '{}' is not loaded", request.model_id))
        })?;

        #[cfg(not(feature = "inference-llamacpp"))]
        {
            let _ = (&state.gguf, &state.spec);
            return Err(DbError::ConfigError(format!(
                "Native llama.cpp inference for '{}' requires building with `--features inference-llamacpp` and LLAMA_CPP_DIR/LLAMA_LIB_DIR",
                request.model_id
            )));
        }

        #[cfg(feature = "inference-llamacpp")]
        {
            use cyberfly_llama_sys::{ffi, LlamaContext};

            let model = state.model.clone();
            let mmproj = state.mmproj.clone();
            let ctx_len = state.spec.context_length.max(512);
            let n_threads = state.spec.threads.max(1) as i32;
            let cancel = request.cancel.clone();

            match request.input {
                InferenceInput::ChatCompletion {
                    messages,
                    sampling,
                    tools,
                    ..
                } => {
                    let (raw_text, prompt_tokens, completion_tokens, mut finish_reason) =
                        run_llama_chat_blocking(
                            request.request_id.clone(),
                            model,
                            mmproj,
                            messages,
                            tools,
                            sampling,
                            ctx_len,
                            n_threads,
                            cancel,
                            None,
                            start,
                        )
                        .await?;
                    let (clean_text, tool_calls) = parse_tool_calls(&raw_text);
                    if !tool_calls.is_empty() {
                        finish_reason = "tool_calls".to_string();
                    }

                    let latency_ms = start.elapsed().as_millis() as u64;
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::ChatCompletion {
                            text: clean_text,
                            finish_reason,
                            tool_calls,
                        },
                        accounting: TokenAccounting {
                            prompt_tokens,
                            completion_tokens,
                            total_tokens: prompt_tokens + completion_tokens,
                            compute_latency_ms: latency_ms,
                            ..Default::default()
                        },
                    })
                }
                InferenceInput::Embeddings {
                    inputs,
                    mode,
                    dimensions,
                    task_prefix,
                    ..
                } => {
                    let mut formatted = Vec::with_capacity(inputs.len());
                    for inp in &inputs {
                        formatted.push(format_embeddinggemma_input(
                            inp,
                            mode,
                            task_prefix.as_deref(),
                        )?);
                    }
                    let res = tokio::task::spawn_blocking(move || -> Result<(Vec<Vec<f32>>, u64), DbError> {
                        let mut ctx = LlamaContext::new(
                            model.clone(),
                            ctx_len,
                            512,
                            n_threads,
                            true,
                            ffi::llama_pooling_type::Mean,
                            1,
                        )
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let mut vectors = Vec::with_capacity(formatted.len());
                        let mut total_tokens = 0u64;

                        for text in formatted {
                            if cancel.is_cancelled() {
                                return Err(DbError::InvalidOperation("Embedding request cancelled".into()));
                            }
                            let tokens = model
                                .tokenize(&text, true, true)
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            total_tokens += tokens.len() as u64;
                            ctx.clear_kv_seq(0);
                            ctx.decode_tokens(&tokens, 0, 0, false)
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let raw_vec = ctx.get_embeddings_seq(0).ok_or_else(|| {
                                DbError::InternalError("Missing pooled embedding output".into())
                            })?;
                            vectors.push(l2_normalize_and_truncate(raw_vec, dimensions)?);
                        }
                        Ok((vectors, total_tokens))
                    })
                    .await
                    .map_err(|e| DbError::InternalError(format!("llama embed join error: {}", e)))??;

                    let (vectors, prompt_tokens) = res;
                    let out_dim = vectors.first().map(|v| v.len() as u32).unwrap_or(0);
                    let latency_ms = start.elapsed().as_millis() as u64;
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::Embeddings {
                            vectors,
                            dimensions: out_dim,
                        },
                        accounting: TokenAccounting {
                            prompt_tokens,
                            total_tokens: prompt_tokens,
                            compute_latency_ms: latency_ms,
                            ..Default::default()
                        },
                    })
                }
                other => Err(DbError::InvalidData(format!(
                    "Unsupported input kind for LlamaCppBackend: {:?}",
                    other
                ))),
            }
        }
    }
}

#[cfg(feature = "inference-llamacpp")]
#[allow(clippy::too_many_arguments)]
async fn run_llama_chat_blocking(
    request_id: String,
    model: Arc<cyberfly_llama_sys::LlamaModel>,
    mmproj: Option<Arc<std::sync::Mutex<cyberfly_llama_sys::MtmdContext>>>,
    messages: Vec<ChatMessage>,
    tools: Vec<ToolDefinition>,
    sampling: SamplingParams,
    ctx_len: u32,
    n_threads: i32,
    cancel: crate::inference_runtime::CancellationHandle,
    stream_tx: Option<mpsc::Sender<Result<StreamChunk, DbError>>>,
    start: std::time::Instant,
) -> Result<(String, u64, u64, String), DbError> {
    use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
    use cyberfly_llama_sys::{ffi, LlamaContext, LlamaSamplerChain, MtmdBitmap, MtmdContext};

    let prompt = if model.chat_template().is_some_and(|template| template.contains("<|im_start|>")) {
        if !tools.is_empty() || messages.iter().any(|m| m.parts.iter().any(|part| !matches!(part, ContentPart::Text { .. }))) {
            return Err(DbError::InvalidData("This chat model accepts text messages only".into()));
        }
        let mut prompt = String::new();
        for message in &messages {
            let role = match message.role {
                ChatRole::User => "user", ChatRole::Assistant => "assistant",
                ChatRole::System => "system", ChatRole::Tool => return Err(DbError::InvalidData("Tool messages unsupported".into())),
            };
            let content = message.content.replace("<|im_start|>", "").replace("<|im_end|>", "").replace("<|endoftext|>", "");
            prompt.push_str(&format!("<|im_start|>{role}\n{content}<|im_end|>\n"));
        }
        prompt.push_str("<|im_start|>assistant\n");
        prompt
    } else {
        format_gemma4_prompt(&messages, &tools, sampling.json_object || sampling.json_schema.is_some())
    };

    tokio::task::spawn_blocking(move || -> Result<(String, u64, u64, String), DbError> {
        let mut ctx = LlamaContext::new(
            model.clone(),
            ctx_len,
            512,
            n_threads,
            false,
            ffi::llama_pooling_type::Unspecified,
            1,
        )
        .map_err(|e| DbError::InternalError(e.to_string()))?;
        let mut sampler = LlamaSamplerChain::build(
            sampling.temperature,
            sampling.top_k,
            sampling.top_p,
            sampling.seed.map(|s| s as u32),
        )
        .map_err(|e| DbError::InternalError(e.to_string()))?;

        // Collect any multimodal bitmaps if media parts were supplied alongside `mmproj`
        let mut bitmaps: Vec<MtmdBitmap> = Vec::new();
        for msg in &messages {
            for part in &msg.parts {
                match part {
                    ContentPart::ImageBase64 { data_base64, .. } => {
                        const MAX_MM_IMAGE_BYTES: usize = 16 * 1024 * 1024;
                        const MAX_MM_IMAGE_PIXELS: u64 = 16_000_000;
                        const MAX_MM_IMAGE_DIM: u32 = 8192;
                        if data_base64.len() > MAX_MM_IMAGE_BYTES * 2 {
                            return Err(DbError::InvalidData(
                                "Multimodal base64 image payload exceeds limit".into(),
                            ));
                        }
                        let bytes = BASE64
                            .decode(data_base64.trim())
                            .map_err(|e| DbError::InvalidData(format!("Invalid base64 image: {}", e)))?;
                        let img = crate::security::decode_image_bounded(
                            &bytes,
                            MAX_MM_IMAGE_BYTES,
                            MAX_MM_IMAGE_PIXELS,
                            MAX_MM_IMAGE_DIM,
                        )?
                        .to_rgb8();
                        bitmaps.push(
                            MtmdBitmap::from_rgb(img.width(), img.height(), img.as_raw())
                                .map_err(|e| DbError::InternalError(e.to_string()))?,
                        );
                    }
                    ContentPart::AudioBase64 { data_base64, .. } => {
                        const MAX_MM_AUDIO_BYTES: usize = 32 * 1024 * 1024;
                        const MAX_MM_AUDIO_SAMPLES: usize = 48_000 * 120;
                        if data_base64.len() > MAX_MM_AUDIO_BYTES * 2 {
                            return Err(DbError::InvalidData(
                                "Multimodal base64 audio payload exceeds limit".into(),
                            ));
                        }
                        let bytes = BASE64
                            .decode(data_base64.trim())
                            .map_err(|e| DbError::InvalidData(format!("Invalid base64 audio: {}", e)))?;
                        if bytes.len() > MAX_MM_AUDIO_BYTES {
                            return Err(DbError::InvalidData(
                                "Audio WAV payload exceeds 32 MiB limit".into(),
                            ));
                        }
                        let mut cursor = std::io::Cursor::new(&bytes);
                        let mut reader = hound::WavReader::new(&mut cursor)
                            .map_err(|e| DbError::InvalidData(format!("WAV audio decode failed: {}", e)))?;
                        let spec = reader.spec();
                        let sample_count = reader.duration() as usize * (spec.channels.max(1) as usize);
                        if sample_count > MAX_MM_AUDIO_SAMPLES {
                            return Err(DbError::InvalidData(
                                "Audio duration/samples exceed safety limit".into(),
                            ));
                        }
                        let pcm: Vec<f32> = match spec.sample_format {
                            hound::SampleFormat::Float => reader
                                .samples::<f32>()
                                .take(MAX_MM_AUDIO_SAMPLES)
                                .filter_map(Result::ok)
                                .collect(),
                            hound::SampleFormat::Int => {
                                let scale = ((1i64 << (spec.bits_per_sample.saturating_sub(1))) as f32).max(1.0);
                                reader
                                    .samples::<i32>()
                                    .take(MAX_MM_AUDIO_SAMPLES)
                                    .filter_map(Result::ok)
                                    .map(|s| s as f32 / scale)
                                    .collect()
                            }
                        };
                        bitmaps.push(
                            MtmdBitmap::from_audio_f32(&pcm)
                                .map_err(|e| DbError::InternalError(e.to_string()))?,
                        );
                    }
                    ContentPart::Text { .. } => {}
                }
            }
        }

        let (mut pos, prompt_tokens) = if !bitmaps.is_empty() {
            let mm_arc = mmproj.as_ref().ok_or_else(|| {
                DbError::ConfigError("Multimodal inputs supplied without loaded `mmproj` asset".into())
            })?;
            let marker = MtmdContext::default_marker();
            let mm_prompt = prompt
                .replace("<|image|>", marker)
                .replace("<|audio|>", marker);
            let mut mm_guard = mm_arc
                .lock()
                .map_err(|_| DbError::InternalError("mtmd mutex poisoned".into()))?;
            mm_guard
                .eval_multimodal_prompt(&mut ctx, &mm_prompt, &bitmaps, 0)
                .map_err(|e| DbError::InternalError(e.to_string()))?
        } else {
            let tokens = model
                .tokenize(&prompt, false, true)
                .map_err(|e| DbError::InternalError(e.to_string()))?;
            let n_tok = tokens.len() as u64;
            if n_tok >= ctx_len as u64 {
                return Err(DbError::InvalidData("Prompt exceeds chat context".into()));
            }
            for (index, batch) in tokens.chunks(512).enumerate() {
                ctx.decode_tokens(batch, 0, (index * 512) as i32, true)
                    .map_err(|e| DbError::InternalError(e.to_string()))?;
            }
            (tokens.len() as i32, n_tok)
        };

        let mut generated = Vec::new();
        let mut emitted_len = 0usize;
        let mut chunk_idx = 0u64;
        let mut completion_tokens = 0u64;
        let mut finish_reason = "length".to_string();

        for _ in 0..sampling.max_tokens.min(ctx_len.saturating_sub(pos as u32)) {
            if cancel.is_cancelled() {
                finish_reason = "cancelled".to_string();
                break;
            }
            let tok = sampler.sample_last(&mut ctx);
            if model.is_eog(tok) {
                finish_reason = "stop".to_string();
                break;
            }
            let piece = model
                .token_to_piece(tok, false)
                .map_err(|e| DbError::InternalError(e.to_string()))?;
            generated.extend_from_slice(&piece);
            completion_tokens += 1;

            if let Some(ref tx) = stream_tx {
                // Flush valid UTF-8 prefix incrementally as each token arrives
                if let Ok(valid_str) = std::str::from_utf8(&generated[emitted_len..]) {
                    if !valid_str.is_empty() {
                        let _ = tx.blocking_send(Ok(StreamChunk {
                            request_id: request_id.clone(),
                            index: chunk_idx,
                            text_delta: Some(valid_str.to_string()),
                            audio_pcm_bytes: None,
                            finish_reason: None,
                            accounting: None,
                        }));
                        emitted_len = generated.len();
                        chunk_idx += 1;
                    }
                }
            }

            let text_so_far = String::from_utf8_lossy(&generated);
            if sampling.stop_sequences.iter().any(|s| text_so_far.ends_with(s)) {
                finish_reason = "stop".to_string();
                break;
            }

            ctx.decode_tokens(&[tok], 0, pos, true)
                .map_err(|e| DbError::InternalError(e.to_string()))?;
            pos += 1;
        }

        if let Some(ref tx) = stream_tx {
            let tail = String::from_utf8_lossy(&generated[emitted_len..]).into_owned();
            let _ = tx.blocking_send(Ok(StreamChunk {
                request_id,
                index: chunk_idx,
                text_delta: if tail.is_empty() { None } else { Some(tail) },
                audio_pcm_bytes: None,
                finish_reason: Some(finish_reason.clone()),
                accounting: Some(TokenAccounting {
                    prompt_tokens,
                    completion_tokens,
                    total_tokens: prompt_tokens + completion_tokens,
                    compute_latency_ms: start.elapsed().as_millis() as u64,
                    ..Default::default()
                }),
            }));
        }

        Ok((
            String::from_utf8_lossy(&generated).into_owned(),
            prompt_tokens,
            completion_tokens,
            finish_reason,
        ))
    })
    .await
    .map_err(|e| DbError::InternalError(format!("llama worker join error: {}", e)))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn test_gemma4_chat_template_and_tool_call_parsing() {
        let msgs = vec![
            ChatMessage {
                role: ChatRole::System,
                content: "You are concise.".into(),
                parts: vec![],
                name: None,
                tool_call_id: None,
            },
            ChatMessage {
                role: ChatRole::User,
                content: "Check weather".into(),
                parts: vec![],
                name: None,
                tool_call_id: None,
            },
        ];
        let prompt = format_gemma4_prompt(&msgs, &[], false);
        assert!(prompt.starts_with("<bos><|turn>user\nYou are concise."));
        assert!(prompt.ends_with("<|turn>model\n"));

        let reply = "Sure <tool_call>{\"name\":\"get_weather\",\"arguments\":{\"city\":\"Chennai\"}}</tool_call>";
        let (clean, calls) = parse_tool_calls(reply);
        assert_eq!(clean, "Sure");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "get_weather");
    }

    #[test]
    fn test_embeddinggemma_prefix_pooling_and_l2_norm() {
        let q = format_embeddinggemma_input("hello world", EmbeddingMode::Query, None).unwrap();
        assert_eq!(q, "task: search result | query: hello world");

        let d = format_embeddinggemma_input("doc text", EmbeddingMode::Document, None).unwrap();
        assert_eq!(d, "title: none | text: doc text");

        let pooled = mean_pool_embeddings(&[1.0, 3.0, 3.0, 5.0], 2).unwrap();
        assert_eq!(pooled, vec![2.0, 4.0]);

        let normed = l2_normalize_and_truncate(vec![3.0, 4.0, 100.0], Some(2)).unwrap();
        assert_eq!(normed.len(), 2);
        let mag = (normed[0] * normed[0] + normed[1] * normed[1]).sqrt();
        assert!((mag - 1.0).abs() < 1e-5);
    }

    #[test]
    fn test_gguf_header_inspector_parses_synthetic_gguf() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mini.gguf");
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(b"GGUF").unwrap();
        f.write_all(&3u32.to_le_bytes()).unwrap(); // v3
        f.write_all(&0u64.to_le_bytes()).unwrap(); // 0 tensors
        f.write_all(&2u64.to_le_bytes()).unwrap(); // 2 kv pairs

        // KV 1: general.architecture = "gemma4"
        let k1 = b"general.architecture";
        f.write_all(&(k1.len() as u64).to_le_bytes()).unwrap();
        f.write_all(k1).unwrap();
        f.write_all(&8u32.to_le_bytes()).unwrap(); // STRING
        let v1 = b"gemma4";
        f.write_all(&(v1.len() as u64).to_le_bytes()).unwrap();
        f.write_all(v1).unwrap();

        // KV 2: gemma4.context_length = 8192 (u32)
        let k2 = b"gemma4.context_length";
        f.write_all(&(k2.len() as u64).to_le_bytes()).unwrap();
        f.write_all(k2).unwrap();
        f.write_all(&4u32.to_le_bytes()).unwrap(); // UINT32
        f.write_all(&8192u32.to_le_bytes()).unwrap();

        let summary = inspect_gguf_header(&path).unwrap();
        assert_eq!(summary.version, 3);
        assert_eq!(summary.architecture.as_deref(), Some("gemma4"));
        assert_eq!(summary.context_length, Some(8192));
    }
}
