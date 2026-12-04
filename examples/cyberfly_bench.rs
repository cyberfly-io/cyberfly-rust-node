//! Reproducible host-local benchmark suite for CyberFly compute & inference primitives.
//!
//! Run with:
//! `cargo run --release --example cyberfly_bench`

use cyberfly_rust_node::distributed_scheduler::{
    AdvertisedModelInfo, ComputeNodePlatform, DistributedScheduler, NodeAdvertisement,
    NodePricingSchedule, SchedulingRequirements, SignedAdvertisement,
};
use cyberfly_rust_node::hardware::HardwareProfile;
use cyberfly_rust_node::inference_runtime::llama_backend::{
    l2_normalize_and_truncate, mean_pool_embeddings,
};
use cyberfly_rust_node::inference_runtime::ncnn_ocr::{
    ctc_greedy_decode, extract_db_boxes, OcrPipelineConfig,
};
use cyberfly_rust_node::inference_runtime::tts_normalize::{
    encode_audio_bytes, normalize_cod_mixed_text,
};
use cyberfly_rust_node::inference_runtime::{AudioOutputFormat, BackendKind, ModelFamily};
use cyberfly_rust_node::metering::{MeteredServiceKind, MeteringLedger, UsageRecord};
use ed25519_dalek::SigningKey;
use std::time::Instant;

fn bench_op<F: FnMut()>(name: &str, iters: usize, mut f: F) {
    for _ in 0..5 {
        f();
    }
    let t0 = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = t0.elapsed();
    let ns_per_op = elapsed.as_nanos() as f64 / iters as f64;
    let ops_per_sec = (iters as f64) / elapsed.as_secs_f64();
    println!(
        "{:<48} {:>8} iters | {:>10.2} us/op | {:>11.1} ops/sec",
        name,
        iters,
        ns_per_op / 1000.0,
        ops_per_sec
    );
}

fn main() {
    let hw = HardwareProfile::discover(std::path::Path::new("."));
    println!("=== CyberFly Node Host Benchmark ===");
    println!(
        "Host: os={} arch={} cores={} avail_ram_mb={} gpus={} kvm={}",
        hw.os,
        hw.cpu.arch,
        hw.cpu.logical_cores,
        hw.available_ram_bytes / (1024 * 1024),
        hw.gpus.len(),
        hw.virtualization.kvm_available
    );
    println!();

    // 1. Mithi Indic + English code-mixed text normalization + WAV encoding
    let sample = "உங்கள் order ₹1,250க்கு 10:30 AM-க்கு confirm ஆகிவிட்டது. OTP 456789.";
    bench_op("tts_normalize_indian_cod_mixed", 5_000, || {
        let _ = normalize_cod_mixed_text(sample, "ta");
    });

    let pcm = vec![0.05f32; 24_000]; // 1 sec 24kHz mono audio
    bench_op("tts_wav_encode_24khz_1s", 500, || {
        let _ = encode_audio_bytes(&pcm, 24_000, AudioOutputFormat::Wav).unwrap();
    });

    // 2. Embedding pooling (768d * 64 tokens -> L2 normalize)
    let raw_emb = vec![0.25f32; 64 * 768];
    bench_op("embedding_mean_pool_768d_64tok_l2_norm", 2_000, || {
        let p = mean_pool_embeddings(&raw_emb, 768).unwrap();
        let _ = l2_normalize_and_truncate(p, Some(768)).unwrap();
    });

    // 3. PP-OCR DB probability box extraction (256x256 synthetic bitmap) + CTC decode
    let mut prob = vec![0.0f32; 256 * 256];
    for y in 20..36 {
        for x in 20..220 {
            prob[y * 256 + x] = 0.92;
        }
    }
    let cfg = OcrPipelineConfig::default();
    bench_op("ocr_db_box_extract_256x256", 200, || {
        let _ = extract_db_boxes(&prob, 256, 256, 512, 512, 0.5, 0.5, &cfg);
    });

    let dict: Vec<String> = (0..128).map(|i| format!("{}", (i % 10))).collect();
    let logits = vec![0.1f32; 40 * 128];
    bench_op("ocr_ctc_greedy_decode_40x128", 2_000, || {
        let _ = ctc_greedy_decode(&logits, 40, 128, &dict);
    });

    // 4. Signed advertisement verify + candidate scoring
    let mut skb = [7u8; 32];
    rand::fill(&mut skb);
    let sk = SigningKey::from_bytes(&skb);
    let eid = iroh::EndpointId::from_bytes(&sk.verifying_key().to_bytes()).unwrap();
    let ad = NodeAdvertisement {
        node_id: eid.to_string(),
        region: "in-south".into(),
        platform: ComputeNodePlatform::DesktopServer,
        timestamp_ms: 1_700_000_000_000,
        ttl_ms: 60_000,
        sequence_no: 1,
        cpu_cores: hw.cpu.logical_cores,
        free_ram_bytes: hw.available_ram_bytes,
        free_vram_bytes: hw.free_vram_bytes(),
        gpu_backends: vec![],
        free_inference_slots: 4,
        queue_depth: 0,
        kvm_available: hw.virtualization.kvm_available,
        free_vm_slots: 2,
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
    };
    let signed = SignedAdvertisement::sign(&sk, &ad).unwrap();
    bench_op("p2p_ad_ed25519_verify_and_decode", 5_000, || {
        let _ = signed.verify_and_decode(1_700_000_005_000).unwrap();
    });

    let sched = DistributedScheduler::new();
    sched.ingest_verified_advertisement(ad).unwrap();
    let reqs = SchedulingRequirements {
        model_id: Some("gemma-4-e4b-it-qat".into()),
        ..Default::default()
    };
    bench_op("p2p_scheduler_rank_candidates", 5_000, || {
        let _ = sched.rank_candidates(&reqs, 1_700_000_005_000);
    });

    // 5. Idempotent signed usage ledger Sled write
    let tmp = tempfile::tempdir().unwrap();
    let db = sled::open(tmp.path()).unwrap();
    let ledger = MeteringLedger::open(db, "CFLY-u");
    let mut idx = 0u64;
    bench_op("metering_sign_and_sled_persist", 1_000, || {
        idx += 1;
        let rec = UsageRecord {
            usage_id: format!("u-{}", idx),
            request_id: format!("r-{}", idx),
            lease_id: None,
            tenant_id: "bench".into(),
            worker_node_id: eid.to_string(),
            model_id: Some("gemma-4-e4b-it-qat".into()),
            service_kind: MeteredServiceKind::Llm,
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            ocr_pages: 0,
            tts_chars: 0,
            audio_duration_ms: 0,
            vm_vcpu_secs: 0.0,
            compute_latency_ms: 10,
            cost_units: 0.15,
            currency: "CFLY-u".into(),
            created_at_ms: 1_700_000_000_000,
            signature_hex: None,
            signer_pubkey_hex: None,
        };
        let _ = ledger.record_idempotent(rec, &sk).unwrap();
    });
}
