# Native build verification

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Windows: `cargo test --locked --no-default-features --lib -j 2` returned 62 passed, 0 failed. `cargo check --locked --offline --no-default-features --bin cyberfly-rust-node -j 2` completed with warnings.

Linux attempt: in Alpine WSL, `CARGO_TARGET_DIR=/tmp/cyberfly-acceptance-target cargo build --locked --release --no-default-features -j 2` reached the vendored OpenSSL configure step and failed. Perl is absent and /usr/include/openssl/ssl.h is missing. CMake is also absent. The full native CI step now invokes the release link script. Green Linux release artifacts for the seven requested profiles remain outstanding.
Baseline CI logs identified NCNN_BATCH missing on SDK 20241226. The locked binding v0.4.1 requires SDK 20261020. Downloaded linux-x64-cpu archive, 9,099,497 bytes, SHA-256 1c660be983b801ae83a524a6e89f10a21fe144a187828d661e5583b15a1c1728. The release script now verifies the archive before extraction. Retain its shared libraries with the release.
