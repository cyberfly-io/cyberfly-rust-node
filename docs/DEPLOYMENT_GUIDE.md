# Deployment preflight

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Candidate target topology: cyberfly.io marketing, docs.cyberfly.io documentation, console.cyberfly.io console, api.cyberfly.io gateway and network.cyberfly.io explorer. Workers, VM sockets, metrics and databases stay private. A resolver check returned addresses for the apex, docs and api. Console and network did not resolve from this workstation. Preserve existing API routing.

Build candidate: `JOBS=2 CYBERFLY_DEV_ROOT=$PWD/build-area bash scripts/build-linux-native.sh --release`. Require an isolated Linux account and an approved artifact inventory. Confirm the effective data path before upgrade: earlier binaries used ./data/iroh even when DATA_DIR or TOML selected another path. Set DATA_DIR to the absolute existing store before the first restart. Verify identity and inventory from a snapshot, keep per-release binaries separate from state.

The template deploy/systemd/cyberfly-node@.service still targets a development checkout. Stage A requires an authorized staging destination, private credentials and measured limits. Stages B–E remain gated. No DNS, firewall, service restart, privileged operation or production command is approved by this report.


## Automatic speech model

ONNX-enabled hybrid and inference nodes download Supertonic 3 in the background on first startup when inference, TTS and that model are enabled. Allow approximately 400 MB of disk budget and outbound HTTPS to Hugging Face and its download CDN. Each asset is pinned to a revision, length and SHA-256 digest. The registry persists the verified installation for subsequent starts. Set CYBERFLY_AUTO_MODEL=off to disable automatic provisioning. Nodes requiring publisher signatures skip this unsigned built-in model.

In the dashboard, choose AI Inference, load the catalog, and select supertonic-3 once it reports Loaded. Enter a short sentence, select M1 or F1 and generate speech.


## Automatic chat model

The Docker image includes the CPU llama.cpp backend for AMD64 and ARM64. Eligible inference and hybrid nodes provision Gemma 4 E4B IT QAT after speech, using the pinned 4,215,695,776-byte UD-Q4_K_XL GGUF. Text chat needs only the weights. The download shares the startup provisioning controls and configured disk budget with speech. Select gemma-4-e4b-it-qat under AI Inference once the catalog reports Loaded.

Automatic startup checks CPU parallelism, available RAM after the system reserve, the configured RAM cap, model disk quota, free space, enabled runtimes and the model allowlist. The default system reserve is one quarter of RAM up to 1 GiB. An explicit reserve still takes precedence. Gemma is preferred on a CPU host with four available cores and enough memory for its weights and context. When Gemma is unavailable, an eligible node can provision the separately named SmolLM2 135M Instruct Q4_K_M for English text chat, with a 1,024-token context. Select the loaded model by its own ID in the dashboard. A request naming Gemma is never redirected to SmolLM2.
