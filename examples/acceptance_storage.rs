use anyhow::{ensure, Context, Result};
use cyberfly_rust_node::{CrdtStore, RedisStorage};
use ed25519_dalek::{Signer, Verifier};
use std::path::PathBuf;

/// Offline release compatibility exercise. Refuse existing non-fixture directories.
#[tokio::main]
async fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let dir = PathBuf::from(args.next().context("fixture directory")?);
    let mode = args.next().context("seed, upgrade or verify")?;
    let marker = dir.join("cyberfly-acceptance-fixture");
    if mode == "seed" {
        std::fs::create_dir(&dir)?;
        std::fs::write(&marker, b"isolated-v1")?;
        std::fs::write(
            dir.join("secret_key"),
            iroh::SecretKey::generate().to_bytes(),
        )?;
    }
    ensure!(std::fs::read(&marker)? == b"isolated-v1");
    let secret: [u8; 32] = std::fs::read(dir.join("secret_key"))?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid identity"))?;
    let signing = ed25519_dalek::SigningKey::from_bytes(&secret);
    let identity = hex::encode(signing.verifying_key().as_bytes());
    let store = iroh_blobs::store::fs::FsStore::load(&dir).await?;
    let data = RedisStorage::new(store.clone(), Some(dir.join("sled_db"))).await?;
    if mode == "seed" {
        let mut crdt = CrdtStore::new();
        crdt.set("city", serde_json::json!("Chennai"))?;
        let bytes = crdt.to_bytes();
        let sig = signing.sign(&bytes);
        data.set_string("fixture:identity", &identity).await?;
        data.set_string("fixture:signature", &hex::encode(sig.to_bytes()))
            .await?;
        data.set_string_with_metadata(
            "fixture:crdt",
            &hex::encode(bytes),
            Some(cyberfly_rust_node::SignatureMetadata {
                public_key: identity.clone(),
                signature: hex::encode(sig.to_bytes()),
                timestamp: 1,
            }),
        )
        .await?;
        data.set_json("fixture:json", "$", r#"{"city":"Chennai"}"#)
            .await?;
        data.xadd("fixture:stream", "1-0", &[("name".into(), "mithi".into())])
            .await?;
        data.add_sorted_set("fixture:rank", 1.0, "model").await?;
        data.ts_add("fixture:time", 1, 42.0).await?;
    }
    ensure!(data.get_string("fixture:identity").await?.as_deref() == Some(identity.as_str()));
    let bytes = hex::decode(
        data.get_string("fixture:crdt")
            .await?
            .context("missing CRDT")?,
    )?;
    let sig = hex::decode(
        data.get_string("fixture:signature")
            .await?
            .context("missing signature")?,
    )?;
    signing
        .verifying_key()
        .verify(&bytes, &ed25519_dalek::Signature::from_slice(&sig)?)?;
    let mut replica = CrdtStore::new();
    replica.merge(&bytes)?;
    ensure!(replica.get("city")? == Some(serde_json::json!("Chennai")));
    ensure!(
        serde_json::from_str::<serde_json::Value>(
            &data
                .get_json("fixture:json", None)
                .await?
                .context("missing JSON")?
        )?["city"]
            == "Chennai"
    );
    ensure!(data.xrange("fixture:stream", "-", "+", None).await?.len() == 1);
    ensure!(data.get_sorted_set("fixture:rank", 0, 0).await? == ["model"]);
    ensure!(data.ts_range("fixture:time", 0, 2).await? == [(1, 42.0)]);
    if mode == "upgrade" {
        data.set_string("fixture:post-upgrade", "retained").await?;
    }
    if mode != "seed" {
        ensure!(data.get_string("fixture:post-upgrade").await?.as_deref() == Some("retained"));
    }
    drop(data);
    store.shutdown().await?;
    println!("Verified fixture identity {identity}, signed CRDT merge, JSON, stream, sorted set and time series");
    Ok(())
}
