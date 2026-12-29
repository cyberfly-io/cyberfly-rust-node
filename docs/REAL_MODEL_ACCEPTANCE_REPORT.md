# Real model intake and inference

Backend baseline `25481e5580795a850a6bdf1066e35443cbcaf438`, checked against the remote feature ref on 2026-12-04. Results include the feature-branch changes accompanying this report.

Queried the Hugging Face model API with blobs=true. Card license identifiers and exact revisions follow.

| Repository | Revision | Card license |
|---|---|---|
| unsloth/gemma-4-E4B-it-qat-GGUF | 8c5a9e4fd5482e2be20fe0bf013b4c262a8f4265 | apache-2.0 |
| unsloth/embeddinggemma-2-GGUF | 031f0d4b35536f69ab3509d4893c923264fcf253 | apache-2.0 |
| qefro/pp-OCRv5-6-ncnn | aa770c1e01b22010522bfaebe3f9bc4d239984fc | apache-2.0 |
| Oomni/mithi-tiny | b56ed156bbcbd059bc70985542c01c16ed1d06ef | apache-2.0 |
| Supertone/supertonic-3 | 3cadd1ee6394adea1bd021217a0e650ede09a323 | openrail |

The former Gemma Q4_K_M glob missed the chat weights. The pinned Q4_K_XL file is 4,215,695,776 bytes. See [Mithi intake](#mithi-tiny-intake) for 16 downloaded files, sizes, SHA-256 and BLAKE3. Model card metadata alone does not establish redistribution approval. No production publisher signature or distribution approval was issued. OCR accuracy, multilingual quality, streaming and remote execution remain open.

## Native speech execution

The Windows debug runner generated six Mithi WAVs in Tamil, Hindi, Telugu and English using the pinned frontend and weights. Both Charvi and Satvik ran. For “Hello Chennai” with Satvik and seed 1, Rust and the upstream JS engine each produced 17,400 samples at 24 kHz. Pearson correlation was 0.99983 and maximum absolute sample difference was 0.00887 or less on a normalized amplitude scale. First and warm Rust inference took 4.566 and 4.061 seconds for this 0.725-second clip. These measurements cover one development machine. Human listening review remains open.

The Supertonic runner also generated a 1.48-second English WAV with voice M1. Production gateway execution remains open for both engines.

## Mithi Tiny intake

Revision `b56ed156bbcbd059bc70985542c01c16ed1d06ef`. Downloaded from Oomni/mithi-tiny. Verified lengths and upstream LFS SHA-256 or Git blob IDs. Compressed graph hashes cover bytes as distributed.

| File | Bytes | SHA-256 | BLAKE3 |
|---|---:|---|---|
| `LICENSE` | 11357 | `c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4` | `3833fc3c91a379ff509b431db1f7fd40dea69a6614249f420ec62398957087b1` |
| `README.md` | 5672 | `c6586b1f9a3ea8723cec5b592ac4150807b8d80b867da502fa9920687ca25d64` | `4b25857e720429cd1694303b3ca3d41b195baaa8563653e4e31174e2f610237c` |
| `chars.json` | 4317 | `8ef3b7ecd5e440f9daffa1c160fc2980aae5c8d12524e66776aaa9a6128e8ee6` | `e301e74b97fbfce8d2e0c2148e75a5388eb321d994527930de2110b404ae6262` |
| `config.json` | 3775 | `289b6b49595d7620f3666b2b827fd627997ac4c0349cd32c6c2741bafee40b38` | `0d714899d1a8a98c4fc67043c0fd8f658e1b37c768a4876cbe57be37688efb05` |
| `onnx/decoder.onnx.gz` | 6915215 | `79c4778baf7ba5fe7eb6e866302b7bd8ee40293e64d2816fa10ff107b3ae8d12` | `af17d3757b93912f989aa35331874f8d90fcd247d4289e343b4a5a2038d76102` |
| `onnx/depth.bin.gz` | 615166 | `1b0ed26b1077b841014246949f5aeae2b26cb72facf6a67f563585ca4e64b84b` | `5c0b03f27bcd79ce9c8388f7fab7f62e8aa48fc39abeb58c14894784d85bcec2` |
| `onnx/depth.json` | 8596 | `b3bdd65a8544a6abb143df1013857df71dcaa89c0767620c591dbd8c6d22f337` | `8c9f88443b80058d9b779b8663adfe8f7a96dcc0920b37157af73824fa1e022b` |
| `onnx/files.json` | 233 | `9904a728352484b0331c346b7ecfc94f1d296bc596b1232868233ae61a1f60c3` | `b71ebec8e91ea4baccc02f02593c69034fb1da5539768290a058c0f48d6703a1` |
| `onnx/mithi.json` | 5118 | `7d488d209a04528f19cd3e3d1dc410dcee12b87e8b9f37195415213c55836a59` | `abae2256e213f57ad6fc91fb84b8550b13418593f4786f2e6ad20ebf3aca3fb5` |
| `onnx/old2new.npy.gz` | 247546 | `6f4f5b925eecd742de74571f608ff9a3390c89cae0af30aa378190b04d317855` | `7f0cda88fe89cd344a350955463c4268cc331a2dc3554d67ebd5f5f8bb2d7be2` |
| `onnx/reader.onnx.gz` | 934318 | `bc7ecf52d343fb3a1fcc484c0124fd8de9cc4d49e44becf3c8d54c5b61680a17` | `b94bc0374fd431071c4aad1744910b8a06c2a127908efae88722428df4cea612` |
| `onnx/spiece.model.gz` | 2238533 | `9c56eb78e7e3e7a1a6e9158b201538adc01b8805ed8441b1abfe2943daa95081` | `da6c1ae33900577aca9cad2cfdcc36aab9c56df8260b846f4236c2311e705dcd` |
| `onnx/voices.json` | 5373 | `5c7e1b11c6df8a28ef07040177d9213c16a2a46e2e5f4783c2175e54e7fc7090` | `b0e19aeee36b0c1aee88201e57d823aae87b37a87fa909da97035979b5ed2189` |
| `onnx/word_encoder.onnx.gz` | 494120 | `04ef0bb28cf4b7167e6df0d52285636ce296df4934de245b86c69bf3beb7cd64` | `e90243329efed6c47fba1621c7543222a9cce7225f499bea26ada190a25586b6` |
| `onnx/writer_kv.onnx.gz` | 1168452 | `df96fd864b7fb721538f5caf4d01c783e6d8e67e0ac2f120b0fc4af496b86229` | `7aa69252e5c6c0c265761da26dc70e9a51c703d172170cd6d43a856ccdcddef9` |
| `onnx/writer_mem.onnx.gz` | 147445 | `2e69eb098a6de135f2351459189183961f55d9b2e7fc6994a32972561bfc9767` | `216db1295aced579765e9c2dfec5181767805b4cade3857117c8ef4722d089f8` |

## Reproducing the native Mithi frontend

Use a worker-owned Python virtual environment. Install phonemizer-fork 3.3.2, espeakng-loader 0.2.4 and regex, then run its Python against `scripts/prepare-mithi-frontend.py`. The installer verifies both reference archives at Space revision `3638bcfb4a32ba0c0953e0fae7bfbfcb48b8c587`. Set `CYBERFLY_MITHI_PYTHON` to that interpreter and `VERIFIED_MITHI_DIR` to the verified decompressed model directory.

The pinned word-encoder graph uses NFC character IDs per word. The reader consumes Kokoro phoneme IDs with zero boundaries and per-token word alignment. The upstream frontend also emits Indic-BERT SentencePiece IDs remapped through old2new. The word-encoder release does not feed that vector into the reader. Rust matches upstream meaning-encoder fixtures for Tamil, Hindi, Telugu, English and numeric text with `cargo test --locked --lib matches_official_meaning_encoder -- --ignored`.

The unchanged opset-17 reader contains 14 DequantizeLinear nodes, 14 INT8 initializers and zero QuantizeLinear nodes. Windows CPU ORT 1.22.0 with full optimization failed while inserting QuantizeLinear_out0 with an INT8/UINT8 mismatch. Disabling optimization loaded the same bytes, as in the official JS demo. ORT 1.32.0 loaded all five graphs with both optimization settings. No graph conversion was required.

Use `cargo run --locked --example acceptance_mithi` with MITHI_TEXT, MITHI_LANG, MITHI_VOICE and MITHI_OUTPUT_WAV. The debug acceptance runner verifies the source weights before loading the sessions. For Supertonic use `cargo run --locked --example acceptance_supertonic` with VERIFIED_SUPERTONIC_DIR and SUPERTONIC_OUTPUT_WAV.

## Recognition fixture

On Windows, `python scripts/acceptance-ocr.py MODEL_DIR --font arial.ttf` ran NCNN 1.0.20261020 against the pinned Qefro revision in the table above. Both the v5 English and v6 small recognizers returned the input line **CyberFly 2026**. First/warm calls took 179/74 ms for v5 and 158/118 ms for v6. Parent process peak working sets were 56.5 MB and 91.4 MB respectively, cumulative over this two-model process. This single rendered crop exercises recognition and CTC decoding. Full-document detection, multilingual accuracy, and the deployed Rust worker remain separate gates.
