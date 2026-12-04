# Native build verification

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Windows: `cargo test --locked --no-default-features --lib -j 2` returned 62 passed, 0 failed. `cargo check --locked --offline --no-default-features --bin cyberfly-rust-node -j 2` completed with warnings.

Linux attempt: in Alpine WSL, `CARGO_TARGET_DIR=/tmp/cyberfly-acceptance-target cargo build --locked --release --no-default-features -j 2` reached the vendored OpenSSL configure step and failed. Perl is absent and /usr/include/openssl/ssl.h is missing. CMake is also absent. The full native CI step now invokes the release link script. Green Linux release artifacts for the seven requested profiles remain outstanding.
