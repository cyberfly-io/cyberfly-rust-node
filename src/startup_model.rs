use crate::{
    config::{Config, NodeRole},
    inference_runtime,
    model_registry::{default_catalog, ModelRegistry},
};
use anyhow::{ensure, Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;

pub fn start(
    registry: Arc<ModelRegistry>,
    runtime: Arc<inference_runtime::InferenceRuntimeManager>,
    mut config: Config,
) {
    if !matches!(config.node.role, NodeRole::Hybrid | NodeRole::Inference)
        || !config.inference.enabled
        || config.security.require_signed_models
        || !config.inference.trusted_publishers.is_empty()
        || std::env::var("CYBERFLY_AUTO_MODEL").as_deref() == Ok("off")
    {
        return;
    }
    let allowed = config.inference.allowed_models.clone();
    let candidates = [
        (
            "supertonic-3",
            cfg!(feature = "inference-onnx")
                && config.inference.tts.enabled
                && config.inference.tts.supertonic_enabled,
        ),
        (
            "gemma-4-e4b-it-qat",
            cfg!(feature = "inference-llamacpp") && config.inference.llama.enabled,
        ),
        ("smollm2-135m-instruct", cfg!(feature = "inference-llamacpp") && config.inference.llama.enabled),
    ];
    tokio::spawn(async move {
        for (model, enabled) in candidates {
            if !enabled || (!allowed.is_empty() && !allowed.iter().any(|id| id == model)) {
                continue;
            }
            if model == "smollm2-135m-instruct" && runtime.get_backend("gemma-4-e4b-it-qat").await.is_some() {
                continue;
            }
            if !default_catalog().iter().any(|m| m.model_id == model && m.hardware.fits_local_cpu(&config)) {
                tracing::info!(model, "Skipping download outside the available hardware budget");
                continue;
            }
            match provision(registry.clone(), config.resources.max_disk_bytes, model).await {
                Ok(true) => {
                    config.inference.allowed_models = vec![model.into()];
                    let loaded = inference_runtime::bootstrap_installed_backends(
                        &registry, &runtime, &config,
                    )
                    .await;
                    tracing::info!(model, loaded, "Startup model provisioning finished");
                }
                Ok(false) => {}
                Err(error) => tracing::error!(model, %error, "Startup model provisioning failed"),
            }
        }
    });
}

async fn provision(registry: Arc<ModelRegistry>, quota: u64, model: &str) -> Result<bool> {
    if registry.get_installed(model)?.is_some() {
        return Ok(false);
    }
    let mut manifest = default_catalog()
        .into_iter()
        .find(|m| m.model_id == model)
        .context("Missing startup model manifest")?;
    if model == "gemma-4-e4b-it-qat" {
        manifest.files.retain(|asset| asset.required);
        manifest.capabilities.supports_multimodal = false;
    }
    let bytes: u64 = manifest.files.iter().map(|f| f.size_bytes).sum();
    let mut used = 0u64;
    for known in registry.list_manifests()? {
        if let Some(record) = registry.get_installed(&known.model_id)? {
            used = used.saturating_add(record.total_bytes);
        }
    }
    ensure!(
        used.saturating_add(bytes) <= quota,
        "Startup model exceeds configured disk budget"
    );
    let stage = tempfile::Builder::new()
        .prefix(".download-")
        .tempdir_in(registry.models_root())?;
    ensure!(
        fs2::available_space(stage.path())? > bytes,
        "Insufficient disk space for startup model"
    );
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(900))
        .build()?;
    for asset in &manifest.files {
        let path = stage.path().join(&asset.relative_path);
        tokio::fs::create_dir_all(path.parent().context("Invalid asset path")?).await?;
        let mut file = tokio::fs::File::create(path).await?;
        let mut response = client
            .get(&asset.download_url)
            .send()
            .await?
            .error_for_status()?;
        let mut written = 0u64;
        while let Some(chunk) = response.chunk().await? {
            written += chunk.len() as u64;
            ensure!(
                written <= asset.size_bytes,
                "Oversized asset {}",
                asset.relative_path
            );
            file.write_all(&chunk).await?;
        }
        file.flush().await?;
        ensure!(
            written == asset.size_bytes,
            "Incomplete asset {}",
            asset.relative_path
        );
    }
    let installer = registry.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        installer.install_from_staged_dir(&manifest, stage.path())?;
        Ok(())
    })
    .await??;
    Ok(true)
}
