//! Public OpenAI-compatible AI inference and CyberFly decentralized compute HTTP API (`/v1/...`).
//!
//! Exposes:
//! - `GET  /v1/models`
//! - `POST /v1/chat/completions` (JSON & SSE streaming + cooperative client-disconnect cancellation)
//! - `POST /v1/embeddings`
//! - `POST /v1/embeddings/multimodal`
//! - `POST /v1/ocr`
//! - `POST /v1/audio/speech` (Mithi Tiny & Supertonic 3, WAV & PCM + chunked streaming)
//! - `POST /v1/requests/{id}/cancel`
//! - `GET  /v1/nodes`
//! - `GET  /v1/capacity`
//! - `GET  /v1/usage`
//! - `POST /v1/compute/instances`
//! - `GET  /v1/compute/instances`
//! - `GET  /v1/compute/instances/{id}`
//! - `DELETE /v1/compute/instances/{id}`

use crate::compute::{ApprovedVmLaunchRequest, ComputeVmManager, VmPublicInstanceView, VmStatus};
use crate::distributed_scheduler::{
    call_remote_compute_stream, call_remote_compute_unary, ComputeRpcRequest, ComputeRpcResponse,
    DistributedScheduler, LeaseAdmissionController, SchedulingRequirements,
};
use crate::error::DbError;
use crate::hardware::HardwareProfile;
use crate::inference_runtime::{
    AudioOutputFormat, CancellationHandle, ChatMessage, ChatRole, ContentPart, EmbeddingMode,
    InferenceInput, InferenceOutput, InferenceRuntimeManager, ModelFamily, RuntimeRequest,
    SamplingParams, ToolDefinition,
};
use crate::metering::{MeteredServiceKind, MeteringLedger, UsageRecord};
use crate::model_registry::ModelRegistry;
use crate::security::{authenticate_request, redact_secrets, AuthIdentity, AuditLogger, TenantRateLimiter};
use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{
        sse::{Event, KeepAlive, Sse},
        IntoResponse, Response,
    },
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use dashmap::DashMap;
use ed25519_dalek::SigningKey;
use futures::{stream::Stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Shared dependencies injected into `/v1/*` Axum handlers.
#[derive(Clone)]
pub struct ApiV1State {
    pub runtime: Arc<InferenceRuntimeManager>,
    pub registry: Arc<ModelRegistry>,
    pub scheduler: Arc<DistributedScheduler>,
    pub admission: Arc<LeaseAdmissionController>,
    pub compute_vm: Arc<ComputeVmManager>,
    pub metering: Arc<MeteringLedger>,
    pub rate_limiter: Arc<TenantRateLimiter>,
    pub audit: Arc<AuditLogger>,
    pub signing_key: Arc<SigningKey>,
    pub endpoint: Option<iroh::Endpoint>,
    pub local_node_id: String,
    pub data_dir: PathBuf,
    pub api_keys: Vec<String>,
    pub require_auth: bool,
    pub allow_remote_routing: bool,
    pub compute_enabled: bool,
    pub max_input_bytes: usize,
    pub max_tts_chars: usize,
    pub request_owners: Arc<DashMap<String, String>>,
    pub remote_vm_hosts: Arc<DashMap<String, (String, Option<String>)>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn now_secs() -> u64 {
    now_ms() / 1000
}

#[derive(Debug, Serialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Debug, Serialize)]
struct ApiErrorBody {
    message: String,
    #[serde(rename = "type")]
    err_type: String,
    code: String,
}

fn map_db_error(err: DbError) -> (StatusCode, Json<ApiErrorEnvelope>) {
    let (status, err_type, code) = match &err {
        DbError::AuthError(_) | DbError::SignatureError(_) => {
            (StatusCode::UNAUTHORIZED, "authentication_error", "unauthorized")
        }
        DbError::RateLimitError(_) => {
            (StatusCode::TOO_MANY_REQUESTS, "rate_limit_error", "rate_limited")
        }
        DbError::NotFound(_) => (StatusCode::NOT_FOUND, "invalid_request_error", "not_found"),
        DbError::InvalidData(_) | DbError::InvalidOperation(_) => (
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "bad_request",
        ),
        DbError::ResourceExhausted(_) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "capacity_error",
            "resource_exhausted",
        ),
        DbError::TimeoutError(_) => (StatusCode::GATEWAY_TIMEOUT, "timeout_error", "timeout"),
        DbError::ConfigError(_) => (
            StatusCode::NOT_IMPLEMENTED,
            "configuration_error",
            "not_configured",
        ),
        _ => (
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "internal_error",
        ),
    };
    let safe_msg = match &err {
        DbError::InternalError(_) | DbError::StorageError(_) => "Internal server error".to_string(),
        _ => redact_secrets(&err.to_string()),
    };
    (
        status,
        Json(ApiErrorEnvelope {
            error: ApiErrorBody {
                message: safe_msg,
                err_type: err_type.to_string(),
                code: code.to_string(),
            },
        }),
    )
}

fn authenticate_and_limit(
    state: &ApiV1State,
    headers: &HeaderMap,
    estimated_tokens: u64,
    action: &str,
    resource: &str,
) -> Result<AuthIdentity, (StatusCode, Json<ApiErrorEnvelope>)> {
    let auth_header = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let api_key_header = headers.get("x-api-key").and_then(|v| v.to_str().ok());
    let tenant_hint = headers.get("x-tenant-id").and_then(|v| v.to_str().ok());

    let identity = authenticate_request(
        state.require_auth,
        &state.api_keys,
        auth_header,
        api_key_header,
        tenant_hint,
    )
    .map_err(|e| {
        state.audit.record(
            tenant_hint.unwrap_or("unknown"),
            action,
            resource,
            "denied",
            &e.to_string(),
        );
        map_db_error(e)
    })?;

    if let Err(e) = state
        .rate_limiter
        .check_and_consume(&identity.tenant_id, estimated_tokens, now_ms())
    {
        state.audit.record(
            &identity.tenant_id,
            action,
            resource,
            "rate_limited",
            &e.to_string(),
        );
        return Err(map_db_error(e));
    }

    Ok(identity)
}

async fn execute_local_or_remote(
    state: &ApiV1State,
    model_id: &str,
    request_id: &str,
    input: InferenceInput,
    family: ModelFamily,
    language: Option<String>,
    require_multimodal: bool,
    cancel: CancellationHandle,
) -> Result<(crate::inference_runtime::RuntimeResponse, String), DbError> {
    if state.runtime.get_backend(model_id).await.is_some() {
        let req = RuntimeRequest {
            request_id: request_id.to_string(),
            model_id: model_id.to_string(),
            input,
            cancel,
        };
        let resp = state.runtime.execute(req).await?;
        return Ok((resp, state.local_node_id.clone()));
    }

    if state.allow_remote_routing {
        if let Some(ref endpoint) = state.endpoint {
            let candidates = state.scheduler.rank_candidates(
                &SchedulingRequirements {
                    model_id: Some(model_id.to_string()),
                    family: Some(family),
                    require_streaming: false,
                    require_multimodal,
                    language,
                    ..Default::default()
                },
                now_ms(),
            );
            for cand in candidates {
                if cand.node_id == state.local_node_id {
                    continue;
                }
                if let Ok(peer_id) = cand.node_id.parse::<iroh::EndpointId>() {
                    match call_remote_compute_unary(
                        endpoint,
                        peer_id,
                        &ComputeRpcRequest::ExecuteInference {
                            request_id: request_id.to_string(),
                            model_id: model_id.to_string(),
                            input: input.clone(),
                            stream: false,
                            lease: None,
                        },
                    )
                    .await
                    {
                        Ok(ComputeRpcResponse::InferenceResult(resp)) => {
                            return Ok((resp, cand.node_id));
                        }
                        Ok(ComputeRpcResponse::Error { message, .. }) => {
                            tracing::warn!(peer = %cand.node_id, error = %message, "Remote peer failed pre-commit inference; failing over");
                            continue;
                        }
                        _ => continue,
                    }
                }
            }
        }
    }

    Err(DbError::NotFound(format!(
        "Model '{}' is not loaded locally and no remote peer served it",
        model_id
    )))
}

async fn execute_local_or_remote_stream(
    state: &ApiV1State,
    model_id: &str,
    request_id: &str,
    input: InferenceInput,
    family: ModelFamily,
    require_multimodal: bool,
    cancel: CancellationHandle,
) -> Result<(crate::inference_runtime::InferenceStream, String), DbError> {
    if state.runtime.get_backend(model_id).await.is_some() {
        let req = RuntimeRequest {
            request_id: request_id.to_string(),
            model_id: model_id.to_string(),
            input,
            cancel,
        };
        let s = state.runtime.execute_stream(req).await?;
        return Ok((s, state.local_node_id.clone()));
    }

    if state.allow_remote_routing {
        if let Some(ref endpoint) = state.endpoint {
            let candidates = state.scheduler.rank_candidates(
                &SchedulingRequirements {
                    model_id: Some(model_id.to_string()),
                    family: Some(family),
                    require_streaming: true,
                    require_multimodal,
                    ..Default::default()
                },
                now_ms(),
            );
            for cand in candidates {
                if cand.node_id == state.local_node_id {
                    continue;
                }
                if let Ok(peer_id) = cand.node_id.parse::<iroh::EndpointId>() {
                    match call_remote_compute_stream(
                        endpoint,
                        peer_id,
                        &ComputeRpcRequest::ExecuteInference {
                            request_id: request_id.to_string(),
                            model_id: model_id.to_string(),
                            input: input.clone(),
                            stream: true,
                            lease: None,
                        },
                    )
                    .await
                    {
                        Ok(s) => return Ok((s, cand.node_id)),
                        Err(e) => {
                            tracing::warn!(peer = %cand.node_id, error = %e, "Remote peer failed pre-commit streaming inference; failing over");
                            continue;
                        }
                    }
                }
            }
        }
    }

    Err(DbError::NotFound(format!(
        "Model '{}' is not loaded locally and no remote streaming peer served it",
        model_id
    )))
}

struct CancelOnDrop {
    runtime: Arc<InferenceRuntimeManager>,
    request_id: String,
    handle: CancellationHandle,
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.handle.cancel();
        let runtime = Arc::clone(&self.runtime);
        let req_id = self.request_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = runtime.cancel(&req_id).await;
            });
        }
    }
}

struct CancelingStream<S> {
    inner: S,
    _guard: CancelOnDrop,
}

impl<S: Stream + Unpin> Stream for CancelingStream<S> {
    type Item = S::Item;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        std::pin::Pin::new(&mut self.inner).poll_next(cx)
    }
}

/// Mount all `/v1/*` routes cleanly onto an Axum `Router` with request body limits.
pub fn v1_router(state: ApiV1State) -> Router {
    let body_cap = state.max_input_bytes.clamp(1024 * 1024, 64 * 1024 * 1024);
    Router::new()
        .route("/v1/models", get(list_models_handler))
        .route("/v1/chat/completions", post(chat_completions_handler))
        .route("/v1/embeddings", post(embeddings_handler))
        .route("/v1/embeddings/multimodal", post(multimodal_embeddings_handler))
        .route("/v1/ocr", post(ocr_handler))
        .route("/v1/audio/speech", post(audio_speech_handler))
        .route("/v1/requests/{id}/cancel", post(cancel_request_handler))
        .route("/v1/nodes", get(list_nodes_handler))
        .route("/v1/capacity", get(capacity_handler))
        .route("/v1/usage", get(usage_handler))
        .route(
            "/v1/compute/instances",
            get(list_vm_instances_handler).post(launch_vm_instance_handler),
        )
        .route(
            "/v1/compute/instances/{id}",
            get(get_vm_instance_handler).delete(stop_vm_instance_handler),
        )
        .route("/v1/crawl/publish", post(crate::crawl_worker::crawl_publish_handler))
        .route("/v1/crawl/results/{task_id}", get(crate::crawl_worker::crawl_result_handler))
        .route("/v1/crawl/status", get(crate::crawl_worker::crawl_status_handler))
        .route("/v1/crawl/task", post(crate::crawl_worker::crawl_task_handler))
        .layer(DefaultBodyLimit::max(body_cap))
        .with_state(state)
}

// -----------------------------------------------------------------------------
// /v1/models
// -----------------------------------------------------------------------------

async fn list_models_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let _id = authenticate_and_limit(&state, &headers, 1, "list_models", "/v1/models")?;
    let manifests = state.registry.list_manifests().map_err(map_db_error)?;
    let loaded = state.runtime.list_capabilities().await;
    let loaded_ids: std::collections::HashSet<String> =
        loaded.iter().map(|c| c.model_id.clone()).collect();

    let data: Vec<serde_json::Value> = manifests
        .into_iter()
        .map(|m| {
            let is_loaded = loaded_ids.contains(&m.model_id);
            serde_json::json!({
                "id": m.model_id,
                "object": "model",
                "created": m.created_at_ms / 1000,
                "owned_by": "cyberfly",
                "revision": m.revision,
                "quantization": m.quantization,
                "target_platform": m.target_platform,
                "loaded": is_loaded,
                "capabilities": m.capabilities,
                "hardware": m.hardware,
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "object": "list",
        "data": data,
    })))
}

// -----------------------------------------------------------------------------
// /v1/chat/completions
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OpenAiChatMessage {
    role: String,
    #[serde(default)]
    content: serde_json::Value,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    tool_call_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAiResponseFormat {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    json_schema: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct ChatCompletionsRequest {
    model: String,
    messages: Vec<OpenAiChatMessage>,
    #[serde(default)]
    temperature: Option<f32>,
    #[serde(default)]
    top_p: Option<f32>,
    #[serde(default)]
    top_k: Option<i32>,
    #[serde(default)]
    repeat_penalty: Option<f32>,
    #[serde(default)]
    max_tokens: Option<u32>,
    #[serde(default)]
    seed: Option<u64>,
    #[serde(default)]
    stop: Option<Vec<String>>,
    #[serde(default)]
    stream: Option<bool>,
    #[serde(default)]
    tools: Option<Vec<OpenAiTool>>,
    #[serde(default)]
    response_format: Option<OpenAiResponseFormat>,
}

#[derive(Debug, Deserialize)]
struct OpenAiTool {
    #[serde(rename = "type")]
    _kind: Option<String>,
    function: OpenAiToolFunction,
}

#[derive(Debug, Deserialize)]
struct OpenAiToolFunction {
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    parameters: serde_json::Value,
}

fn parse_chat_messages(
    raw: Vec<OpenAiChatMessage>,
) -> Result<(Vec<ChatMessage>, bool), DbError> {
    let mut out = Vec::with_capacity(raw.len());
    let mut has_mm = false;
    for msg in raw {
        let role = match msg.role.to_ascii_lowercase().as_str() {
            "system" => ChatRole::System,
            "user" => ChatRole::User,
            "assistant" => ChatRole::Assistant,
            "tool" => ChatRole::Tool,
            other => {
                return Err(DbError::InvalidData(format!(
                    "Unsupported chat role '{}'",
                    other
                )))
            }
        };

        let mut text_buf = String::new();
        let mut parts = Vec::new();
        match msg.content {
            serde_json::Value::String(s) => {
                text_buf = s;
            }
            serde_json::Value::Array(items) => {
                for item in items {
                    let kind = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match kind {
                        "text" => {
                            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                                if !text_buf.is_empty() {
                                    text_buf.push('\n');
                                }
                                text_buf.push_str(t);
                                parts.push(ContentPart::Text {
                                    text: t.to_string(),
                                });
                            }
                        }
                        "image_url" | "image_base64" => {
                            has_mm = true;
                            let raw_url = item
                                .get("image_url")
                                .and_then(|u| u.get("url").or(Some(u)))
                                .and_then(|v| v.as_str())
                                .or_else(|| item.get("data_base64").and_then(|v| v.as_str()))
                                .ok_or_else(|| {
                                    DbError::InvalidData("image part missing url/data_base64".into())
                                })?;
                            let (mime, b64) = parse_data_uri_or_b64(raw_url, "image/png");
                            parts.push(ContentPart::ImageBase64 {
                                mime_type: mime,
                                data_base64: b64,
                            });
                        }
                        "input_audio" | "audio_base64" => {
                            has_mm = true;
                            let b64 = item
                                .get("input_audio")
                                .and_then(|a| a.get("data"))
                                .and_then(|v| v.as_str())
                                .or_else(|| item.get("data_base64").and_then(|v| v.as_str()))
                                .ok_or_else(|| {
                                    DbError::InvalidData("audio part missing base64 data".into())
                                })?;
                            let fmt = item
                                .get("input_audio")
                                .and_then(|a| a.get("format"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("wav");
                            parts.push(ContentPart::AudioBase64 {
                                mime_type: format!("audio/{}", fmt),
                                data_base64: b64.to_string(),
                            });
                        }
                        other => {
                            return Err(DbError::InvalidData(format!(
                                "Unsupported content part type '{}'",
                                other
                            )))
                        }
                    }
                }
            }
            serde_json::Value::Null => {}
            _ => {
                return Err(DbError::InvalidData(
                    "message.content must be string, array, or null".into(),
                ))
            }
        }

        out.push(ChatMessage {
            role,
            content: text_buf,
            parts,
            name: msg.name,
            tool_call_id: msg.tool_call_id,
        });
    }
    Ok((out, has_mm))
}

fn parse_data_uri_or_b64(raw: &str, default_mime: &str) -> (String, String) {
    if let Some(rest) = raw.strip_prefix("data:") {
        if let Some((meta, data)) = rest.split_once(";base64,") {
            return (meta.to_string(), data.to_string());
        }
    }
    (default_mime.to_string(), raw.to_string())
}

async fn chat_completions_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionsRequest>,
) -> Result<Response, (StatusCode, Json<ApiErrorEnvelope>)> {
    if req.messages.is_empty() {
        return Err(map_db_error(DbError::InvalidData(
            "messages cannot be empty".into(),
        )));
    }
    if req.messages.len() > 256 {
        return Err(map_db_error(DbError::InvalidData(
            "Too many chat messages (max 256)".into(),
        )));
    }
    if let Some(mt) = req.max_tokens {
        if mt == 0 || mt > 8192 {
            return Err(map_db_error(DbError::InvalidData(
                "max_tokens must be between 1 and 8192".into(),
            )));
        }
    }
    let explicit_req_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let req_id = explicit_req_id
        .clone()
        .unwrap_or_else(|| format!("chatcmpl-{}", uuid::Uuid::new_v4()));

    let est_tokens = req.max_tokens.unwrap_or(256).min(8192) as u64 + 64;
    let identity = authenticate_and_limit(
        &state,
        &headers,
        est_tokens,
        "chat_completions",
        &req.model,
    )?;

    let req_digest = hex::encode(Sha256::digest(
        serde_json::to_vec(&serde_json::json!({
            "model": &req.model,
            "prompt_msgs": req.messages.len(),
            "first": req.messages.first().map(|m| &m.content),
            "last": req.messages.last().map(|m| &m.content),
            "max_tokens": req.max_tokens,
            "stream": req.stream,
        }))
        .unwrap_or_default(),
    ));
    if explicit_req_id.is_some() {
        if let Some(existing) = state
            .metering
            .get_idempotent(&identity.tenant_id, &req_id, Some(&req_digest))
            .map_err(map_db_error)?
        {
            return Ok(Json(serde_json::json!({
                "id": existing.request_id,
                "object": "chat.completion",
                "created": existing.created_at_ms / 1000,
                "model": existing.model_id,
                "cached_idempotent_replay": true,
                "usage": {
                    "prompt_tokens": existing.prompt_tokens,
                    "completion_tokens": existing.completion_tokens,
                    "total_tokens": existing.total_tokens,
                },
                "cyberfly_receipt_signature": existing.signature_hex,
            }))
            .into_response());
        }
    }

    state
        .request_owners
        .insert(req_id.clone(), identity.tenant_id.clone());

    let (messages, has_mm) = parse_chat_messages(req.messages).map_err(map_db_error)?;
    let tools: Vec<ToolDefinition> = req
        .tools
        .unwrap_or_default()
        .into_iter()
        .map(|t| ToolDefinition {
            name: t.function.name,
            description: t.function.description,
            parameters_json_schema: t.function.parameters,
        })
        .collect();

    let (json_object, json_schema) = match req.response_format {
        Some(rf) => match rf.kind.as_str() {
            "json_object" => (true, None),
            "json_schema" => (true, rf.json_schema),
            _ => (false, None),
        },
        None => (false, None),
    };

    let sampling = SamplingParams {
        temperature: req.temperature.unwrap_or(0.7),
        top_p: req.top_p.unwrap_or(0.95),
        top_k: req.top_k.unwrap_or(40),
        repeat_penalty: req.repeat_penalty.unwrap_or(1.05),
        max_tokens: req.max_tokens.unwrap_or(1024),
        seed: req.seed,
        stop_sequences: req.stop.unwrap_or_default(),
        json_schema,
        json_object,
    };

    let is_stream = req.stream.unwrap_or(false);
    let cancel = CancellationHandle::new();
    let input = InferenceInput::ChatCompletion {
        messages,
        sampling,
        tools,
        stream: is_stream,
    };

    crate::metrics::RUNTIME_REQUESTS_TOTAL.inc();
    let t0 = std::time::Instant::now();

    if is_stream {
        let model_id = req.model.clone();
        let (stream, worker_node_id) = execute_local_or_remote_stream(
            &state,
            &model_id,
            &req_id,
            input,
            ModelFamily::Llm,
            has_mm,
            cancel.clone(),
        )
        .await
        .map_err(|e| {
            crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
            map_db_error(e)
        })?;

        let drop_guard = CancelOnDrop {
            runtime: Arc::clone(&state.runtime),
            request_id: req_id.clone(),
            handle: cancel,
        };
        let created = now_secs();
        let state_clone = state.clone();
        let tenant_id = identity.tenant_id.clone();

        let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(32);
        tokio::spawn(async move {
            let mut s = stream;
            while let Some(item) = s.next().await {
                match item {
                    Ok(chunk) => {
                        if let Some(ref acc) = chunk.accounting {
                            crate::metrics::RUNTIME_TOKENS_GENERATED_TOTAL.inc_by(acc.completion_tokens);
                            let rec = UsageRecord {
                                usage_id: uuid::Uuid::new_v4().to_string(),
                                request_id: req_id.clone(),
                                lease_id: None,
                                tenant_id: tenant_id.clone(),
                                worker_node_id: worker_node_id.clone(),
                                model_id: Some(model_id.clone()),
                                service_kind: MeteredServiceKind::Llm,
                                prompt_tokens: acc.prompt_tokens,
                                completion_tokens: acc.completion_tokens,
                                total_tokens: acc.total_tokens,
                                ocr_pages: 0,
                                tts_chars: 0,
                                audio_duration_ms: 0,
                                vm_vcpu_secs: 0.0,
                                compute_latency_ms: acc.compute_latency_ms,
                                cost_units: (acc.total_tokens as f64) * 0.001,
                                currency: "CFLY".into(),
                                created_at_ms: now_ms(),
                                signature_hex: None,
                                signer_pubkey_hex: None,
                            };
                            let _ = state_clone.metering.record_idempotent(rec, &state_clone.signing_key);
                        }
                        let payload = serde_json::json!({
                            "id": req_id,
                            "object": "chat.completion.chunk",
                            "created": created,
                            "model": model_id,
                            "choices": [{
                                "index": 0,
                                "delta": chunk.text_delta.map(|t| serde_json::json!({"content": t})).unwrap_or_else(|| serde_json::json!({})),
                                "finish_reason": chunk.finish_reason,
                            }],
                            "usage": chunk.accounting.map(|a| serde_json::json!({
                                "prompt_tokens": a.prompt_tokens,
                                "completion_tokens": a.completion_tokens,
                                "total_tokens": a.total_tokens,
                            })),
                        });
                        if tx.send(Ok(Event::default().data(payload.to_string()))).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => {
                        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
                        let _ = tx.send(Ok(Event::default().data(serde_json::json!({"error": e.to_string()}).to_string()))).await;
                        break;
                    }
                }
            }
            let _ = tx.send(Ok(Event::default().data("[DONE]"))).await;
        });

        let sse_stream = CancelingStream {
            inner: tokio_stream::wrappers::ReceiverStream::new(rx),
            _guard: drop_guard,
        };

        return Ok(Sse::new(sse_stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }

    let (resp, worker_node_id) = execute_local_or_remote(
        &state,
        &req.model,
        &req_id,
        input,
        ModelFamily::Llm,
        None,
        has_mm,
        cancel,
    )
    .await
    .map_err(|e| {
        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
        map_db_error(e)
    })?;

    crate::metrics::RUNTIME_EXECUTION_LATENCY_MS.observe(t0.elapsed().as_secs_f64() * 1000.0);
    crate::metrics::RUNTIME_TOKENS_GENERATED_TOTAL.inc_by(resp.accounting.completion_tokens);

    let (text, finish_reason, tool_calls) = match resp.output {
        InferenceOutput::ChatCompletion {
            text,
            finish_reason,
            tool_calls,
        } => (text, finish_reason, tool_calls),
        _ => {
            return Err(map_db_error(DbError::InternalError(
                "Backend returned non-chat output for chat request".into(),
            )))
        }
    };

    let receipt = state
        .metering
        .record_idempotent_with_digest(
            UsageRecord {
                usage_id: uuid::Uuid::new_v4().to_string(),
                request_id: req_id.clone(),
                lease_id: None,
                tenant_id: identity.tenant_id.clone(),
                worker_node_id,
                model_id: Some(req.model.clone()),
                service_kind: MeteredServiceKind::Llm,
                prompt_tokens: resp.accounting.prompt_tokens,
                completion_tokens: resp.accounting.completion_tokens,
                total_tokens: resp.accounting.total_tokens,
                ocr_pages: 0,
                tts_chars: 0,
                audio_duration_ms: 0,
                vm_vcpu_secs: 0.0,
                compute_latency_ms: resp.accounting.compute_latency_ms,
                cost_units: (resp.accounting.total_tokens as f64) * 0.001,
                currency: "CFLY".into(),
                created_at_ms: now_ms(),
                signature_hex: None,
                signer_pubkey_hex: None,
            },
            Some(&req_digest),
            &state.signing_key,
        )
        .map_err(map_db_error)?;
    state.request_owners.remove(&req_id);

    state.audit.record(
        &identity.tenant_id,
        "chat_completions",
        &req.model,
        "ok",
        &format!("tokens={}", resp.accounting.total_tokens),
    );

    let tool_calls_json: Vec<serde_json::Value> = tool_calls
        .into_iter()
        .map(|tc| {
            serde_json::json!({
                "id": tc.id,
                "type": "function",
                "function": {
                    "name": tc.name,
                    "arguments": tc.arguments_json,
                }
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "id": req_id,
        "object": "chat.completion",
        "created": now_secs(),
        "model": req.model,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": text,
                "tool_calls": if tool_calls_json.is_empty() { serde_json::Value::Null } else { serde_json::Value::Array(tool_calls_json) },
            },
            "finish_reason": finish_reason,
        }],
        "usage": {
            "prompt_tokens": resp.accounting.prompt_tokens,
            "completion_tokens": resp.accounting.completion_tokens,
            "total_tokens": resp.accounting.total_tokens,
        },
        "cyberfly_receipt_signature": receipt.signature_hex,
    }))
    .into_response())
}

// -----------------------------------------------------------------------------
// /v1/embeddings & /v1/embeddings/multimodal
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum EmbeddingInputField {
    Single(String),
    Batch(Vec<String>),
}

#[derive(Debug, Deserialize)]
struct EmbeddingsRequest {
    model: String,
    input: EmbeddingInputField,
    #[serde(default)]
    mode: Option<EmbeddingMode>,
    #[serde(default)]
    dimensions: Option<u32>,
    #[serde(default)]
    task_prefix: Option<String>,
}

async fn embeddings_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingsRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let inputs = match req.input {
        EmbeddingInputField::Single(s) => vec![s],
        EmbeddingInputField::Batch(v) => v,
    };
    if inputs.is_empty() {
        return Err(map_db_error(DbError::InvalidData(
            "Embedding input cannot be empty".into(),
        )));
    }
    run_embeddings(
        state,
        headers,
        req.model,
        inputs,
        req.mode.unwrap_or(EmbeddingMode::Document),
        req.dimensions,
        req.task_prefix,
        Vec::new(),
    )
    .await
}

#[derive(Debug, Deserialize)]
struct MultimodalEmbeddingsRequest {
    model: String,
    #[serde(default)]
    inputs: Vec<String>,
    #[serde(default)]
    mode: Option<EmbeddingMode>,
    #[serde(default)]
    dimensions: Option<u32>,
    #[serde(default)]
    parts: Vec<ContentPart>,
}

async fn multimodal_embeddings_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<MultimodalEmbeddingsRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    if req.inputs.is_empty() && req.parts.is_empty() {
        return Err(map_db_error(DbError::InvalidData(
            "Multimodal embedding request requires text inputs or media parts".into(),
        )));
    }
    run_embeddings(
        state,
        headers,
        req.model,
        req.inputs,
        req.mode.unwrap_or(EmbeddingMode::Document),
        req.dimensions,
        None,
        req.parts,
    )
    .await
}

async fn run_embeddings(
    state: ApiV1State,
    headers: HeaderMap,
    model: String,
    inputs: Vec<String>,
    mode: EmbeddingMode,
    dimensions: Option<u32>,
    task_prefix: Option<String>,
    multimodal_parts: Vec<ContentPart>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let req_id = format!("emb-{}", uuid::Uuid::new_v4());
    let est_tokens: u64 = inputs.iter().map(|s| (s.len() / 4).max(1) as u64).sum::<u64>().max(1);
    let identity = authenticate_and_limit(&state, &headers, est_tokens, "embeddings", &model)?;

    let has_mm = !multimodal_parts.is_empty();
    let input = InferenceInput::Embeddings {
        inputs,
        mode,
        dimensions,
        task_prefix,
        multimodal_parts,
    };

    crate::metrics::RUNTIME_REQUESTS_TOTAL.inc();
    let t0 = std::time::Instant::now();
    let (resp, worker_node_id) = execute_local_or_remote(
        &state,
        &model,
        &req_id,
        input,
        ModelFamily::Embedding,
        None,
        has_mm,
        CancellationHandle::new(),
    )
    .await
    .map_err(|e| {
        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
        map_db_error(e)
    })?;
    crate::metrics::RUNTIME_EXECUTION_LATENCY_MS.observe(t0.elapsed().as_secs_f64() * 1000.0);

    let (vectors, dims) = match resp.output {
        InferenceOutput::Embeddings {
            vectors,
            dimensions,
        } => (vectors, dimensions),
        _ => {
            return Err(map_db_error(DbError::InternalError(
                "Backend returned non-embedding output".into(),
            )))
        }
    };

    let receipt = state
        .metering
        .record_idempotent(
            UsageRecord {
                usage_id: uuid::Uuid::new_v4().to_string(),
                request_id: req_id.clone(),
                lease_id: None,
                tenant_id: identity.tenant_id,
                worker_node_id,
                model_id: Some(model.clone()),
                service_kind: MeteredServiceKind::Embedding,
                prompt_tokens: resp.accounting.prompt_tokens,
                completion_tokens: 0,
                total_tokens: resp.accounting.total_tokens,
                ocr_pages: 0,
                tts_chars: 0,
                audio_duration_ms: 0,
                vm_vcpu_secs: 0.0,
                compute_latency_ms: resp.accounting.compute_latency_ms,
                cost_units: (resp.accounting.total_tokens as f64) * 0.0005,
                currency: "CFLY".into(),
                created_at_ms: now_ms(),
                signature_hex: None,
                signer_pubkey_hex: None,
            },
            &state.signing_key,
        )
        .map_err(map_db_error)?;

    let data: Vec<serde_json::Value> = vectors
        .into_iter()
        .enumerate()
        .map(|(index, embedding)| {
            serde_json::json!({
                "object": "embedding",
                "index": index,
                "embedding": embedding,
            })
        })
        .collect();

    Ok(Json(serde_json::json!({
        "object": "list",
        "model": model,
        "dimensions": dims,
        "data": data,
        "usage": {
            "prompt_tokens": resp.accounting.prompt_tokens,
            "total_tokens": resp.accounting.total_tokens,
        },
        "cyberfly_receipt_signature": receipt.signature_hex,
    })))
}

// -----------------------------------------------------------------------------
// /v1/ocr
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct OcrHttpRequest {
    #[serde(default = "default_ocr_model")]
    model: String,
    data_base64: String,
    #[serde(default = "default_ocr_mime")]
    mime_type: String,
    #[serde(default = "default_ocr_lang")]
    language: String,
    #[serde(default = "default_ocr_profile")]
    profile: String,
}

fn default_ocr_model() -> String {
    "pp-ocrv5-6-ncnn".to_string()
}
fn default_ocr_mime() -> String {
    "image/png".to_string()
}
fn default_ocr_lang() -> String {
    "en".to_string()
}
fn default_ocr_profile() -> String {
    "mobile".to_string()
}

async fn ocr_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<OcrHttpRequest>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let req_id = format!("ocr-{}", uuid::Uuid::new_v4());
    let identity = authenticate_and_limit(&state, &headers, 10, "ocr", &req.model)?;

    let (_, clean_b64) = parse_data_uri_or_b64(&req.data_base64, &req.mime_type);
    let data = BASE64
        .decode(clean_b64.trim())
        .map_err(|e| map_db_error(DbError::InvalidData(format!("Invalid base64 OCR payload: {}", e))))?;
    let is_pdf = req.mime_type.eq_ignore_ascii_case("application/pdf")
        || data.starts_with(b"%PDF-");

    let input = InferenceInput::Ocr {
        data,
        mime_type: req.mime_type.clone(),
        language: req.language.clone(),
        profile: req.profile.clone(),
        is_pdf,
    };

    crate::metrics::RUNTIME_REQUESTS_TOTAL.inc();
    let t0 = std::time::Instant::now();
    let (resp, worker_node_id) = execute_local_or_remote(
        &state,
        &req.model,
        &req_id,
        input,
        ModelFamily::Ocr,
        Some(req.language.clone()),
        true,
        CancellationHandle::new(),
    )
    .await
    .map_err(|e| {
        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
        map_db_error(e)
    })?;
    crate::metrics::RUNTIME_EXECUTION_LATENCY_MS.observe(t0.elapsed().as_secs_f64() * 1000.0);

    let (full_text, lines_json, pages, language) = match resp.output {
        InferenceOutput::Ocr {
            full_text,
            lines_json,
            pages,
            language,
        } => (full_text, lines_json, pages, language),
        _ => {
            return Err(map_db_error(DbError::InternalError(
                "Backend returned non-OCR output".into(),
            )))
        }
    };

    let receipt = state
        .metering
        .record_idempotent(
            UsageRecord {
                usage_id: uuid::Uuid::new_v4().to_string(),
                request_id: req_id.clone(),
                lease_id: None,
                tenant_id: identity.tenant_id,
                worker_node_id,
                model_id: Some(req.model.clone()),
                service_kind: MeteredServiceKind::Ocr,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                ocr_pages: pages,
                tts_chars: 0,
                audio_duration_ms: 0,
                vm_vcpu_secs: 0.0,
                compute_latency_ms: resp.accounting.compute_latency_ms,
                cost_units: (pages.max(1) as f64) * 0.5,
                currency: "CFLY".into(),
                created_at_ms: now_ms(),
                signature_hex: None,
                signer_pubkey_hex: None,
            },
            &state.signing_key,
        )
        .map_err(map_db_error)?;

    Ok(Json(serde_json::json!({
        "id": req_id,
        "model": req.model,
        "language": language,
        "pages": pages,
        "text": full_text,
        "lines": lines_json,
        "latency_ms": resp.accounting.compute_latency_ms,
        "cyberfly_receipt_signature": receipt.signature_hex,
    })))
}

// -----------------------------------------------------------------------------
// /v1/audio/speech
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct AudioSpeechRequest {
    model: String,
    input: String,
    #[serde(default = "default_tts_voice")]
    voice: String,
    #[serde(default = "default_tts_lang")]
    language: String,
    #[serde(default = "default_tts_speed")]
    speed: f32,
    #[serde(default = "default_tts_format")]
    response_format: String,
    #[serde(default)]
    stream: bool,
    #[serde(default)]
    total_steps: Option<usize>,
    #[serde(default)]
    seed: Option<u64>,
}

fn default_tts_voice() -> String {
    "charvi".to_string()
}
fn default_tts_lang() -> String {
    "auto".to_string()
}
fn default_tts_speed() -> f32 {
    1.0
}
fn default_tts_format() -> String {
    "wav".to_string()
}

async fn audio_speech_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<AudioSpeechRequest>,
) -> Result<Response, (StatusCode, Json<ApiErrorEnvelope>)> {
    if req.input.trim().is_empty() {
        return Err(map_db_error(DbError::InvalidData(
            "TTS input text cannot be empty".into(),
        )));
    }
    let chars_n = req.input.chars().count() as u64;
    if chars_n as usize > state.max_tts_chars.max(1) {
        return Err(map_db_error(DbError::InvalidData(format!(
            "TTS input {} characters exceeds limit {}",
            chars_n,
            state.max_tts_chars.max(1)
        ))));
    }
    let req_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("tts-{}", uuid::Uuid::new_v4()));
    let identity = authenticate_and_limit(&state, &headers, (chars_n / 4).max(1), "tts", &req.model)?;

    let format = match req.response_format.to_ascii_lowercase().as_str() {
        "wav" => AudioOutputFormat::Wav,
        "pcm" | "pcm16" | "s16le" => AudioOutputFormat::Pcm16,
        "pcm_f32" | "f32le" => AudioOutputFormat::PcmF32,
        other => {
            return Err(map_db_error(DbError::InvalidData(format!(
                "Unsupported audio format '{}'. Supported: wav, pcm16, pcm_f32",
                other
            ))))
        }
    };

    let input = InferenceInput::Tts {
        text: req.input,
        language: req.language.clone(),
        voice: req.voice,
        speed: req.speed,
        format,
        stream: req.stream,
        seed: req.seed,
        total_steps: req.total_steps,
    };

    crate::metrics::RUNTIME_REQUESTS_TOTAL.inc();
    let t0 = std::time::Instant::now();
    let (resp, worker_node_id) = execute_local_or_remote(
        &state,
        &req.model,
        &req_id,
        input,
        ModelFamily::Tts,
        Some(req.language),
        false,
        CancellationHandle::new(),
    )
    .await
    .map_err(|e| {
        crate::metrics::RUNTIME_REQUESTS_FAILED.inc();
        map_db_error(e)
    })?;
    crate::metrics::RUNTIME_EXECUTION_LATENCY_MS.observe(t0.elapsed().as_secs_f64() * 1000.0);

    let (audio_bytes, sample_rate_hz, duration_ms, normalized_text) = match resp.output {
        InferenceOutput::TtsAudio {
            audio_bytes,
            sample_rate_hz,
            duration_ms,
            normalized_text,
            ..
        } => (audio_bytes, sample_rate_hz, duration_ms, normalized_text),
        _ => {
            return Err(map_db_error(DbError::InternalError(
                "Backend returned non-TTS output".into(),
            )))
        }
    };

    let _receipt = state
        .metering
        .record_idempotent(
            UsageRecord {
                usage_id: uuid::Uuid::new_v4().to_string(),
                request_id: req_id.clone(),
                lease_id: None,
                tenant_id: identity.tenant_id,
                worker_node_id,
                model_id: Some(req.model),
                service_kind: MeteredServiceKind::Tts,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                ocr_pages: 0,
                tts_chars: chars_n,
                audio_duration_ms: duration_ms,
                vm_vcpu_secs: 0.0,
                compute_latency_ms: resp.accounting.compute_latency_ms,
                cost_units: (chars_n as f64) * 0.00025,
                currency: "CFLY".into(),
                created_at_ms: now_ms(),
                signature_hex: None,
                signer_pubkey_hex: None,
            },
            &state.signing_key,
        )
        .map_err(map_db_error)?;

    let content_type = match format {
        AudioOutputFormat::Wav => "audio/wav",
        AudioOutputFormat::Pcm16 | AudioOutputFormat::PcmF32 => "audio/pcm",
    };

    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(axum::http::header::CONTENT_TYPE, content_type)
        .body(Body::from(audio_bytes))
        .unwrap();

    let hdrs = response.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&sample_rate_hz.to_string()) {
        hdrs.insert("x-cyberfly-sample-rate", v);
    }
    if let Ok(v) = HeaderValue::from_str(&duration_ms.to_string()) {
        hdrs.insert("x-cyberfly-duration-ms", v);
    }
    if let Ok(v) = HeaderValue::from_str(&req_id) {
        hdrs.insert("x-cyberfly-request-id", v);
    }
    let bounded_norm: String = normalized_text.chars().take(1024).collect();
    let ascii_norm = percent_encode_non_ascii_header(&bounded_norm);
    if let Ok(v) = HeaderValue::from_str(&ascii_norm) {
        hdrs.insert("x-cyberfly-normalized-text", v);
    }

    Ok(response)
}

fn percent_encode_non_ascii_header(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.as_bytes() {
        if (0x20..=0x7E).contains(b) {
            out.push(*b as char);
        } else if *b == b'\n' || *b == b'\r' || *b == b'\t' {
            out.push(' ');
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{:02X}", b);
        }
    }
    out
}

// -----------------------------------------------------------------------------
// Cancellation, Discovery & Usage
// -----------------------------------------------------------------------------

async fn cancel_request_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 1, "cancel_request", &id)?;
    if let Some(owner) = state.request_owners.get(&id) {
        if !identity.is_admin && identity.auth_method != "open" && owner.value() != &identity.tenant_id {
            return Err(map_db_error(DbError::AuthError(
                "Tenant does not own active request".into(),
            )));
        }
    }
    let cancelled = state.runtime.cancel(&id).await;
    Ok(Json(serde_json::json!({
        "request_id": id,
        "cancelled": cancelled,
    })))
}

async fn list_nodes_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let _id = authenticate_and_limit(&state, &headers, 1, "list_nodes", "/v1/nodes")?;
    let peers = state.scheduler.snapshot_peers(now_ms());
    Ok(Json(serde_json::json!({
        "local_node_id": state.local_node_id,
        "count": peers.len(),
        "nodes": peers,
    })))
}

async fn capacity_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let _id = authenticate_and_limit(&state, &headers, 1, "capacity", "/v1/capacity")?;
    let hw = HardwareProfile::discover(&state.data_dir);
    let backends = state.runtime.health_snapshot().await;
    let vms = state.compute_vm.list_instances();
    Ok(Json(serde_json::json!({
        "node_id": state.local_node_id,
        "hardware": hw,
        "admission": {
            "free_ram_bytes": state.admission.free_ram_bytes(),
            "free_inference_slots": state.admission.free_inference_slots(),
            "free_vm_slots": state.admission.free_vm_slots(),
        },
        "backends": backends,
        "active_vms": vms.len(),
    })))
}

#[derive(Debug, Deserialize)]
struct UsageQuery {
    tenant_id: Option<String>,
}

async fn usage_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Query(q): Query<UsageQuery>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 1, "usage", "/v1/usage")?;
    if !identity.is_admin && identity.auth_method != "open" {
        if let Some(ref requested_tenant) = q.tenant_id {
            if requested_tenant != &identity.tenant_id {
                return Err(map_db_error(DbError::AuthError(
                    "Cross-tenant usage inspection denied".into(),
                )));
            }
        }
    }
    let filter_owned: Option<String> = if identity.is_admin || identity.auth_method == "open" {
        q.tenant_id
    } else {
        Some(identity.tenant_id)
    };
    let (summary, records) = state
        .metering
        .summarize(filter_owned.as_deref())
        .map_err(map_db_error)?;
    Ok(Json(serde_json::json!({
        "summary": summary,
        "records": records,
    })))
}

// -----------------------------------------------------------------------------
// /v1/compute/instances (Firecracker + KVM MicroVMs — Approved Catalog Only)
// -----------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct LaunchVmHttpRequest {
    vcpu_count: u8,
    mem_size_mib: u32,
    #[serde(default = "default_disk_quota")]
    disk_quota_mib: u32,
    #[serde(default = "default_lease_secs")]
    lease_duration_secs: u64,
    #[serde(default)]
    kernel_id: Option<String>,
    #[serde(default)]
    rootfs_id: Option<String>,
    #[serde(default)]
    kernel_sha256: Option<String>,
    #[serde(default)]
    rootfs_sha256: Option<String>,
    #[serde(default)]
    kernel_path: Option<String>,
    #[serde(default)]
    rootfs_path: Option<String>,
    #[serde(default)]
    boot_args: Option<String>,
    #[serde(default)]
    allow_outbound_network: bool,
    #[serde(default)]
    env: HashMap<String, String>,
}

fn default_disk_quota() -> u32 {
    512
}
fn default_lease_secs() -> u64 {
    300
}

async fn launch_vm_instance_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Json(req): Json<LaunchVmHttpRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 50, "launch_vm", "/v1/compute/instances")?;
    let _ = &req.boot_args;
    if req.kernel_path.is_some() || req.rootfs_path.is_some() {
        return Err(map_db_error(DbError::AuthError(
            "Direct host paths (kernel_path/rootfs_path) are disallowed; supply approved kernel_id and rootfs_id".into(),
        )));
    }
    let kernel_id = req.kernel_id.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        map_db_error(DbError::InvalidData(
            "Approved kernel_id is required".into(),
        ))
    })?;
    let rootfs_id = req.rootfs_id.filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        map_db_error(DbError::InvalidData(
            "Approved rootfs_id is required".into(),
        ))
    })?;

    let approved_req = ApprovedVmLaunchRequest {
        tenant_id: identity.tenant_id.clone(),
        vcpu_count: req.vcpu_count,
        mem_size_mib: req.mem_size_mib,
        disk_quota_mib: req.disk_quota_mib,
        lease_duration_secs: req.lease_duration_secs,
        kernel_id,
        rootfs_id,
        kernel_sha256: req.kernel_sha256,
        rootfs_sha256: req.rootfs_sha256,
        allow_outbound_network: req.allow_outbound_network,
        env: req.env,
    };

    if state.compute_enabled {
        let ram_bytes = (approved_req.mem_size_mib as u64) * 1024 * 1024;
        let lease_req_id = format!("vm-{}", uuid::Uuid::new_v4());
        let lease = state
            .admission
            .try_acquire_lease(
                &state.signing_key,
                lease_req_id,
                identity.tenant_id.clone(),
                None,
                ram_bytes,
                1,
                true,
                approved_req.lease_duration_secs.saturating_mul(1000),
                now_ms(),
            )
            .await
            .map_err(map_db_error)?;

        match state
            .compute_vm
            .launch_vm_approved(
                approved_req.clone(),
                Some(lease.lease_id.clone()),
                Some(state.local_node_id.clone()),
            )
            .await
        {
            Ok(instance) => {
                crate::metrics::COMPUTE_VMS_ACTIVE.set(state.compute_vm.list_instances().len() as i64);
                state.audit.record(
                    &identity.tenant_id,
                    "launch_vm",
                    &instance.vm_id,
                    "ok",
                    "local vm launched",
                );
                return Ok((
                    StatusCode::CREATED,
                    Json(serde_json::json!({
                        "instance": VmPublicInstanceView::from(&instance),
                        "lease": lease,
                    })),
                ));
            }
            Err(local_err) => {
                let _ = state.admission.release_lease(&lease.lease_id).await;
                if !state.allow_remote_routing {
                    state.audit.record(
                        &identity.tenant_id,
                        "launch_vm",
                        "/v1/compute/instances",
                        "failed",
                        &local_err.to_string(),
                    );
                    return Err(map_db_error(local_err));
                }
            }
        }
    }

    if state.allow_remote_routing {
        if let Some(ref endpoint) = state.endpoint {
            let candidates = state.scheduler.rank_candidates(
                &SchedulingRequirements {
                    require_kvm: true,
                    min_ram_bytes: (approved_req.mem_size_mib as u64) * 1024 * 1024,
                    ..Default::default()
                },
                now_ms(),
            );
            for cand in candidates {
                if cand.node_id == state.local_node_id {
                    continue;
                }
                if let Ok(peer_id) = cand.node_id.parse::<iroh::EndpointId>() {
                    match call_remote_compute_unary(
                        endpoint,
                        peer_id,
                        &ComputeRpcRequest::ProvisionVm {
                            request_id: format!("vm-{}", uuid::Uuid::new_v4()),
                            request: approved_req.clone(),
                            lease: None,
                        },
                    )
                    .await
                    {
                        Ok(ComputeRpcResponse::VmInstance { instance, lease }) => {
                            let lid = lease.as_ref().map(|l| l.lease_id.clone());
                            state
                                .remote_vm_hosts
                                .insert(instance.vm_id.clone(), (cand.node_id.clone(), lid));
                            state.audit.record(
                                &identity.tenant_id,
                                "launch_vm_remote",
                                &instance.vm_id,
                                "ok",
                                &format!("peer={}", cand.node_id),
                            );
                            return Ok((
                                StatusCode::CREATED,
                                Json(serde_json::json!({
                                    "instance": instance,
                                    "lease": lease,
                                })),
                            ));
                        }
                        _ => continue,
                    }
                }
            }
        }
    }

    Err(map_db_error(DbError::ConfigError(
        "Firecracker KVM compute is disabled or unavailable locally and on P2P peers".into(),
    )))
}

async fn list_vm_instances_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 1, "list_vms", "/v1/compute/instances")?;
    let all = state.compute_vm.list_instances();
    let visible: Vec<VmPublicInstanceView> = all
        .iter()
        .filter(|v| identity.is_admin || identity.auth_method == "open" || v.tenant_id == identity.tenant_id)
        .map(VmPublicInstanceView::from)
        .collect();
    Ok(Json(serde_json::json!({
        "count": visible.len(),
        "instances": visible,
    })))
}

async fn get_vm_instance_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 1, "get_vm", &id)?;
    if let Some(rec) = state.compute_vm.get_instance(&id) {
        if !identity.is_admin && identity.auth_method != "open" && rec.tenant_id != identity.tenant_id {
            return Err(map_db_error(DbError::AuthError(
                "Tenant does not own VM instance".into(),
            )));
        }
        return Ok(Json(serde_json::json!({
            "instance": VmPublicInstanceView::from(&rec)
        })));
    }

    if let Some(remote) = state.remote_vm_hosts.get(&id) {
        if let Some(ref endpoint) = state.endpoint {
            if let Ok(peer_id) = remote.value().0.parse::<iroh::EndpointId>() {
                if let Ok(ComputeRpcResponse::VmStatus {
                    instance: Some(view),
                }) = call_remote_compute_unary(
                    endpoint,
                    peer_id,
                    &ComputeRpcRequest::GetVmStatus {
                        vm_id: id.clone(),
                        tenant_id: identity.tenant_id.clone(),
                    },
                )
                .await
                {
                    return Ok(Json(serde_json::json!({ "instance": view })));
                }
            }
        }
    }

    Err(map_db_error(DbError::NotFound(format!(
        "VM '{}' not found",
        id
    ))))
}

async fn stop_vm_instance_handler(
    State(state): State<ApiV1State>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, (StatusCode, Json<ApiErrorEnvelope>)> {
    let identity = authenticate_and_limit(&state, &headers, 1, "stop_vm", &id)?;
    if let Some(existing) = state.compute_vm.get_instance(&id) {
        if !identity.is_admin
            && identity.auth_method != "open"
            && existing.tenant_id != identity.tenant_id
        {
            return Err(map_db_error(DbError::AuthError(
                "Tenant does not own VM instance".into(),
            )));
        }
        let stopped = state.compute_vm.stop_vm(&id).await.map_err(map_db_error)?;
        if let Some(ref lid) = stopped.lease_id {
            let _ = state.admission.release_lease(lid).await;
        }
        crate::metrics::COMPUTE_VMS_ACTIVE.set(state.compute_vm.list_instances().len() as i64);

        let elapsed_secs = now_ms()
            .saturating_sub(stopped.created_at_ms)
            .max(1000) as f64
            / 1000.0;
        let vcpu_secs = elapsed_secs * (stopped.vcpu_count as f64);
        let _ = state.metering.record_idempotent(
            UsageRecord {
                usage_id: uuid::Uuid::new_v4().to_string(),
                request_id: format!("vm-stop-{}", stopped.vm_id),
                lease_id: stopped.lease_id.clone(),
                tenant_id: stopped.tenant_id.clone(),
                worker_node_id: stopped
                    .host_node_id
                    .clone()
                    .unwrap_or_else(|| state.local_node_id.clone()),
                model_id: None,
                service_kind: MeteredServiceKind::ComputeVm,
                prompt_tokens: 0,
                completion_tokens: 0,
                total_tokens: 0,
                ocr_pages: 0,
                tts_chars: 0,
                audio_duration_ms: 0,
                vm_vcpu_secs: vcpu_secs,
                compute_latency_ms: (elapsed_secs * 1000.0) as u64,
                cost_units: (vcpu_secs / 3600.0) * 10.0,
                currency: "CFLY".into(),
                created_at_ms: now_ms(),
                signature_hex: None,
                signer_pubkey_hex: None,
            },
            &state.signing_key,
        );

        state
            .audit
            .record(&identity.tenant_id, "stop_vm", &id, "ok", "vm stopped");
        return Ok(Json(serde_json::json!({
            "instance": VmPublicInstanceView::from(&stopped)
        })));
    }

    if let Some(remote) = state.remote_vm_hosts.get(&id).map(|e| e.value().clone()) {
        if let Some(ref endpoint) = state.endpoint {
            if let Ok(peer_id) = remote.0.parse::<iroh::EndpointId>() {
                match call_remote_compute_unary(
                    endpoint,
                    peer_id,
                    &ComputeRpcRequest::StopVm {
                        vm_id: id.clone(),
                        tenant_id: identity.tenant_id.clone(),
                    },
                )
                .await
                {
                    Ok(ComputeRpcResponse::VmInstance { instance, .. }) => {
                        state.remote_vm_hosts.remove(&id);
                        state.audit.record(
                            &identity.tenant_id,
                            "stop_vm_remote",
                            &id,
                            "ok",
                            &format!("peer={}", remote.0),
                        );
                        return Ok(Json(serde_json::json!({ "instance": instance })));
                    }
                    Ok(ComputeRpcResponse::Error { code, message }) if code == "unauthorized" => {
                        return Err(map_db_error(DbError::AuthError(message)));
                    }
                    _ => {}
                }
            }
        }
    }

    Err(map_db_error(DbError::NotFound(format!(
        "VM '{}' not found",
        id
    ))))
}
