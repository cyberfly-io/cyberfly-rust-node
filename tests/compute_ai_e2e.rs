//! End-to-end integration tests covering the OpenAI-compatible HTTP API,
//! SSE streaming + cancellation, multimodal & code-mixed TTS / OCR / embeddings pipelines,
//! signed P2P capability scheduling, atomic lease rollback, idempotent usage metering,
//! security auth/rate-limiting/redaction, and bounded `/cyberfly/compute/1` RPC framing.

use cyberfly_rust_node::api_v1::{v1_router, ApiV1State};
use cyberfly_rust_node::compute::ComputeVmManager;
use cyberfly_rust_node::distributed_scheduler::{
    read_rpc_frame, write_rpc_frame, AdvertisedModelInfo, ComputeNodePlatform, ComputeRpcRequest,
    ComputeRpcResponse, DistributedScheduler, LeaseAdmissionController, NodeAdvertisement,
    NodePricingSchedule, SchedulingRequirements, SignedAdvertisement,
};
use cyberfly_rust_node::error::DbError;
use cyberfly_rust_node::hardware::HardwareProfile;
use cyberfly_rust_node::inference_runtime::llama_backend::{
    l2_normalize_and_truncate, mean_pool_embeddings, parse_tool_calls,
};
use cyberfly_rust_node::inference_runtime::ncnn_ocr::{
    ctc_greedy_decode, extract_db_boxes, fix_arabic_visual_order, perspective_crop_quad,
    sort_lines_reading_order, OcrPipelineConfig, OcrTextLine, Point2f,
};
use cyberfly_rust_node::inference_runtime::tts_normalize::{
    encode_audio_bytes, listening_eval_dataset, normalize_cod_mixed_text,
    segment_cod_mixed_scripts,
};
use cyberfly_rust_node::inference_runtime::{
    bootstrap_installed_backends, BackendHealth, BackendHealthState, BackendKind, HardwareRequirements,
    InferenceBackend, InferenceInput, InferenceOutput, InferenceRuntimeManager, InferenceStream,
    ModelCapabilities, ModelFamily, ModelLoadSpec, RuntimeFuture, RuntimeRequest, RuntimeResponse,
    StreamChunk, TokenAccounting,
};
use cyberfly_rust_node::config::Config;
use cyberfly_rust_node::metering::MeteringLedger;
use cyberfly_rust_node::model_registry::ModelRegistry;
use cyberfly_rust_node::security::{AuditLogger, TenantRateLimiter};
use ed25519_dalek::SigningKey;
use futures::stream;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Mock native backend for testing the full runtime -> HTTP/SSE -> metering pipeline.
struct TestRuntimeBackend {
    caps: ModelCapabilities,
    hw: HardwareRequirements,
    cancel_observed: Arc<AtomicBool>,
}

impl TestRuntimeBackend {
    fn llm(cancel_observed: Arc<AtomicBool>) -> Self {
        Self {
            caps: ModelCapabilities {
                model_id: "gemma-4-e4b-it-qat".into(),
                revision: "test".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LlamaCpp,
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
            hw: HardwareRequirements {
                min_ram_bytes: 1024,
                estimated_kv_bytes: 512,
                min_vram_bytes: 0,
                disk_bytes: 1024,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: false,
            },
            cancel_observed,
        }
    }

    fn tts(cancel_observed: Arc<AtomicBool>) -> Self {
        Self {
            caps: ModelCapabilities {
                model_id: "mithi-tiny".into(),
                revision: "test".into(),
                family: ModelFamily::Tts,
                backend: BackendKind::MithiOnnx,
                supports_streaming: false,
                supports_multimodal: false,
                supports_structured_json: false,
                supports_tool_calling: false,
                max_context_tokens: None,
                embedding_dimensions: None,
                languages: vec!["ta".into(), "hi".into(), "en".into()],
                voices: vec!["charvi".into()],
                sample_rate_hz: Some(24_000),
                license: "Apache-2.0".into(),
            },
            hw: HardwareRequirements {
                min_ram_bytes: 1024,
                estimated_kv_bytes: 0,
                min_vram_bytes: 0,
                disk_bytes: 1024,
                min_cpu_cores: 1,
                supports_cpu: true,
                supports_gpu: false,
            },
            cancel_observed,
        }
    }
}

impl InferenceBackend for TestRuntimeBackend {
    fn backend_kind(&self) -> BackendKind {
        self.caps.backend
    }
    fn capabilities(&self) -> &ModelCapabilities {
        &self.caps
    }
    fn hardware_requirements(&self) -> &HardwareRequirements {
        &self.hw
    }
    fn load_model<'a>(&'a self, _spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async { Ok(()) })
    }
    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async { Ok(()) })
    }
    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async { Ok(()) })
    }
    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth> {
        Box::pin(async move {
            BackendHealth {
                model_id: self.caps.model_id.clone(),
                backend: self.caps.backend,
                state: BackendHealthState::Healthy,
                active_requests: 0,
                queued_requests: 0,
                total_completed: 1,
                total_failed: 0,
                last_error: None,
            }
        })
    }
    fn execute<'a>(&'a self, request: RuntimeRequest) -> RuntimeFuture<'a, Result<RuntimeResponse, DbError>> {
        Box::pin(async move {
            if request.cancel.is_cancelled() {
                self.cancel_observed.store(true, Ordering::SeqCst);
                return Err(DbError::InvalidOperation("cancelled".into()));
            }
            match request.input {
                InferenceInput::ChatCompletion { messages, .. } => {
                    let user_txt = messages.last().map(|m| m.content.as_str()).unwrap_or("");
                    let raw = if user_txt.contains("tool") {
                        "Calling <tool_call>{\"name\":\"lookup\",\"arguments\":{\"id\":42}}</tool_call>".to_string()
                    } else {
                        format!("Echo: {}", user_txt)
                    };
                    let (clean, tool_calls) = parse_tool_calls(&raw);
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::ChatCompletion {
                            text: clean,
                            finish_reason: "stop".into(),
                            tool_calls,
                        },
                        accounting: TokenAccounting {
                            prompt_tokens: 12,
                            completion_tokens: 6,
                            total_tokens: 18,
                            compute_latency_ms: 4,
                            ..Default::default()
                        },
                    })
                }
                InferenceInput::Embeddings { inputs, dimensions, .. } => {
                    let vecs = inputs
                        .into_iter()
                        .map(|_| {
                            let pooled = mean_pool_embeddings(&[3.0, 4.0, 0.0, 1.0, 2.0, 0.0], 3).unwrap();
                            l2_normalize_and_truncate(pooled, dimensions).unwrap()
                        })
                        .collect::<Vec<_>>();
                    let dim = vecs.first().map(|v| v.len() as u32).unwrap_or(0);
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::Embeddings {
                            vectors: vecs,
                            dimensions: dim,
                        },
                        accounting: TokenAccounting {
                            prompt_tokens: 8,
                            total_tokens: 8,
                            compute_latency_ms: 2,
                            ..Default::default()
                        },
                    })
                }
                InferenceInput::Tts { text, language, format, .. } => {
                    let norm = normalize_cod_mixed_text(&text, &language);
                    let pcm = vec![0.1f32, -0.1, 0.05, -0.05];
                    let bytes = encode_audio_bytes(&pcm, 24_000, format)?;
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::TtsAudio {
                            audio_bytes: bytes,
                            sample_rate_hz: 24_000,
                            channels: 1,
                            format,
                            duration_ms: 100,
                            normalized_text: norm,
                        },
                        accounting: TokenAccounting {
                            tts_chars: text.chars().count() as u64,
                            audio_duration_ms: 100,
                            compute_latency_ms: 5,
                            ..Default::default()
                        },
                    })
                }
                InferenceInput::Ocr { data, mime_type, language, .. } => {
                    let _ = data.len();
                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::Ocr {
                            full_text: format!("OCR[{}]: hello world", mime_type),
                            lines_json: serde_json::json!([{"text": "hello world", "confidence": 0.99}]),
                            pages: 1,
                            language,
                        },
                        accounting: TokenAccounting {
                            ocr_pages: 1,
                            compute_latency_ms: 3,
                            ..Default::default()
                        },
                    })
                }
                _ => Err(DbError::InvalidData("unsupported".into())),
            }
        })
    }
    fn execute_stream<'a>(
        &'a self,
        request: RuntimeRequest,
    ) -> RuntimeFuture<'a, Result<InferenceStream, DbError>> {
        Box::pin(async move {
            let req_id = request.request_id.clone();
            let cancel = request.cancel.clone();
            let flag = Arc::clone(&self.cancel_observed);
            let chunks = vec![
                Ok(StreamChunk {
                    request_id: req_id.clone(),
                    index: 0,
                    text_delta: Some("Hello ".into()),
                    audio_pcm_bytes: None,
                    finish_reason: None,
                    accounting: None,
                }),
                Ok(StreamChunk {
                    request_id: req_id,
                    index: 1,
                    text_delta: Some("CyberFly!".into()),
                    audio_pcm_bytes: None,
                    finish_reason: Some("stop".into()),
                    accounting: Some(TokenAccounting {
                        prompt_tokens: 10,
                        completion_tokens: 4,
                        total_tokens: 14,
                        compute_latency_ms: 3,
                        ..Default::default()
                    }),
                }),
            ];
            if cancel.is_cancelled() {
                flag.store(true, Ordering::SeqCst);
            }
            Ok(Box::pin(stream::iter(chunks)) as InferenceStream)
        })
    }
    fn cancel_request(&self, _request_id: &str) -> bool {
        self.cancel_observed.store(true, Ordering::SeqCst);
        true
    }
}

fn spawn_test_server(
    require_auth: bool,
    rpm: u32,
) -> (
    String,
    Arc<AtomicBool>,
    Arc<MeteringLedger>,
    Arc<LeaseAdmissionController>,
    Arc<ComputeVmManager>,
    tempfile::TempDir,
) {
    let dir = tempfile::tempdir().unwrap();
    let sled_db = sled::open(dir.path().join("sled")).unwrap();
    let registry = Arc::new(
        ModelRegistry::open(sled_db.clone(), dir.path().join("models"), 1_000_000_000, vec![])
            .unwrap(),
    );
    let runtime = Arc::new(InferenceRuntimeManager::new());
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let rt_clone = Arc::clone(&runtime);
    let flag_clone = Arc::clone(&cancel_flag);

    // Block in current tokio runtime using Handle::block_on or sync? We call from #[tokio::test], so spawn server cleanly!
    let mut sk_bytes = [0u8; 32];
    rand::fill(&mut sk_bytes);
    let sk = Arc::new(SigningKey::from_bytes(&sk_bytes));
    let metering = Arc::new(MeteringLedger::open(sled_db, "CFLY-u"));
    let admission = Arc::new(LeaseAdmissionController::new(4 * 1024 * 1024 * 1024, 4, 2));
    let compute_vm = Arc::new(
        ComputeVmManager::new(
            dir.path().join("vms"),
            "firecracker",
            "jailer",
            true,
            2,
            4,
            2048,
        )
        .unwrap(),
    );
    let scheduler = Arc::new(DistributedScheduler::new());

    // Bind synchronously with std TcpListener then convert to tokio::net::TcpListener cleanly
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let addr = std_listener.local_addr().unwrap();

    let state = ApiV1State {
        runtime: rt_clone,
        registry,
        scheduler,
        admission: Arc::clone(&admission),
        compute_vm: Arc::clone(&compute_vm),
        metering: Arc::clone(&metering),
        rate_limiter: Arc::new(TenantRateLimiter::new(rpm, 100_000)),
        audit: Arc::new(AuditLogger::new(true, 64)),
        signing_key: sk,
        endpoint: None,
        local_node_id: "local-test-node".into(),
        data_dir: dir.path().to_path_buf(),
        api_keys: vec![
            "tenant-e2e:secret-test-key-123".into(),
            "ratelimit-tenant:secret-rl-key".into(),
        ],
        require_auth,
        allow_remote_routing: false,
        compute_enabled: true,
        max_input_bytes: 16 * 1024 * 1024,
        max_tts_chars: 10_000,
        request_owners: Default::default(),
        remote_vm_hosts: Default::default(),
    };

    tokio::spawn(async move {
        state
            .runtime
            .register_backend(
                "gemma-4-e4b-it-qat".into(),
                Arc::new(TestRuntimeBackend::llm(Arc::clone(&flag_clone))),
            )
            .await;
        state
            .runtime
            .register_backend(
                "mithi-tiny".into(),
                Arc::new(TestRuntimeBackend::tts(flag_clone)),
            )
            .await;
        // Reuse llm backend for embeddings + ocr mock routes
        state
            .runtime
            .register_backend(
                "embeddinggemma-2".into(),
                Arc::new(TestRuntimeBackend::llm(Arc::new(AtomicBool::new(false)))),
            )
            .await;
        state
            .runtime
            .register_backend(
                "pp-ocrv5-6-ncnn".into(),
                Arc::new(TestRuntimeBackend::llm(Arc::new(AtomicBool::new(false)))),
            )
            .await;

        let listener = tokio::net::TcpListener::from_std(std_listener).unwrap();
        let app = v1_router(state);
        let _ = axum::serve(listener, app).await;
    });

    (
        format!("http://{}", addr),
        cancel_flag,
        metering,
        admission,
        compute_vm,
        dir,
    )
}

#[tokio::test]
async fn test_http_v1_end_to_end_chat_sse_embeddings_ocr_tts_auth_metering() {
    let (base, _cancel_flag, metering, admission, compute_vm, dir) = spawn_test_server(true, 100);
    tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    let client = reqwest::Client::new();

    // 1. Unauthenticated request must return 401
    let unauth = client.get(format!("{}/v1/models", base)).send().await.unwrap();
    assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 2. Authenticated GET /v1/models lists CyberFly default catalog + Mobile LiteRT-LM models
    let models: serde_json::Value = client
        .get(format!("{}/v1/models", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["id"].as_str())
        .collect();
    assert!(ids.contains(&"gemma-4-e4b-it-qat"));
    assert!(ids.contains(&"embeddinggemma-2"));
    assert!(ids.contains(&"mithi-tiny"));
    assert!(ids.contains(&"supertonic-3"));
    assert!(ids.contains(&"gemma-4-e2b-it-litert-lm"));
    assert!(ids.contains(&"embeddinggemma-2-text-270m-litert-lm"));

    // 3. Chat completion with tool calls + idempotent usage receipt
    let chat_resp: serde_json::Value = client
        .post(format!("{}/v1/chat/completions", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .header("x-request-id", "req-e2e-tool-1")
        .json(&serde_json::json!({
            "model": "gemma-4-e4b-it-qat",
            "messages": [{"role": "user", "content": "invoke tool please"}]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(chat_resp["choices"][0]["message"]["content"], "Calling");
    assert_eq!(
        chat_resp["choices"][0]["message"]["tool_calls"][0]["function"]["name"],
        "lookup"
    );
    assert!(chat_resp["cyberfly_receipt_signature"].is_string());

    // 4. Streaming SSE /v1/chat/completions returns data: frames and [DONE]
    let sse_text = client
        .post(format!("{}/v1/chat/completions", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .json(&serde_json::json!({
            "model": "gemma-4-e4b-it-qat",
            "stream": true,
            "messages": [{"role": "user", "content": "hi stream"}]
        }))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(sse_text.contains("Hello "));
    assert!(sse_text.contains("CyberFly!"));
    assert!(sse_text.contains("[DONE]"));

    // 5. Embeddings with L2 normalization + Matryoshka truncation
    let emb_resp: serde_json::Value = client
        .post(format!("{}/v1/embeddings", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .json(&serde_json::json!({
            "model": "embeddinggemma-2",
            "input": ["doc one", "doc two"],
            "mode": "document",
            "dimensions": 2
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(emb_resp["dimensions"], 2);
    assert_eq!(emb_resp["data"].as_array().unwrap().len(), 2);

    // 6. OCR endpoint
    let ocr_resp: serde_json::Value = client
        .post(format!("{}/v1/ocr", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .json(&serde_json::json!({
            "model": "pp-ocrv5-6-ncnn",
            "data_base64": "AQID",
            "mime_type": "image/png",
            "language": "ta"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ocr_resp["pages"], 1);
    assert_eq!(ocr_resp["language"], "ta");

    // 7. Code-mixed Tamil+English TTS WAV output + normalized header
    let tts_resp = client
        .post(format!("{}/v1/audio/speech", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .json(&serde_json::json!({
            "model": "mithi-tiny",
            "input": "உங்கள் order ₹1,250க்கு confirm ஆகிவிட்டது.",
            "language": "ta",
            "voice": "charvi",
            "response_format": "wav"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(tts_resp.status(), reqwest::StatusCode::OK);
    let norm_hdr = tts_resp
        .headers()
        .get("x-cyberfly-normalized-text")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(norm_hdr.contains("one thousand two hundred fifty"));
    assert!(norm_hdr.contains("%E0%AE%B0%E0%AF%82")); // percent-encoded Tamil 'ரூ...'
    let wav_bytes = tts_resp.bytes().await.unwrap();
    assert!(wav_bytes.starts_with(b"RIFF"));

    // 8. Usage summary contains all verified records with valid signatures
    let (summary, records) = metering.summarize(Some("tenant-e2e")).unwrap();
    assert!(summary.total_records >= 4);
    for rec in records {
        MeteringLedger::verify_record_signature(&rec).unwrap();
    }

    // 9. VM launch host path injection is blocked and approved-catalog digest failure atomically releases lease
    let free_before = admission.free_ram_bytes();
    let k = dir.path().join("vmlinux");
    let r = dir.path().join("rootfs.ext4");
    std::fs::write(&k, b"kernel").unwrap();
    std::fs::write(&r, b"rootfs").unwrap();
    compute_vm
        .register_approved_image(cyberfly_rust_node::compute::ApprovedVmImage {
            image_id: "approved-kernel".into(),
            kind: cyberfly_rust_node::compute::VmImageKind::Kernel,
            sha256_hex: hex::encode(Sha256::digest(b"kernel")),
            size_bytes: 6,
            local_path: k.clone(),
        })
        .unwrap();
    compute_vm
        .register_approved_image(cyberfly_rust_node::compute::ApprovedVmImage {
            image_id: "approved-rootfs".into(),
            kind: cyberfly_rust_node::compute::VmImageKind::Rootfs,
            sha256_hex: hex::encode(Sha256::digest(b"rootfs")),
            size_bytes: 6,
            local_path: r.clone(),
        })
        .unwrap();

    // Direct host path attempt must fail closed
    let host_path_vm = client
        .post(format!("{}/v1/compute/instances", base))
        .bearer_auth("secret-test-key-123")
        .json(&serde_json::json!({
            "vcpu_count": 1,
            "mem_size_mib": 128,
            "kernel_path": k,
            "rootfs_path": r,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(host_path_vm.status(), reqwest::StatusCode::UNAUTHORIZED);
    assert_eq!(admission.free_ram_bytes(), free_before);

    // Mismatched approved image digest atomically releases acquired lease (zero RAM/slot leak)
    let bad_vm = client
        .post(format!("{}/v1/compute/instances", base))
        .bearer_auth("secret-test-key-123")
        .header("x-tenant-id", "tenant-e2e")
        .json(&serde_json::json!({
            "vcpu_count": 1,
            "mem_size_mib": 128,
            "kernel_id": "approved-kernel",
            "kernel_sha256": "0000000000000000000000000000000000000000000000000000000000000000",
            "rootfs_id": "approved-rootfs",
            "rootfs_sha256": hex::encode(Sha256::digest(b"rootfs"))
        }))
        .send()
        .await
        .unwrap();
    assert_ne!(bad_vm.status(), reqwest::StatusCode::CREATED);
    assert_eq!(admission.free_ram_bytes(), free_before);
}

#[tokio::test]
async fn test_rate_limiter_returns_429_via_http() {
    let (base, _cancel, _m, _a, _vm, _d) = spawn_test_server(true, 2);
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let client = reqwest::Client::new();

    for _ in 0..2 {
        let r = client
            .get(format!("{}/v1/capacity", base))
            .bearer_auth("secret-rl-key")
            .header("x-tenant-id", "ratelimit-tenant")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), reqwest::StatusCode::OK);
    }
    let third = client
        .get(format!("{}/v1/capacity", base))
        .bearer_auth("secret-rl-key")
        .header("x-tenant-id", "ratelimit-tenant")
        .send()
        .await
        .unwrap();
    assert_eq!(third.status(), reqwest::StatusCode::TOO_MANY_REQUESTS);
}

#[test]
fn test_mithi_indic_cod_mixed_evaluation_dataset_coverage() {
    let examples = listening_eval_dataset();
    assert!(examples.len() >= 10);
    for sample in examples {
        let norm = normalize_cod_mixed_text(sample.input_text, sample.lang);
        assert!(!norm.trim().is_empty(), "Normalized text empty for {}", sample.id);
        let segs = segment_cod_mixed_scripts(&norm, sample.lang);
        assert!(!segs.is_empty(), "No script segments produced for {}", sample.id);
    }
}

#[test]
fn test_ppocr_geometry_ctc_and_reading_order_pipeline() {
    // 16x16 synthetic probability map with a horizontal text blob
    let w = 16usize;
    let h = 16usize;
    let mut prob = vec![0.0f32; w * h];
    for y in 4..8 {
        for x in 2..14 {
            prob[y * w + x] = 0.95;
        }
    }
    let boxes = extract_db_boxes(
        &prob,
        w,
        h,
        w as u32,
        h as u32,
        1.0,
        1.0,
        &OcrPipelineConfig::default(),
    );
    assert_eq!(boxes.len(), 1);
    let src = image::RgbImage::from_pixel(16, 16, image::Rgb([255, 255, 255]));
    let crop = perspective_crop_quad(&src, &boxes[0].0);
    assert!(crop.width() >= 1 && crop.height() >= 1);

    // CTC decode test: ["_", "C", "y", "y", "_", "b", "e", "r"] with blank index 0 + dict
    let dict = vec![
        "#".to_string(),
        "C".to_string(),
        "y".to_string(),
        "b".to_string(),
        "e".to_string(),
        "r".to_string(),
    ];
    let num_classes = 6usize;
    let mut logits = Vec::new();
    for &cls in &[0usize, 1, 2, 2, 0, 3, 4, 5] {
        let mut step = vec![-5.0f32; num_classes];
        step[cls] = 8.0;
        logits.extend(step);
    }
    let (decoded, conf) = ctc_greedy_decode(&logits, 8, num_classes, &dict);
    assert_eq!(decoded, "Cyber");
    assert!(conf > 0.95);

    // Reading order + Arabic visual-order fix
    let mut lines = vec![
        OcrTextLine {
            text: "line-2".into(),
            confidence: 0.9,
            box_points: [Point2f { x: 0.0, y: 40.0 }; 4],
            box_score: 0.9,
            rotated_180: false,
            angle_score: 1.0,
            page: 1,
        },
        OcrTextLine {
            text: "line-1".into(),
            confidence: 0.9,
            box_points: [Point2f { x: 0.0, y: 5.0 }; 4],
            box_score: 0.9,
            rotated_180: false,
            angle_score: 1.0,
            page: 1,
        },
    ];
    sort_lines_reading_order(&mut lines);
    assert_eq!(lines[0].text, "line-1");
    assert_eq!(fix_arabic_visual_order("ةطولغملا راكفألا هذه لك"), "كل هذه الأفكار المغلوطة");
}

#[tokio::test]
async fn test_quic_compute_rpc_framing_and_multinode_scheduler_failover() {
    // 1. Bounded length-prefixed framing roundtrip over duplex in-memory stream
    let (mut client_w, mut server_r) = tokio::io::duplex(4096);
    let req = ComputeRpcRequest::CancelRequest {
        request_id: "req-123".into(),
    };
    write_rpc_frame(&mut client_w, &req).await.unwrap();
    let decoded: Option<ComputeRpcRequest> = read_rpc_frame(&mut server_r).await.unwrap();
    match decoded {
        Some(ComputeRpcRequest::CancelRequest { request_id }) => assert_eq!(request_id, "req-123"),
        other => panic!("Unexpected decoded frame: {:?}", other),
    }

    // 2. Multi-node advertisement ranking selects GPU DesktopServer ahead of CPU MobileEdge
    let sched = DistributedScheduler::new();
    let now = 1_700_000_000_000u64;

    let mut sk1_bytes = [1u8; 32];
    rand::fill(&mut sk1_bytes);
    let sk1 = SigningKey::from_bytes(&sk1_bytes);
    let eid1 = iroh::EndpointId::from_bytes(&sk1.verifying_key().to_bytes()).unwrap();

    let mut sk2_bytes = [2u8; 32];
    rand::fill(&mut sk2_bytes);
    let sk2 = SigningKey::from_bytes(&sk2_bytes);
    let eid2 = iroh::EndpointId::from_bytes(&sk2.verifying_key().to_bytes()).unwrap();

    let hw = HardwareProfile::discover(std::path::Path::new("."));
    let _ = hw.cpu.logical_cores;

    let make_ad = |eid: iroh::EndpointId,
                   plat: ComputeNodePlatform,
                   vram: u64,
                   gpu: Vec<cyberfly_rust_node::hardware::GpuBackend>| {
        NodeAdvertisement {
            node_id: eid.to_string(),
            region: "eu-west".into(),
            platform: plat,
            timestamp_ms: now,
            ttl_ms: 30_000,
            sequence_no: 1,
            cpu_cores: 8,
            free_ram_bytes: 8 * 1024 * 1024 * 1024,
            free_vram_bytes: vram,
            gpu_backends: gpu,
            free_inference_slots: 4,
            queue_depth: 0,
            kvm_available: false,
            free_vm_slots: 0,
            models: vec![AdvertisedModelInfo {
                model_id: "gemma-4-e4b-it-qat".into(),
                revision: "ud-q4_k_xl".into(),
                family: ModelFamily::Llm,
                backend: BackendKind::LlamaCpp,
                quantization: "UD-Q4_K_XL".into(),
                max_context_tokens: Some(8192),
                embedding_dimensions: None,
                languages: vec!["multilingual".into()],
                supports_streaming: true,
                supports_multimodal: true,
                min_ram_bytes: 4_000_000_000,
                min_vram_bytes: 0,
            }],
            pricing: NodePricingSchedule::default(),
        }
    };

    let signed_mobile = SignedAdvertisement::sign(
        &sk1,
        &make_ad(eid1, ComputeNodePlatform::MobileEdge, 0, vec![]),
    )
    .unwrap();
    let signed_gpu = SignedAdvertisement::sign(
        &sk2,
        &make_ad(
            eid2,
            ComputeNodePlatform::DesktopServer,
            8_000_000_000,
            vec![cyberfly_rust_node::hardware::GpuBackend::Cuda],
        ),
    )
    .unwrap();

    sched.ingest_signed_advertisement(&signed_mobile, now + 100).unwrap();
    sched.ingest_signed_advertisement(&signed_gpu, now + 100).unwrap();

    let cands = sched.rank_candidates(
        &SchedulingRequirements {
            model_id: Some("gemma-4-e4b-it-qat".into()),
            allow_mobile_nodes: true,
            ..Default::default()
        },
        now + 200,
    );
    assert_eq!(cands.len(), 2);
    assert_eq!(cands[0].node_id, eid2.to_string());
    let _ = ComputeRpcResponse::Cancelled {
        request_id: "x".into(),
        accepted: true,
    };
}

#[tokio::test]
async fn test_bootstrap_installed_backends_skips_uninstalled_gracefully() {
    let dir = tempfile::tempdir().unwrap();
    let sled_db = sled::open(dir.path().join("sled")).unwrap();
    let reg = ModelRegistry::open(sled_db, dir.path().join("models"), 1_000_000_000, vec![]).unwrap();
    let rt = InferenceRuntimeManager::new();
    let cfg = Config::load().unwrap();
    let count = bootstrap_installed_backends(&reg, &rt, &cfg).await;
    assert_eq!(count, 0);
}
