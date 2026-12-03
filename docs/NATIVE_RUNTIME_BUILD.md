# Native Inference Runtime Build Guide

## Cargo Features (`Cargo.toml`)

| Feature Flag | Backends Enabled | External Build Requirements |
|---|---|---|
| `--no-default-features` | Storage, CRDT sync, Iroh P2P, Scheduler, HTTP API | Pure Rust (`cargo test --no-default-features --lib` passes) |
| `default` (`inference-onnx`) | ONNX Runtime (`ort =2.0.0-rc.10`) for Mithi Tiny & Supertonic 3 | None on supported hosts (`download-binaries` handles ORT; custom ORT via `ORT_LIB_LOCATION`) |
| `inference-llamacpp` | Native `llama.cpp` C ABI via `crates/cyberfly-llama-sys` | `cmake`, C++17 toolchain (`cl.exe` / `gcc` / `clang`), or prebuilt `LLAMA_LIB_DIR` + `LLAMA_INCLUDE_DIR` |
| `inference-llamacpp-cuda` | CUDA GPU offloading in `llama.cpp` | NVIDIA CUDA Toolkit + `inference-llamacpp` |
| `inference-llamacpp-vulkan` | Vulkan GPU offloading in `llama.cpp` | Vulkan SDK + `inference-llamacpp` |
| `inference-ncnn` | Thread-confined `ncnn-rust v0.4.1` for PP-OCRv5/v6 | Pinned NCNN SDK (`20261020`) via `NCNN_INSTALL_DIR` + `libclang` (`LIBCLANG_PATH`) |
| `inference-ncnn-vulkan` | Vulkan compute in `ncnn-rust` | NCNN built with Vulkan + Vulkan SDK |
| `compute-firecracker` | Linux KVM Firecracker MicroVM launcher | Linux host with `/dev/kvm`, `firecracker`, `jailer`, cgroups v2 |
| `legacy-mnn-ocr` | Deprecated `ocr-rs v2.0` MNN engine | `libclang` |

## Upstream Pinning
- **`llama.cpp`**: Pinned in `crates/cyberfly-llama-sys` to upstream commit `75d911fff3e880fda4d5eadb3bba22bcebbb7293` (`include/llama.h` + `tools/mtmd/mtmd.h`).
- **`ncnn-rust`**: Pinned to Git tag `v0.4.1` (`https://github.com/Edwardssss/ncnn.rust`, NCNN SDK `20261020`).
- **RAII Safety (`crates/cyberfly-llama-sys/src/lib.rs`)**:
  - `LlamaModel` wraps `Arc` around `*mut llama_model` and frees on final `Drop`.
  - `LlamaContext` holds `Arc<LlamaModel>` after `*mut llama_context`, guaranteeing context drops before model; marked `!Sync` via `PhantomData<*mut ()>`.
  - `LlamaSamplerChain` and `MtmdContext` enforce strict non-null validation and deterministic teardown.

## Worker Process Isolation
When `inference.worker_isolation = true`, coordinators launch child worker processes via `cyberfly-rust-node --inference-worker <model_id>` managed by `SupervisedWorker` (`src/inference_runtime/worker.rs`) with bounded 64 MiB length-prefixed stdin/stdout JSON frames, timeouts, and automatic restart on crash.

## Linux Build Example (Full Native Backends)
```bash
sudo apt-get update && sudo apt-get install -y build-essential cmake clang libclang-dev pkg-config poppler-utils
export NCNN_INSTALL_DIR=/opt/ncnn-20261020
export LLAMA_CPP_DIR=/opt/llama.cpp
cargo build --release --features "inference-onnx,inference-llamacpp,inference-ncnn,compute-firecracker"
```
