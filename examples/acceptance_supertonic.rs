use cyberfly_rust_node::inference_runtime::{
    supertonic_tts::SupertonicOnnxEngine, AudioOutputFormat, InferenceBackend, InferenceInput,
    InferenceOutput, ModelLoadSpec, RuntimeRequest,
};
use cyberfly_rust_node::model_registry::default_catalog;
use std::path::PathBuf;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let dir = PathBuf::from(std::env::var("VERIFIED_SUPERTONIC_DIR")?);
    let model = default_catalog()
        .into_iter()
        .find(|m| m.model_id == "supertonic-3")
        .unwrap();
    let engine = SupertonicOnnxEngine::new(model.capabilities, model.hardware);
    engine
        .load_model(ModelLoadSpec {
            model_id: model.model_id.clone(),
            revision: "3cadd1ee6394adea1bd021217a0e650ede09a323".into(),
            primary_file: dir.join("onnx/vocoder.onnx"),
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
                    text: std::env::var("SUPERTONIC_TEXT")
                        .unwrap_or_else(|_| "Hello Chennai".into()),
                    language: std::env::var("SUPERTONIC_LANG").unwrap_or_else(|_| "en".into()),
                    voice: std::env::var("SUPERTONIC_VOICE").unwrap_or_else(|_| "M1".into()),
                    speed: 1.0,
                    format: AudioOutputFormat::Wav,
                    stream: false,
                    seed: Some(1),
                    total_steps: Some(5),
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
                audio_bytes.starts_with(b"RIFF") && duration_ms > 0 && sample_rate_hz == 44100
            );
            if let Some(path) = std::env::var_os("SUPERTONIC_OUTPUT_WAV") {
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
