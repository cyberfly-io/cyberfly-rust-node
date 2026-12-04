# Qefro Performance Report

## 1. Host Micro-Benchmarks Observed (Local Environment)

- Verified `examples/batch_writer_usage.rs` fix & execution (`cargo run --example batch_writer_usage --jobs 1`): **12,279.36 writes/sec**.
- Previously verified `examples/cyberfly_bench.rs` host kernels (**8/8** kernels executed in dev profile).

## 2. Qefro Dedicated Linux Server Benchmarks (Blocked)

- Hardware target (`AMD Ryzen 5 PRO 4650G`, 6c/12t, 64 GB RAM, NVMe RAID 1, 1 Gbps): Prepared reproducible release benchmark suite `scripts/run-qefro-benchmarks.sh` covering `cyberfly_bench --release` and concurrent request tests (`C = 1, 2, 4, 8, 16`) for TPS, TTFT, RSS memory, OCR/TTS latency, and capacity sizing.
- Actual Qefro measurements: **BLOCKED** pending explicit SSH access authorization to the Qefro server. No projected or synthetic figures are reported here.
