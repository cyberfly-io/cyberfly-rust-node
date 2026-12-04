# CyberFly Decentralized AI & Compute Benchmark Report

> [!NOTE]
> All timings below were directly measured on the host development machine running [`examples/cyberfly_bench.rs`](../examples/cyberfly_bench.rs). Live multi-GB native model weights, C++ SDKs (`cmake`, `libclang`, `NCNN_INSTALL_DIR`), and Linux `/dev/kvm` are not present on this host and are explicitly marked **BLOCKED / SKIPPED** below.

## 1. Test Environment & Build Profile

- **OS / Arch**: `windows` (`x86_64`)
- **CPU Cores**: `12` logical cores
- **Available RAM Reported at Run Time**: `3928 MB`
- **GPUs Detected**: `1`
- **KVM Available**: `false`
- **Cargo Command**: `cargo run --manifest-path cyberfly-rust-node\Cargo.toml --example cyberfly_bench`
- **Cargo Profile**: `dev` (`[profile.dev]` sets `opt-level = 0` for `cyberfly-rust-node` crate code, while `[profile.dev.package."*"]` sets `opt-level = 2` for dependencies)

## 2. Measured Host Micro-Benchmarks

| Benchmark | Iterations | Latency (`us/op`) | Throughput (`ops/sec`) | Subsystem Covered |
| :--- | ---: | ---: | ---: | :--- |
| `tts_normalize_indian_cod_mixed` | 5,000 | `40.12` | `24,925.1` | Multilingual / Indian English code-mixed TTS text normalization |
| `tts_wav_encode_24khz_1s` | 500 | `934.43` | `1,070.2` | 24 kHz 1-second PCM-to-WAV audio container encoding (`hound`) |
| `embedding_mean_pool_768d_64tok_l2_norm` | 2,000 | `494.99` | `2,020.2` | 768-dim x 64-token mean pooling + L2 vector normalization |
| `ocr_db_box_extract_256x256` | 200 | `839.80` | `1,190.8` | 256x256 DB text-detection probability-map bounding-box extraction |
| `ocr_ctc_greedy_decode_40x128` | 2,000 | `36.85` | `27,136.7` | 40-step x 128-class CTC greedy sequence decoding |
| `p2p_ad_ed25519_verify_and_decode` | 5,000 | `52.41` | `19,080.6` | Ed25519 signature verification + compute-ad deserialization |
| `p2p_scheduler_rank_candidates` | 5,000 | `8.54` | `117,047.0` | Distributed scheduler multi-peer capability & health ranking |
| `metering_sign_and_sled_persist` | 1,000 | `69.64` | `14,359.0` | Canonical Ed25519 usage-receipt signing + `sled` persistence |

### Key Observations

1. **Control-Plane & Scheduler Overhead Is Sub-100 us**: Verifying signed gossip compute ads (`52.41 us/op`), ranking peer candidates (`8.54 us/op`), and signing + persisting metering receipts (`69.64 us/op`) add well under `0.2 ms` total orchestration overhead per routed request — even with crate code compiled at `opt-level = 0`.
2. **Pre/Post-Processing Pipeline Fits Inside Real-Time Budgets**: Code-mixed TTS normalization (`40.12 us/op`), CTC decoding (`36.85 us/op`), 768-D embedding pooling/normalization (`494.99 us/op`), DB box extraction (`839.80 us/op`), and 24 kHz WAV encoding (`934.43 us/op`) each stay under `1 ms` on CPU.

## 3. Blocked / Skipped Native & Hardware Benchmarks

Live end-to-end model and hypervisor benchmarks require external native toolchains, Linux KVM hardware access, and multi-gigabyte model weights that are absent from this Windows workstation:

| Benchmark Target | Status | Blocking Prerequisite on Current Host | Target Environment Command |
| :--- | :--- | :--- | :--- |
| `llama.cpp` GGUF / `mtmd` Decode & Stream (`tokens/s`, TTFT) | **BLOCKED** | Missing `cmake`, `libclang.dll`, compiled `llama`/`mtmd` C++ libraries, and downloaded `.gguf` / projector weights | `cargo run --release --features inference-llamacpp --example ...` (see [`NATIVE_RUNTIME_BUILD.md`](./NATIVE_RUNTIME_BUILD.md)) |
| `ncnn-rust` PP-OCRv5/v6 End-to-End Image OCR (`ms/image`) | **BLOCKED** | Missing `NCNN_INSTALL_DIR`, `libclang`, and PP-OCR `.param`/`.bin` weight files | `cargo run --release --features inference-ncnn ...` |
| ONNX TTS (`MithiOnnxEngine`, `SupertonicOnnxEngine`) Live RTF / Audio Synthesis | **SKIPPED** | `inference-onnx` builds cleanly, but acoustic/vocoder `.onnx` weight files are not downloaded on host | Download `mithi-tiny` / `supertonic-3` registry artifacts to model store and run `/v1/audio/speech` |
| Firecracker MicroVM Boot & Snapshot Restore (`compute-firecracker`) | **BLOCKED** | Windows host (`kvm=false`); requires Linux with `/dev/kvm`, `firecracker`, and `jailer` binaries | Deploy on KVM-enabled Linux node with `--features compute-firecracker` |

## 4. Reproducing These Benchmarks

Run the host micro-benchmark suite locally:

```powershell
$env:CARGO_INCREMENTAL = "0"
cargo run --manifest-path cyberfly-rust-node\Cargo.toml --example cyberfly_bench
```

For production release measurements on CPU/GPU hosts:

```bash
cargo run --release --example cyberfly_bench
```
