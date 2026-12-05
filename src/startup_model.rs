use crate::{
    config::{Config, NodeRole},
    inference_runtime,
    model_registry::{default_catalog, ModelRegistry},
};
use anyhow::{ensure, Context, Result};
use std::{sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;

const MODEL: &str = "supertonic-3";

pub fn start(
    registry: Arc<ModelRegistry>,
    runtime: Arc<inference_runtime::InferenceRuntimeManager>,
    mut config: Config,
) {
    if !cfg!(feature = "inference-onnx")
        || !matches!(config.node.role, NodeRole::Hybrid | NodeRole::Inference)
        || !config.inference.enabled
        || !config.inference.tts.enabled
        || !config.inference.tts.supertonic_enabled
        || config.security.require_signed_models
        || !config.inference.trusted_publishers.is_empty()
        || (!config.inference.allowed_models.is_empty()
            && !config.inference.allowed_models.iter().any(|id| id == MODEL))
        || std::env::var("CYBERFLY_AUTO_MODEL").as_deref() == Ok("off")
    {
        return;
    }
    config.inference.allowed_models = vec![MODEL.into()];
    tokio::spawn(async move {
        match provision(registry.clone(), config.resources.max_disk_bytes).await {
            Ok(true) => {
                let loaded =
                    inference_runtime::bootstrap_installed_backends(&registry, &runtime, &config)
                        .await;
                tracing::info!(model = MODEL, loaded, "Startup model provisioning finished");
            }
            Ok(false) => {}
            Err(error) => {
                tracing::error!(model = MODEL, %error, "Startup model provisioning failed")
            }
        }
    });
}

async fn provision(registry: Arc<ModelRegistry>, quota: u64) -> Result<bool> {
    if registry.get_installed(MODEL)?.is_some() {
        return Ok(false);
    }
    let manifest = default_catalog()
        .into_iter()
        .find(|m| m.model_id == MODEL)
        .context("Missing startup model manifest")?;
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
