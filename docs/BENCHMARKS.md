# CyberFly Performance & Benchmark Report

> [!NOTE]
> Local workstation micro-benchmarks below were directly measured on Windows `x86_64` (`dev` profile) alongside `batch_writer_usage`. End-to-end native Linux inference and concurrency scaling benchmarks (`scripts/run-qefro-benchmarks.sh`) are **BLOCKED** pending explicit Qefro SSH authorization.

## 1. Host Micro-Benchmarks Observed

- **`examples/batch_writer_usage.rs`**: **12,279.36 writes/sec** (`cargo run --example batch_writer_usage --jobs 1`).
- **`examples/cyberfly_bench.rs`** (`12` logical cores, Windows `x86_64`, `dev` profile):

| Benchmark | Iterations | Latency (`us/op`) | Throughput (`ops/sec`) | Subsystem Covered |
|---|---:|---:|---:|---|
| `tts_normalize_indian_cod_mixed` | 5,000 | 40.12 | 24,925.1 | Code-mixed TTS normalization |
| `tts_wav_encode_24khz_1s` | 500 | 934.43 | 1,070.2 | 24 kHz WAV encoding (`hound`) |
| `embedding_mean_pool_768d_64tok_l2_norm` | 2,000 | 494.99 | 2,020.2 | 768-D mean pooling + L2 norm |
| `ocr_db_box_extract_256x256` | 200 | 839.80 | 1,190.8 | DB probability-map box extraction |
| `ocr_ctc_greedy_decode_40x128` | 2,000 | 36.85 | 27,136.7 | CTC greedy decoding |
| `p2p_ad_ed25519_verify_and_decode` | 5,000 | 52.41 | 19,080.6 | Signed compute ad verify + decode |
| `p2p_scheduler_rank_candidates` | 5,000 | 8.54 | 117,047.0 | Peer capability ranking |
| `metering_sign_and_sled_persist` | 1,000 | 69.64 | 14,359.0 | Receipt signing + Sled write |

## 2. Qefro Dedicated Linux Server Benchmarks (Prepared / Blocked)

Prepared [scripts/run-qefro-benchmarks.sh](../scripts/run-qefro-benchmarks.sh) for `AMD Ryzen 5 PRO 4650G` (6c/12t, 64 GB RAM, NVMe RAID 1, 1 Gbps) covering `cyberfly_bench --release` and concurrency levels `C = 1, 2, 4, 8, 16`. Live execution is **BLOCKED** pending Qefro SSH authorization; no synthetic metrics are projected.

## Qefro capacity

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

No SSH destination was supplied for the authorized acceptance account. The Windows host and the Alpine WSL instance are distinct from Qefro. No Qefro percentiles, throughput or capacity limit have been measured. Source inspection of scripts/run-qefro-benchmarks.sh found that the loop continues after errors. The revised script requires an explicit concurrency ceiling, latency deadline and tenant secret and stops on failed requests. This change has passed Bash syntax checking only. Require operator headroom, error and latency thresholds before increasing concurrency.
