//! Native Rust + ONNX Runtime implementation for Supertonic 3 (Supertone/supertonic-3).
//!
//! Verified upstream language catalog (31 languages):
//! `en, ko, ja, ar, bg, cs, da, de, el, es, et, fi, fr, hi, hr, hu, id, it, lt, lv, nl, pl, pt, ro, ru, sk, sl, sv, tr, uk, vi`
//! Weights license: BigScience Open RAIL-M (`LICENSE` in `Supertone/supertonic-3`, distinct from MIT/Apache helper code).

use crate::error::DbError;
use crate::inference_runtime::tts_normalize::encode_audio_bytes;
use crate::inference_runtime::{
    AudioOutputFormat, BackendHealth, BackendHealthState, BackendKind, HardwareRequirements,
    InferenceBackend, InferenceInput, InferenceOutput, InferenceStream, ModelCapabilities,
    ModelLoadSpec, RuntimeFuture, RuntimeRequest, RuntimeResponse, StreamChunk, TokenAccounting,
};
use futures::stream;
use serde::Deserialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use tokio::sync::RwLock;
use tracing::info;
use unicode_normalization::UnicodeNormalization;

pub const SUPERTONIC_WEIGHTS_LICENSE: &str = "BigScience Open RAIL-M";

pub const SUPERTONIC_LANGUAGES: &[&str] = &[
    "en", "ko", "ja", "ar", "bg", "cs", "da", "de", "el", "es", "et", "fi", "fr", "hi", "hr",
    "hu", "id", "it", "lt", "lv", "nl", "pl", "pt", "ro", "ru", "sk", "sl", "sv", "tr", "uk",
    "vi",
];

pub const SUPERTONIC_VOICES: &[&str] = &[
    "F1", "F2", "F3", "F4", "F5", "M1", "M2", "M3", "M4", "M5",
];

#[derive(Debug, Clone, Deserialize)]
pub struct SupertonicConfigJson {
    pub ae: SupertonicAeConfig,
    pub ttl: SupertonicTtlConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SupertonicAeConfig {
    pub sample_rate: i32,
    pub base_chunk_size: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SupertonicTtlConfig {
    pub chunk_compress_factor: i32,
    pub latent_dim: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct VoiceStyleJson {
    pub style_ttl: StyleTensorJson,
    pub style_dp: StyleTensorJson,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StyleTensorJson {
    pub data: Vec<Vec<Vec<f32>>>,
    pub dims: Vec<usize>,
}

/// Preprocess input text identically to `supertone-inc/supertonic/rust/src/helper.rs`.
pub fn supertonic_preprocess_text(raw: &str, lang: &str) -> Result<String, DbError> {
    if !SUPERTONIC_LANGUAGES.contains(&lang) && lang != "na" {
        return Err(DbError::InvalidData(format!(
            "Unsupported Supertonic 3 language '{}'; valid: {:?}",
            lang, SUPERTONIC_LANGUAGES
        )));
    }
    let mut text: String = raw.nfkd().collect();
    for (from, to) in [
        ("–", "-"),
        ("‑", "-"),
        ("—", "-"),
        ("_", " "),
        ("\u{201C}", "\""),
        ("\u{201D}", "\""),
        ("\u{2018}", "'"),
        ("\u{2019}", "'"),
        ("´", "'"),
        ("`", "'"),
        ("[", " "),
        ("]", " "),
        ("|", " "),
        ("/", " "),
        ("#", " "),
    ] {
        text = text.replace(from, to);
    }
    for (from, to) in [("@", " at "), ("e.g.,", "for example, "), ("i.e.,", "that is, ")] {
        text = text.replace(from, to);
    }
    text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if !text.is_empty() && !text.ends_with(['.', '!', '?', ';', ':', ',', '\'', '"', '。']) {
        text.push('.');
    }
    Ok(format!("<{}>{}</{}>", lang, text, lang))
}

/// Map preprocessed text through Supertonic `unicode_indexer.json`.
pub fn encode_unicode_indices(text: &str, indexer: &[i64]) -> Vec<i64> {
    text.chars()
        .map(|c| {
            let cp = c as usize;
            if cp < indexer.len() {
                indexer[cp]
            } else {
                -1
            }
        })
        .collect()
}

/// Split long input into chunks under `max_len` characters preserving sentence/clause boundaries.
pub fn chunk_supertonic_text(text: &str, max_len: usize) -> Vec<String> {
    let trimmed = text.trim();
    let max_chars = max_len.max(1);
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.chars().count() <= max_chars {
        return vec![trimmed.to_string()];
    }
    let mut chunks = Vec::new();
    let mut cur = String::new();
    let mut cur_chars = 0usize;
    for sentence in trimmed.split_inclusive(['.', '!', '?', '\n']) {
        let s = sentence.trim();
        if s.is_empty() {
            continue;
        }
        let s_chars = s.chars().count();
        if !cur.is_empty() && cur_chars + s_chars + 1 > max_chars {
            chunks.push(cur.trim().to_string());
            cur.clear();
            cur_chars = 0;
        }
        if s_chars > max_chars {
            if !cur.is_empty() {
                chunks.push(cur.trim().to_string());
                cur.clear();
                cur_chars = 0;
            }
            let mut sub = String::new();
            let mut sub_chars = 0usize;
            for ch in s.chars() {
                sub.push(ch);
                sub_chars += 1;
                if sub_chars >= max_chars {
                    chunks.push(sub.trim().to_string());
                    sub.clear();
                    sub_chars = 0;
                }
            }
            if !sub.trim().is_empty() {
                cur = sub;
                cur_chars = sub_chars;
            }
            continue;
        }
        if !cur.is_empty() {
            cur.push(' ');
            cur_chars += 1;
        }
        cur.push_str(s);
        cur_chars += s_chars;
    }
    if !cur.trim().is_empty() {
        chunks.push(cur.trim().to_string());
    }
    chunks
}

fn resolve_supertonic_asset(dir: &Path, filename: &str) -> std::path::PathBuf {
    let onnx_nested = dir.join("onnx").join(filename);
    if onnx_nested.is_file() {
        return onnx_nested;
    }
    let root_path = dir.join(filename);
    if root_path.is_file() {
        return root_path;
    }
    onnx_nested
}

fn resolve_supertonic_voice_path(dir: &Path, voice_name: &str) -> std::path::PathBuf {
    let style_nested = dir.join("voice_styles").join(format!("{}.json", voice_name));
    if style_nested.is_file() {
        return style_nested;
    }
    dir.join(format!("{}.json", voice_name))
}

#[cfg(feature = "inference-onnx")]
struct SupertonicLoaded {
    cfg: SupertonicConfigJson,
    indexer: Vec<i64>,
    model_dir: std::path::PathBuf,
    dp_ort: ort::session::Session,
    text_enc_ort: ort::session::Session,
    vector_est_ort: ort::session::Session,
    vocoder_ort: ort::session::Session,
}

#[cfg(not(feature = "inference-onnx"))]
struct SupertonicLoaded {
    cfg: SupertonicConfigJson,
    indexer: Vec<i64>,
    model_dir: std::path::PathBuf,
}

/// Native ONNX Runtime backend for Supertone Supertonic 3 (31 international languages).
pub struct SupertonicOnnxEngine {
    capabilities: ModelCapabilities,
    hardware: HardwareRequirements,
    #[cfg(feature = "inference-onnx")]
    loaded: RwLock<Option<tokio::sync::Mutex<SupertonicLoaded>>>,
    #[cfg(not(feature = "inference-onnx"))]
    loaded: RwLock<Option<SupertonicLoaded>>,
    active_requests: AtomicU32,
    total_completed: AtomicU64,
    total_failed: AtomicU64,
    last_error: RwLock<Option<String>>,
    warmed: AtomicBool,
}

impl SupertonicOnnxEngine {
    pub fn new(capabilities: ModelCapabilities, hardware: HardwareRequirements) -> Self {
        Self {
            capabilities,
            hardware,
            loaded: RwLock::new(None),
            active_requests: AtomicU32::new(0),
            total_completed: AtomicU64::new(0),
            total_failed: AtomicU64::new(0),
            last_error: RwLock::new(None),
            warmed: AtomicBool::new(false),
        }
    }
}

impl InferenceBackend for SupertonicOnnxEngine {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::SupertonicOnnx
    }

    fn capabilities(&self) -> &ModelCapabilities {
        &self.capabilities
    }

    fn hardware_requirements(&self) -> &HardwareRequirements {
        &self.hardware
    }

    fn load_model<'a>(&'a self, spec: ModelLoadSpec) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            let dir = if spec.model_dir.exists() {
                spec.model_dir
            } else {
                spec.primary_file
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .to_path_buf()
            };

            let cfg_path = resolve_supertonic_asset(&dir, "tts.json");
            let indexer_path = resolve_supertonic_asset(&dir, "unicode_indexer.json");
            let cfg: SupertonicConfigJson =
                serde_json::from_str(&tokio::fs::read_to_string(&cfg_path).await?)?;
            let indexer: Vec<i64> =
                serde_json::from_str(&tokio::fs::read_to_string(&indexer_path).await?)?;

            #[cfg(feature = "inference-onnx")]
            {
                use ort::session::Session;
                let build_sess = |f: &str| -> Result<Session, DbError> {
                    let asset_path = resolve_supertonic_asset(&dir, f);
                    Session::builder()
                        .and_then(|b| b.commit_from_file(&asset_path))
                        .map_err(|e| DbError::InternalError(format!("ORT load '{}' failed: {}", f, e)))
                };
                let dp_ort = build_sess("duration_predictor.onnx")?;
                let text_enc_ort = build_sess("text_encoder.onnx")?;
                let vector_est_ort = build_sess("vector_estimator.onnx")?;
                let vocoder_ort = build_sess("vocoder.onnx")?;
                let state = SupertonicLoaded {
                    cfg,
                    indexer,
                    model_dir: dir,
                    dp_ort,
                    text_enc_ort,
                    vector_est_ort,
                    vocoder_ort,
                };
                *self.loaded.write().await = Some(tokio::sync::Mutex::new(state));
            }

            #[cfg(not(feature = "inference-onnx"))]
            {
                *self.loaded.write().await = Some(SupertonicLoaded {
                    cfg,
                    indexer,
                    model_dir: dir,
                });
            }

            info!(model_id = %spec.model_id, license = SUPERTONIC_WEIGHTS_LICENSE, "Supertonic 3 TTS loaded");
            Ok(())
        })
    }

    fn unload_model<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            *self.loaded.write().await = None;
            self.warmed.store(false, Ordering::SeqCst);
            Ok(())
        })
    }

    fn warmup<'a>(&'a self) -> RuntimeFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            if self.loaded.read().await.is_none() {
                return Err(DbError::InvalidOperation("Supertonic 3 not loaded".into()));
            }
            self.warmed.store(true, Ordering::SeqCst);
            Ok(())
        })
    }

    fn health_check<'a>(&'a self) -> RuntimeFuture<'a, BackendHealth> {
        Box::pin(async move {
            let loaded = self.loaded.read().await.is_some();
            BackendHealth {
                model_id: self.capabilities.model_id.clone(),
                backend: BackendKind::SupertonicOnnx,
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
            let start = std::time::Instant::now();

            let res = async {
                let (text, language, voice, speed, format, total_steps) = match request.input {
                    InferenceInput::Tts {
                        text,
                        language,
                        voice,
                        speed,
                        format,
                        total_steps,
                        ..
                    } => (text, language, voice, speed, format, total_steps),
                    other => {
                        return Err(DbError::InvalidData(format!(
                            "Unsupported input for SupertonicOnnxEngine: {:?}",
                            other
                        )))
                    }
                };

                let trimmed_lang = language.trim();
                let lang = if trimmed_lang.is_empty() || trimmed_lang.eq_ignore_ascii_case("auto") {
                    "en".to_string()
                } else {
                    trimmed_lang.to_ascii_lowercase()
                };
                let max_len = if lang == "ko" || lang == "ja" { 120 } else { 300 };
                let chunks = chunk_supertonic_text(&text, max_len);

                #[cfg(not(feature = "inference-onnx"))]
                {
                    let _ = (voice, speed, format, total_steps, chunks);
                    return Err(DbError::ConfigError(
                        "Supertonic 3 ONNX execution requires `--features inference-onnx`".into(),
                    ));
                }

                #[cfg(feature = "inference-onnx")]
                {
                    let guard = self.loaded.read().await;
                    let sess_mutex = guard.as_ref().ok_or_else(|| {
                        DbError::NotFound("Supertonic 3 sessions not loaded".into())
                    })?;
                    let mut sess = sess_mutex.lock().await;

                    let voice_name = if SUPERTONIC_VOICES.contains(&voice.as_str()) {
                        voice.clone()
                    } else {
                        "M1".to_string()
                    };
                    let voice_path = resolve_supertonic_voice_path(&sess.model_dir, &voice_name);
                    let voice_json: VoiceStyleJson =
                        serde_json::from_str(&std::fs::read_to_string(&voice_path)?)?;

                    let ttl_flat: Vec<f32> = voice_json
                        .style_ttl
                        .data
                        .iter()
                        .flatten()
                        .flatten()
                        .copied()
                        .collect();
                    let dp_flat: Vec<f32> = voice_json
                        .style_dp
                        .data
                        .iter()
                        .flatten()
                        .flatten()
                        .copied()
                        .collect();
                    let ttl_arr = ndarray::Array3::from_shape_vec(
                        (1, voice_json.style_ttl.dims[1], voice_json.style_ttl.dims[2]),
                        ttl_flat,
                    )
                    .map_err(|e| DbError::InternalError(e.to_string()))?;
                    let dp_arr = ndarray::Array3::from_shape_vec(
                        (1, voice_json.style_dp.dims[1], voice_json.style_dp.dims[2]),
                        dp_flat,
                    )
                    .map_err(|e| DbError::InternalError(e.to_string()))?;

                    let sample_rate = sess.cfg.ae.sample_rate as u32;
                    let steps = total_steps.unwrap_or(5).clamp(1, 32);
                    let spd = speed.clamp(0.5, 2.5);
                    let mut all_wav: Vec<f32> = Vec::new();
                    let mut normalized_parts = Vec::new();

                    for (ci, chunk) in chunks.iter().enumerate() {
                        let pre = supertonic_preprocess_text(chunk, &lang)?;
                        normalized_parts.push(pre.clone());
                        let ids = encode_unicode_indices(&pre, &sess.indexer);
                        let tlen = ids.len();
                        let mask = ndarray::Array3::<f32>::ones((1, 1, tlen));
                        let ids_arr = ndarray::Array2::from_shape_vec((1, tlen), ids)
                            .map_err(|e| DbError::InternalError(e.to_string()))?;

                        let ids_val = ort::value::Value::from_array(ids_arr)
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let mask_val = ort::value::Value::from_array(mask.clone())
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let dp_val = ort::value::Value::from_array(dp_arr.clone())
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let ttl_val = ort::value::Value::from_array(ttl_arr.clone())
                            .map_err(|e| DbError::InternalError(e.to_string()))?;

                        let dur = {
                            let dp_out = sess
                                .dp_ort
                                .run(ort::inputs! {
                                    "text_ids" => &ids_val,
                                    "style_dp" => &dp_val,
                                    "text_mask" => &mask_val,
                                })
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let (_, dur_data) = dp_out["duration"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            (dur_data[0] / spd).max(0.05)
                        };

                        let text_emb = {
                            let enc_out = sess
                                .text_enc_ort
                                .run(ort::inputs! {
                                    "text_ids" => &ids_val,
                                    "style_ttl" => &ttl_val,
                                    "text_mask" => &mask_val,
                                })
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let (emb_s, emb_d) = enc_out["text_emb"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            ndarray::Array3::from_shape_vec(
                                (emb_s[0] as usize, emb_s[1] as usize, emb_s[2] as usize),
                                emb_d.to_vec(),
                            )
                            .map_err(|e| DbError::InternalError(e.to_string()))?
                        };

                        let base_chunk = sess.cfg.ae.base_chunk_size.max(1) as usize;
                        let compress = sess.cfg.ttl.chunk_compress_factor.max(1) as usize;
                        let chunk_size = base_chunk.saturating_mul(compress).max(1);
                        let wav_len = (dur * sample_rate as f32).max(1.0) as usize;
                        let latent_len = wav_len.saturating_add(chunk_size - 1) / chunk_size;
                        let latent_dim = (sess.cfg.ttl.latent_dim.max(1) as usize).saturating_mul(compress);

                        // Box-Muller normal noise latent + all-ones mask
                        let mut xt = ndarray::Array3::<f32>::zeros((1, latent_dim, latent_len));
                        for v in xt.iter_mut() {
                            let u1 = (rand::random::<f32>()).clamp(1e-7, 1.0);
                            let u2 = rand::random::<f32>();
                            *v = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f32::consts::PI * u2).cos();
                        }
                        let latent_mask = ndarray::Array3::<f32>::ones((1, 1, latent_len));
                        let total_step_arr = ndarray::Array1::from_elem(1, steps as f32);

                        for step in 0..steps {
                            let cur_step_arr = ndarray::Array1::from_elem(1, step as f32);
                            let next_xt = {
                                let v_out = sess
                                    .vector_est_ort
                                    .run(ort::inputs! {
                                        "noisy_latent" => ort::value::Value::from_array(xt.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                        "text_emb" => ort::value::Value::from_array(text_emb.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                        "style_ttl" => &ttl_val,
                                        "latent_mask" => ort::value::Value::from_array(latent_mask.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                        "text_mask" => &mask_val,
                                        "current_step" => ort::value::Value::from_array(cur_step_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                        "total_step" => ort::value::Value::from_array(total_step_arr.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    })
                                    .map_err(|e| DbError::InternalError(e.to_string()))?;
                                let (ds, dd) = v_out["denoised_latent"]
                                    .try_extract_tensor::<f32>()
                                    .map_err(|e| DbError::InternalError(e.to_string()))?;
                                ndarray::Array3::from_shape_vec(
                                    (ds[0] as usize, ds[1] as usize, ds[2] as usize),
                                    dd.to_vec(),
                                )
                                .map_err(|e| DbError::InternalError(e.to_string()))?
                            };
                            xt = next_xt;
                        }

                        let wav_vec = {
                            let voc_out = sess
                                .vocoder_ort
                                .run(ort::inputs! {
                                    "latent" => ort::value::Value::from_array(xt).map_err(|e| DbError::InternalError(e.to_string()))?,
                                })
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let (_, wav_data) = voc_out["wav_tts"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            wav_data.to_vec()
                        };
                        let take_n = wav_len.min(wav_vec.len());
                        if ci > 0 {
                            all_wav.resize(all_wav.len() + (sample_rate as usize / 4), 0.0);
                        }
                        all_wav.extend_from_slice(&wav_vec[..take_n]);
                    }

                    let duration_ms = ((all_wav.len() as f64 / sample_rate as f64) * 1000.0) as u64;
                    let audio_bytes = encode_audio_bytes(&all_wav, sample_rate, format)?;

                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::TtsAudio {
                            audio_bytes,
                            sample_rate_hz: sample_rate,
                            channels: 1,
                            format,
                            duration_ms,
                            normalized_text: normalized_parts.join(" "),
                        },
                        accounting: TokenAccounting {
                            tts_chars: text.chars().count() as u64,
                            audio_duration_ms: duration_ms,
                            compute_latency_ms: start.elapsed().as_millis() as u64,
                            ..Default::default()
                        },
                    })
                }
            }
            .await;

            self.active_requests.fetch_sub(1, Ordering::Relaxed);
            match &res {
                Ok(_) => {
                    self.total_completed.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    self.total_failed.fetch_add(1, Ordering::Relaxed);
                    *self.last_error.write().await = Some(e.to_string());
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
            let req_id = request.request_id.clone();
            let resp = self.execute(request).await?;
            let pcm = match resp.output {
                InferenceOutput::TtsAudio { audio_bytes, .. } => audio_bytes,
                _ => Vec::new(),
            };
            let chunk = StreamChunk {
                request_id: req_id,
                index: 0,
                text_delta: None,
                audio_pcm_bytes: Some(pcm),
                finish_reason: Some("stop".into()),
                accounting: Some(resp.accounting),
            };
            Ok(Box::pin(stream::once(async move { Ok(chunk) })) as InferenceStream)
        })
    }

    fn cancel_request(&self, _request_id: &str) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_supertonic_preprocess_catalog_and_chunking() {
        let formatted = supertonic_preprocess_text("Hello @user — check e.g., AI", "en").unwrap();
        assert!(formatted.starts_with("<en>"));
        assert!(formatted.ends_with("</en>"));
        assert!(formatted.contains("at user"));

        assert!(supertonic_preprocess_text("test", "invalid_xx").is_err());
        assert_eq!(SUPERTONIC_LANGUAGES.len(), 31);

        let chunks = chunk_supertonic_text("One short sentence. Two short sentence. Three short sentence.", 25);
        assert!(chunks.len() >= 2);
    }
}
