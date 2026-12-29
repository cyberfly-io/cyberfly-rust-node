mod api_v1;
mod compute;
mod config;
mod crawl_worker;
mod startup_model;
mod crdt;
mod crypto;
mod distributed_scheduler;
mod error;
mod filters;
mod gossip_discovery; // Improved gossip-based peer discovery
mod graphql;
mod hardware;
mod inference; // AI inference execution
mod inference_runtime;
mod ipfs;
mod iroh_network; // Iroh-based networking
mod kadena; // Kadena blockchain integration
mod metering;
mod metrics; // Performance metrics
mod model_registry;
mod mqtt_bridge;
mod network_resilience; // Circuit breaker, reputation, bandwidth throttling
mod node_region; // Node region detection
mod peer_registry; // Centralized peer lifecycle management
mod retry; // Enhanced retry and circuit breaker mechanisms
mod security;
mod storage;
mod sync; // Data synchronization with CRDT

// Use jemalloc on Linux for better multi-threaded allocation performance
#[cfg(all(target_os = "linux", feature = "jemalloc"))]
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

use anyhow::Result;
use axum::{routing::get, Router};
// iroh 1.x moved mDNS and mainline/pkarr DHT address lookup into standalone crates.
use iroh_mainline_address_lookup::DhtAddressLookup;
use iroh_mdns_address_lookup::MdnsAddressLookup;
use iroh::endpoint::presets;
// Arc used in places during runtime; prefix to avoid unused import warning in some builds
#[allow(unused_imports)]
use std::sync::Arc;
use std::time::Instant;

/// Start the Iroh Relay Server
async fn start_relay_server(_endpoint: iroh::Endpoint, bind_addr: String) -> Result<()> {
    tracing::info!("🔧 Initializing relay server on {}", bind_addr);

    // Parse the bind address
    let addr: std::net::SocketAddr = bind_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("Invalid relay bind address: {}", e))?;

    // Create a simple HTTP server for relay handshake
    let app = Router::new()
        .route("/relay", get(relay_handler))
        .route("/health", get(health_handler))
        .route("/metrics", get(metrics_handler));

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!("🌐 Relay HTTP server listening on {}", addr);

    axum::serve(listener, app)
        .await
        .map_err(|e| anyhow::anyhow!("Relay server error: {}", e))
}

/// Relay handler endpoint
async fn relay_handler() -> &'static str {
    "Iroh Relay Server - Active"
}

/// Health check endpoint
async fn health_handler() -> &'static str {
    "OK"
}

/// Prometheus metrics endpoint
async fn metrics_handler() -> String {
    metrics::export_metrics()
}

#[tokio::main]
async fn main() -> Result<()> {
    // Support isolated subprocess inference worker mode cleanly before initializing network/ports
    if std::env::args().any(|a| a == "--inference-worker") {
        let rt = std::sync::Arc::new(inference_runtime::InferenceRuntimeManager::new());
        if let Ok(cfg) = config::Config::load() {
            let worker_data_dir = std::path::PathBuf::from(&cfg.node.data_dir);
            if let Ok(sled_db) = sled::open(worker_data_dir.join("runtime_worker_sled")) {
                if let Ok(reg) = model_registry::ModelRegistry::open_with_policy(
                    sled_db,
                    worker_data_dir.join("models"),
                    cfg.resources.max_disk_bytes,
                    cfg.inference.trusted_publishers.clone(),
                    cfg.security.require_signed_models || !cfg.inference.trusted_publishers.is_empty(),
                ) {
                    let _ = inference_runtime::bootstrap_installed_backends(&reg, &rt, &cfg).await;
                }
            }
        }
        return inference_runtime::worker::run_stdio_worker_loop(move |req| {
            let rt = std::sync::Arc::clone(&rt);
            Box::pin(async move {
                match req {
                    inference_runtime::worker::WorkerIpcRequest::Execute {
                        request_id,
                        model_id,
                        input,
                    } => {
                        let r = inference_runtime::RuntimeRequest {
                            request_id: request_id.clone(),
                            model_id,
                            input,
                            cancel: inference_runtime::CancellationHandle::new(),
                        };
                        match rt.execute(r).await {
                            Ok(resp) => inference_runtime::worker::WorkerIpcResponse::Result {
                                request_id: resp.request_id,
                                output: resp.output,
                                accounting: resp.accounting,
                            },
                            Err(e) => inference_runtime::worker::WorkerIpcResponse::Error {
                                request_id: Some(request_id),
                                message: e.to_string(),
                            },
                        }
                    }
                    inference_runtime::worker::WorkerIpcRequest::Cancel { request_id } => {
                        let _ = rt.cancel(&request_id).await;
                        inference_runtime::worker::WorkerIpcResponse::Error {
                            request_id: Some(request_id),
                            message: "cancelled".to_string(),
                        }
                    }
                    inference_runtime::worker::WorkerIpcRequest::Ping
                    | inference_runtime::worker::WorkerIpcRequest::Shutdown => {
                        unreachable!("handled by run_stdio_worker_loop")
                    }
                }
            })
        })
        .await
        .map_err(|e| anyhow::anyhow!("Inference worker failed: {}", e));
    }

    // Initialize logging with filters
    // Filter out noisy Iroh warnings that don't indicate real problems:
    // - AEAD errors: crypto mismatch with incompatible peers (normal in heterogeneous network)
    // - Protocol errors: when incompatible clients try to connect
    // - IPv6 unreachable: when peers advertise IPv6 but we're IPv4-only
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("info")
                    // Reduce Iroh protocol connection noise
                    .add_directive("iroh::protocol=error".parse().unwrap())
                    // Filter AEAD errors (incompatible peers, not actionable)
                    .add_directive("iroh::magicsock=error".parse().unwrap())
                    // Filter UDP sendmsg errors (IPv6 unreachable, network issues)
                    .add_directive("iroh_quinn_udp=error".parse().unwrap())
                    // Disable verbose ONNX Runtime logs
                    .add_directive("ort::logging=error".parse().unwrap())
            }),
        )
        .init();

    #[cfg(all(target_os = "linux", feature = "jemalloc"))]
    tracing::info!("Using jemalloc allocator for improved performance");

    tracing::info!("Starting decentralized database node...");

    // Fetch and set node region on startup (same as JS implementation)
    node_region::fetch_and_set_node_region().await;

    // Initialize metrics
    metrics::init_metrics();
    tracing::info!("Metrics system initialized");

    // Initialize ResourceManager and AppState (single source of truth)
    let resource_manager = std::sync::Arc::new(cyberfly_rust_node::resource_manager::ResourceManager::new(
        cyberfly_rust_node::resource_manager::ResourceLimits::default(),
    ));
    tracing::info!("ResourceManager initialized with defaults");

    let app_state = std::sync::Arc::new(cyberfly_rust_node::state_manager::AppState::new());
    tracing::info!("AppState (single source of truth) initialized");

    // Load configuration
    let config = config::Config::load()?;

    // Initialize single shared Iroh node</parameter>
    // Initialize single shared Iroh node
    tracing::info!("Initializing shared Iroh node...");
    let data_dir = std::path::PathBuf::from(&config.node.data_dir);
    tokio::fs::create_dir_all(&data_dir).await?;

    // Load or generate secret key for persistent identity
    // If Kadena config is available, derive from Kadena private key, otherwise use file-based key
    let secret_key = if let Some(ref kadena_config) = config.kadena_config {
        tracing::info!("Using Kadena private key to generate Iroh node identity");
        // Decode the Kadena secret key (hex string)
        let kadena_secret_bytes = hex::decode(&kadena_config.secret_key)
            .map_err(|e| anyhow::anyhow!("Failed to decode Kadena secret key: {}", e))?;
        
        if kadena_secret_bytes.len() != 32 {
            return Err(anyhow::anyhow!(
                "Invalid Kadena secret key length: expected 32 bytes, got {}",
                kadena_secret_bytes.len()
            ));
        }
        
        // Create Iroh SecretKey from the same 32 bytes
        iroh::SecretKey::try_from(&kadena_secret_bytes[..])?
    } else {
        let key_path = data_dir.join("secret_key");
        if key_path.exists() {
            let key_bytes = tokio::fs::read(&key_path).await?;
            iroh::SecretKey::try_from(&key_bytes[0..32])?
        } else {
            // iroh 0.98: SecretKey::generate() no longer takes an RNG argument.
            let key = iroh::SecretKey::generate();
            tokio::fs::write(&key_path, key.to_bytes()).await?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600));
            }
            tracing::info!("Generated new Iroh secret key (mode 0600 on Unix)");
            key
        }
    };

    let bind_addr = std::env::var("IROH_BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:31001".to_owned())
        .parse::<std::net::SocketAddrV4>()?;
    let dht_discovery = DhtAddressLookup::builder();
    let mdns = MdnsAddressLookup::builder();

    // Clone secret key for later use in inference worker (before it's consumed by endpoint builder)
    let secret_key_clone = secret_key.clone();

    // iroh 0.98: Endpoint::builder now takes a preset; presets::N0 keeps n0's default relays
    // and DNS address-lookup. `discovery(...)` was renamed to `address_lookup(...)`.
    let endpoint = iroh::Endpoint::builder(presets::N0)
        .secret_key(secret_key)
        .address_lookup(dht_discovery)
        .address_lookup(mdns)
        .relay_mode(iroh::RelayMode::Default) // Use n0's default relay servers for NAT traversal
        .bind_addr(std::net::SocketAddr::V4(bind_addr))?
        .bind()
        .await?;

    // Log the actual bound addresses for bootstrap configuration
    let local_endpoints = endpoint.bound_sockets();
    for addr in local_endpoints {
        tracing::info!("🔌 Iroh QUIC endpoint listening on: {}", addr);
    }

    let node_id = endpoint.id();
    tracing::info!("═══════════════════════════════════════════════════════");
    tracing::info!("🆔 Iroh Node ID: {}", node_id);
    tracing::info!("🆔 Iroh Public Key: {}", hex::encode(node_id.as_bytes()));
    tracing::info!("═══════════════════════════════════════════════════════");
    tracing::info!("🔄 Relay mode enabled - using n0 default relay servers for NAT traversal");
    tracing::info!("🔍 Peer discovery: DHT + mDNS + relay fallback for peers behind NAT");

    // Start Iroh relay server if enabled
    let relay_url_with_public_ip = if config.relay_config.enabled {
        tracing::info!("🚀 Starting Iroh Relay Server...");
        tracing::info!(
            "   HTTP Bind Address: {}",
            config.relay_config.http_bind_addr
        );
        tracing::info!("   STUN Port: {}", config.relay_config.stun_port);

        let relay_endpoint = endpoint.clone();
        let relay_bind_addr = config.relay_config.http_bind_addr.clone();

        tokio::spawn(async move {
            // Start the relay server
            if let Err(e) = start_relay_server(relay_endpoint, relay_bind_addr).await {
                tracing::error!("❌ Relay server error: {}", e);
            }
        });

        // Get public IP for relay URL
        let relay_public_ip = match kadena::get_public_ip().await {
            Ok(ip) => ip,
            Err(e) => {
                tracing::warn!("Failed to get public IP for relay: {}, using config.api_host", e);
                config.api_host.clone()
            }
        };

        let relay_url = format!("iroh-relay://{}:{}", relay_public_ip, config.relay_config.stun_port);

        tracing::info!("✅ Relay server started successfully");
        tracing::info!("📡 Other nodes can connect to this relay at: {}", relay_url);
        
        Some(relay_url)
    } else {
        tracing::info!("⚠️ Relay server disabled");
        None
    };

    // Create blob storage
    tracing::info!("🔧 Loading blob store from {:?}...", data_dir);
    let store = iroh_blobs::store::fs::FsStore::load(&data_dir).await?;
    tracing::info!("✅ Blob store loaded from {:?}", data_dir);

    // Create blobs protocol handler
    let blobs = iroh_blobs::BlobsProtocol::new(&store, None);

    // Create gossip protocol
    let gossip = iroh_gossip::Gossip::builder().spawn(endpoint.clone());
    tracing::info!("Gossip protocol initialized");

    // Initialize hardware discovery, runtime manager, signed model registry, scheduler, compute VM & metering
    let hw_profile = hardware::HardwareProfile::discover(&data_dir);
    let runtime_sled_path = data_dir.join("runtime_state_sled");
    let runtime_sled = sled::open(&runtime_sled_path)?;
    let strict_prod = matches!(
        std::env::var("CYBERFLY_ENV").as_deref(),
        Ok("production") | Ok("prod")
    ) || matches!(std::env::var("CYBERFLY_STRICT_SECURITY").as_deref(), Ok("1") | Ok("true"));
    if strict_prod {
        config
            .security
            .validate_production()
            .map_err(|e| anyhow::anyhow!("Strict production security check failed: {}", e))?;
    } else if !config.security.require_auth {
        tracing::warn!(
            api_host = %config.api_host,
            "SECURITY WARNING: starting with security.require_auth=false; set [security].require_auth=true before public deployment"
        );
    }

    let model_registry = std::sync::Arc::new(model_registry::ModelRegistry::open_with_policy(
        runtime_sled.clone(),
        data_dir.join("models"),
        config.resources.max_disk_bytes,
        config.inference.trusted_publishers.clone(),
        config.security.require_signed_models || !config.inference.trusted_publishers.is_empty(),
    )?);
    let runtime_manager = std::sync::Arc::new(inference_runtime::InferenceRuntimeManager::new());
    {
        let registry = model_registry.clone();
        let runtime = runtime_manager.clone();
        let settings = config.clone();
        tokio::spawn(async move {
            let loaded = inference_runtime::bootstrap_installed_backends(&registry, &runtime, &settings).await;
            tracing::info!(loaded, "Initialized installed inference backends");
            startup_model::start(registry, runtime, settings);
        });
    }

    let ram_budget = if config.resources.max_ram_bytes > 0 {
        config.resources.max_ram_bytes
    } else {
        hw_profile
            .available_ram_bytes
            .saturating_sub(config.resources.reserved_system_ram_bytes)
    };
    let admission_controller = std::sync::Arc::new(
        distributed_scheduler::LeaseAdmissionController::new(
            ram_budget,
            config.resources.max_concurrent_inference as u32,
            config.resources.max_concurrent_vms as u32,
        ),
    );
    let dist_scheduler = std::sync::Arc::new(
        distributed_scheduler::DistributedScheduler::with_state_db(runtime_sled.clone()),
    );

    let compute_vm = std::sync::Arc::new(
        compute::ComputeVmManager::new(
            &config.compute.runtime_dir,
            &config.compute.firecracker_bin,
            &config.compute.jailer_bin,
            config.compute.use_jailer,
            config.compute.max_vms,
            config.compute.max_vcpu_per_vm,
            config.compute.max_ram_mb_per_vm,
        )?
        .with_max_lease_secs(config.compute.max_lease_secs),
    );
    for img_cfg in &config.compute.approved_images {
        let kind = match img_cfg.kind.to_ascii_lowercase().as_str() {
            "kernel" => compute::VmImageKind::Kernel,
            "rootfs" => compute::VmImageKind::Rootfs,
            other => {
                tracing::warn!(image_id = %img_cfg.id, kind = %other, "Skipping VM image with unknown kind");
                continue;
            }
        };
        let img = compute::ApprovedVmImage {
            image_id: img_cfg.id.clone(),
            kind,
            sha256_hex: img_cfg.sha256.clone(),
            size_bytes: 0,
            local_path: std::path::PathBuf::from(&img_cfg.path),
        };
        if let Err(e) = compute_vm.register_approved_image(img) {
            tracing::warn!(image_id = %img_cfg.id, error = %e, "Failed registering approved VM image");
        }
    }
    let metering_ledger = std::sync::Arc::new(metering::MeteringLedger::open(
        runtime_sled,
        &config.metering.currency_unit,
    ));

    let signing_key_early = std::sync::Arc::new(ed25519_dalek::SigningKey::from_bytes(
        &secret_key_clone.to_bytes(),
    ));

    let advertised_models = model_registry
        .list_manifests()
        .unwrap_or_default()
        .into_iter()
        .map(|m| distributed_scheduler::AdvertisedModelInfo {
            model_id: m.model_id,
            revision: m.revision,
            family: m.capabilities.family,
            backend: m.capabilities.backend,
            quantization: m.quantization,
            max_context_tokens: m.capabilities.max_context_tokens,
            embedding_dimensions: m.capabilities.embedding_dimensions,
            languages: m.capabilities.languages,
            supports_streaming: m.capabilities.supports_streaming,
            supports_multimodal: m.capabilities.supports_multimodal,
            min_ram_bytes: m.hardware.min_ram_bytes,
            min_vram_bytes: m.hardware.min_vram_bytes,
        })
        .collect();

    let local_compute_ad = std::sync::Arc::new(tokio::sync::RwLock::new(Some(
        distributed_scheduler::NodeAdvertisement {
            node_id: node_id.to_string(),
            region: node_region::get_node_region(),
            platform: distributed_scheduler::ComputeNodePlatform::DesktopServer,
            timestamp_ms: chrono::Utc::now().timestamp_millis().max(0) as u64,
            ttl_ms: 45_000,
            sequence_no: 1,
            cpu_cores: hw_profile.cpu.logical_cores,
            free_ram_bytes: admission_controller.free_ram_bytes(),
            free_vram_bytes: hw_profile.free_vram_bytes(),
            gpu_backends: hw_profile.gpus.iter().map(|g| g.backend).collect(),
            free_inference_slots: admission_controller.free_inference_slots(),
            queue_depth: 0,
            kvm_available: hw_profile.virtualization.kvm_available,
            free_vm_slots: admission_controller.free_vm_slots(),
            models: advertised_models,
            pricing: distributed_scheduler::NodePricingSchedule {
                price_per_1k_tokens: config.metering.price_per_1k_tokens,
                price_per_ocr_page: config.metering.price_per_ocr_page,
                price_per_tts_1k_chars: config.metering.price_per_tts_1k_chars,
                price_per_vcpu_hour: config.metering.price_per_vcpu_hour,
            },
        },
    )));

    let compute_rpc_handler = distributed_scheduler::ComputeProtocolHandler::new(
        runtime_manager.clone(),
        admission_controller.clone(),
        local_compute_ad.clone(),
    )
    .with_security(
        if config.compute.enabled {
            Some(compute_vm.clone())
        } else {
            None
        },
        Some(signing_key_early),
        config.security.require_signed_p2p,
        config.security.p2p_allowed_peers.clone(),
    );

    // Build protocol router with blobs, gossip, AND `/cyberfly/compute/1` protocols
    let router = iroh::protocol::Router::builder(endpoint.clone())
        .accept(iroh_blobs::ALPN, blobs.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .accept(distributed_scheduler::CYBERFLY_COMPUTE_ALPN, compute_rpc_handler)
        .spawn();

    tracing::info!("Iroh router spawned with shared components");

    // Initialize BlobStorage (Redis-like API on top of blob storage)
    tracing::info!("🔧 Initializing BlobStorage with Sled DB...");
    let sled_db_path = data_dir.join("sled_db");
    let storage = storage::BlobStorage::new(store.clone(), Some(sled_db_path)).await?;
    tracing::info!("✅ BlobStorage initialized (Redis-like API on blob store)");

    // Initialize IpfsStorage using shared Iroh components
    let ipfs = ipfs::IpfsStorage::from_components(router.clone(), blobs.clone(), store.clone());
    tracing::info!("IPFS storage initialized with shared Iroh node");

    // Initialize SyncManager with blob store for persistent operations
    let sync_manager =
        sync::SyncManager::with_store(storage.clone(), node_id, store.clone());
    tracing::info!("SyncManager initialized with persistent blob storage");

    // Attempt to load previous sync index hashes from disk (if present)
    let index_hash_path = data_dir.join("sync_index_hashes.json");
    if index_hash_path.exists() {
        match tokio::fs::read_to_string(&index_hash_path).await {
            Ok(s) => {
                if let Ok(json) = serde_json::from_str::<serde_json::Value>(&s) {
                    // Load storage index if present
                    if let Some(storage_hash) = json.get("storage_index_hash").and_then(|v| v.as_str()) {
                        if let Ok(hash) = storage_hash.parse() {
                            match storage.load_index_from_hash(hash).await {
                                Ok(_) => tracing::info!("Loaded storage index from {}", storage_hash),
                                Err(e) => tracing::warn!("Failed to load storage index {}: {}", storage_hash, e),
                            }
                        }
                    }
                    if let Some(ops_hash) = json.get("ops_index_hash").and_then(|v| v.as_str()) {
                        if let Ok(hash) = ops_hash.parse() {
                            match sync_manager.load_from_storage(hash).await {
                                Ok(count) => tracing::info!("Loaded {} operations from ops index {}", count, ops_hash),
                                Err(e) => tracing::warn!("Failed to load ops index {}: {}", ops_hash, e),
                            }
                        }
                    }

                    if let Some(applied_hash) = json.get("applied_index_hash").and_then(|v| v.as_str()) {
                        if let Ok(hash) = applied_hash.parse() {
                            match sync_manager.load_applied_index(hash).await {
                                Ok(_) => tracing::info!("Loaded applied index from {}", applied_hash),
                                Err(e) => tracing::warn!("Failed to load applied index {}: {}", applied_hash, e),
                            }
                        }
                    }
                }
            }
            Err(e) => tracing::warn!("Failed to read sync index hash file: {}", e),
        }
    }

    // Background task: persist sync indexes periodically to blob storage
    let sync_mgr_clone = sync_manager.clone();
    let index_hash_path_clone = index_hash_path.clone();
    // Clone the BlobStorage for use inside the background task so we don't move the
    // original `storage` which is still needed later when constructing other components.
    let _storage_for_saver = storage.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            match sync_mgr_clone.save_indexes_to_storage().await {
                Ok((ops_hash, applied_hash)) => {
                    tracing::info!("Saved sync indexes (ops: {}, applied: {})", ops_hash, applied_hash);

                    let mut json_obj = serde_json::Map::new();
                    json_obj.insert("ops_index_hash".to_string(), serde_json::Value::String(ops_hash.to_string()));
                    json_obj.insert("applied_index_hash".to_string(), serde_json::Value::String(applied_hash.to_string()));

                    // Atomic write: write to tmp file then rename
                    let tmp_path = index_hash_path_clone.with_extension("tmp");
                    if let Err(e) = tokio::fs::write(&tmp_path, serde_json::to_string(&serde_json::Value::Object(json_obj)).unwrap()).await {
                        tracing::warn!("Failed to write temp sync index hash file: {}", e);
                    } else if let Err(e) = tokio::fs::rename(&tmp_path, &index_hash_path_clone).await {
                        tracing::warn!("Failed to rename temp sync index hash file: {}", e);
                    }
                }
                Err(e) => tracing::warn!("Failed to save sync indexes: {}", e),
            }
        }
    });

    // Initialize IrohNetwork using shared Iroh components (single instance)
    let mut network = iroh_network::IrohNetwork::from_components(
        endpoint.clone(),
        router,
        gossip,
        blobs,
        store,
        config.iroh_config.bootstrap_peers.clone(),
    );
    let peer_id = network.peer_id();
    tracing::info!("Iroh network initialized with shared Node ID: {}", peer_id);

    // Initialize network resilience (circuit breaker, reputation, bandwidth)
    let resilience = std::sync::Arc::new(network_resilience::NetworkResilience::new(
        network_resilience::CircuitBreakerConfig::default(),
        network_resilience::ReputationConfig::default(),
        network_resilience::BandwidthConfig::default(),
    ));
    // Start background tasks (decay, etc.) for resilience
    resilience.clone().start_background_tasks();
    // Attach resilience manager to the network so dialing respects circuit/reputation
    network.attach_resilience(resilience.clone());
    tracing::info!("NetworkResilience attached to Iroh network");

    // Attach SyncManager to the network for inbound event handling
    network.attach_sync_manager(sync_manager.clone());
    tracing::info!("SyncManager attached to Iroh network for sync routing");

    // Initialize InferenceScheduler for AI inference job coordination
    let inference_capabilities = inference::InferenceCapabilities::from_system();
    let inference_scheduler = std::sync::Arc::new(inference::InferenceScheduler::new(
        node_id,
        inference_capabilities.clone(),
    ));
    tracing::info!(
        "🧠 InferenceScheduler initialized (tflite={}, cpu={}, ram={}MB)",
        inference_capabilities.supports_tflite,
        inference_capabilities.cpu_cores,
        inference_capabilities.ram_mb
    );

    // Attach scheduler to network for receiving gossip jobs
    network.attach_inference_scheduler(inference_scheduler.clone());
    // Attach decentralized compute & inference capability directory + local signed beacon
    network.attach_distributed_scheduler(dist_scheduler.clone(), local_compute_ad.clone());
    // Attach Qefro Intel distributed crawl mesh over Iroh Gossip
    let crawl_signing_key = std::sync::Arc::new(ed25519_dalek::SigningKey::from_bytes(
        &secret_key_clone.to_bytes(),
    ));
    let (crawl_mesh, crawl_jobs_rx, crawl_results_rx) =
        crawl_worker::init_crawl_mesh(crawl_signing_key);
    network.attach_crawl_mesh(crawl_mesh, crawl_jobs_rx, crawl_results_rx);
    tracing::info!("InferenceScheduler + Iroh Gossip Crawl Mesh attached to network");

    // Create channel for worker to send results for gossip broadcast
    let (inference_result_tx, mut inference_result_rx) = tokio::sync::mpsc::unbounded_channel::<inference::InferenceResult>();

    // Get the inference jobs sender for broadcasting completed results
    let inference_results_sender = network.inference_results_sender();

    // Spawn inference result broadcaster (listens for worker results, broadcasts via gossip)
    let scheduler_for_broadcaster = inference_scheduler.clone();
    tokio::spawn(async move {
        while let Some(result) = inference_result_rx.recv().await {
            tracing::info!(
                "📤 Broadcasting inference result: job={} latency={}ms success={}",
                result.job_id, result.latency_ms, result.success
            );
            
            // Sign and broadcast result
            // Note: For now just log - full implementation needs SigningKey
            // let signed = SignedInferenceMessage::sign_and_encode(&result, &signing_key);
            // inference_results_sender.lock().await.broadcast(signed).await;
            
            // Update metrics
            if result.success {
                crate::metrics::INFERENCE_JOBS_COMPLETED.inc();
                crate::metrics::INFERENCE_LATENCY_MS.observe(result.latency_ms as f64);
            }
        }
    });

    // Initialize models directory for TFLite models
    let models_dir = data_dir.join("models");
    tokio::fs::create_dir_all(&models_dir).await?;
    tracing::info!("📁 Models directory: {:?}", models_dir);

    // Download default models if not present
    tracing::info!("🔍 Checking for default inference models...");
    let model_results = inference::ensure_models_downloaded(&models_dir).await;
    for (name, success, msg) in &model_results {
        if *success {
            tracing::info!("   ✓ {}: {}", name, msg);
        } else {
            tracing::warn!("   ✗ {}: {}", name, msg);
        }
    }
    let downloaded_count = model_results.iter().filter(|(_, s, _)| *s).count();
    tracing::info!("📦 {} inference models ready", downloaded_count);

    // Preload PaddleOCR dictionary so the worker uses the downloaded file
    // This forces the OnceLock in `inference` to initialize from the
    // freshly-downloaded `paddleocr_dict_en.txt` instead of falling back.
    let dict_len = inference::get_paddleocr_dictionary().len();
    tracing::info!("📥 Preloaded PaddleOCR dictionary ({} chars)", dict_len);

    // Initialize and start inference worker
    // Convert iroh::SecretKey to ed25519_dalek::SigningKey
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&secret_key_clone.to_bytes());
    
    let inference_worker = std::sync::Arc::new(inference::InferenceWorker::new(
        models_dir.clone(),
        node_id, // EndpointId is Copy
        signing_key,
        storage.inner_store(),
    ));

    let worker_scheduler = inference_scheduler.clone();
    let worker_tx = inference_result_tx.clone();
    let worker = inference_worker.clone();
    
    // Spawn worker task
    tokio::spawn(async move {
        tracing::info!("🧠 Starting inference worker loop...");
        if let Err(e) = worker.run(worker_scheduler, worker_tx).await {
            tracing::error!("❌ Inference worker failed: {}", e);
        }
    });

    // Initialize Kadena node registry if configured
    if let Some(kadena_config) = config.kadena_config.clone() {
        tracing::info!("Initializing Kadena blockchain integration...");
        let registry = kadena::NodeRegistry::new(kadena_config.clone());
        
        // Generate libp2p peer ID from Kadena private key for backward compatibility
        let kadena_peer_id = match registry.generate_peer_id() {
            Ok(pid) => {
                tracing::info!("═══════════════════════════════════════════════════════");
                tracing::info!("🔑 libp2p PeerId (from Kadena key): {}", pid);
                tracing::info!("═══════════════════════════════════════════════════════");
                pid
            }
            Err(e) => {
                tracing::error!("Failed to generate peer ID from Kadena key: {}", e);
                tracing::info!("Falling back to Iroh peer ID for Kadena registration");
                peer_id.to_string()
            }
        };
        
        // Get public IP address
        let public_ip = match kadena::get_public_ip().await {
            Ok(ip) => {
                tracing::info!("Public IP detected: {}", ip);
                ip
            }
            Err(e) => {
                tracing::warn!("Failed to get public IP: {}, using 0.0.0.0", e);
                "0.0.0.0".to_string()
            }
        };
        
        // Get QUIC port from bound socket
        let local_endpoints = endpoint.bound_sockets();
        let quic_port = local_endpoints
            .first()
            .map(|addr| addr.port())
            .unwrap_or(0);
        
        // Derive public key from the private key
        let public_key = kadena_config.public_key()
            .map_err(|e| anyhow::anyhow!("Failed to derive public key: {}", e))?;
        
        // Format multiaddr as: publickey@ip:quicport
        let node_multiaddr = format!("{}@{}:{}", public_key, public_ip, quic_port);
        
        tracing::info!("═══════════════════════════════════════════════════════");
        tracing::info!("🔐 Kadena Public Key: {}", public_key);
        tracing::info!("🌐 Kadena Multiaddr: {}", node_multiaddr);
        tracing::info!("📍 Public IP: {} | Port: {}", public_ip, quic_port);
        tracing::info!("═══════════════════════════════════════════════════════");
        let registry = Arc::new(tokio::sync::Mutex::new(registry));

        // Ensure node is registered and active
        let multiaddr = node_multiaddr.clone();
        let registry_clone = registry.clone();
        let kadena_peer_id_clone = kadena_peer_id.clone();
        
        tokio::spawn(async move {
            let registry = registry_clone.lock().await;
            if let Err(e) = registry.ensure_registered(&kadena_peer_id_clone, &multiaddr).await {
                tracing::error!("Failed to register node with Kadena: {}", e);
            } else {
                tracing::info!("Node successfully registered with Kadena blockchain (PeerId: {})", kadena_peer_id_clone);
            }
        });

        // Spawn periodic status check and auto-claim task (every 1 minute)
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(60)); // 1 minute
            interval.tick().await; // Skip first immediate tick
            
            loop {
                interval.tick().await;
                let registry = registry.lock().await;
                if let Err(e) = registry.check_and_claim_rewards(&kadena_peer_id).await {
                    tracing::warn!("Kadena status check/claim failed: {}", e);
                } else {
                    tracing::debug!("Kadena status check completed");
                }
            }
        });
    } else {
        tracing::info!("Kadena blockchain integration disabled (no KADENA_ACCOUNT configured)");
    }

    // Initialize MQTT bridge if enabled
    // Create broadcast channel for real-time message subscriptions first
    let (message_broadcast_tx, _message_broadcast_rx) = tokio::sync::broadcast::channel(1000);

    let (mqtt_tx, mqtt_store, mqtt_to_gossip_tx) = if config.mqtt_config.enabled {
        tracing::info!("Initializing MQTT bridge...");

        // Use Iroh node ID as MQTT client ID for consistent identification
        let mqtt_client_id = format!("cyberfly-{}", peer_id);

        let bridge_config = mqtt_bridge::MqttBridgeConfig {
            broker_host: config.mqtt_config.broker_host.clone(),
            broker_port: config.mqtt_config.broker_port,
            client_id: mqtt_client_id.clone(),
            keep_alive: std::time::Duration::from_secs(60),
        };

        tracing::info!("MQTT client ID: {}", mqtt_client_id);

        let (mut mqtt_bridge, gossip_to_mqtt_tx, mqtt_to_gossip_tx, mqtt_eventloop) =
            mqtt_bridge::MqttBridge::new(bridge_config)?;
        let mqtt_to_gossip_rx = mqtt_bridge.get_mqtt_to_gossip_receiver();

        // Connect MQTT bridge to Iroh network
        network.connect_mqtt_bridge(mqtt_to_gossip_rx, gossip_to_mqtt_tx.clone());

        // Create message store for GraphQL queries and wire broadcast for subscriptions
        let mqtt_store = mqtt_bridge::MqttMessageStore::new(1000);

        // Set the message store on the MQTT bridge so it can store incoming messages
        mqtt_bridge.set_message_store(mqtt_store.clone());
        let mqtt_store_clone = mqtt_store.clone();
        let broadcast_clone = message_broadcast_tx.clone();

        // Forward MQTT messages to broadcast channel for subscriptions
        tokio::spawn(async move {
            let mut last_processed_timestamp = chrono::Utc::now().timestamp();
            let mut interval = tokio::time::interval(std::time::Duration::from_millis(200)); // Reduced from 100ms
            
            // Use a bounded VecDeque instead of unbounded HashSet to prevent memory growth
            let mut seen_message_ids: std::collections::VecDeque<String> = 
                std::collections::VecDeque::with_capacity(1000);
            const MAX_SEEN_IDS: usize = 1000;

            loop {
                interval.tick().await;

                // OPTIMIZED: Use new get_messages_since to filter at source
                let new_messages = mqtt_store_clone
                    .get_messages_since(last_processed_timestamp, None, None)
                    .await;

                // Update last processed timestamp
                if let Some(latest_msg) = new_messages.last() {
                    last_processed_timestamp = latest_msg.timestamp;
                }

                // Send new messages to broadcast channel, deduping by message_id
                for msg in new_messages.into_iter() {  // Use into_iter to consume and avoid clones
                    // If message_id exists and we've already sent it, skip
                    if !msg.message_id.is_empty() && seen_message_ids.contains(&msg.message_id) {
                        continue;
                    }

                    let event = graphql::MessageEvent {
                        topic: msg.topic,      // Move instead of clone
                        payload: msg.payload,  // Move instead of clone
                        timestamp: msg.timestamp,
                    };

                    if broadcast_clone.send(event).is_ok() {
                        if !msg.message_id.is_empty() {
                            // Bounded queue: remove oldest if at capacity
                            if seen_message_ids.len() >= MAX_SEEN_IDS {
                                seen_message_ids.pop_front();
                            }
                            seen_message_ids.push_back(msg.message_id);
                        }
                    }
                }
            }
        });

        // Start MQTT bridge event loop
        tokio::spawn(async move {
            if let Err(e) = mqtt_bridge.run(mqtt_eventloop).await {
                tracing::error!("MQTT bridge error: {}", e);
            }
        });

        tracing::info!("MQTT bridge initialized and connected to Iroh network");
        // Pass both directions: gossip_to_mqtt_tx (gossip->mqtt) and mqtt_to_gossip_tx (mqtt->gossip)
        (
            Some(gossip_to_mqtt_tx),
            Some(mqtt_store),
            Some(mqtt_to_gossip_tx),
        )
    } else {
        tracing::info!("MQTT bridge disabled");
        (None, None, None)
    };

    // For GraphQL queries, pass the endpoint directly instead of the network
    // This avoids the mutex deadlock issue with run()
    let endpoint_for_graphql = endpoint.clone();

    // Get cloneable reference to discovered peers map before moving network
    let discovered_peers_map = network.discovered_peers_map();
    
    // Create PeerRegistry for centralized peer management
    let peer_registry = std::sync::Arc::new(peer_registry::PeerRegistry::new(
        peer_id,
        peer_registry::PeerRegistryConfig::default(),
    ));
    tracing::info!("PeerRegistry initialized for centralized peer management");
    
    // Create NetworkResilience for circuit breaker, reputation, and bandwidth throttling
    let network_resilience = std::sync::Arc::new(network_resilience::NetworkResilience::new(
        network_resilience::CircuitBreakerConfig::default(),
        network_resilience::ReputationConfig::default(),
        network_resilience::BandwidthConfig::default(),
    ));
    // Start background tasks (reputation decay)
    network_resilience::NetworkResilience::start_background_tasks(network_resilience.clone());
    tracing::info!("NetworkResilience initialized (circuit breaker, reputation, bandwidth throttling)");
    
    // Start TTL cleanup background task (runs every 60 seconds)
    storage::BlobStorage::start_ttl_cleanup_task(storage.clone(), Some(60));
    tracing::info!("TTL cleanup background task started (interval: 60s)");
    
    // Network will be moved into its own task - no Arc<Mutex<>> needed
    // GraphQL uses the Endpoint directly, not IrohNetwork

    // Create outbound sync channel so other components (GraphQL) can send SyncMessage to network
    let (sync_out_tx, sync_out_rx) = tokio::sync::mpsc::unbounded_channel::<crate::sync::SyncMessage>();

    tracing::info!("🔧 Creating GraphQL server...");
    let graphql_server = match tokio::time::timeout(
        tokio::time::Duration::from_secs(30),
        graphql::create_server_with_security(
            storage.clone(),
            ipfs,
            Some(sync_manager),
            Some(endpoint_for_graphql),
            Some(discovered_peers_map),
            None,
            Some(peer_registry.clone()),
            Some(network_resilience.clone()),
            relay_url_with_public_ip,
            mqtt_tx,
            mqtt_to_gossip_tx,
            mqtt_store,
            Some(message_broadcast_tx.clone()),
            Some(sync_out_tx.clone()),
            Some(inference_scheduler),
            &config.security.cors_allowed_origins,
            config.inference.max_input_bytes,
        )
    ).await {
        Ok(Ok(server)) => {
            tracing::info!("✅ GraphQL server created successfully");
            server
        }
        Ok(Err(e)) => {
            tracing::error!("❌ GraphQL server creation failed: {}", e);
            return Err(e);
        }
        Err(_) => {
            tracing::error!("❌ GraphQL server creation timed out after 30s");
            return Err(anyhow::anyhow!("GraphQL server creation timeout - possible resource exhaustion or deadlock"));
        }
    };
    tracing::info!("GraphQL server initialized with WebSocket subscription support");

    // Start network event loop on a dedicated Tokio runtime thread.
    // This prevents heavy peer churn / gossip processing from starving the HTTP server.
    // Attach sync outbound receiver so GraphQL can submit SyncMessage to be broadcast.
    network.set_sync_outbound_rx(sync_out_rx);

    std::thread::Builder::new()
        .name("iroh-network".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("iroh-net-worker")
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("Failed to build iroh network runtime: {e}");
                    return;
                }
            };

            rt.block_on(async move {
                let mut net = network;
                loop {
                    if let Err(e) = net.run().await {
                        tracing::error!("Network error: {}", e);
                        tokio::time::sleep(tokio::time::Duration::from_secs(1)).await;
                    }
                }
            });
        })
        .map_err(|e| anyhow::anyhow!("Failed to spawn iroh network thread: {e}"))?;

    // Scheduler-lag watchdog for the API runtime.
    // If the runtime is being starved, this will log the observed lag.
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(1));
        let mut last = Instant::now();
        loop {
            interval.tick().await;
            let now = Instant::now();
            let elapsed = now.saturating_duration_since(last);
            // Expected is ~1s; log only if we're badly delayed.
            if elapsed > std::time::Duration::from_secs(3) {
                tracing::warn!(
                    "API runtime lag detected: tick delay = {:?}",
                    elapsed
                );
            }
            last = now;
        }
    });

    // Start GraphQL API server
    tracing::info!("🔌 Binding API server to {}:{}", config.api_host, config.api_port);
    let listener = match tokio::net::TcpListener::bind(
        format!("{}:{}", config.api_host, config.api_port)
    ).await {
        Ok(l) => {
            tracing::info!("✅ API server bound successfully");
            l
        }
        Err(e) => {
            tracing::error!(
                "❌ Failed to bind API server to {}:{} - {}",
                config.api_host,
                config.api_port,
                e
            );
            tracing::error!("   Port may already be in use or insufficient permissions");
            return Err(e.into());
        }
    };
    
    // Get public IP for informational logging
    let api_public_ip = match kadena::get_public_ip().await {
        Ok(ip) => ip,
        Err(_) => config.api_host.clone(),
    };
    
    let signing_key_arc = std::sync::Arc::new(ed25519_dalek::SigningKey::from_bytes(
        &secret_key_clone.to_bytes(),
    ));
    let v1_state = api_v1::ApiV1State {
        runtime: runtime_manager.clone(),
        registry: model_registry,
        scheduler: dist_scheduler,
        admission: admission_controller.clone(),
        compute_vm: compute_vm.clone(),
        metering: metering_ledger,
        rate_limiter: std::sync::Arc::new(security::TenantRateLimiter::new(
            config.security.rate_limit_rpm,
            config.security.max_tokens_per_minute,
        )),
        audit: std::sync::Arc::new(security::AuditLogger::new(
            config.security.audit_log_enabled,
            512,
        )),
        signing_key: signing_key_arc,
        endpoint: Some(endpoint.clone()),
        local_node_id: node_id.to_string(),
        data_dir: data_dir.clone(),
        api_keys: config.security.api_keys.clone(),
        require_auth: config.security.require_auth,
        allow_remote_routing: true,
        compute_enabled: config.compute.enabled,
        max_input_bytes: config.inference.max_input_bytes,
        max_tts_chars: config.inference.tts.max_input_chars,
        request_owners: std::sync::Arc::new(dashmap::DashMap::new()),
        remote_vm_hosts: std::sync::Arc::new(dashmap::DashMap::new()),
    };

    // Background reaper enforcing execution lease and MicroVM expirations cleanly
    {
        let adm = admission_controller.clone();
        let vm_mgr = compute_vm.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
            loop {
                interval.tick().await;
                let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                let _ = adm.reap_expired(now).await;
                let _ = vm_mgr.enforce_leases().await;
                metrics::COMPUTE_VMS_ACTIVE.set(vm_mgr.list_instances().len() as i64);
            }
        });
    }

    tracing::info!("🚀 GraphQL API listening on {}:{} (bind: {}:{})",
        api_public_ip,
        config.api_port,
        config.api_host,
        config.api_port
    );
    tracing::info!("📊 GraphQL Playground: http://{}:{}/", api_public_ip, config.api_port);
    tracing::info!("🧠 OpenAI & CyberFly Compute REST API: http://{}:{}/v1/models", api_public_ip, config.api_port);

    let legacy = graphql_server.route_layer(axum::middleware::from_fn_with_state(
        (config.security.require_auth, Arc::new(config.security.api_keys.clone())),
        security::guard_legacy_routes,
    ));
    let probe_storage = storage.clone();
    let probe_endpoint = endpoint.clone();
    let core_health = move || {
        let storage = probe_storage.clone();
        let endpoint = probe_endpoint.clone();
        async move {
            !endpoint.is_closed() && matches!(tokio::time::timeout(
                std::time::Duration::from_secs(3), storage.probe()
            ).await, Ok(Ok(())))
        }
    };
    let live = core_health.clone();
    let state = v1_state.clone();
    let ai_required = config.inference.enabled;
    let compute_required = config.compute.enabled;
    let probes = Router::new()
        .route("/health", get(move || {
            let live = live.clone();
            async move { if live().await { (axum::http::StatusCode::OK, "OK") }
                else { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "UNHEALTHY") } }
        }))
        .route("/ready", get(move || {
            let core = core_health.clone();
            let state = state.clone();
            async move {
                let ready = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                    if !core().await { return false; }
                    if compute_required && !state.compute_vm.host_ready() { return false; }
                    if !state.scheduler.persistent_state_ready() || state.registry.list_manifests().is_err() { return false; }
                    if ai_required {
                        let health = state.runtime.health_snapshot().await;
                        if health.is_empty() || health.iter().any(|h| h.state != inference_runtime::BackendHealthState::Healthy) { return false; }
                    }
                    true
                }).await.unwrap_or(false);
                if ready { (axum::http::StatusCode::OK, "READY") }
                else { (axum::http::StatusCode::SERVICE_UNAVAILABLE, "NOT READY") }
            }
        }));
    let full_app = legacy.merge(api_v1::v1_router(v1_state)).merge(probes);
    axum::serve(listener, full_app.into_make_service()).await?;

    Ok(())
}
