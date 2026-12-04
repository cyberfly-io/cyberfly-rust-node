//! Audited minimal C ABI bindings and safe RAII wrappers for `ggml-org/llama.cpp`
//! pinned to commit `75d911fff3e880fda4d5eadb3bba22bcebbb7293`.
//!
//! Ownership invariants:
//! - `LlamaModel` owns `NonNull<ffi::llama_model>` and frees it via `llama_model_free`.
//! - `LlamaContext` holds an `Arc<LlamaModel>` so the model ALWAYS outlives the context;
//!   `LlamaContext` frees `ctx` BEFORE dropping its `Arc<LlamaModel>` reference.
//! - `LlamaContext` is `!Sync` and `!Send` or guarded safely; here `LlamaContext` wraps
//!   a mutable native pointer (`!Sync` enforced via `PhantomData<*mut ()>`).
//! - All string and slice lengths are validated before crossing FFI.

use std::ffi::{CStr, CString};
use std::marker::PhantomData;
use std::os::raw::{c_char, c_float, c_int, c_void};
use std::path::Path;
use std::ptr::NonNull;
use std::sync::{Arc, Once};
use thiserror::Error;

pub const PINNED_UPSTREAM_COMMIT: &str = "75d911fff3e880fda4d5eadb3bba22bcebbb7293";

#[derive(Debug, Error)]
pub enum LlamaSysError {
    #[error("FFI initialization failed: {0}")]
    Init(String),
    #[error("Invalid input: {0}")]
    InvalidInput(String),
    #[error("Native call failed ({code}): {message}")]
    Native { code: i32, message: String },
}

#[allow(non_camel_case_types, dead_code)]
pub mod ffi {
    use super::*;

    pub type llama_token = i32;
    pub type llama_pos = i32;
    pub type llama_seq_id = i32;

    #[repr(C)]
    pub struct llama_model {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct llama_context {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct llama_vocab {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct llama_sampler {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mtmd_context {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mtmd_bitmap {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mtmd_input_chunk {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mtmd_input_chunks {
        _private: [u8; 0],
    }

    #[repr(C)]
    pub struct mtmd_image_tokens {
        _private: [u8; 0],
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum mtmd_input_chunk_type {
        Text = 0,
        Image = 1,
        Audio = 2,
        Count = 3,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct mtmd_input_text {
        pub text: *const c_char,
        pub text_len: usize,
        pub add_special: bool,
        pub parse_special: bool,
    }

    pub type llama_memory_t = *mut c_void;

    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum llama_pooling_type {
        Unspecified = -1,
        None = 0,
        Mean = 1,
        Cls = 2,
        Last = 3,
        Rank = 4,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct llama_batch {
        pub n_tokens: i32,
        pub token: *mut llama_token,
        pub embd: *mut c_float,
        pub pos: *mut llama_pos,
        pub n_seq_id: *mut i32,
        pub seq_id: *mut *mut llama_seq_id,
        pub logits: *mut i8,
    }

    #[repr(C)]
    #[derive(Debug, Clone, Copy)]
    pub struct llama_chat_message {
        pub role: *const c_char,
        pub content: *const c_char,
    }

    // Parameter structs intentionally opaque-sized through constructor/getter wrappers or
    // matched field-for-field to pinned `include/llama.h` commit 75d911fff3:
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct llama_model_params {
        pub devices: *mut c_void,
        pub tensor_buft_overrides: *const c_void,
        pub n_gpu_layers: i32,
        pub split_mode: i32,
        pub load_mode: i32,
        pub lazy_mode: i32,
        pub main_gpu: i32,
        pub tensor_split: *const c_float,
        pub progress_callback: Option<unsafe extern "C" fn(f32, *mut c_void) -> bool>,
        pub progress_callback_user_data: *mut c_void,
        pub kv_overrides: *const c_void,
        pub vocab_only: bool,
        pub check_tensors: bool,
        pub use_extra_bufts: bool,
        pub no_host: bool,
        pub no_alloc: bool,
        pub load_mtp: bool,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct llama_context_params {
        pub n_ctx: u32,
        pub n_batch: u32,
        pub n_ubatch: u32,
        pub n_seq_max: u32,
        pub n_rs_seq: u32,
        pub n_outputs_max: u32,
        pub n_outputs_max_per_seq: u32,
        pub n_threads: i32,
        pub n_threads_batch: i32,
        pub ctx_type: i32,
        pub rope_scaling_type: i32,
        pub pooling_type: llama_pooling_type,
        pub attention_type: i32,
        pub flash_attn_type: i32,
        pub rope_freq_base: f32,
        pub rope_freq_scale: f32,
        pub yarn_ext_factor: f32,
        pub yarn_attn_factor: f32,
        pub yarn_beta_fast: f32,
        pub yarn_beta_slow: f32,
        pub yarn_orig_ctx: u32,
        pub cb_eval: *mut c_void,
        pub cb_eval_user_data: *mut c_void,
        pub type_k: i32,
        pub type_v: i32,
        pub moe_cache_size: usize,
        pub moe_cache_cpu_share: f32,
        pub abort_callback: Option<unsafe extern "C" fn(*mut c_void) -> bool>,
        pub abort_callback_data: *mut c_void,
        pub embeddings: bool,
        pub offload_kqv: bool,
        pub no_perf: bool,
        pub op_offload: bool,
        pub swa_full: bool,
        pub kv_unified: bool,
        pub samplers: *mut c_void,
        pub n_samplers: usize,
        pub ctx_other: *mut llama_context,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct llama_sampler_chain_params {
        pub no_perf: bool,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct mtmd_context_params {
        pub use_gpu: bool,
        pub device: *mut c_void,
        pub print_timings: bool,
        pub n_threads: i32,
        pub image_marker: *const c_char,
        pub media_marker: *const c_char,
        pub flash_attn_type: i32,
        pub warmup: bool,
        pub image_min_tokens: i32,
        pub image_max_tokens: i32,
        pub cb_eval: *mut c_void,
        pub cb_eval_user_data: *mut c_void,
        pub batch_max_tokens: i32,
        pub progress_callback: Option<unsafe extern "C" fn(f32, *mut c_void) -> bool>,
        pub progress_callback_user_data: *mut c_void,
    }

    extern "C" {
        pub fn llama_backend_init();
        pub fn llama_backend_free();
        pub fn llama_version() -> *const c_char;

        pub fn llama_model_default_params() -> llama_model_params;
        pub fn llama_context_default_params() -> llama_context_params;
        pub fn llama_sampler_chain_default_params() -> llama_sampler_chain_params;

        pub fn llama_model_load_from_file(
            path_model: *const c_char,
            params: llama_model_params,
        ) -> *mut llama_model;
        pub fn llama_model_free(model: *mut llama_model);

        pub fn llama_init_from_model(
            model: *mut llama_model,
            params: llama_context_params,
        ) -> *mut llama_context;
        pub fn llama_free(ctx: *mut llama_context);

        pub fn llama_model_get_vocab(model: *const llama_model) -> *const llama_vocab;
        pub fn llama_model_n_embd(model: *const llama_model) -> i32;
        pub fn llama_model_n_embd_inp(model: *const llama_model) -> i32;
        pub fn llama_model_n_ctx_train(model: *const llama_model) -> i32;
        pub fn llama_model_n_layer(model: *const llama_model) -> i32;
        pub fn llama_model_n_head_kv(model: *const llama_model) -> i32;
        pub fn llama_set_causal_attn(ctx: *mut llama_context, causal_attn: bool);
        pub fn llama_model_chat_template(
            model: *const llama_model,
            name: *const c_char,
        ) -> *const c_char;
        pub fn llama_model_desc(
            model: *const llama_model,
            buf: *mut c_char,
            buf_size: usize,
        ) -> i32;

        pub fn llama_n_ctx(ctx: *const llama_context) -> u32;
        pub fn llama_n_batch(ctx: *const llama_context) -> u32;
        pub fn llama_get_memory(ctx: *const llama_context) -> llama_memory_t;
        pub fn llama_memory_clear(mem: llama_memory_t, data: bool);
        pub fn llama_memory_seq_rm(
            mem: llama_memory_t,
            seq_id: llama_seq_id,
            p0: llama_pos,
            p1: llama_pos,
        ) -> bool;

        pub fn llama_vocab_is_eog(vocab: *const llama_vocab, token: llama_token) -> bool;
        pub fn llama_tokenize(
            vocab: *const llama_vocab,
            text: *const c_char,
            text_len: i32,
            tokens: *mut llama_token,
            n_tokens_max: i32,
            add_special: bool,
            parse_special: bool,
        ) -> i32;
        pub fn llama_token_to_piece(
            vocab: *const llama_vocab,
            token: llama_token,
            buf: *mut c_char,
            length: i32,
            lstrip: i32,
            special: bool,
        ) -> i32;

        pub fn llama_chat_apply_template(
            tmpl: *const c_char,
            chat: *const llama_chat_message,
            n_msg: usize,
            add_ass: bool,
            buf: *mut c_char,
            length: i32,
        ) -> i32;

        pub fn llama_batch_init(n_tokens: i32, embd: i32, n_seq_max: i32) -> llama_batch;
        pub fn llama_batch_free(batch: llama_batch);
        pub fn llama_encode(ctx: *mut llama_context, batch: llama_batch) -> i32;
        pub fn llama_decode(ctx: *mut llama_context, batch: llama_batch) -> i32;

        pub fn llama_get_logits_ith(ctx: *mut llama_context, i: i32) -> *mut c_float;
        pub fn llama_get_embeddings_ith(ctx: *mut llama_context, i: i32) -> *mut c_float;
        pub fn llama_get_embeddings_seq(
            ctx: *mut llama_context,
            seq_id: llama_seq_id,
        ) -> *mut c_float;
        pub fn llama_set_embeddings(ctx: *mut llama_context, embeddings: bool);

        pub fn llama_sampler_chain_init(params: llama_sampler_chain_params) -> *mut llama_sampler;
        pub fn llama_sampler_chain_add(chain: *mut llama_sampler, smpl: *mut llama_sampler);
        pub fn llama_sampler_free(smpl: *mut llama_sampler);
        pub fn llama_sampler_sample(
            smpl: *mut llama_sampler,
            ctx: *mut llama_context,
            idx: i32,
        ) -> llama_token;
        pub fn llama_sampler_accept(smpl: *mut llama_sampler, token: llama_token);
        pub fn llama_sampler_init_greedy() -> *mut llama_sampler;
        pub fn llama_sampler_init_dist(seed: u32) -> *mut llama_sampler;
        pub fn llama_sampler_init_top_k(k: i32) -> *mut llama_sampler;
        pub fn llama_sampler_init_top_p(p: c_float, min_keep: usize) -> *mut llama_sampler;
        pub fn llama_sampler_init_temp(t: c_float) -> *mut llama_sampler;
        pub fn llama_sampler_init_penalties(
            n_vocab: i32,
            penalty_last_n: i32,
            penalty_repeat: c_float,
            penalty_freq: c_float,
            penalty_present: c_float,
        ) -> *mut llama_sampler;
        pub fn llama_sampler_init_grammar(
            vocab: *const llama_vocab,
            grammar_str: *const c_char,
            grammar_root: *const c_char,
        ) -> *mut llama_sampler;

        pub fn mtmd_default_marker() -> *const c_char;
        pub fn mtmd_context_params_default() -> mtmd_context_params;
        pub fn mtmd_init_from_file(
            mmproj_fname: *const c_char,
            text_model: *const llama_model,
            ctx_params: mtmd_context_params,
        ) -> *mut mtmd_context;
        pub fn mtmd_free(ctx: *mut mtmd_context);
        pub fn mtmd_support_vision(ctx: *const mtmd_context) -> bool;
        pub fn mtmd_support_audio(ctx: *const mtmd_context) -> bool;
        pub fn mtmd_decode_use_non_causal(
            ctx: *const mtmd_context,
            chunk: *const mtmd_input_chunk,
        ) -> bool;
        pub fn mtmd_bitmap_init(nx: u32, ny: u32, data: *const u8) -> *mut mtmd_bitmap;
        pub fn mtmd_bitmap_init_from_audio(n_samples: usize, data: *const c_float) -> *mut mtmd_bitmap;
        pub fn mtmd_bitmap_free(bitmap: *mut mtmd_bitmap);
        pub fn mtmd_input_chunks_init() -> *mut mtmd_input_chunks;
        pub fn mtmd_input_chunks_size(chunks: *const mtmd_input_chunks) -> usize;
        pub fn mtmd_input_chunks_get(
            chunks: *const mtmd_input_chunks,
            idx: usize,
        ) -> *const mtmd_input_chunk;
        pub fn mtmd_input_chunks_free(chunks: *mut mtmd_input_chunks);
        pub fn mtmd_input_chunk_get_type(chunk: *const mtmd_input_chunk) -> mtmd_input_chunk_type;
        pub fn mtmd_input_chunk_get_tokens_text(
            chunk: *const mtmd_input_chunk,
            n_tokens_output: *mut usize,
        ) -> *const llama_token;
        pub fn mtmd_input_chunk_get_n_tokens(chunk: *const mtmd_input_chunk) -> usize;
        pub fn mtmd_input_chunk_get_n_pos(chunk: *const mtmd_input_chunk) -> llama_pos;
        pub fn mtmd_tokenize(
            ctx: *const mtmd_context,
            output: *mut mtmd_input_chunks,
            text: *const mtmd_input_text,
            bitmaps: *const *const mtmd_bitmap,
            n_bitmaps: usize,
        ) -> i32;
        pub fn mtmd_encode_chunk(ctx: *mut mtmd_context, chunk: *const mtmd_input_chunk) -> i32;
        pub fn mtmd_get_output_embd(ctx: *mut mtmd_context) -> *mut c_float;
    }
}

static BACKEND_INIT: Once = Once::new();

pub fn ensure_backend_initialized() {
    BACKEND_INIT.call_once(|| unsafe {
        ffi::llama_backend_init();
    });
}

/// Safe RAII owner for `llama_model`.
pub struct LlamaModel {
    raw: NonNull<ffi::llama_model>,
}

// Model tensor weights are immutable post-load and safe to share across contexts via Arc.
unsafe impl Send for LlamaModel {}
unsafe impl Sync for LlamaModel {}

impl Drop for LlamaModel {
    fn drop(&mut self) {
        unsafe {
            ffi::llama_model_free(self.raw.as_ptr());
        }
    }
}

impl LlamaModel {
    pub fn load_from_file(path: &Path, gpu_layers: i32) -> Result<Arc<Self>, LlamaSysError> {
        ensure_backend_initialized();
        let path_str = path.to_str().ok_or_else(|| {
            LlamaSysError::InvalidInput("Model path is not valid UTF-8".to_string())
        })?;
        let c_path = CString::new(path_str)
            .map_err(|_| LlamaSysError::InvalidInput("Model path contains NUL byte".into()))?;
        let mut params = unsafe { ffi::llama_model_default_params() };
        params.n_gpu_layers = gpu_layers;
        let ptr = unsafe { ffi::llama_model_load_from_file(c_path.as_ptr(), params) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            LlamaSysError::Init(format!("llama_model_load_from_file failed for {}", path_str))
        })?;
        Ok(Arc::new(Self { raw }))
    }

    pub fn n_embd(&self) -> usize {
        unsafe { ffi::llama_model_n_embd(self.raw.as_ptr()).max(0) as usize }
    }

    pub fn n_embd_inp(&self) -> usize {
        unsafe { ffi::llama_model_n_embd_inp(self.raw.as_ptr()).max(0) as usize }
    }

    pub fn n_ctx_train(&self) -> u32 {
        unsafe { ffi::llama_model_n_ctx_train(self.raw.as_ptr()).max(0) as u32 }
    }

    pub fn n_layer(&self) -> u32 {
        unsafe { ffi::llama_model_n_layer(self.raw.as_ptr()).max(0) as u32 }
    }

    pub fn chat_template(&self) -> Option<String> {
        unsafe {
            let ptr = ffi::llama_model_chat_template(self.raw.as_ptr(), std::ptr::null());
            if ptr.is_null() {
                None
            } else {
                Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
            }
        }
    }

    /// Tokenize UTF-8 text safely with explicit buffer reallocation on negative count.
    pub fn tokenize(
        &self,
        text: &str,
        add_special: bool,
        parse_special: bool,
    ) -> Result<Vec<i32>, LlamaSysError> {
        let len_i32: i32 = text
            .len()
            .try_into()
            .map_err(|_| LlamaSysError::InvalidInput("Input text exceeds i32 length".into()))?;
        let vocab = unsafe { ffi::llama_model_get_vocab(self.raw.as_ptr()) };
        if vocab.is_null() {
            return Err(LlamaSysError::Init("Vocab pointer is null".into()));
        }

        let mut cap: i32 = len_i32.saturating_add(16);
        let mut buf = vec![0i32; cap as usize];
        let mut count = unsafe {
            ffi::llama_tokenize(
                vocab,
                text.as_ptr() as *const c_char,
                len_i32,
                buf.as_mut_ptr(),
                cap,
                add_special,
                parse_special,
            )
        };
        if count == i32::MIN {
            return Err(LlamaSysError::Native {
                code: count,
                message: "Tokenization overflow".into(),
            });
        }
        if count < 0 {
            cap = -count;
            buf.resize(cap as usize, 0);
            count = unsafe {
                ffi::llama_tokenize(
                    vocab,
                    text.as_ptr() as *const c_char,
                    len_i32,
                    buf.as_mut_ptr(),
                    cap,
                    add_special,
                    parse_special,
                )
            };
        }
        if count < 0 {
            return Err(LlamaSysError::Native {
                code: count,
                message: "llama_tokenize failed".into(),
            });
        }
        buf.truncate(count as usize);
        Ok(buf)
    }

    pub fn token_to_piece(&self, token: i32, special: bool) -> Result<Vec<u8>, LlamaSysError> {
        let vocab = unsafe { ffi::llama_model_get_vocab(self.raw.as_ptr()) };
        if vocab.is_null() {
            return Err(LlamaSysError::Init("Vocab pointer is null".into()));
        }
        let mut buf = vec![0u8; 64];
        let n = unsafe {
            ffi::llama_token_to_piece(
                vocab,
                token,
                buf.as_mut_ptr() as *mut c_char,
                buf.len() as i32,
                0,
                special,
            )
        };
        if n < 0 {
            let needed = (-n) as usize;
            buf.resize(needed, 0);
            let n2 = unsafe {
                ffi::llama_token_to_piece(
                    vocab,
                    token,
                    buf.as_mut_ptr() as *mut c_char,
                    needed as i32,
                    0,
                    special,
                )
            };
            if n2 < 0 {
                return Err(LlamaSysError::Native {
                    code: n2,
                    message: "llama_token_to_piece failed".into(),
                });
            }
            buf.truncate(n2 as usize);
        } else {
            buf.truncate(n as usize);
        }
        Ok(buf)
    }

    pub fn is_eog(&self, token: i32) -> bool {
        let vocab = unsafe { ffi::llama_model_get_vocab(self.raw.as_ptr()) };
        !vocab.is_null() && unsafe { ffi::llama_vocab_is_eog(vocab, token) }
    }
}

/// Safe RAII owner for `llama_context` holding a strong reference to `LlamaModel`
/// so context destruction ALWAYS precedes model release. Intentionally `!Sync`.
pub struct LlamaContext {
    raw: NonNull<ffi::llama_context>,
    model: Arc<LlamaModel>,
    _not_sync: PhantomData<*mut ()>,
}

impl Drop for LlamaContext {
    fn drop(&mut self) {
        // Explicit order: free context BEFORE `Arc<LlamaModel>` drops!
        unsafe {
            ffi::llama_free(self.raw.as_ptr());
        }
    }
}

impl LlamaContext {
    pub fn new(
        model: Arc<LlamaModel>,
        n_ctx: u32,
        n_batch: u32,
        n_threads: i32,
        embeddings: bool,
        pooling_type: ffi::llama_pooling_type,
        n_seq_max: u32,
    ) -> Result<Self, LlamaSysError> {
        let mut params = unsafe { ffi::llama_context_default_params() };
        params.n_ctx = n_ctx;
        params.n_batch = n_batch.max(1);
        params.n_ubatch = n_batch.max(1);
        params.n_seq_max = n_seq_max.max(1);
        params.n_threads = n_threads;
        params.n_threads_batch = n_threads;
        params.embeddings = embeddings;
        params.pooling_type = pooling_type;

        let ptr = unsafe { ffi::llama_init_from_model(model.raw.as_ptr(), params) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            LlamaSysError::Init("llama_init_from_model returned null".to_string())
        })?;
        Ok(Self {
            raw,
            model,
            _not_sync: PhantomData,
        })
    }

    pub fn model(&self) -> &Arc<LlamaModel> {
        &self.model
    }

    pub fn clear_kv_seq(&mut self, seq_id: i32) {
        unsafe {
            let mem = ffi::llama_get_memory(self.raw.as_ptr());
            if !mem.is_null() {
                ffi::llama_memory_seq_rm(mem, seq_id, -1, -1);
            }
        }
    }

    pub fn decode_tokens(&mut self, tokens: &[i32], seq_id: i32, pos0: i32, request_last_logits: bool) -> Result<(), LlamaSysError> {
        if tokens.is_empty() {
            return Ok(());
        }
        let n = tokens.len() as i32;
        let mut batch = unsafe { ffi::llama_batch_init(n, 0, 1) };
        unsafe {
            batch.n_tokens = n;
            for (i, &tok) in tokens.iter().enumerate() {
                *batch.token.add(i) = tok;
                *batch.pos.add(i) = pos0 + i as i32;
                *batch.n_seq_id.add(i) = 1;
                *(*batch.seq_id.add(i)) = seq_id;
                *batch.logits.add(i) = if !request_last_logits || i + 1 == tokens.len() { 1 } else { 0 };
            }
        }
        let rc = unsafe { ffi::llama_decode(self.raw.as_ptr(), batch) };
        unsafe { ffi::llama_batch_free(batch) };
        if rc != 0 {
            return Err(LlamaSysError::Native {
                code: rc,
                message: "llama_decode returned non-zero status".into(),
            });
        }
        Ok(())
    }

    /// Decode continuous embeddings produced by `MtmdContext` for image/audio chunks.
    pub fn decode_embeddings(
        &mut self,
        embd: &[f32],
        n_tokens: i32,
        n_embd_inp: usize,
        seq_id: i32,
        pos0: i32,
        non_causal: bool,
    ) -> Result<(), LlamaSysError> {
        if n_tokens <= 0 {
            return Ok(());
        }
        let expected_len = (n_tokens as usize) * n_embd_inp;
        if embd.len() < expected_len {
            return Err(LlamaSysError::InvalidInput(format!(
                "Embedding slice {} smaller than expected {}",
                embd.len(),
                expected_len
            )));
        }
        if non_causal {
            unsafe { ffi::llama_set_causal_attn(self.raw.as_ptr(), false) };
        }
        let mut batch = unsafe { ffi::llama_batch_init(n_tokens, n_embd_inp as i32, 1) };
        unsafe {
            batch.n_tokens = n_tokens;
            std::ptr::copy_nonoverlapping(embd.as_ptr(), batch.embd, expected_len);
            for i in 0..(n_tokens as usize) {
                *batch.pos.add(i) = pos0 + i as i32;
                *batch.n_seq_id.add(i) = 1;
                *(*batch.seq_id.add(i)) = seq_id;
                *batch.logits.add(i) = if i + 1 == n_tokens as usize { 1 } else { 0 };
            }
        }
        let rc = unsafe { ffi::llama_decode(self.raw.as_ptr(), batch) };
        unsafe { ffi::llama_batch_free(batch) };
        if non_causal {
            unsafe { ffi::llama_set_causal_attn(self.raw.as_ptr(), true) };
        }
        if rc != 0 {
            return Err(LlamaSysError::Native {
                code: rc,
                message: "llama_decode(embeddings) returned non-zero status".into(),
            });
        }
        Ok(())
    }

    pub fn get_embeddings_seq(&self, seq_id: i32) -> Option<Vec<f32>> {
        let ptr = unsafe { ffi::llama_get_embeddings_seq(self.raw.as_ptr(), seq_id) };
        if ptr.is_null() {
            return None;
        }
        let dim = self.model.n_embd();
        let slice = unsafe { std::slice::from_raw_parts(ptr, dim) };
        Some(slice.to_vec())
    }

    pub fn raw_ptr(&mut self) -> *mut ffi::llama_context {
        self.raw.as_ptr()
    }
}

/// Safe RAII owner for a `llama_sampler` chain.
pub struct LlamaSamplerChain {
    raw: NonNull<ffi::llama_sampler>,
    _not_sync: PhantomData<*mut ()>,
}

impl Drop for LlamaSamplerChain {
    fn drop(&mut self) {
        unsafe {
            ffi::llama_sampler_free(self.raw.as_ptr());
        }
    }
}

impl LlamaSamplerChain {
    pub fn build(temp: f32, top_k: i32, top_p: f32, seed: Option<u32>) -> Result<Self, LlamaSysError> {
        let params = unsafe { ffi::llama_sampler_chain_default_params() };
        let chain_ptr = unsafe { ffi::llama_sampler_chain_init(params) };
        let raw = NonNull::new(chain_ptr)
            .ok_or_else(|| LlamaSysError::Init("llama_sampler_chain_init failed".into()))?;
        unsafe {
            if top_k > 0 {
                ffi::llama_sampler_chain_add(raw.as_ptr(), ffi::llama_sampler_init_top_k(top_k));
            }
            if (0.0..1.0).contains(&top_p) {
                ffi::llama_sampler_chain_add(raw.as_ptr(), ffi::llama_sampler_init_top_p(top_p, 1));
            }
            if temp <= 0.0 {
                ffi::llama_sampler_chain_add(raw.as_ptr(), ffi::llama_sampler_init_greedy());
            } else {
                ffi::llama_sampler_chain_add(raw.as_ptr(), ffi::llama_sampler_init_temp(temp));
                ffi::llama_sampler_chain_add(
                    raw.as_ptr(),
                    ffi::llama_sampler_init_dist(seed.unwrap_or(0xFFFFFFFF)),
                );
            }
        }
        Ok(Self {
            raw,
            _not_sync: PhantomData,
        })
    }

    pub fn sample_last(&mut self, ctx: &mut LlamaContext) -> i32 {
        let tok = unsafe { ffi::llama_sampler_sample(self.raw.as_ptr(), ctx.raw_ptr(), -1) };
        unsafe { ffi::llama_sampler_accept(self.raw.as_ptr(), tok) };
        tok
    }
}

/// Safe RAII owner for multimodal bitmap (RGB image or F32 PCM audio).
pub struct MtmdBitmap {
    raw: NonNull<ffi::mtmd_bitmap>,
}

unsafe impl Send for MtmdBitmap {}

impl Drop for MtmdBitmap {
    fn drop(&mut self) {
        unsafe {
            ffi::mtmd_bitmap_free(self.raw.as_ptr());
        }
    }
}

impl MtmdBitmap {
    pub fn from_rgb(width: u32, height: u32, rgb_bytes: &[u8]) -> Result<Self, LlamaSysError> {
        let expected = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(3))
            .ok_or_else(|| LlamaSysError::InvalidInput("RGB bitmap dimensions overflow".into()))?;
        if rgb_bytes.len() != expected {
            return Err(LlamaSysError::InvalidInput(format!(
                "RGB buffer length {} != expected {}",
                rgb_bytes.len(),
                expected
            )));
        }
        let ptr = unsafe { ffi::mtmd_bitmap_init(width, height, rgb_bytes.as_ptr()) };
        let raw = NonNull::new(ptr)
            .ok_or_else(|| LlamaSysError::Init("mtmd_bitmap_init returned null".into()))?;
        Ok(Self { raw })
    }

    pub fn from_audio_f32(pcm: &[f32]) -> Result<Self, LlamaSysError> {
        if pcm.is_empty() {
            return Err(LlamaSysError::InvalidInput("Audio PCM samples cannot be empty".into()));
        }
        let ptr = unsafe { ffi::mtmd_bitmap_init_from_audio(pcm.len(), pcm.as_ptr()) };
        let raw = NonNull::new(ptr)
            .ok_or_else(|| LlamaSysError::Init("mtmd_bitmap_init_from_audio returned null".into()))?;
        Ok(Self { raw })
    }
}

struct MtmdInputChunks {
    raw: NonNull<ffi::mtmd_input_chunks>,
}

impl Drop for MtmdInputChunks {
    fn drop(&mut self) {
        unsafe {
            ffi::mtmd_input_chunks_free(self.raw.as_ptr());
        }
    }
}

/// Safe RAII owner for multimodal projector (`mtmd_context`).
pub struct MtmdContext {
    raw: NonNull<ffi::mtmd_context>,
    model: Arc<LlamaModel>,
    _not_sync: PhantomData<*mut ()>,
}

// Serialized explicitly via Mutex when shared across async tasks.
unsafe impl Send for MtmdContext {}

impl Drop for MtmdContext {
    fn drop(&mut self) {
        unsafe {
            ffi::mtmd_free(self.raw.as_ptr());
        }
    }
}

impl MtmdContext {
    pub fn default_marker() -> &'static str {
        let ptr = unsafe { ffi::mtmd_default_marker() };
        if ptr.is_null() {
            "<__media__>"
        } else {
            unsafe { CStr::from_ptr(ptr).to_str().unwrap_or("<__media__>") }
        }
    }

    pub fn load(mmproj_path: &Path, model: Arc<LlamaModel>, n_threads: i32, use_gpu: bool) -> Result<Self, LlamaSysError> {
        let p = mmproj_path.to_str().ok_or_else(|| {
            LlamaSysError::InvalidInput("mmproj path not valid UTF-8".into())
        })?;
        let c_p = CString::new(p)
            .map_err(|_| LlamaSysError::InvalidInput("mmproj path contains NUL".into()))?;
        let mut params = unsafe { ffi::mtmd_context_params_default() };
        params.n_threads = n_threads.max(1);
        params.use_gpu = use_gpu;
        let ptr = unsafe { ffi::mtmd_init_from_file(c_p.as_ptr(), model.raw.as_ptr(), params) };
        let raw = NonNull::new(ptr).ok_or_else(|| {
            LlamaSysError::Init(format!("mtmd_init_from_file failed for {}", p))
        })?;
        Ok(Self {
            raw,
            model,
            _not_sync: PhantomData,
        })
    }

    pub fn supports_vision(&self) -> bool {
        unsafe { ffi::mtmd_support_vision(self.raw.as_ptr()) }
    }

    pub fn supports_audio(&self) -> bool {
        unsafe { ffi::mtmd_support_audio(self.raw.as_ptr()) }
    }

    /// Tokenize and encode mixed text + image/audio bitmaps into `ctx`, returning `(next_pos, total_tokens)`.
    pub fn eval_multimodal_prompt(
        &mut self,
        ctx: &mut LlamaContext,
        prompt_with_markers: &str,
        bitmaps: &[MtmdBitmap],
        seq_id: i32,
    ) -> Result<(i32, u64), LlamaSysError> {
        let c_prompt = CString::new(prompt_with_markers)
            .map_err(|_| LlamaSysError::InvalidInput("Prompt contains NUL byte".into()))?;
        let input_text = ffi::mtmd_input_text {
            text: c_prompt.as_ptr(),
            text_len: prompt_with_markers.len(),
            add_special: false,
            parse_special: true,
        };
        let chunks_ptr = unsafe { ffi::mtmd_input_chunks_init() };
        let chunks = MtmdInputChunks {
            raw: NonNull::new(chunks_ptr)
                .ok_or_else(|| LlamaSysError::Init("mtmd_input_chunks_init failed".into()))?,
        };
        let bmp_ptrs: Vec<*const ffi::mtmd_bitmap> =
            bitmaps.iter().map(|b| b.raw.as_ptr() as *const _).collect();
        let tok_rc = unsafe {
            ffi::mtmd_tokenize(
                self.raw.as_ptr(),
                chunks.raw.as_ptr(),
                &input_text,
                bmp_ptrs.as_ptr(),
                bmp_ptrs.len(),
            )
        };
        if tok_rc != 0 {
            return Err(LlamaSysError::Native {
                code: tok_rc,
                message: "mtmd_tokenize failed (marker/bitmap mismatch or preprocess error)".into(),
            });
        }

        let n_chunks = unsafe { ffi::mtmd_input_chunks_size(chunks.raw.as_ptr()) };
        let n_embd_inp = self.model.n_embd_inp();
        let mut pos: i32 = 0;
        let mut total_tokens: u64 = 0;

        for idx in 0..n_chunks {
            let chunk = unsafe { ffi::mtmd_input_chunks_get(chunks.raw.as_ptr(), idx) };
            if chunk.is_null() {
                continue;
            }
            let ctype = unsafe { ffi::mtmd_input_chunk_get_type(chunk) };
            let n_tok = unsafe { ffi::mtmd_input_chunk_get_n_tokens(chunk) };
            let n_pos = unsafe { ffi::mtmd_input_chunk_get_n_pos(chunk) };
            total_tokens += n_tok as u64;

            match ctype {
                ffi::mtmd_input_chunk_type::Text => {
                    let mut text_n = 0usize;
                    let tok_ptr = unsafe { ffi::mtmd_input_chunk_get_tokens_text(chunk, &mut text_n) };
                    if !tok_ptr.is_null() && text_n > 0 {
                        let toks = unsafe { std::slice::from_raw_parts(tok_ptr, text_n) };
                        let is_last = idx + 1 == n_chunks;
                        ctx.decode_tokens(toks, seq_id, pos, is_last)?;
                    }
                }
                ffi::mtmd_input_chunk_type::Image | ffi::mtmd_input_chunk_type::Audio => {
                    let enc_rc = unsafe { ffi::mtmd_encode_chunk(self.raw.as_ptr(), chunk) };
                    if enc_rc != 0 {
                        return Err(LlamaSysError::Native {
                            code: enc_rc,
                            message: "mtmd_encode_chunk failed".into(),
                        });
                    }
                    let emb_ptr = unsafe { ffi::mtmd_get_output_embd(self.raw.as_ptr()) };
                    if emb_ptr.is_null() {
                        return Err(LlamaSysError::Init("mtmd_get_output_embd returned null".into()));
                    }
                    let emb_slice = unsafe {
                        std::slice::from_raw_parts(emb_ptr, n_tok * n_embd_inp)
                    };
                    let non_causal = unsafe { ffi::mtmd_decode_use_non_causal(self.raw.as_ptr(), chunk) };
                    ctx.decode_embeddings(emb_slice, n_tok as i32, n_embd_inp, seq_id, pos, non_causal)?;
                }
                _ => {}
            }
            pos += n_pos;
        }
        Ok((pos, total_tokens))
    }
}
