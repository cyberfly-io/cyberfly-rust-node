// Example: Using BatchWriter for high-throughput parallel writes with bounded concurrency.

use anyhow::Result;
use cyberfly_rust_node::{BatchWriter, RedisStorage, StoreType, StoredValue};
use std::sync::Arc;
use tokio::time::{Duration, Instant};

async fn create_temp_storage() -> Result<(tempfile::TempDir, RedisStorage)> {
    let dir = tempfile::tempdir()?;
    let blobs_dir = dir.path().join("blobs");
    let sled_dir = dir.path().join("sled");
    std::fs::create_dir_all(&blobs_dir)?;
    let store = iroh_blobs::store::fs::FsStore::load(&blobs_dir).await?;
    let storage = RedisStorage::new(store, Some(sled_dir)).await?;
    Ok((dir, storage))
}

#[tokio::main]
async fn main() -> Result<()> {
    let (_tmp, storage) = create_temp_storage().await?;
    let batch_writer = Arc::new(storage.batch_writer(Some(10)));

    single_write_example(&batch_writer).await?;
    batch_write_example(&batch_writer).await?;
    streaming_write_example(Arc::clone(&batch_writer)).await?;
    stats_example(&batch_writer).await?;
    performance_comparison(&storage).await?;
    iot_streaming_example(&storage).await?;

    Ok(())
}

/// Example 1: Write a single item with concurrency control.
async fn single_write_example(batch_writer: &BatchWriter) -> Result<()> {
    println!("=== Example 1: Single Write ===");
    let key = "sensor:temperature:001".to_string();
    let value = StoredValue::from_json(serde_json::json!({
        "value": 23.5,
        "timestamp": 1698504000,
        "unit": "celsius"
    }));
    batch_writer.write_one(key, value, StoreType::Json).await?;
    println!("Single write completed");
    Ok(())
}

/// Example 2: Batch write multiple items in parallel.
async fn batch_write_example(batch_writer: &BatchWriter) -> Result<()> {
    println!("=== Example 2: Batch Write ===");
    let items: Vec<_> = (0..100)
        .map(|i| {
            let key = format!("sensor:temp:{:03}", i);
            let value = StoredValue::from_json(serde_json::json!({
                "sensor_id": i,
                "temperature": 20.0 + (i as f64 * 0.1),
                "timestamp": 1698504000 + i,
            }));
            (key, value, StoreType::Json)
        })
        .collect();

    let results = batch_writer.write_batch(items).await;
    let success_count = results.iter().filter(|r| r.is_ok()).count();
    let error_count = results.iter().filter(|r| r.is_err()).count();
    println!(
        "Batch write completed: {} success, {} errors",
        success_count, error_count
    );
    Ok(())
}

/// Example 3: High-throughput concurrent streaming writes.
async fn streaming_write_example(batch_writer: Arc<BatchWriter>) -> Result<()> {
    println!("=== Example 3: Streaming Write ===");
    let start = Instant::now();
    let mut handles = Vec::with_capacity(200);

    for i in 0..200 {
        let writer = Arc::clone(&batch_writer);
        let key = format!("stream:data:{:04}", i);
        handles.push(tokio::spawn(async move {
            let value = StoredValue::from_json(serde_json::json!({ "seq": i }));
            writer.write_one(key, value, StoreType::Json).await
        }));
    }

    for handle in handles {
        handle.await??;
    }

    let elapsed = start.elapsed();
    let throughput = 200.0 / elapsed.as_secs_f64().max(1e-6);
    println!(
        "Streaming write completed: {:?} ({:.2} writes/sec)",
        elapsed, throughput
    );
    Ok(())
}

/// Example 4: Monitor batch writer statistics.
async fn stats_example(batch_writer: &BatchWriter) -> Result<()> {
    println!("=== Example 4: Batch Writer Stats ===");
    let stats = batch_writer.stats();
    println!(
        "Max concurrent: {}, available permits: {}",
        stats.max_concurrent, stats.available_permits
    );
    Ok(())
}

/// Sequential vs batched comparison.
async fn performance_comparison(storage: &RedisStorage) -> Result<()> {
    println!("=== Performance Comparison ===");
    let items_count = 100usize;

    let start = Instant::now();
    for i in 0..items_count {
        let key = format!("seq:{}", i);
        storage
            .set_json(&key, "$", &serde_json::json!({ "value": i }).to_string())
            .await?;
    }
    let sequential_time = start.elapsed();

    let batch_writer = storage.batch_writer(Some(10));
    let start = Instant::now();
    let batch: Vec<_> = (0..items_count)
        .map(|i| {
            let key = format!("batch:{}", i);
            let value = StoredValue::from_json(serde_json::json!({ "value": i }));
            (key, value, StoreType::Json)
        })
        .collect();
    batch_writer.write_batch(batch).await;
    let batch_time = start.elapsed();

    println!(
        "Sequential: {:?} | Batch: {:?}",
        sequential_time, batch_time
    );
    Ok(())
}

/// Simulated IoT batch ingestion.
async fn iot_streaming_example(storage: &RedisStorage) -> Result<()> {
    println!("=== IoT Sensor Streaming ===");
    let batch_writer = storage.batch_writer(Some(20));
    let mut total_writes = 0usize;

    for second in 0..5 {
        let batch: Vec<_> = (0..10)
            .map(|sensor_id| {
                let key = format!("iot:sensor:{}:ts:{}", sensor_id, second);
                let value = StoredValue::from_json(serde_json::json!({
                    "sensor_id": sensor_id,
                    "timestamp": 1698504000 + second,
                    "temperature": 20.0 + (sensor_id as f64 * 0.5),
                    "humidity": 50.0 + (second as f64 * 0.1),
                }));
                (key, value, StoreType::Json)
            })
            .collect();
        let results = batch_writer.write_batch(batch).await;
        total_writes += results.iter().filter(|r| r.is_ok()).count();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    println!("IoT streaming completed: {} total writes", total_writes);
    Ok(())
}
