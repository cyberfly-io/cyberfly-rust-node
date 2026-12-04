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

The former Gemma Q4_K_M glob missed the chat weights. The pinned Q4_K_XL file is 4,215,695,776 bytes. See [Mithi intake](MITHI_ARTIFACT_DIGESTS.md) for 16 downloaded files, sizes, SHA-256 and BLAKE3. Model card metadata alone does not establish redistribution approval. No production publisher signature or distribution approval was issued. OCR accuracy, multilingual quality, streaming and remote execution remain open.

Source review found that the Mithi reader constructs IDs with a character-code modulo operation instead of applying the distributed SentencePiece model and old2new mapping. A generated waveform alone cannot establish phonetic accuracy.
Real execution attempt on Windows: VERIFIED_MITHI_DIR pointed to decompressed, hash-checked assets. cargo run --locked --offline --example acceptance_mithi -j 2 reached the native model loader and exited 1. Error: ORT load reader.onnx failed: Type (tensor(int8)) of output arg (QuantizeLinear_out0) of node (QuantizeLinear) does not match expected type (tensor(uint8)). No waveform was produced. Resolve graph/runtime compatibility and verify the official tokenizer before acoustic acceptance.
