use cyberfly_rust_node::inference_runtime::{
    mithi_tts::MithiOnnxEngine, AudioOutputFormat, InferenceBackend, InferenceInput,
    InferenceOutput, ModelLoadSpec, RuntimeRequest,
};
use cyberfly_rust_node::model_registry::default_catalog;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::var("VERIFIED_MITHI_DIR")?);
    use sha2::{Digest, Sha256};
    for (name, expected) in [
        (
            "decoder.onnx",
            "6155694c40bf26599ef5dd645e824fc7944be6553b981864f4c0f5fdae4555fc",
        ),
        (
            "depth.bin",
            "70376a487f170637c47d70c538079952735525269f5777e550b747cb1492e1a5",
        ),
        (
            "depth.json",
            "b3bdd65a8544a6abb143df1013857df71dcaa89c0767620c591dbd8c6d22f337",
        ),
        (
            "files.json",
            "9904a728352484b0331c346b7ecfc94f1d296bc596b1232868233ae61a1f60c3",
        ),
        (
            "mithi.json",
            "7d488d209a04528f19cd3e3d1dc410dcee12b87e8b9f37195415213c55836a59",
        ),
        (
            "old2new.npy",
            "5aafbba764e27ff63fad04dbb5a297cc00fb01cb63b29a0efcd4a532a8d3aa54",
        ),
        (
            "reader.onnx",
            "3470ae620ec7475d59f8a37b48b1d8504169f49ef94bcc5e2d592b76cdac595f",
        ),
        (
            "spiece.model",
            "3a1173c2b6e144a02c001e289a05b5dbefddf247c50d4dcf42633158b2968fcb",
        ),
        (
            "voices.json",
            "5c7e1b11c6df8a28ef07040177d9213c16a2a46e2e5f4783c2175e54e7fc7090",
        ),
        (
            "word_encoder.onnx",
            "acf63146cbfe43715a2dd871c4e8f90333dad17c9de40427b4f17f33a99f5c1a",
        ),
        (
            "writer_kv.onnx",
            "a9556089134375be78b42b5b615638d12ccf389152e3310cf9cb57c54c4d303a",
        ),
        (
            "writer_mem.onnx",
            "0f0009d88b8dd21cbde445bd63308aa330326dcb10f29e4c8e6777bb859b0e89",
        ),
    ] {
        let bytes = std::fs::read(dir.join(name))?;
        anyhow::ensure!(
            hex::encode(Sha256::digest(bytes)) == expected,
            "Digest mismatch for {name}"
        );
    }
    let model = default_catalog()
        .into_iter()
        .find(|m| m.model_id == "mithi-tiny")
        .unwrap();
    let engine = MithiOnnxEngine::new(model.capabilities, model.hardware);
    engine
        .load_model(ModelLoadSpec {
            model_id: model.model_id.clone(),
            revision: "b56ed156bbcbd059bc70985542c01c16ed1d06ef".into(),
            primary_file: dir.join("decoder.onnx"),
            model_dir: dir,
            aux_files: Default::default(),
            context_length: 0,
            threads: 1,
            gpu_layers: 0,
            use_gpu: false,
        })
        .await?;
    for run in ["first", "warm"] {
        let started = std::time::Instant::now();
        let response = engine
            .execute(RuntimeRequest {
                request_id: "acceptance".into(),
                model_id: model.model_id.clone(),
                cancel: Default::default(),
                input: InferenceInput::Tts {
                    text: std::env::var("MITHI_TEXT").unwrap_or_else(|_| "Hello Chennai".into()),
                    language: std::env::var("MITHI_LANG").unwrap_or_else(|_| "en".into()),
                    voice: std::env::var("MITHI_VOICE").unwrap_or_else(|_| "satvik".into()),
                    speed: 1.0,
                    format: AudioOutputFormat::Wav,
                    stream: false,
                    seed: Some(1),
                    total_steps: None,
                },
            })
            .await?;
        if let InferenceOutput::TtsAudio {
            audio_bytes,
            sample_rate_hz,
            duration_ms,
            ..
        } = response.output
        {
            anyhow::ensure!(
                audio_bytes.starts_with(b"RIFF") && duration_ms > 0 && sample_rate_hz == 24000
            );
            if let Some(path) = std::env::var_os("MITHI_OUTPUT_WAV") {
                std::fs::write(path, &audio_bytes)?;
            }
            println!("{} inference_ms={}", run, started.elapsed().as_millis());
            println!(
                "{} Hz, {} ms, {} bytes",
                sample_rate_hz,
                duration_ms,
                audio_bytes.len()
            );
        } else {
            anyhow::bail!("Expected audio");
        }
    }
    Ok(())
}
