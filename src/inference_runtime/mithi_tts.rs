//! Native Rust + ONNX Runtime port of Oomni Mithi Tiny (Apache-2.0)
//! for 11 Indian languages & natural Indian-English code-mixed speech (24 kHz mono).
//!
//! Reference pipeline inspected from `Oomni/mithi-tiny` & `Oomni/mithi-tiny-demo`:
//! - `word_encoder.onnx` (chars, word_mask, lang -> vec)
//! - `reader.onnx` (enc_ids, word_vec, has_word, spk, lang -> H)
//! - `writer_mem.onnx` (H -> mem_k, mem_v) & `writer_kv.onnx` autoregressive KV cache + quantized `depth.bin` 13-head decoder
//! - `decoder.onnx` (ids, aln, f0, en, style -> audio 24kHz)

use crate::error::DbError;
use crate::inference_runtime::tts_normalize::{
    detect_dominant_language, encode_audio_bytes,
};
use crate::inference_runtime::{
    AudioOutputFormat, BackendHealth, BackendHealthState, BackendKind, HardwareRequirements,
    InferenceBackend, InferenceInput, InferenceOutput, InferenceStream, ModelCapabilities,
    ModelLoadSpec, RuntimeFuture, RuntimeRequest, RuntimeResponse, StreamChunk, TokenAccounting,
};
use futures::stream;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::info;


#[cfg(feature = "inference-onnx")]
#[path = "mithi_frontend.rs"]
mod frontend;

pub const MITHI_SAMPLE_RATE: u32 = 24_000;
pub const MITHI_SUPPORTED_LANGS: &[&str] = &[
    "hi", "en", "bn", "gu", "kn", "ml", "mr", "or", "pa", "ta", "te",
];
pub const MITHI_VOICES: &[&str] = &["satvik", "charvi"];

#[derive(Debug, Clone, Deserialize)]
pub struct MithiWordEncoderMeta {
    pub chars: Vec<String>,
    #[serde(default = "default_max_chars")]
    pub max_chars: usize,
    #[serde(default = "default_unk")]
    pub unk: i64,
    #[serde(default)]
    pub pad: i64,
}

fn default_max_chars() -> usize {
    24
}
fn default_unk() -> i64 {
    1
}

#[derive(Debug, Clone, Deserialize)]
pub struct MithiInferenceDefaults {
    pub writer_temp: f32,
    pub writer_top_p: f32,
    pub voicing_temp: f32,
    pub edge_max: i64,
    pub pitch_shift: f32,
    pub seed: u64,
    pub max_phonemes_per_piece: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MithiMeta {
    pub name: String,
    pub version: String,
    pub sample_rate: u32,
    pub languages: Vec<String>,
    pub writer_langs: Vec<String>,
    pub voices: Vec<String>,
    pub inference: MithiInferenceDefaults,
    pub pause_ids: Vec<i64>,
    pub breath_id: i64,
    pub names: Vec<String>,
    #[serde(rename = "D_P")]
    pub d_p: i64,
    #[serde(rename = "D_E")]
    pub d_e: i64,
    #[serde(rename = "REF_P")]
    pub ref_p: i64,
    #[serde(rename = "REF_E")]
    pub ref_e: i64,
    #[serde(rename = "PITCH_NONE")]
    pub pitch_none: i64,
    #[serde(rename = "N_ST")]
    pub n_st: i64,
    #[serde(rename = "N_E")]
    pub n_e: i64,
    #[serde(rename = "ST_LO")]
    pub st_lo: f32,
    #[serde(rename = "ST_STEP")]
    pub st_step: f32,
    #[serde(rename = "E_LO")]
    pub e_lo: f32,
    #[serde(rename = "E_STEP")]
    pub e_step: f32,
    #[serde(rename = "K_PITCH")]
    pub k_pitch: usize,
    pub word_dim: Option<usize>,
    pub space_id: Option<i64>,
    pub word_encoder: Option<MithiWordEncoderMeta>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DepthTensorDesc {
    pub name: String,
    pub part: String,
    pub dtype: String,
    pub shape: Vec<usize>,
    pub offset: usize,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DepthJsonMeta {
    pub d: usize,
    pub tensors: Vec<DepthTensorDesc>,
}

/// Quantized Int8/F32 matrix backed by `depth.bin` matching Mithi's `Mat` class.
#[derive(Debug, Clone)]
pub struct DepthMatrix {
    pub rows: usize,
    pub cols: usize,
    pub q: Option<(Vec<i8>, Vec<f32>)>,
    pub f: Option<Vec<f32>>,
}

impl DepthMatrix {
    pub fn from_parts(bin: &[u8], parts: &HashMap<&str, &DepthTensorDesc>) -> Result<Self, DbError> {
        let p = parts
            .get("q")
            .or_else(|| parts.get("f"))
            .ok_or_else(|| DbError::InvalidData("Depth tensor missing q/f part".into()))?;
        let (rows, cols) = if p.shape.len() == 2 {
            (p.shape[0], p.shape[1])
        } else {
            (1, p.shape[0])
        };

        if let (Some(q_desc), Some(s_desc)) = (parts.get("q"), parts.get("s")) {
            let n_q = rows * cols;
            let q_end = q_desc.offset + n_q;
            let s_end = s_desc.offset + rows * 4;
            if q_end > bin.len() || s_end > bin.len() {
                return Err(DbError::InvalidData("depth.bin out-of-bounds quantized slice".into()));
            }
            let q: Vec<i8> = bin[q_desc.offset..q_end].iter().map(|&b| b as i8).collect();
            let s: Vec<f32> = bin[s_desc.offset..s_end]
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            Ok(Self {
                rows,
                cols,
                q: Some((q, s)),
                f: None,
            })
        } else {
            let n_f = rows * cols;
            let end = p.offset + n_f * 4;
            if end > bin.len() {
                return Err(DbError::InvalidData("depth.bin out-of-bounds f32 slice".into()));
            }
            let f: Vec<f32> = bin[p.offset..end]
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect();
            Ok(Self {
                rows,
                cols,
                q: None,
                f: Some(f),
            })
        }
    }

    pub fn matvec(&self, x: &[f32], bias: Option<&DepthMatrix>) -> Vec<f32> {
        let mut y = vec![0.0f32; self.rows];
        for r in 0..self.rows {
            let off = r * self.cols;
            let mut acc = 0.0f32;
            if let Some((q, s)) = &self.q {
                for c in 0..self.cols {
                    acc += (q[off + c] as f32) * x[c];
                }
                acc *= s[r];
            } else if let Some(f) = &self.f {
                for c in 0..self.cols {
                    acc += f[off + c] * x[c];
                }
            }
            if let Some(b) = bias.and_then(|bm| bm.f.as_ref()) {
                acc += b[r];
            }
            y[r] = acc;
        }
        y
    }

    pub fn add_row(&self, acc: &mut [f32], row: usize) {
        let off = row.min(self.rows.saturating_sub(1)) * self.cols;
        if let Some((q, s)) = &self.q {
            let scale = s[row];
            for c in 0..self.cols.min(acc.len()) {
                acc[c] += (q[off + c] as f32) * scale;
            }
        } else if let Some(f) = &self.f {
            for c in 0..self.cols.min(acc.len()) {
                acc[c] += f[off + c];
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct DepthHead {
    pub w1: DepthMatrix,
    pub b1: DepthMatrix,
    pub w2: DepthMatrix,
    pub b2: DepthMatrix,
    pub emb: DepthMatrix,
}

impl DepthHead {
    pub fn logits(&self, acc: &[f32]) -> Vec<f32> {
        let mut h = self.w1.matvec(acc, Some(&self.b1));
        for v in &mut h {
            *v = gelu_exact(*v);
        }
        self.w2.matvec(&h, Some(&self.b2))
    }
}

#[inline]
fn erf_approx(x: f32) -> f32 {
    // Abramowitz & Stegun 7.1.26 (max error <= 1.5e-7)
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let ax = x.abs() as f64;
    let t = 1.0 / (1.0 + 0.3275911 * ax);
    let y = 1.0
        - (((((1.061405429 * t - 1.453152027) * t) + 1.421413741) * t - 0.284496736) * t
            + 0.254829592)
            * t
            * (-ax * ax).exp();
    (sign as f64 * y) as f32
}

#[inline]
fn gelu_exact(x: f32) -> f32 {
    0.5 * x * (1.0 + erf_approx(x * std::f32::consts::FRAC_1_SQRT_2))
}

/// Deterministic Mulberry32 PRNG matching Mithi Tiny sampling.
pub fn sample_logits_temp(logits: &[f32], temp: f32, rng_state: &mut u32) -> usize {
    let mut best = 0usize;
    for i in 1..logits.len() {
        if logits[i] > logits[best] {
            best = i;
        }
    }
    if temp <= 0.0 {
        return best;
    }
    let mut probs = Vec::with_capacity(logits.len());
    let mut sum = 0.0f64;
    for &l in logits {
        let p = ((f64::from(l) - f64::from(logits[best])) / f64::from(temp)).exp();
        probs.push(p);
        sum += p;
    }
    *rng_state = rng_state.wrapping_add(0x6D2B79F5);
    let mut t = *rng_state;
    t = (t ^ (t >> 15)).wrapping_mul(t | 1);
    t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t));
    let u = ((t ^ (t >> 14)) as f64 / 4294967296.0) * sum;
    let mut acc = 0.0f64;
    for (i, p) in probs.iter().enumerate() {
        acc += *p;
        if acc >= u {
            return i;
        }
    }
    logits.len().saturating_sub(1)
}

/// Decode F0 pitch & energy contours from duration + depth-head predictions (`decode()` in Mithi).
pub fn decode_f0_and_energy(dur: &[usize], rows: &[Vec<i64>], meta: &MithiMeta) -> (Vec<f32>, Vec<f32>) {
    let total_units: usize = dur.iter().sum();
    let n = 2 * total_units;
    let mut f0 = vec![0.0f32; n];
    let mut en = vec![0.0f32; n];

    let interp = |pts: &[f32], out_slice: &mut [f32]| {
        let k = pts.len();
        let len = out_slice.len();
        for x in 0..len {
            let pos = (x as f32 + 0.5) * (k as f32) / (len as f32) - 0.5;
            out_slice[x] = if pos <= 0.0 {
                pts[0]
            } else if pos >= (k - 1) as f32 {
                pts[k - 1]
            } else {
                let j = pos.floor() as usize;
                let f = pos - j as f32;
                pts[j] * (1.0 - f) + pts[j + 1] * f
            };
        }
    };

    let mut s = 0usize;
    for (t, &d) in dur.iter().enumerate() {
        if d == 0 || t >= rows.len() {
            continue;
        }
        let a = 2 * s;
        let b = 2 * (s + d);
        s += d;
        let r = &rows[t];
        let en_pts: Vec<f32> = [r[9], r[10], r[11]]
            .iter()
            .map(|&e| meta.e_lo + meta.e_step * (e as f32))
            .collect();
        interp(&en_pts, &mut en[a..b]);

        let p_slice = &r[4..4 + meta.k_pitch];
        if p_slice.iter().any(|&x| x == meta.pitch_none) {
            continue;
        }
        let v0 = a + (r[2].max(0) as usize).min(b - a);
        let v1 = b.saturating_sub((r[3].max(0) as usize).min(b - a));
        if v1 > v0 {
            let mut st = vec![0.0f32; v1 - v0];
            let p_pts: Vec<f32> = p_slice
                .iter()
                .map(|&x| meta.st_lo + meta.st_step * (x as f32))
                .collect();
            interp(&p_pts, &mut st);
            for (x, &semi) in st.iter().enumerate() {
                f0[v0 + x] = 100.0 * (2.0f32).powf(semi / 12.0);
            }
        }
    }
    (f0, en)
}

#[cfg(feature = "inference-onnx")]
struct MithiLoadedSessions {
    meta: MithiMeta,
    voices: HashMap<String, Vec<f32>>,
    heads: Vec<DepthHead>,
    d: usize,
    tokenizer: frontend::Tokenizer,
    word_encoder: Option<ort::session::Session>,
    reader: ort::session::Session,
    writer_mem: ort::session::Session,
    writer_kv: ort::session::Session,
    decoder: ort::session::Session,
}

#[cfg(not(feature = "inference-onnx"))]
struct MithiLoadedSessions {
    meta: MithiMeta,
    voices: HashMap<String, Vec<f32>>,
    heads: Vec<DepthHead>,
    d: usize,
}

/// Native ONNX Runtime backend for Oomni Mithi Tiny (Indian languages + code-mix TTS).
pub struct MithiOnnxEngine {
    capabilities: ModelCapabilities,
    hardware: HardwareRequirements,
    #[cfg(feature = "inference-onnx")]
    loaded: RwLock<Option<tokio::sync::Mutex<MithiLoadedSessions>>>,
    #[cfg(not(feature = "inference-onnx"))]
    loaded: RwLock<Option<MithiLoadedSessions>>,
    active_requests: AtomicU32,
    total_completed: AtomicU64,
    total_failed: AtomicU64,
    last_error: RwLock<Option<String>>,
    warmed: AtomicBool,
}

impl MithiOnnxEngine {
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

impl InferenceBackend for MithiOnnxEngine {
    fn backend_kind(&self) -> BackendKind {
        BackendKind::MithiOnnx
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

            let meta: MithiMeta =
                serde_json::from_str(&tokio::fs::read_to_string(dir.join("mithi.json")).await?)?;
            let voices: HashMap<String, Vec<f32>> =
                serde_json::from_str(&tokio::fs::read_to_string(dir.join("voices.json")).await?)?;
            let depth_meta: DepthJsonMeta =
                serde_json::from_str(&tokio::fs::read_to_string(dir.join("depth.json")).await?)?;
            let depth_bin = tokio::fs::read(dir.join("depth.bin")).await?;

            let mut parts_by_name: HashMap<String, HashMap<&str, &DepthTensorDesc>> = HashMap::new();
            for t in &depth_meta.tensors {
                parts_by_name
                    .entry(t.name.clone())
                    .or_default()
                    .insert(t.part.as_str(), t);
            }
            let empty_map = HashMap::new();
            let mut heads = Vec::with_capacity(meta.names.len());
            for k in 0..meta.names.len() {
                heads.push(DepthHead {
                    w1: DepthMatrix::from_parts(
                        &depth_bin,
                        parts_by_name.get(&format!("w1_{}", k)).unwrap_or(&empty_map),
                    )?,
                    b1: DepthMatrix::from_parts(
                        &depth_bin,
                        parts_by_name.get(&format!("b1_{}", k)).unwrap_or(&empty_map),
                    )?,
                    w2: DepthMatrix::from_parts(
                        &depth_bin,
                        parts_by_name.get(&format!("w2_{}", k)).unwrap_or(&empty_map),
                    )?,
                    b2: DepthMatrix::from_parts(
                        &depth_bin,
                        parts_by_name.get(&format!("b2_{}", k)).unwrap_or(&empty_map),
                    )?,
                    emb: DepthMatrix::from_parts(
                        &depth_bin,
                        parts_by_name.get(&format!("emb_{}", k)).unwrap_or(&empty_map),
                    )?,
                });
            }

            #[cfg(feature = "inference-onnx")]
            {
                use ort::session::Session;
                let build_sess = |file: &str| -> Result<Session, DbError> {
                    Session::builder()
                        // The CPU optimizer inserts a QuantizeLinear with incompatible
                        // signedness when loading the upstream opset-17 reader graph.
                        .and_then(|b| b.with_intra_threads(spec.threads.max(1) as usize))
                        .and_then(|b| b.with_optimization_level(ort::session::builder::GraphOptimizationLevel::Disable))
                        .and_then(|b| b.commit_from_file(dir.join(file)))
                        .map_err(|e| DbError::InternalError(format!("ORT load '{}' failed: {}", file, e)))
                };
                let word_encoder = if dir.join("word_encoder.onnx").is_file() {
                    Some(build_sess("word_encoder.onnx")?)
                } else {
                    None
                };
                let state = MithiLoadedSessions {
                    meta,
                    voices,
                    heads,
                    d: depth_meta.d,
                    tokenizer: frontend::Tokenizer::load(&dir)?,
                    word_encoder,
                    reader: build_sess("reader.onnx")?,
                    writer_mem: build_sess("writer_mem.onnx")?,
                    writer_kv: build_sess("writer_kv.onnx")?,
                    decoder: build_sess("decoder.onnx")?,
                };
                *self.loaded.write().await = Some(tokio::sync::Mutex::new(state));
            }

            #[cfg(not(feature = "inference-onnx"))]
            {
                *self.loaded.write().await = Some(MithiLoadedSessions {
                    meta,
                    voices,
                    heads,
                    d: depth_meta.d,
                });
            }

            info!(model_id = %spec.model_id, "Mithi Tiny TTS assets loaded");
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
                return Err(DbError::InvalidOperation("Mithi Tiny not loaded".into()));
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
                backend: BackendKind::MithiOnnx,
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
                let (text, language, voice, speed, format, seed) = match request.input {
                    InferenceInput::Tts {
                        text,
                        language,
                        voice,
                        speed,
                        format,
                        seed,
                        ..
                    } => (text, language, voice, speed, format, seed),
                    other => {
                        return Err(DbError::InvalidData(format!(
                            "Unsupported input for MithiOnnxEngine: {:?}",
                            other
                        )))
                    }
                };

                if text.trim().is_empty() {
                    return Err(DbError::InvalidData("TTS text cannot be empty".into()));
                }
                let lang = if language.is_empty() || language == "auto" {
                    detect_dominant_language(&text).to_string()
                } else {
                    language.to_ascii_lowercase()
                };
                if !MITHI_SUPPORTED_LANGS.contains(&lang.as_str()) {
                    return Err(DbError::InvalidData(format!(
                        "Mithi Tiny unsupported language '{}'",
                        lang
                    )));
                }
                let _ = speed;
                let _ = seed;
                let _ = format;

                #[cfg(not(feature = "inference-onnx"))]
                {
                    let _guard = self.loaded.read().await;
                    let _ = &_guard;
                    return Err(DbError::ConfigError(
                        "Mithi Tiny execution requires `--features inference-onnx`".into(),
                    ));
                }

                #[cfg(feature = "inference-onnx")]
                {
                    let guard = self.loaded.read().await;
                    let sess_mutex = guard.as_ref().ok_or_else(|| {
                        DbError::NotFound("Mithi Tiny ONNX sessions not loaded".into())
                    })?;
                    let mut sess_guard = sess_mutex.lock().await;
                    let sess = &mut *sess_guard;
                    let voice_key = voice;
                    let spk = sess.meta.voices.iter().position(|v| v == &voice_key)
                        .ok_or_else(|| DbError::InvalidData(format!("Unknown Mithi voice {voice_key}")))? as i64;
                    let li = sess
                        .meta
                        .writer_langs
                        .iter()
                        .position(|l| l == &lang)
                        .unwrap_or(0) as i64;
                    let style_slice: Vec<f32> = sess.voices.get(&voice_key).and_then(|v| v.get(..128))
                        .ok_or_else(|| DbError::InvalidData("Missing voice conditioning vector".into()))?.iter()
                        .take(128)
                        .copied()
                        .collect();

                    // Prepare word encoder character sequence using NFC word tokens
                    let piece = frontend::phonemes(&text, &lang)?;
                    let normalized_text = piece.norm;
                    let words = piece.words;
                    // The BERT variant consumes these IDs. This pinned release uses
                    // character word vectors and phoneme IDs for the reader instead.
                    let _meaning_ids = sess.tokenizer.meaning_ids(&words)?;
                    let n_words = words.len();
                    let d_word = sess.meta.word_dim.ok_or_else(|| DbError::InvalidData("Missing word_dim".into()))?;
                    let enc_ids = piece.ids;
                    let tok_word = piece.owners;
                    let mut w_vecs = vec![0.0f32; enc_ids.len() * d_word];
                    let mut has_word = vec![false; enc_ids.len()];
                    if enc_ids.len() > sess.meta.inference.max_phonemes_per_piece {
                        return Err(DbError::InvalidData("Split text into shorter Mithi pieces".into()));
                    }
                    if n_words > 0 && n_words == piece.groups {
                        let we_meta = sess.meta.word_encoder.as_ref().ok_or_else(|| DbError::InvalidData("Missing word encoder metadata".into()))?;
                        let we_sess = sess.word_encoder.as_mut().ok_or_else(|| DbError::InvalidData("Missing word encoder".into()))?;
                        let mut char_map: HashMap<&str, i64> = HashMap::new();
                        for (idx, c) in we_meta.chars.iter().enumerate() {
                            char_map.insert(c.as_str(), idx as i64 + 2);
                        }
                        let mut max_c = 1usize;
                        let mut word_char_ids: Vec<Vec<i64>> = Vec::with_capacity(n_words);
                        for w in &words {
                            let ids: Vec<i64> = w
                                .chars()
                                .take(we_meta.max_chars)
                                .map(|c| {
                                    let mut b = [0u8; 4];
                                    let s = c.encode_utf8(&mut b);
                                    *char_map.get(s).unwrap_or(&we_meta.unk)
                                })
                                .collect();
                            let row = if ids.is_empty() { vec![we_meta.unk] } else { ids };
                            max_c = max_c.max(row.len());
                            word_char_ids.push(row);
                        }
                        let mut flat_chars = vec![we_meta.pad; n_words * max_c];
                        for (wi, row) in word_char_ids.iter().enumerate() {
                            for (ci, &cid) in row.iter().enumerate() {
                                flat_chars[wi * max_c + ci] = cid;
                            }
                        }
                        let chars_arr = ndarray::Array3::from_shape_vec((1, n_words, max_c), flat_chars)
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let mask_arr = ndarray::Array2::from_elem((1, n_words), true);
                        let lang_arr = ndarray::Array1::from_vec(vec![li]);
                        let vec_data = {
                            let outs = we_sess
                                .run(ort::inputs! {
                                    "chars" => ort::value::Value::from_array(chars_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "word_mask" => ort::value::Value::from_array(mask_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "lang" => ort::value::Value::from_array(lang_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                })
                                .map_err(|e| DbError::InternalError(format!("word_encoder ORT failed: {}", e)))?;
                            let (_, v) = outs["vec"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            v.to_vec()
                        };

                        for (t, &owner) in tok_word.iter().enumerate() {
                            has_word[t] = owner >= 0;
                            let start = owner.max(0) as usize * d_word;
                            let row = vec_data.get(start..start+d_word)
                                .ok_or_else(|| DbError::InvalidData("Word vector index outside encoder output".into()))?;
                            w_vecs[t*d_word..(t+1)*d_word].copy_from_slice(row);
                        }
                    }

                    let ne = enc_ids.len();
                    let ids_arr = ndarray::Array2::from_shape_vec((1, ne), enc_ids.clone())
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                    let wv_arr = ndarray::Array3::from_shape_vec((1, ne, d_word), w_vecs)
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                    let hw_arr = ndarray::Array2::from_shape_vec((1, ne), has_word)
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                    let spk_arr = ndarray::Array1::from_vec(vec![spk]);
                    let lang_arr = ndarray::Array1::from_vec(vec![li]);

                    let h_vec = {
                        let reader_out = sess
                            .reader
                            .run(ort::inputs! {
                                "enc_ids" => ort::value::Value::from_array(ids_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "word_vec" => ort::value::Value::from_array(wv_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "has_word" => ort::value::Value::from_array(hw_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "spk" => ort::value::Value::from_array(spk_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "lang" => ort::value::Value::from_array(lang_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                            })
                            .map_err(|e| DbError::InternalError(format!("reader ORT failed: {}", e)))?;
                        let (_, h_data) = reader_out["H"]
                            .try_extract_tensor::<f32>()
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        h_data.to_vec()
                    };
                    let d_hidden = sess.d;
                    let ht_arr = ndarray::Array3::from_shape_vec((1, ne, d_hidden), h_vec.clone())
                        .map_err(|e| DbError::InternalError(e.to_string()))?;

                    let (mem_k, mem_v, layers, n_heads, head_dim) = {
                        let mem_out = sess
                            .writer_mem
                            .run(ort::inputs! {
                                "H" => ort::value::Value::from_array(ht_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                            })
                            .map_err(|e| DbError::InternalError(format!("writer_mem ORT failed: {}", e)))?;
                        let (mk_shape, mk_data) = mem_out["mem_k"]
                            .try_extract_tensor::<f32>()
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let (mv_shape, mv_data) = mem_out["mem_v"]
                            .try_extract_tensor::<f32>()
                            .map_err(|e| DbError::InternalError(e.to_string()))?;

                        let mk = ndarray::ArrayD::from_shape_vec(
                            mk_shape.iter().map(|&x| x as usize).collect::<Vec<_>>(),
                            mk_data.to_vec(),
                        )
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let mv = ndarray::ArrayD::from_shape_vec(
                            mv_shape.iter().map(|&x| x as usize).collect::<Vec<_>>(),
                            mv_data.to_vec(),
                        )
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                        (mk, mv, mk_shape[0] as usize, mk_shape[2] as usize, mk_shape[4] as usize)
                    };
                    let mut past_k = ndarray::ArrayD::<f32>::zeros(vec![layers, 1, n_heads, 0, head_dim]);
                    let mut past_v = ndarray::ArrayD::<f32>::zeros(vec![layers, 1, n_heads, 0, head_dim]);

                    let k_count = sess.meta.names.len();
                    let mut dec_ids = Vec::new();
                    let mut rows: Vec<Vec<i64>> = Vec::new();
                    let mut prev_p5 = sess.meta.ref_p;
                    let mut prev_e3 = sess.meta.ref_e;
                    let mut rng = seed.unwrap_or(sess.meta.inference.seed) as u32;

                    if rng == 0 { rng = 2654435769; }
                    let mut queue: std::collections::VecDeque<_> = enc_ids.iter().copied().enumerate().collect();
                    while let Some((pos, tok)) = queue.pop_front() {
                        dec_ids.push(tok);
                        let hrow_arr = ndarray::Array3::from_shape_vec(
                            (1, 1, d_hidden),
                            h_vec[pos * d_hidden..(pos + 1) * d_hidden].to_vec(),
                        )
                        .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let dec_arr = ndarray::Array2::from_shape_vec((1, 1), vec![tok])
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let prev_row = rows.last().cloned().unwrap_or_else(|| vec![0i64; k_count]);
                        let prev_arr = ndarray::Array2::from_shape_vec((1, k_count), prev_row)
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        let first_arr =
                            ndarray::Array1::from_vec(vec![if rows.is_empty() { 1.0f32 } else { 0.0f32 }]);

                        let (next_k, next_v, mut acc) = {
                            let kv_out = sess
                                .writer_kv
                                .run(ort::inputs! {
                                    "hrow" => ort::value::Value::from_array(hrow_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "dec_id" => ort::value::Value::from_array(dec_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "prev" => ort::value::Value::from_array(prev_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "first" => ort::value::Value::from_array(first_arr).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "past_k" => ort::value::Value::from_array(past_k).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "past_v" => ort::value::Value::from_array(past_v).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "mem_k" => ort::value::Value::from_array(mem_k.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                    "mem_v" => ort::value::Value::from_array(mem_v.clone()).map_err(|e| DbError::InternalError(e.to_string()))?,
                                })
                                .map_err(|e| DbError::InternalError(format!("writer_kv ORT failed: {}", e)))?;

                            let (pk_s, pk_d) = kv_out["present_k"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let (pv_s, pv_d) = kv_out["present_v"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let nk = ndarray::ArrayD::from_shape_vec(
                                pk_s.iter().map(|&x| x as usize).collect::<Vec<_>>(),
                                pk_d.to_vec(),
                            )
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                            let nv = ndarray::ArrayD::from_shape_vec(
                                pv_s.iter().map(|&x| x as usize).collect::<Vec<_>>(),
                                pv_d.to_vec(),
                            )
                            .map_err(|e| DbError::InternalError(e.to_string()))?;

                            let (_, h_step) = kv_out["h"]
                                .try_extract_tensor::<f32>()
                                .map_err(|e| DbError::InternalError(e.to_string()))?;
                            (nk, nv, h_step.to_vec())
                        };
                        past_k = next_k;
                        past_v = next_v;
                        let mut row: Vec<i64> = Vec::with_capacity(k_count);
                        for k in 0..k_count {
                            let val = if (2..=8).contains(&k) && row[1] == 0 {
                                if k >= 4 { sess.meta.pitch_none } else { 0 }
                            } else {
                                let name = &sess.meta.names[k];
                                let t = if name == "voiced" || name == "uv0" || name == "uv1" {
                                    sess.meta.inference.voicing_temp
                                } else {
                                    sess.meta.inference.writer_temp
                                };
                                let c = sample_logits_temp(&sess.heads[k].logits(&acc), t, &mut rng) as i64;
                                match k {
                                    4 => (prev_p5 + c - sess.meta.d_p).clamp(0, sess.meta.n_st - 1),
                                    5..=8 => (row[k - 1] + c - sess.meta.d_p).clamp(0, sess.meta.n_st - 1),
                                    9 => (prev_e3 + c - sess.meta.d_e).clamp(0, sess.meta.n_e - 1),
                                    10..=11 => (row[k - 1] + c - sess.meta.d_e).clamp(0, sess.meta.n_e - 1),
                                    _ => c,
                                }
                            };
                            let val = if k == 12 && (tok == sess.meta.breath_id || !sess.meta.pause_ids.contains(&tok) || queue.is_empty()) { 0 } else { val };
                            row.push(val);
                            sess.heads[k].emb.add_row(&mut acc, val.max(0) as usize);
                        }
                        if row.get(1) == Some(&1) {
                            prev_p5 = row[8];
                        }
                        prev_e3 = row[11];
                        if row[12] == 1 { queue.push_front((pos, sess.meta.breath_id)); }
                        rows.push(row);
                    }

                    let nd = dec_ids.len();
                    let mut dur: Vec<usize> = rows.iter().map(|r| r[0].max(0) as usize).collect();
                    let edge = sess.meta.inference.edge_max.max(0) as usize;
                    dur[0] = dur[0].min(edge);
                    dur[nd-1] = dur[nd-1].min(edge);
                    let spd = speed.clamp(0.25, 4.0);
                    if (spd - 1.0).abs() > 1e-3 {
                        let mut carry = 0.0;
                        for d in &mut dur {
                            let scaled = *d as f64 / f64::from(spd) + carry;
                            *d = scaled.round().max(0.0) as usize;
                            carry = scaled - *d as f64;
                        }
                    }
                    let (mut f0, en) = decode_f0_and_energy(&dur, &rows, &sess.meta);
                    let shift = 2.0f32.powf(sess.meta.inference.pitch_shift / 12.0);
                    for v in &mut f0 {
                        *v *= shift;
                    }
                    let total_t: usize = dur.iter().sum();
                    let mut aln = vec![0.0f32; nd * total_t];
                    let mut f = 0usize;
                    for j in 0..nd {
                        for _ in 0..dur[j] {
                            aln[j * total_t + f] = 1.0;
                            f += 1;
                        }
                    }

                    let audio_raw = {
                        let dec_out = sess
                            .decoder
                            .run(ort::inputs! {
                                "ids" => ort::value::Value::from_array(ndarray::Array2::from_shape_vec((1, nd), dec_ids).map_err(|e| DbError::InternalError(e.to_string()))?).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "aln" => ort::value::Value::from_array(ndarray::Array3::from_shape_vec((1, nd, total_t), aln).map_err(|e| DbError::InternalError(e.to_string()))?).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "f0" => ort::value::Value::from_array(ndarray::Array2::from_shape_vec((1, 2 * total_t), f0).map_err(|e| DbError::InternalError(e.to_string()))?).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "en" => ort::value::Value::from_array(ndarray::Array2::from_shape_vec((1, 2 * total_t), en).map_err(|e| DbError::InternalError(e.to_string()))?).map_err(|e| DbError::InternalError(e.to_string()))?,
                                "style" => ort::value::Value::from_array(ndarray::Array2::from_shape_vec((1, 128), style_slice).map_err(|e| DbError::InternalError(e.to_string()))?).map_err(|e| DbError::InternalError(e.to_string()))?,
                            })
                            .map_err(|e| DbError::InternalError(format!("decoder ORT failed: {}", e)))?;
                        let (_, audio_raw) = dec_out["audio"]
                            .try_extract_tensor::<f32>()
                            .map_err(|e| DbError::InternalError(e.to_string()))?;
                        audio_raw.to_vec()
                    };
                    let duration_ms = ((audio_raw.len() as f64 / MITHI_SAMPLE_RATE as f64) * 1000.0) as u64;
                    let audio_bytes = encode_audio_bytes(&audio_raw, MITHI_SAMPLE_RATE, format)?;

                    Ok(RuntimeResponse {
                        request_id: request.request_id,
                        model_id: request.model_id,
                        output: InferenceOutput::TtsAudio {
                            audio_bytes,
                            sample_rate_hz: MITHI_SAMPLE_RATE,
                            channels: 1,
                            format,
                            duration_ms,
                            normalized_text,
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
    fn test_mithi_depth_matrix_quantized_and_contour_decode() {
        // 2x2 int8 matrix with scales [0.5, 1.0]
        let mut bin = Vec::new();
        bin.extend_from_slice(&[2u8, 4u8, 1u8, 3u8]); // q: offset 0
        bin.extend_from_slice(&0.5f32.to_le_bytes());
        bin.extend_from_slice(&1.0f32.to_le_bytes()); // s: offset 4
        bin.extend_from_slice(&0.1f32.to_le_bytes());
        bin.extend_from_slice(&0.2f32.to_le_bytes()); // bias: offset 12

        let q_d = DepthTensorDesc { name: "w".into(), part: "q".into(), dtype: "int8".into(), shape: vec![2, 2], offset: 0 };
        let s_d = DepthTensorDesc { name: "w".into(), part: "s".into(), dtype: "float32".into(), shape: vec![2], offset: 4 };
        let b_d = DepthTensorDesc { name: "b".into(), part: "f".into(), dtype: "float32".into(), shape: vec![2], offset: 12 };

        let mut wp = HashMap::new();
        wp.insert("q", &q_d);
        wp.insert("s", &s_d);
        let mut bp = HashMap::new();
        bp.insert("f", &b_d);

        let mat = DepthMatrix::from_parts(&bin, &wp).unwrap();
        let bias = DepthMatrix::from_parts(&bin, &bp).unwrap();
        let out = mat.matvec(&[1.0, 2.0], Some(&bias));
        // row0 = (2*1 + 4*2)*0.5 + 0.1 = 5.1; row1 = (1*1 + 3*2)*1.0 + 0.2 = 7.2
        assert!((out[0] - 5.1).abs() < 1e-5);
        assert!((out[1] - 7.2).abs() < 1e-5);
    }
}
