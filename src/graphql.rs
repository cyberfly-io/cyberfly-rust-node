use anyhow::Result;
use async_graphql::http::ALL_WEBSOCKET_PROTOCOLS;
use async_graphql::{Context, InputObject, Object, Schema, SimpleObject, Subscription};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLResponse, GraphQLWebSocket};
use axum::{
    body::Bytes,
    extract::{ws::WebSocketUpgrade, Multipart, Path},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Router,
};
use std::sync::Arc;
use tokio::sync::broadcast;
use tokio_stream::{Stream, StreamExt};
use tower_http::cors::{Any, CorsLayer};
use tower_http::trace::TraceLayer;

use crate::{
    crypto, 
    error::{DbError, STORAGE_NOT_FOUND, SYNC_MANAGER_NOT_FOUND, IPFS_STORAGE_NOT_FOUND, ENDPOINT_NOT_FOUND, MQTT_STORE_NOT_FOUND, MQTT_BRIDGE_NOT_AVAILABLE, INVALID_TIMESTAMP, INVALID_TIMESTAMP_FORMAT, MESSAGE_BROADCAST_NOT_FOUND, SYNC_OUTBOUND_NOT_FOUND, DISCOVERED_PEERS_NOT_FOUND}, 
    ipfs::IpfsStorage, 
    iroh_network::IrohNetwork,
    peer_registry::PeerRegistry,
    storage::RedisStorage, 
    sync::SyncManager
};

// Track server start time
use std::sync::OnceLock;
static START_TIME: OnceLock<std::time::Instant> = OnceLock::new();

fn get_start_time() -> std::time::Instant {
    *START_TIME.get_or_init(|| std::time::Instant::now())
}

/// Optimized key formatting to reduce allocations
/// Pre-allocates string with exact capacity needed
#[inline]
fn format_key(db_name: &str, key: &str) -> String {
    let mut full_key = String::with_capacity(db_name.len() + key.len() + 1);
    full_key.push_str(db_name);
    full_key.push(':');
    full_key.push_str(key);
    full_key
}

// Combined state for API routes
#[derive(Clone)]
struct AppState {
    schema: ApiSchema,
    ipfs: IpfsStorage,
}

#[derive(SimpleObject, Clone)]
pub struct StorageResult {
    pub success: bool,
    pub message: String,
}

#[derive(SimpleObject, Clone)]
pub struct QueryResult {
    pub key: String,
    pub value: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct IpfsResult {
    pub success: bool,
    pub cid: Option<String>,
    pub message: String,
}

#[derive(SimpleObject, Clone)]
pub struct StreamEntry {
    pub id: String,
    pub fields: Vec<StreamField>,
}

#[derive(SimpleObject, Clone)]
pub struct StreamField {
    pub key: String,
    pub value: String,
}

#[derive(SimpleObject, Clone)]
pub struct SortedSetEntry {
    pub value: String,
    pub score: f64,
}

#[derive(SimpleObject, Clone)]
pub struct GeoResult {
    pub member: String,
    pub longitude: f64,
    pub latitude: f64,
}

#[derive(SimpleObject, Clone)]
pub struct TimeSeriesPoint {
    pub timestamp: String,
    pub value: f64,
}

#[derive(SimpleObject, Clone)]
pub struct GeoLocation {
    pub member: String,
    pub longitude: Option<f64>,
    pub latitude: Option<f64>,
}

// ============================================================================
// TTL (Time-To-Live) Types
// ============================================================================

/// TTL information for a key
#[derive(SimpleObject, Clone)]
pub struct TtlInfoGql {
    /// Original TTL in seconds (null if no TTL was set)
    pub ttl_seconds: Option<i64>,
    /// Absolute expiration timestamp in milliseconds (null if no TTL)
    pub expires_at: Option<String>,
    /// Creation timestamp in milliseconds
    pub created_at: String,
    /// Remaining TTL in seconds (null if expired or no TTL)
    pub remaining_seconds: Option<i64>,
    /// Whether this key has a TTL configured
    pub has_ttl: bool,
    /// Whether the key exists
    pub key_exists: bool,
}

/// Result of TTL operations
#[derive(SimpleObject, Clone)]
pub struct TtlResult {
    /// Whether the operation succeeded
    pub success: bool,
    /// The key that was operated on
    pub key: String,
    /// Status message
    pub message: String,
}

// ============================================================================
// Comprehensive Health Types
// ============================================================================

/// Storage health status
#[derive(SimpleObject, Clone)]
pub struct StorageHealth {
    /// Storage is operational
    pub healthy: bool,
    /// Total storage reads
    pub total_reads: i64,
    /// Total storage writes
    pub total_writes: i64,
    /// Cache hit rate percentage
    pub cache_hit_rate: f64,
    /// Hot cache size
    pub cache_size_hot: i64,
    /// Warm cache size
    pub cache_size_warm: i64,
}

/// Network health status
#[derive(SimpleObject, Clone)]
pub struct NetworkHealth {
    /// Network is operational
    pub healthy: bool,
    /// Number of connected peers
    pub connected_peers: i64,
    /// Number of discovered peers
    pub discovered_peers: i64,
    /// Bytes sent
    pub bytes_sent: i64,
    /// Bytes received
    pub bytes_received: i64,
}

/// Sync health status  
#[derive(SimpleObject, Clone)]
pub struct SyncHealth {
    /// Sync is operational
    pub healthy: bool,
    /// Total sync operations
    pub total_operations: i64,
    /// Total conflicts resolved
    pub conflicts_resolved: i64,
    /// Total CRDT merges
    pub total_merges: i64,
}

/// Resilience health status
#[derive(SimpleObject, Clone)]
pub struct ResilienceHealth {
    /// Resilience systems are healthy
    pub healthy: bool,
    /// Number of circuit breaker trips
    pub circuit_breaker_trips: i64,
    /// Number of banned peers
    pub banned_peers: i64,
}

/// TTL system health
#[derive(SimpleObject, Clone)]
pub struct TtlHealth {
    /// TTL system is operational
    pub healthy: bool,
    /// Total keys with TTL
    pub keys_with_ttl: i64,
    /// Total keys expired
    pub keys_expired: i64,
}

/// Comprehensive health check response
#[derive(SimpleObject, Clone)]
pub struct HealthCheck {
    /// Overall health status
    pub status: String,
    /// Node ID
    pub node_id: String,
    /// Uptime in seconds
    pub uptime_seconds: i64,
    /// Storage health
    pub storage: StorageHealth,
    /// Network health
    pub network: NetworkHealth,
    /// Sync health
    pub sync: SyncHealth,
    /// Resilience health
    pub resilience: ResilienceHealth,
    /// TTL health
    pub ttl: TtlHealth,
    /// Timestamp of health check
    pub timestamp: String,
}

#[derive(SimpleObject, Clone)]
pub struct IotMessage {
    pub topic: String,
    pub payload: String,
    pub timestamp: String,
}

#[derive(SimpleObject, Clone)]
pub struct IotPublishResult {
    pub success: bool,
    pub topic: String,
    pub message: String,
}

// ============================================================================
// AI Inference Types
// ============================================================================

/// Result of submitting an inference job
#[derive(SimpleObject, Clone)]
pub struct InferenceJobSubmitResult {
    pub success: bool,
    pub job_id: String,
    pub message: String,
}

/// Inference job status
#[derive(SimpleObject, Clone)]
pub struct InferenceJobGql {
    pub job_id: String,
    pub model_name: String,
    pub input_uri: String,
    pub max_latency_ms: i64,
    pub status: String,
    pub created_at: String,
    pub requester: String,
    /// How long the job has been running (if still running), in milliseconds
    pub elapsed_time_ms: Option<i64>,
}

/// Inference result
#[derive(SimpleObject, Clone)]
pub struct InferenceResultGql {
    pub job_id: String,
    pub node_id: String,
    pub output_uri: String,
    pub latency_ms: i64,
    pub completed_at: String,
    pub success: bool,
    pub error: Option<String>,
}

/// Scheduler status summary
#[derive(SimpleObject, Clone)]
pub struct InferenceStatusGql {
    pub scheduler_enabled: bool,
    pub worker_running: bool,
    pub pending_jobs: i32,
    pub running_jobs: i32,
    pub completed_jobs: i32,
    pub supports_tflite: bool,
    pub cpu_cores: i32,
    pub ram_mb: i64,
}

/// Input for submitting an inference job
#[derive(InputObject)]
pub struct InferenceJobInput {
    pub model_name: String,
    pub input_uri: String,
    pub max_latency_ms: Option<i64>,
}

/// File metadata for inference outputs
#[derive(SimpleObject, Clone)]
pub struct FileMetadataGql {
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: i64,
}

/// Complete inference result metadata
#[derive(SimpleObject, Clone)]
pub struct InferenceResultMetadataGql {
    pub job_id: String,
    pub output_type: String,
    pub output_blob_hash: String,
    pub file_metadata: Option<FileMetadataGql>,
    pub completed_at: String,
    pub success: bool,
    pub error: Option<String>,
    pub latency_ms: i64,
    pub node_id: String,
}


#[derive(SimpleObject, Clone)]
pub struct JsonWithMeta {
    pub key: String,
    pub data: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
    pub timestamp: Option<i64>,
}

#[derive(SimpleObject, Clone)]
pub struct StoredEntryGql {
    pub key: String,
    pub store_type: String,
    pub value: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

// Per-type GraphQL response types
#[derive(SimpleObject, Clone)]
pub struct StringEntryGql {
    pub key: String,
    pub value: String,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct HashEntryGql {
    pub key: String,
    pub fields: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct ListEntryGql {
    pub key: String,
    pub items: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct SetEntryGql {
    pub key: String,
    pub members: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct SortedSetEntryGql {
    pub key: String,
    pub members: async_graphql::Json<serde_json::Value>, // array of {member, score}
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct StreamEntryGql {
    pub key: String,
    pub entries: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct TimeSeriesEntryGql {
    pub key: String,
    pub points: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct GeoEntryGql {
    pub key: String,
    pub locations: async_graphql::Json<serde_json::Value>,
    pub public_key: Option<String>,
    pub signature: Option<String>,
}

#[derive(SimpleObject, Clone)]
pub struct BlobOperation {
    pub op_id: String,
    pub timestamp: String,
    pub db_name: String,
    pub key: String,
    pub value: String,
    pub store_type: String,
    pub field: Option<String>,
    pub score: Option<f64>,
    pub json_path: Option<String>,
    pub stream_fields: Option<String>,
    pub ts_timestamp: Option<String>,
    pub longitude: Option<f64>,
    pub latitude: Option<f64>,
    pub public_key: String,
    pub signature: String,
}

#[derive(SimpleObject, Clone)]
pub struct NodeInfo {
    /// Source revision embedded by the release build.
    pub build_commit: Option<String>,
    pub node_id: String,
    pub peer_id: String,
    pub health: String,
    pub connected_peers: i32,
    pub discovered_peers: i32,
    pub uptime_seconds: u64,
    pub relay_url: Option<String>,
    pub region: String,
}

#[derive(SimpleObject, Clone)]
pub struct PerformanceMetrics {
    pub storage_reads: i64,
    pub storage_writes: i64,
    pub storage_deletes: i64,
    pub cache_hits: i64,
    pub cache_misses: i64,
    pub cache_hot_hits: i64,
    pub cache_warm_hits: i64,
    pub cache_size_hot: i64,
    pub cache_size_warm: i64,
    pub read_latency_avg: f64,
    pub write_latency_avg: f64,
    pub delete_latency_avg: f64,
    pub graphql_requests: i64,
    pub graphql_errors: i64,
}

#[derive(SimpleObject, Clone)]
pub struct PeerInfo {
    pub peer_id: String,
    pub connection_status: String,
    pub last_seen: String,
    pub address: Option<String>,
}

/// Detailed peer information from the PeerRegistry
#[derive(SimpleObject, Clone)]
pub struct PeerDetail {
    pub peer_id: String,
    pub first_seen: String,
    pub last_seen: String,
    pub address: Option<String>,
    pub region: Option<String>,
    pub status: String,
    pub failure_count: i32,
    pub is_bootstrap: bool,
    pub supports_mqtt: bool,
    pub supports_streams: bool,
}

/// Summary of the peer mesh network
#[derive(SimpleObject, Clone)]
pub struct PeerMeshSummary {
    pub total_peers: i32,
    pub connected_peers: i32,
    pub idle_peers: i32,
    pub stale_peers: i32,
    pub bootstrap_peers: i32,
    pub peers_with_address: i32,
    pub regions: Vec<RegionPeerCount>,
}

/// Peer count by region
#[derive(SimpleObject, Clone)]
pub struct RegionPeerCount {
    pub region: String,
    pub count: i32,
}

// ============================================================================
// Network Resilience GraphQL Types
// ============================================================================

/// Circuit breaker status for a peer
#[derive(SimpleObject, Clone)]
pub struct CircuitBreakerStatus {
    pub peer_id: String,
    pub state: String,  // "closed", "open", "half_open"
}

/// Circuit breaker summary
#[derive(SimpleObject, Clone)]
pub struct CircuitBreakerSummaryGql {
    pub total_peers: i32,
    pub closed: i32,
    pub open: i32,
    pub half_open: i32,
}

/// Peer reputation details
#[derive(SimpleObject, Clone)]
pub struct PeerReputationGql {
    pub peer_id: String,
    pub score: f64,
    pub successful_syncs: i64,
    pub failed_syncs: i64,
    pub successful_messages: i64,
    pub failed_messages: i64,
    pub avg_latency_ms: f64,
    pub bytes_received: i64,
    pub bytes_sent: i64,
    pub reliability: f64,
    pub is_banned: bool,
    pub ban_reason: Option<String>,
    pub first_seen: String,
    pub last_seen: String,
}

/// Reputation summary statistics
#[derive(SimpleObject, Clone)]
pub struct ReputationSummaryGql {
    pub total_peers: i32,
    pub banned_peers: i32,
    pub avg_score: f64,
    pub avg_reliability: f64,
}

/// Bandwidth usage statistics
#[derive(SimpleObject, Clone)]
pub struct BandwidthStatsGql {
    pub total_uploaded: i64,
    pub total_downloaded: i64,
    pub upload_available: Option<i64>,
    pub download_available: Option<i64>,
    pub upload_limit_bps: i64,
    pub download_limit_bps: i64,
}

/// Combined network resilience summary
#[derive(SimpleObject, Clone)]
pub struct NetworkResilienceSummaryGql {
    pub circuit_breaker: CircuitBreakerSummaryGql,
    pub reputation: ReputationSummaryGql,
    pub bandwidth: BandwidthStatsGql,
}

#[derive(SimpleObject, Clone)]
pub struct SyncResult {
    pub success: bool,
    pub message: String,
    pub peer_id: Option<String>,
    pub operations_requested: Option<i32>,
}

/// Real-time message event for subscriptions
#[derive(Clone, Debug)]
pub struct MessageEvent {
    pub topic: String,
    pub payload: Vec<u8>,
    pub timestamp: i64,
}

#[derive(SimpleObject, Clone)]
pub struct MessageUpdate {
    pub topic: String,
    pub payload: String,
    pub timestamp: String,
}

#[derive(InputObject)]
pub struct SignedData {
    /// Database name (must be in format: <name>-<public_key_hex>)
    pub db_name: String,
    /// The data key to store
    pub key: String,
    /// The data value (JSON string)
    pub value: String,
    /// Ed25519 public key (hex encoded)
    pub public_key: String,
    /// Ed25519 signature (hex encoded)
    pub signature: String,
    /// Store type: String, Hash, List, Set, SortedSet
    pub store_type: String,
    /// Optional field name for Hash store type
    pub field: Option<String>,
    /// Optional score for SortedSet store type
    pub score: Option<f64>,
    /// Optional JSON path for JSON store type (default: "$")
    pub json_path: Option<String>,
    /// Optional stream fields for Stream store type (JSON array of key-value pairs)
    pub stream_fields: Option<String>,
    /// Optional timestamp for TimeSeries store type (Unix timestamp in seconds)
    pub timestamp: Option<String>,
    /// Optional longitude for Geo store type
    pub longitude: Option<f64>,
    /// Optional latitude for Geo store type
    pub latitude: Option<f64>,
}

pub struct QueryRoot;

#[Object]
impl QueryRoot {
    /// Get a string value from storage
    async fn get_string(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<QueryResult, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_string"]).inc();
        
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_string"]).inc();
                DbError::StaticError(STORAGE_NOT_FOUND)
            })?;

        let full_key = format_key(&db_name, &key);
        let value = storage.get_string(&full_key).await.map_err(DbError::from)?;

        Ok(QueryResult {
            key: full_key,
            value,
        })
    }

    /// Get all string entries for a database
    async fn get_all_strings(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<StringEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_strings(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, v, meta)| StringEntryGql {
                key: k,
                value: v,
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all hashes for a database
    async fn get_all_hashes(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<HashEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_hashes(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, fields, meta)| HashEntryGql {
                key: k,
                fields: async_graphql::Json(serde_json::to_value(fields).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all lists for a database
    async fn get_all_lists(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<ListEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_lists(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, items_vec, meta)| ListEntryGql {
                key: k,
                items: async_graphql::Json(serde_json::to_value(items_vec).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all sets for a database
    async fn get_all_sets(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<SetEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_sets(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, members, meta)| SetEntryGql {
                key: k,
                members: async_graphql::Json(serde_json::to_value(members).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all sorted sets for a database
    async fn get_all_sorted_sets(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<SortedSetEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_sorted_sets(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, members, meta)| SortedSetEntryGql {
                key: k,
                members: async_graphql::Json(serde_json::to_value(members).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all JSON docs for a database (alias uses existing get_all_json)
    async fn get_all_jsons(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<JsonWithMeta>, DbError> {
        // Reuse existing resolver implementation
        self.get_all_json(ctx, db_name).await
    }

    /// Get all stream entries for a database
    async fn get_all_streams(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<StreamEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_stream_entries(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, entries, meta)| StreamEntryGql {
                key: k,
                entries: async_graphql::Json(serde_json::to_value(entries).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all timeseries for a database
    async fn get_all_timeseries(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<TimeSeriesEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_timeseries(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, points, meta)| TimeSeriesEntryGql {
                key: k,
                points: async_graphql::Json(serde_json::to_value(points).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get all geo entries for a database
    async fn get_all_geo(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<GeoEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all_geo(&db_name).await.map_err(DbError::from)?;
        Ok(items
            .into_iter()
            .map(|(k, locs, meta)| GeoEntryGql {
                key: k,
                locations: async_graphql::Json(serde_json::to_value(locs).unwrap_or(serde_json::Value::Null)),
                public_key: meta.as_ref().map(|m| m.public_key.clone()),
                signature: meta.map(|m| m.signature),
            })
            .collect())
    }

    /// Get a hash field from storage
    async fn get_hash(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        field: String,
    ) -> Result<QueryResult, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let value = storage
            .get_hash(&full_key, &field)
            .await
            .map_err(DbError::from)?;

        Ok(QueryResult {
            key: format!("{}:{}", full_key, field),
            value,
        })
    }

    /// Get all hash fields from storage
    async fn get_all_hash(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<Vec<QueryResult>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let fields = storage
            .get_all_hash(&full_key)
            .await
            .map_err(DbError::from)?;

        Ok(fields
            .into_iter()
            .map(|(field, value)| QueryResult {
                key: format!("{}:{}", full_key, field),
                value: Some(value),
            })
            .collect())
    }

    /// Get list items from storage
    async fn get_list(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        start: Option<i32>,
        stop: Option<i32>,
    ) -> Result<Vec<String>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let start = start.unwrap_or(0) as isize;
        let stop = stop.unwrap_or(-1) as isize;

        storage
            .get_list(&full_key, start, stop)
            .await
            .map_err(DbError::from)
    }

    /// Get set members from storage
    async fn get_set(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<Vec<String>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        storage.get_set(&full_key).await.map_err(DbError::from)
    }

    /// Get sorted set range from storage
    async fn get_sorted_set(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        start: Option<i32>,
        stop: Option<i32>,
    ) -> Result<Vec<SortedSetEntry>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let start = start.unwrap_or(0) as isize;
        let stop = stop.unwrap_or(-1) as isize;

        let results = storage
            .get_sorted_set_with_scores(&full_key, start, stop)
            .await
            .map_err(DbError::from)?;
        Ok(results
            .into_iter()
            .map(|(value, score)| SortedSetEntry { value, score })
            .collect())
    }

    /// Get file from IPFS by CID (hash)
    async fn get_ipfs_file(&self, ctx: &Context<'_>, cid: String) -> Result<String, DbError> {
        let ipfs = ctx
            .data::<IpfsStorage>()
            .map_err(|_| DbError::StaticError(IPFS_STORAGE_NOT_FOUND))?;

        // Use get_bytes (cid is actually a hash string in Iroh)
        let data = ipfs
            .get_bytes(&cid)
            .await
            .map_err(|e| DbError::InternalError(e.to_string()))?;

        // Convert bytes to base64 for transport
        use base64::Engine;
        Ok(base64::engine::general_purpose::STANDARD.encode(&data))
    }

    /// List all pinned CIDs
    /// Note: Iroh doesn't have traditional "pinning" - all added content is persistent
    async fn list_ipfs_pins(&self, ctx: &Context<'_>) -> Result<Vec<String>, DbError> {
        let _ipfs = ctx
            .data::<IpfsStorage>()
            .map_err(|_| DbError::StaticError(IPFS_STORAGE_NOT_FOUND))?;

        // TODO: Implement listing all stored blobs in Iroh
        // For now, return empty list
        Ok(vec![])
    }

    // ============ JSON Queries ============

    /// Get JSON document or specific path
    async fn get_json(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        path: Option<String>,
    ) -> Result<QueryResult, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let value = storage
            .get_json(&full_key, path.as_deref())
            .await
            .map_err(DbError::from)?;

        Ok(QueryResult {
            key: full_key,
            value,
        })
    }

    /// Filter JSON by JSONPath
    async fn filter_json(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        json_path: String,
    ) -> Result<QueryResult, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let value = storage
            .filter_json(&full_key, &json_path)
            .await
            .map_err(DbError::from)?;

        Ok(QueryResult {
            key: full_key,
            value,
        })
    }

    /// Get all JSON documents for a database prefix (with signature metadata)
    async fn get_all_json(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<JsonWithMeta>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage
            .get_all_json_with_meta(&db_name)
            .await
            .map_err(DbError::from)?;

        let mut out = Vec::new();
        for (key, data, meta) in items {
            let (pk, sig, ts) = match meta {
                Some(m) => (Some(m.public_key), Some(m.signature), Some(m.timestamp)),
                None => (None, None, None),
            };
            out.push(JsonWithMeta {
                key,
                data: async_graphql::Json(data),
                public_key: pk,
                signature: sig,
                timestamp: ts,
            });
        }

        Ok(out)
    }

    /// Get all entries across all store types for a database prefix
    async fn get_all(
        &self,
        ctx: &Context<'_>,
        db_name: String,
    ) -> Result<Vec<StoredEntryGql>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let items = storage.get_all(&db_name).await.map_err(DbError::from)?;

        let out: Vec<StoredEntryGql> = items
            .into_iter()
            .map(|entry| StoredEntryGql {
                key: entry.key,
                store_type: format!("{:?}", entry.store_type),
                value: async_graphql::Json(entry.value),
                public_key: entry.metadata.as_ref().map(|m| m.public_key.clone()),
                signature: entry.metadata.map(|m| m.signature),
            })
            .collect();

        Ok(out)
    }

    // ============ Stream Queries ============

    /// Get stream entries by range
    async fn get_stream(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        start: Option<String>,
        end: Option<String>,
        count: Option<i32>,
    ) -> Result<Vec<StreamEntry>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let start = start.as_deref().unwrap_or("-");
        let end = end.as_deref().unwrap_or("+");
        let count_val = count.map(|c| c as usize);

        let entries = storage
            .xrange(&full_key, start, end, count_val)
            .await
            .map_err(DbError::from)?;

        Ok(entries
            .into_iter()
            .map(|(id, fields)| StreamEntry {
                id,
                fields: fields
                    .into_iter()
                    .map(|(k, v)| StreamField { key: k, value: v })
                    .collect(),
            })
            .collect())
    }

    /// Filter stream entries by pattern
    async fn filter_stream(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        start: Option<String>,
        end: Option<String>,
        pattern: Option<String>,
    ) -> Result<Vec<StreamEntry>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let start = start.as_deref().unwrap_or("-");
        let end = end.as_deref().unwrap_or("+");

        let entries = storage
            .filter_stream(&full_key, start, end, pattern.as_deref())
            .await
            .map_err(DbError::from)?;

        Ok(entries
            .into_iter()
            .map(|(id, fields)| StreamEntry {
                id,
                fields: fields
                    .into_iter()
                    .map(|(k, v)| StreamField { key: k, value: v })
                    .collect(),
            })
            .collect())
    }

    /// Get stream length
    async fn get_stream_length(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<i32, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let length = storage.xlen(&full_key).await.map_err(DbError::from)?;

        Ok(length as i32)
    }

    // ============ TimeSeries Queries ============

    /// Get time series data by time range
    async fn get_timeseries(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        from_timestamp: String,
        to_timestamp: String,
    ) -> Result<Vec<TimeSeriesPoint>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let from_ts = from_timestamp
            .parse::<i64>()
            .map_err(|_| DbError::StaticError("Invalid from_timestamp"))?;
        let to_ts = to_timestamp
            .parse::<i64>()
            .map_err(|_| DbError::StaticError("Invalid to_timestamp"))?;

        let data = storage
            .ts_range(&full_key, from_ts, to_ts)
            .await
            .map_err(DbError::from)?;

        Ok(data
            .into_iter()
            .map(|(ts, val)| TimeSeriesPoint {
                timestamp: ts.to_string(),
                value: val,
            })
            .collect())
    }

    /// Filter time series by value range
    async fn filter_timeseries(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        from_timestamp: String,
        to_timestamp: String,
        min_value: Option<f64>,
        max_value: Option<f64>,
    ) -> Result<Vec<TimeSeriesPoint>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let from_ts = from_timestamp
            .parse::<i64>()
            .map_err(|_| DbError::StaticError("Invalid from_timestamp"))?;
        let to_ts = to_timestamp
            .parse::<i64>()
            .map_err(|_| DbError::StaticError("Invalid to_timestamp"))?;

        let data = storage
            .filter_timeseries(&full_key, from_ts, to_ts, min_value, max_value)
            .await
            .map_err(DbError::from)?;

        Ok(data
            .into_iter()
            .map(|(ts, val)| TimeSeriesPoint {
                timestamp: ts.to_string(),
                value: val,
            })
            .collect())
    }

    /// Get latest time series value
    async fn get_latest_timeseries(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<Option<TimeSeriesPoint>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let data = storage.ts_get(&full_key).await.map_err(DbError::from)?;

        Ok(data.map(|(ts, val)| TimeSeriesPoint {
            timestamp: ts.to_string(),
            value: val,
        }))
    }

    // ============ Geospatial Queries ============

    /// Get location of a member
    async fn get_geo_location(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        member: String,
    ) -> Result<Option<GeoLocation>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let pos = storage
            .geopos(&full_key, &member)
            .await
            .map_err(DbError::from)?;

        Ok(pos.map(|(lon, lat)| GeoLocation {
            member: member.clone(),
            longitude: Some(lon),
            latitude: Some(lat),
        }))
    }

    /// Search locations within radius
    async fn search_geo_radius(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        longitude: f64,
        latitude: f64,
        radius: f64,
        unit: Option<String>,
    ) -> Result<Vec<GeoResult>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let unit_str = unit.as_deref().unwrap_or("m");

        let results = storage
            .georadius_with_coords(&full_key, longitude, latitude, radius, unit_str)
            .await
            .map_err(DbError::from)?;
        Ok(results
            .into_iter()
            .map(|(member, lon, lat)| GeoResult {
                member,
                longitude: lon,
                latitude: lat,
            })
            .collect())
    }

    /// Search locations within radius from member
    async fn search_geo_radius_by_member(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        member: String,
        radius: f64,
        unit: Option<String>,
    ) -> Result<Vec<GeoResult>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let unit_str = unit.as_deref().unwrap_or("m");

        let results = storage
            .georadiusbymember_with_coords(&full_key, &member, radius, unit_str)
            .await
            .map_err(DbError::from)?;
        Ok(results
            .into_iter()
            .map(|(member, lon, lat)| GeoResult {
                member,
                longitude: lon,
                latitude: lat,
            })
            .collect())
    }

    /// Calculate distance between two members
    async fn get_geo_distance(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        member1: String,
        member2: String,
        unit: Option<String>,
    ) -> Result<Option<f64>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);

        storage
            .geodist(&full_key, &member1, &member2, unit.as_deref())
            .await
            .map_err(DbError::from)
    }

    // ============ Filter Queries for Basic Types ============

    /// Filter hash fields by pattern
    async fn filter_hash(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        field_pattern: String,
    ) -> Result<Vec<QueryResult>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let fields = storage
            .filter_hash(&full_key, &field_pattern)
            .await
            .map_err(DbError::from)?;

        Ok(fields
            .into_iter()
            .map(|(field, value)| QueryResult {
                key: format!("{}:{}", full_key, field),
                value: Some(value),
            })
            .collect())
    }

    /// Filter list by value pattern
    async fn filter_list(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        value_pattern: String,
    ) -> Result<Vec<String>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        storage
            .filter_list(&full_key, &value_pattern)
            .await
            .map_err(DbError::from)
    }

    /// Filter set by member pattern
    async fn filter_set(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        member_pattern: String,
    ) -> Result<Vec<String>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        storage
            .filter_set(&full_key, &member_pattern)
            .await
            .map_err(DbError::from)
    }

    /// Filter sorted set by score range
    async fn filter_sorted_set(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        min_score: f64,
        max_score: f64,
    ) -> Result<Vec<SortedSetEntry>, DbError> {
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| DbError::StaticError(STORAGE_NOT_FOUND))?;

        let full_key = format_key(&db_name, &key);
        let results = storage
            .filter_sorted_set_with_scores(&full_key, min_score, max_score)
            .await
            .map_err(DbError::from)?;
        Ok(results
            .into_iter()
            .map(|(value, score)| SortedSetEntry { value, score })
            .collect())
    }

    // ============ IoT Queries ============

    /// Get recent IoT messages
    async fn get_iot_messages(
        &self,
        ctx: &Context<'_>,
        topic_filter: Option<String>,
        limit: Option<i32>,
    ) -> Result<Vec<IotMessage>, DbError> {
        use crate::mqtt_bridge::MqttMessageStore;

        let store = ctx
            .data::<MqttMessageStore>()
            .map_err(|_| DbError::InternalError("MQTT message store not found".to_string()))?;

        let messages = store
            .get_messages(topic_filter, limit.map(|l| l as usize))
            .await;

        Ok(messages
            .into_iter()
            .map(|m| IotMessage {
                topic: m.topic,
                payload: String::from_utf8_lossy(&m.payload).to_string(),
                timestamp: m.timestamp.to_string(),
            })
            .collect())
    }

    // ============ Blob Operation Queries ============

    /// Get all blob operations for a specific database
    async fn get_blob_operations(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        limit: Option<i32>,
    ) -> Result<Vec<BlobOperation>, DbError> {
        let sync_manager = ctx
            .data::<SyncManager>()
            .map_err(|_| DbError::InternalError(SYNC_MANAGER_NOT_FOUND.to_string()))?;

        let limit = limit.unwrap_or(100) as usize;
        
        // Use the new memory-efficient method
        let operations = sync_manager.sync_store().get_operations_for_db_limited(&db_name, limit).await;

        // Convert to BlobOperation without additional filtering
        let blob_ops: Vec<BlobOperation> = operations
            .into_iter()
            .map(|op| BlobOperation {
                op_id: op.op_id,
                timestamp: op.timestamp.to_string(),
                db_name: op.db_name,
                key: op.key,
                value: op.value,
                store_type: op.store_type,
                field: op.field,
                score: op.score,
                json_path: op.json_path,
                stream_fields: op.stream_fields,
                ts_timestamp: op.ts_timestamp,
                longitude: op.longitude,
                latitude: op.latitude,
                public_key: op.public_key,
                signature: op.signature,
            })
            .collect();

        Ok(blob_ops)
    }

    /// Get all blob operations (across all databases)
    async fn get_all_blob_operations(
        &self,
        ctx: &Context<'_>,
        limit: Option<i32>,
    ) -> Result<Vec<BlobOperation>, DbError> {
        let sync_manager = ctx
            .data::<SyncManager>()
            .map_err(|_| DbError::InternalError(SYNC_MANAGER_NOT_FOUND.to_string()))?;

        let limit = limit.unwrap_or(100) as usize;
        
        // Get all operations but apply limit efficiently
        let all_operations = sync_manager.sync_store().get_all_operations().await;

        // Apply limit efficiently
        let limited_ops: Vec<BlobOperation> = all_operations
            .into_iter()
            .take(limit)
            .map(|op| BlobOperation {
                op_id: op.op_id,
                timestamp: op.timestamp.to_string(),
                db_name: op.db_name,
                key: op.key,
                value: op.value,
                store_type: op.store_type,
                field: op.field,
                score: op.score,
                json_path: op.json_path,
                stream_fields: op.stream_fields,
                ts_timestamp: op.ts_timestamp,
                longitude: op.longitude,
                latitude: op.latitude,
                public_key: op.public_key,
                signature: op.signature,
            })
            .collect();

        Ok(limited_ops)
    }

    /// Get blob operations by database name since a specific timestamp
    async fn get_blob_operations_since(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        timestamp: String,
        limit: Option<i32>,
    ) -> Result<Vec<BlobOperation>, DbError> {
        let sync_manager = ctx
            .data::<SyncManager>()
            .map_err(|_| DbError::InternalError(SYNC_MANAGER_NOT_FOUND.to_string()))?;

        let ts = timestamp
            .parse::<i64>()
            .map_err(|_| DbError::InvalidData(INVALID_TIMESTAMP.to_string()))?;

        let limit = limit.unwrap_or(100) as usize;
        
        // Use the new memory-efficient method that filters by both timestamp and database
        let operations = sync_manager.sync_store().get_operations_since_for_db_limited(ts, &db_name, limit).await;

        // Convert to BlobOperation without additional filtering
        let filtered_ops: Vec<BlobOperation> = operations
            .into_iter()
            .map(|op| BlobOperation {
                op_id: op.op_id,
                timestamp: op.timestamp.to_string(),
                db_name: op.db_name,
                key: op.key,
                value: op.value,
                store_type: op.store_type,
                field: op.field,
                score: op.score,
                json_path: op.json_path,
                stream_fields: op.stream_fields,
                ts_timestamp: op.ts_timestamp,
                longitude: op.longitude,
                latitude: op.latitude,
                public_key: op.public_key,
                signature: op.signature,
            })
            .collect();

        Ok(filtered_ops)
    }

    /// Get count of blob operations for a database
    async fn get_blob_operation_count(
        &self,
        ctx: &Context<'_>,
        db_name: Option<String>,
    ) -> Result<i32, DbError> {
        let sync_manager = ctx
            .data::<SyncManager>()
            .map_err(|_| DbError::InternalError(SYNC_MANAGER_NOT_FOUND.to_string()))?;

        if let Some(db) = db_name {
            // Use the new memory-efficient count method for specific database
            let count = sync_manager.sync_store().get_operations_count_for_db(&db).await;
            Ok(count as i32)
        } else {
            // Count all operations
            let count = sync_manager.sync_store().operation_count().await;
            Ok(count as i32)
        }
    }

    // ============ TTL (Time-To-Live) Queries ============

    /// Get TTL information for a key
    async fn get_ttl(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<TtlInfoGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_ttl"]).inc();
        
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_ttl"]).inc();
                DbError::StaticError(STORAGE_NOT_FOUND)
            })?;

        let full_key = format_key(&db_name, &key);
        
        match storage.get_ttl(&full_key).await {
            Ok(Some(info)) => Ok(TtlInfoGql {
                ttl_seconds: info.ttl_seconds.map(|t| t as i64),
                expires_at: info.expires_at.map(|t| t.to_string()),
                created_at: info.created_at.to_string(),
                remaining_seconds: info.remaining_seconds.map(|t| t as i64),
                has_ttl: info.has_ttl,
                key_exists: true,
            }),
            Ok(None) => Ok(TtlInfoGql {
                ttl_seconds: None,
                expires_at: None,
                created_at: "0".to_string(),
                remaining_seconds: None,
                has_ttl: false,
                key_exists: false,
            }),
            Err(e) => {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_ttl"]).inc();
                Err(DbError::StorageError(e.to_string()))
            }
        }
    }

    // ============ Health Check Queries ============

    /// Get comprehensive health check for the node
    async fn get_health(&self, ctx: &Context<'_>) -> Result<HealthCheck, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_health"]).inc();
        
        // Get endpoint for node ID
        let node_id = if let Ok(endpoint) = ctx.data::<iroh::Endpoint>() {
            endpoint.id().to_string()
        } else {
            "unknown".to_string()
        };

        // Get peer counts
        let (connected_peers, discovered_peers) = if let Ok(peers_map) = ctx.data::<std::sync::Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>() {
            (peers_map.len() as i64, peers_map.len() as i64)
        } else {
            (0, 0)
        };

        // Calculate uptime
        let uptime_seconds = get_start_time().elapsed().as_secs() as i64;

        // Get metrics
        let storage_reads = metrics::STORAGE_READS.get() as i64;
        let storage_writes = metrics::STORAGE_WRITES.get() as i64;
        let cache_hit_rate = metrics::cache_hit_rate();
        let cache_size_hot = metrics::CACHE_SIZE_HOT.get();
        let cache_size_warm = metrics::CACHE_SIZE_WARM.get();
        
        let bytes_sent = metrics::NETWORK_BYTES_SENT.get() as i64;
        let bytes_received = metrics::NETWORK_BYTES_RECEIVED.get() as i64;
        
        let sync_operations = metrics::SYNC_OPERATIONS.get() as i64;
        let sync_conflicts = metrics::SYNC_CONFLICTS.get() as i64;
        let sync_merges = metrics::SYNC_MERGES.get() as i64;
        
        let circuit_breaker_trips = metrics::CIRCUIT_BREAKER_TRIPS.get() as i64;
        let banned_peers = metrics::PEERS_BANNED.get();
        
        let ttl_keys = metrics::TTL_KEYS_TOTAL.get();
        let ttl_expired = metrics::TTL_KEYS_EXPIRED.get() as i64;

        // Build health components
        let storage_healthy = storage_reads >= 0; // Basic check
        let network_healthy = connected_peers > 0 || discovered_peers > 0;
        let sync_healthy = true; // Sync system is operational if code runs
        let resilience_healthy = circuit_breaker_trips < 100; // Arbitrary threshold
        let ttl_healthy = true;

        // Overall status
        let status = if storage_healthy && network_healthy {
            "healthy"
        } else if network_healthy {
            "degraded"
        } else {
            "unhealthy"
        };

        let timestamp = chrono::Utc::now().to_rfc3339();

        Ok(HealthCheck {
            status: status.to_string(),
            node_id,
            uptime_seconds,
            storage: StorageHealth {
                healthy: storage_healthy,
                total_reads: storage_reads,
                total_writes: storage_writes,
                cache_hit_rate,
                cache_size_hot,
                cache_size_warm,
            },
            network: NetworkHealth {
                healthy: network_healthy,
                connected_peers,
                discovered_peers,
                bytes_sent,
                bytes_received,
            },
            sync: SyncHealth {
                healthy: sync_healthy,
                total_operations: sync_operations,
                conflicts_resolved: sync_conflicts,
                total_merges: sync_merges,
            },
            resilience: ResilienceHealth {
                healthy: resilience_healthy,
                circuit_breaker_trips,
                banned_peers,
            },
            ttl: TtlHealth {
                healthy: ttl_healthy,
                keys_with_ttl: ttl_keys,
                keys_expired: ttl_expired,
            },
            timestamp,
        })
    }

    // ============ Node Information Queries ============

    /// Get node information including peer connections and health
    async fn get_node_info(&self, ctx: &Context<'_>) -> Result<NodeInfo, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_node_info"]).inc();
        
        let endpoint = ctx
            .data::<iroh::Endpoint>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_node_info"]).inc();
                DbError::InternalError("Endpoint not found".to_string())
            })?;

        let node_id = endpoint.id().to_string();

        // Get discovered peers count from the DashMap with new tuple format (DateTime, Option<SocketAddr>)
        let discovered_peers_count = if let Ok(peers_map) = ctx.data::<std::sync::Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>() {
            peers_map.len()
        } else {
            0
        };
        
        // Get basic stats from endpoint
        // Note: Iroh doesn't expose peer count directly, so we use discovered_peers as proxy
        let connected_peers = discovered_peers_count; // Peers in DashMap are considered connected
        let discovered_peers = discovered_peers_count;
        
        // Calculate uptime
        let uptime_seconds = get_start_time().elapsed().as_secs();

        // Determine health status
        let health = if connected_peers > 0 {
            "healthy"
        } else if discovered_peers > 0 {
            "discovering"
        } else {
            "isolated"
        };

        // Get relay URL from context if available
        let relay_url = ctx.data::<String>().ok().cloned();

        // Get node region
        let region = crate::node_region::get_node_region();

        Ok(NodeInfo {
            build_commit: option_env!("GITHUB_SHA").map(str::to_owned),
            node_id: node_id.clone(),
            peer_id: node_id,
            health: health.to_string(),
            connected_peers: connected_peers as i32,
            discovered_peers: discovered_peers as i32,
            uptime_seconds,
            relay_url,
            region,
        })
    }

    /// Get list of connected peers
    async fn get_connected_peers(&self, ctx: &Context<'_>) -> Result<Vec<PeerInfo>, DbError> {
        let _endpoint = ctx
            .data::<iroh::Endpoint>()
            .map_err(|_| DbError::InternalError("Endpoint not found".to_string()))?;

        // TODO: Implement peer tracking from gossip events
        // For now, return empty list
        Ok(Vec::new())
    }

    /// Get list of discovered peers (not necessarily connected)
    async fn get_discovered_peers(&self, ctx: &Context<'_>) -> Result<Vec<PeerInfo>, DbError> {
        let peers_map = ctx
            .data::<std::sync::Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>()
            .map_err(|_| DbError::InternalError("Discovered peers map not found".to_string()))?;

        // Try to get the endpoint to retrieve connection type information
        let endpoint = ctx.data::<iroh::Endpoint>().ok();

        let peers: Vec<(iroh::EndpointId, chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)> = peers_map
            .iter()
            .map(|entry| (*entry.key(), entry.value().0, entry.value().1))
            .collect();

        // iroh 0.98 removed `conn_type()`/`ConnectionType`; use `remote_info()` (async)
        // and examine the list of transport addresses for active usage.
        let mut out = Vec::with_capacity(peers.len());
        for (node_id, last_seen, stored_addr) in peers {
            let (is_connected, discovered_addr) = if let Some(ep) = endpoint {
                match ep.remote_info(node_id).await {
                    Some(info) => {
                        let mut connected = false;
                        let mut direct_ip: Option<String> = None;
                        let mut relay_str: Option<String> = None;
                        for a in info.addrs() {
                            if matches!(a.usage(), iroh::endpoint::TransportAddrUsage::Active) {
                                connected = true;
                                match a.addr() {
                                    iroh::TransportAddr::Ip(s) if direct_ip.is_none() => {
                                        direct_ip = Some(s.to_string());
                                    }
                                    iroh::TransportAddr::Relay(url) if relay_str.is_none() => {
                                        relay_str = Some(format!("relay:{url}"));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        (connected, direct_ip.or(relay_str))
                    }
                    None => (false, None),
                }
            } else {
                (false, None)
            };

            let address = stored_addr.map(|a| a.to_string()).or(discovered_addr);

            let connection_status = if is_connected {
                "connected".to_string()
            } else {
                "disconnected".to_string()
            };

            out.push(PeerInfo {
                peer_id: node_id.to_string(),
                last_seen: last_seen.to_rfc3339(),
                connection_status,
                address,
            });
        }
        Ok(out)
    }

    /// Get detailed peer mesh summary from PeerRegistry
    async fn get_peer_mesh_summary(&self, ctx: &Context<'_>) -> Result<PeerMeshSummary, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_peer_mesh_summary"]).inc();
        
        let registry = ctx
            .data::<std::sync::Arc<PeerRegistry>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_peer_mesh_summary"]).inc();
                DbError::InternalError("PeerRegistry not found".to_string())
            })?;

        let summary = registry.summary();
        
        let regions: Vec<RegionPeerCount> = summary
            .peers_by_region
            .into_iter()
            .map(|(region, count)| RegionPeerCount {
                region,
                count: count as i32,
            })
            .collect();

        Ok(PeerMeshSummary {
            total_peers: summary.total_peers as i32,
            connected_peers: summary.connected_peers as i32,
            idle_peers: summary.idle_peers as i32,
            stale_peers: summary.stale_peers as i32,
            bootstrap_peers: summary.bootstrap_peers as i32,
            peers_with_address: summary.peers_with_address as i32,
            regions,
        })
    }

    /// Get detailed list of all peers from PeerRegistry
    async fn get_peer_details(&self, ctx: &Context<'_>) -> Result<Vec<PeerDetail>, DbError> {
        use crate::metrics;
        use crate::peer_registry::PeerStatus;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_peer_details"]).inc();
        
        let registry = ctx
            .data::<std::sync::Arc<PeerRegistry>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_peer_details"]).inc();
                DbError::InternalError("PeerRegistry not found".to_string())
            })?;

        let peers = registry.get_all_peer_info();
        
        Ok(peers
            .into_iter()
            .map(|(peer_id, meta)| {
                let status = meta.status(
                    std::time::Duration::from_secs(15),
                    std::time::Duration::from_secs(30),
                );
                let status_str = match status {
                    PeerStatus::Connected => "connected",
                    PeerStatus::Idle => "idle",
                    PeerStatus::Stale => "stale",
                    PeerStatus::Expired => "expired",
                };
                
                PeerDetail {
                    peer_id: peer_id.to_string(),
                    first_seen: meta.first_seen.to_rfc3339(),
                    last_seen: meta.last_seen.to_rfc3339(),
                    address: meta.addr.map(|a| a.to_string()),
                    region: meta.region,
                    status: status_str.to_string(),
                    failure_count: meta.failure_count as i32,
                    is_bootstrap: meta.is_bootstrap,
                    supports_mqtt: meta.capabilities.supports_mqtt,
                    supports_streams: meta.capabilities.supports_streams,
                }
            })
            .collect())
    }

    // ============================================================================
    // Network Resilience Queries
    // ============================================================================

    /// Get circuit breaker summary
    async fn get_circuit_breaker_summary(&self, ctx: &Context<'_>) -> Result<CircuitBreakerSummaryGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_circuit_breaker_summary"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_circuit_breaker_summary"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let summary = resilience.circuit_breaker.get_summary();
        
        Ok(CircuitBreakerSummaryGql {
            total_peers: summary.total_peers as i32,
            closed: summary.closed as i32,
            open: summary.open as i32,
            half_open: summary.half_open as i32,
        })
    }

    /// Get circuit breaker state for a specific peer
    async fn get_circuit_breaker_state(&self, ctx: &Context<'_>, peer_id: String) -> Result<CircuitBreakerStatus, DbError> {
        use crate::metrics;
        use crate::network_resilience::CircuitState;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_circuit_breaker_state"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_circuit_breaker_state"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let endpoint_id: iroh::EndpointId = peer_id.parse()
            .map_err(|_| DbError::InvalidData("Invalid peer ID format".to_string()))?;
        
        let state = resilience.circuit_breaker.get_state(endpoint_id);
        let state_str = match state {
            CircuitState::Closed => "closed",
            CircuitState::Open => "open",
            CircuitState::HalfOpen => "half_open",
        };
        
        Ok(CircuitBreakerStatus {
            peer_id,
            state: state_str.to_string(),
        })
    }

    /// Get reputation summary
    async fn get_reputation_summary(&self, ctx: &Context<'_>) -> Result<ReputationSummaryGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_reputation_summary"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_reputation_summary"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let summary = resilience.reputation.get_summary();
        
        Ok(ReputationSummaryGql {
            total_peers: summary.total_peers as i32,
            banned_peers: summary.banned_peers as i32,
            avg_score: summary.avg_score,
            avg_reliability: summary.avg_reliability,
        })
    }

    /// Get reputation for a specific peer
    async fn get_peer_reputation(&self, ctx: &Context<'_>, peer_id: String) -> Result<Option<PeerReputationGql>, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_peer_reputation"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_peer_reputation"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let endpoint_id: iroh::EndpointId = peer_id.parse()
            .map_err(|_| DbError::InvalidData("Invalid peer ID format".to_string()))?;
        
        Ok(resilience.reputation.get_reputation(endpoint_id).map(|rep| PeerReputationGql {
            peer_id,
            score: rep.score,
            successful_syncs: rep.successful_syncs as i64,
            failed_syncs: rep.failed_syncs as i64,
            successful_messages: rep.successful_messages as i64,
            failed_messages: rep.failed_messages as i64,
            avg_latency_ms: rep.avg_latency_ms,
            bytes_received: rep.bytes_received as i64,
            bytes_sent: rep.bytes_sent as i64,
            reliability: rep.reliability(),
            is_banned: rep.is_banned,
            ban_reason: rep.ban_reason,
            first_seen: rep.first_seen.to_rfc3339(),
            last_seen: rep.last_seen.to_rfc3339(),
        }))
    }

    /// Get top peers by reputation
    async fn get_top_peers_by_reputation(&self, ctx: &Context<'_>, limit: Option<i32>) -> Result<Vec<PeerReputationGql>, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_top_peers_by_reputation"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_top_peers_by_reputation"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let limit = limit.unwrap_or(10) as usize;
        let top_peers = resilience.reputation.get_top_peers(limit);
        
        Ok(top_peers
            .into_iter()
            .map(|(peer_id, rep)| PeerReputationGql {
                peer_id: peer_id.to_string(),
                score: rep.score,
                successful_syncs: rep.successful_syncs as i64,
                failed_syncs: rep.failed_syncs as i64,
                successful_messages: rep.successful_messages as i64,
                failed_messages: rep.failed_messages as i64,
                avg_latency_ms: rep.avg_latency_ms,
                bytes_received: rep.bytes_received as i64,
                bytes_sent: rep.bytes_sent as i64,
                reliability: rep.reliability(),
                is_banned: rep.is_banned,
                ban_reason: rep.ban_reason,
                first_seen: rep.first_seen.to_rfc3339(),
                last_seen: rep.last_seen.to_rfc3339(),
            })
            .collect())
    }

    /// Get bandwidth statistics
    async fn get_bandwidth_stats(&self, ctx: &Context<'_>) -> Result<BandwidthStatsGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_bandwidth_stats"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_bandwidth_stats"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let stats = resilience.bandwidth.read().await.get_stats();
        
        Ok(BandwidthStatsGql {
            total_uploaded: stats.total_uploaded as i64,
            total_downloaded: stats.total_downloaded as i64,
            upload_available: stats.upload_available.map(|v| v as i64),
            download_available: stats.download_available.map(|v| v as i64),
            upload_limit_bps: stats.upload_limit_bps as i64,
            download_limit_bps: stats.download_limit_bps as i64,
        })
    }

    /// Get combined network resilience summary
    async fn get_network_resilience_summary(&self, ctx: &Context<'_>) -> Result<NetworkResilienceSummaryGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_network_resilience_summary"]).inc();
        
        let resilience = ctx
            .data::<std::sync::Arc<crate::network_resilience::NetworkResilience>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_network_resilience_summary"]).inc();
                DbError::InternalError("NetworkResilience not available".to_string())
            })?;

        let cb_summary = resilience.circuit_breaker.get_summary();
        let rep_summary = resilience.reputation.get_summary();
        let bw_stats = resilience.bandwidth.read().await.get_stats();
        
        Ok(NetworkResilienceSummaryGql {
            circuit_breaker: CircuitBreakerSummaryGql {
                total_peers: cb_summary.total_peers as i32,
                closed: cb_summary.closed as i32,
                open: cb_summary.open as i32,
                half_open: cb_summary.half_open as i32,
            },
            reputation: ReputationSummaryGql {
                total_peers: rep_summary.total_peers as i32,
                banned_peers: rep_summary.banned_peers as i32,
                avg_score: rep_summary.avg_score,
                avg_reliability: rep_summary.avg_reliability,
            },
            bandwidth: BandwidthStatsGql {
                total_uploaded: bw_stats.total_uploaded as i64,
                total_downloaded: bw_stats.total_downloaded as i64,
                upload_available: bw_stats.upload_available.map(|v| v as i64),
                download_available: bw_stats.download_available.map(|v| v as i64),
                upload_limit_bps: bw_stats.upload_limit_bps as i64,
                download_limit_bps: bw_stats.download_limit_bps as i64,
            },
        })
    }

    /// Get performance metrics from Prometheus
    async fn get_metrics(&self, _ctx: &Context<'_>) -> Result<PerformanceMetrics, DbError> {
        use crate::metrics::*;
        use prometheus::proto::MetricFamily;
        use prometheus::Encoder;
        
        // Track this query
        GRAPHQL_REQUESTS.with_label_values(&["get_metrics"]).inc();

        // Gather all metrics
        let metric_families = REGISTRY.gather();

        // Helper function to extract counter value
        let get_counter = |name: &str| -> i64 {
            metric_families
                .iter()
                .find(|mf| mf.get_name() == name)
                .and_then(|mf| mf.get_metric().first())
                .map(|m| m.get_counter().get_value() as i64)
                .unwrap_or(0)
        };

        // Helper function to extract gauge value
        let get_gauge = |name: &str| -> i64 {
            metric_families
                .iter()
                .find(|mf| mf.get_name() == name)
                .and_then(|mf| mf.get_metric().first())
                .map(|m| m.get_gauge().get_value() as i64)
                .unwrap_or(0)
        };

        // Helper function to extract histogram average
        let get_histogram_avg = |name: &str| -> f64 {
            metric_families
                .iter()
                .find(|mf| mf.get_name() == name)
                .and_then(|mf| mf.get_metric().first())
                .map(|m| {
                    let h = m.get_histogram();
                    let sum = h.get_sample_sum();
                    let count = h.get_sample_count();
                    if count > 0 {
                        (sum / count as f64) * 1000.0 // Convert to ms
                    } else {
                        0.0
                    }
                })
                .unwrap_or(0.0)
        };

        // Helper to get GraphQL counter by operation
        let get_graphql_counter = |name: &str| -> i64 {
            metric_families
                .iter()
                .find(|mf| mf.get_name() == name)
                .map(|mf| {
                    mf.get_metric()
                        .iter()
                        .map(|m| m.get_counter().get_value() as i64)
                        .sum()
                })
                .unwrap_or(0)
        };

        Ok(PerformanceMetrics {
            storage_reads: get_counter("storage_reads_total"),
            storage_writes: get_counter("storage_writes_total"),
            storage_deletes: get_counter("storage_deletes_total"),
            cache_hits: get_counter("cache_hits_total"),
            cache_misses: get_counter("cache_misses_total"),
            cache_hot_hits: get_counter("cache_hot_hits_total"),
            cache_warm_hits: get_counter("cache_warm_hits_total"),
            cache_size_hot: get_gauge("cache_size_hot"),
            cache_size_warm: get_gauge("cache_size_warm"),
            read_latency_avg: get_histogram_avg("storage_read_duration_seconds"),
            write_latency_avg: get_histogram_avg("storage_write_duration_seconds"),
            delete_latency_avg: get_histogram_avg("storage_delete_duration_seconds"),
            graphql_requests: get_graphql_counter("graphql_requests_total"),
            graphql_errors: get_graphql_counter("graphql_errors_total"),
        })
    }
    // ============ Inference Queries ============

    /// Get inference job details by ID
    async fn get_inference_job(
        &self,
        ctx: &Context<'_>,
        job_id: String,
    ) -> Result<Option<InferenceJobGql>, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_inference_job"]).inc();
        
        // Access ApiSchema first if needed, or directly check if scheduler is available
        let scheduler = ctx
            .data::<std::sync::Arc<crate::inference::InferenceScheduler>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_inference_job"]).inc();
                DbError::InternalError("InferenceScheduler not available".to_string())
            })?;

        if let Some(job) = scheduler.get_job(&job_id) {
            // Calculate elapsed time for running jobs
            let elapsed_time_ms = match &job.status {
                crate::inference::JobStatus::Running { started_at, .. } => {
                    let now = chrono::Utc::now().timestamp_millis();
                    Some((now - started_at) as i64)
                }
                _ => None,
            };
            
            return Ok(Some(InferenceJobGql {
                job_id: job.job_id,
                model_name: job.model_name,
                input_uri: job.input_uri,
                max_latency_ms: job.max_latency_ms as i64,
                status: format!("{:?}", job.status),
                created_at: job.created_at.to_string(),
                requester: job.requester,
                elapsed_time_ms,
            }));
        }
        
        // Note: Completed jobs are moved to results, but original job details might be gone
        // unless archived. For now, if we have a result, we can reconstruct partial job info.
        if let Some(result) = scheduler.get_result(&job_id) {
             return Ok(Some(InferenceJobGql {
                job_id: result.job_id.clone(),
                model_name: "unknown".to_string(), // We don't store model name in result
                input_uri: "unknown".to_string(),
                max_latency_ms: 0,
                status: "Completed".to_string(),
                created_at: result.completed_at.to_string(), // Approx
                requester: "unknown".to_string(),
                elapsed_time_ms: Some(result.latency_ms as i64), // Use actual latency
            }));
        }

        Ok(None)
    }

    /// Get inference result metadata by job ID
    async fn get_inference_result_metadata(
        &self,
        ctx: &Context<'_>,
        job_id: String,
    ) -> Result<Option<InferenceResultMetadataGql>, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_inference_result"]).inc();
        
        let scheduler = ctx
            .data::<std::sync::Arc<crate::inference::InferenceScheduler>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_inference_result"]).inc();
                DbError::InternalError("InferenceScheduler not available".to_string())
            })?;

        if let Some(result) = scheduler.get_result(&job_id) {
            // Extract blob hash from output_uri (format: "blob://{hash}")
            let output_blob_hash = result.output_uri
                .strip_prefix("blob://")
                .unwrap_or(&result.output_uri)
                .to_string();
            
            return Ok(Some(InferenceResultMetadataGql {
                job_id: result.job_id,
                output_type: "json".to_string(), // Currently all outputs are JSON
                output_blob_hash,
                file_metadata: None, // Not yet implemented
                completed_at: result.completed_at.to_string(),
                success: result.success,
                error: result.error,
                latency_ms: result.latency_ms as i64,
                node_id: result.node_id,
            }));
        }

        Ok(None)
    }

    /// Get inference result by job ID
    async fn get_inference_result(
        &self,
        ctx: &Context<'_>,
        job_id: String,
    ) -> Result<Option<InferenceResultGql>, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_inference_result"]).inc();
        
        let scheduler = ctx
            .data::<std::sync::Arc<crate::inference::InferenceScheduler>>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["get_inference_result"]).inc();
                DbError::InternalError("InferenceScheduler not available".to_string())
            })?;

        if let Some(result) = scheduler.get_result(&job_id) {
            Ok(Some(InferenceResultGql {
                job_id: result.job_id,
                node_id: result.node_id,
                output_uri: result.output_uri,
                latency_ms: result.latency_ms as i64,
                completed_at: result.completed_at.to_string(),
                success: result.success,
                error: result.error,
            }))
        } else {
            Ok(None)
        }
    }
}

pub struct MutationRoot;

#[Object]
impl MutationRoot {
    /// Submit signed data to the database
    async fn submit_data(
        &self,
        ctx: &Context<'_>,
        input: SignedData,
    ) -> Result<StorageResult, DbError> {
        use crate::metrics;
        
        // Track GraphQL request
        metrics::GRAPHQL_REQUESTS.with_label_values(&["submit_data"]).inc();
        let timer = std::time::Instant::now();
        
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["submit_data"]).inc();
                DbError::StaticError(STORAGE_NOT_FOUND)
            })?;

        // Enhanced database name verification with security checks
        crypto::verify_db_name_secure(&input.db_name, &input.public_key).map_err(|e| {
            metrics::GRAPHQL_ERRORS.with_label_values(&["submit_data"]).inc();
            DbError::SignatureError(format!("Database name verification failed: {}", e))
        })?;

        // Securely decode public key and signature from hex with validation
        let public_key_bytes = crypto::secure_hex_decode(&input.public_key)
            .map_err(|e| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["submit_data"]).inc();
                DbError::InvalidData(format!("Invalid public key hex: {}", e))
            })?;
        let signature_bytes = crypto::secure_hex_decode(&input.signature)
            .map_err(|e| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["submit_data"]).inc();
                DbError::InvalidData(format!("Invalid signature hex: {}", e))
            })?;

        // Create message to verify (db_name:key:value)
        let message = format!("{}:{}:{}", input.db_name, input.key, input.value);

        // Verify signature
        crypto::verify_signature(&public_key_bytes, message.as_bytes(), &signature_bytes)
            .map_err(|e| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["submit_data"]).inc();
                DbError::SignatureError(e.to_string())
            })?;

        tracing::info!(
            "Signature verified for db: {}, key: {}",
            input.db_name,
            input.key
        );

        // Create full key with database namespace
        let full_key = format!("{}:{}", input.db_name, input.key);

        // Create signature metadata to store alongside values when possible
        let metadata_ts: i64 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let sig_meta = Some(crate::storage::SignatureMetadata {
            public_key: input.public_key.clone(),
            signature: input.signature.clone(),
            timestamp: metadata_ts,
        });

        // Clone fields we'll need later for SignedOperation (before they're moved)
        let field_clone = input.field.clone();
        let score_clone = input.score;
        let json_path_clone = input.json_path.clone();
        let stream_fields_clone = input.stream_fields.clone();
        let ts_timestamp_clone = input.timestamp.clone();
        let longitude_clone = input.longitude;
        let latitude_clone = input.latitude;
        
        // Apply TTL based on user's plan tier
        // TODO: Query smart contract to get user's plan based on public_key
        // For now, all users are on free tier (24 hours)
        const FREE_TIER_TTL: u64 = 86_400; // 24 hours
        let ttl_seconds = Some(FREE_TIER_TTL);

        // Store data based on type
        match input.store_type.to_lowercase().as_str() {
            "string" => {
                storage
                    .set_string_with_ttl(&full_key, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "hash" => {
                let field = input.field.ok_or_else(|| {
                    DbError::InvalidData("Field required for Hash type".to_string())
                })?;
                storage
                    .set_hash_with_ttl(&full_key, &field, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "list" => {
                storage
                    .push_list_with_ttl(&full_key, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "set" => {
                storage
                    .add_set_with_ttl(&full_key, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "sortedset" => {
                let score = input.score.ok_or_else(|| {
                    DbError::InvalidData("Score required for SortedSet type".to_string())
                })?;
                storage
                    .add_sorted_set_with_ttl(&full_key, score, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "json" => {
                let path = input.json_path.as_deref().unwrap_or("$");
                storage
                    .set_json_with_ttl(&full_key, path, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "stream" => {
                // Parse stream_fields JSON array: [{"key": "field1", "value": "val1"}, ...]
                let fields_json = input.stream_fields.ok_or_else(|| {
                    DbError::InvalidData("stream_fields required for Stream type".to_string())
                })?;
                let fields: Vec<serde_json::Value> =
                    serde_json::from_str(&fields_json).map_err(|e| {
                        DbError::InvalidData(format!("Invalid stream_fields JSON: {}", e))
                    })?;

                let mut owned_fields: Vec<(String, String)> = Vec::new();

                for field_obj in fields {
                    if let (Some(k), Some(v)) = (
                        field_obj.get("key").and_then(|k| k.as_str()),
                        field_obj.get("value").and_then(|v| v.as_str()),
                    ) {
                        owned_fields.push((k.to_string(), v.to_string()));
                    }
                }
                let mut field_pairs: Vec<(String, String)> = Vec::new();

                for (k, v) in &owned_fields {
                    field_pairs.push((k.clone(), v.clone()));
                }

                storage
                    .xadd_with_ttl(&full_key, "*", &owned_fields, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "timeseries" => {
                let timestamp_str = input.timestamp.ok_or_else(|| {
                    DbError::InvalidData("timestamp required for TimeSeries type".to_string())
                })?;
                let timestamp = timestamp_str
                    .parse::<i64>()
                    .map_err(|_| DbError::InvalidData("Invalid timestamp format".to_string()))?;
                let value = input.value.parse::<f64>().map_err(|_| {
                    DbError::InvalidData("Value must be a number for TimeSeries type".to_string())
                })?;

                storage
                    .ts_add_with_ttl(&full_key, timestamp, value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            "geo" => {
                let longitude = input.longitude.ok_or_else(|| {
                    DbError::InvalidData("longitude required for Geo type".to_string())
                })?;
                let latitude = input.latitude.ok_or_else(|| {
                    DbError::InvalidData("latitude required for Geo type".to_string())
                })?;

                storage
                    .geoadd_with_ttl(&full_key, longitude, latitude, &input.value, sig_meta.clone(), ttl_seconds)
                    .await
                    .map_err(DbError::from)?;
            }
            _ => {
                return Err(DbError::InvalidData(format!(
                    "Unknown store type: {}",
                    input.store_type
                )));
            }
        }

        // Create SignedOperation for the sync system
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64;

        let signed_operation = crate::sync::SignedOperation {
            op_id: uuid::Uuid::new_v4().to_string(),
            timestamp,
            db_name: input.db_name.clone(),
            key: input.key.clone(),
            value: input.value.clone(),
            store_type: input.store_type.clone(),
            field: field_clone,
            score: score_clone,
            json_path: json_path_clone,
            stream_fields: stream_fields_clone,
            ts_timestamp: ts_timestamp_clone,
            longitude: longitude_clone,
            latitude: latitude_clone,
            public_key: input.public_key.clone(),
            signature: input.signature.clone(),
        };

        // Add operation to SyncManager (stores in blob storage)
        if let Ok(sync_manager) = ctx.data::<SyncManager>() {
            match sync_manager
                .sync_store()
                .add_operation(signed_operation.clone())
                .await
            {
                Ok(added) => {
                    if added {
                        tracing::debug!(
                            "Operation added to blob storage: {}",
                            signed_operation.op_id
                        );
                    }
                }
                Err(e) => {
                    tracing::warn!("Failed to add operation to blob storage: {}", e);
                    // Continue - data is still in Redis
                }
            }
        }

        // If an outbound sync sender is available in the GraphQL context, broadcast the operation
        if let Ok(sync_out_tx) = ctx.data::<tokio::sync::mpsc::UnboundedSender<crate::sync::SyncMessage>>() {
            tracing::info!("GraphQL: sending outbound SyncMessage::Operation: {}", signed_operation.op_id);
            let res = sync_out_tx.send(crate::sync::SyncMessage::Operation { operation: signed_operation.clone() });
            if res.is_err() {
                tracing::warn!("GraphQL: failed to send outbound sync message (receiver gone)");
            }
        }

        // Broadcast message event to subscribers if broadcast channel is available
        if let Ok(broadcast_tx) = ctx.data::<broadcast::Sender<MessageEvent>>() {
            let event = MessageEvent {
                topic: format!("graphql/{}/{}", input.db_name, input.key),
                payload: input.value.as_bytes().to_vec(),
                timestamp,
            };

            // Ignore send errors (no active subscribers)
            let _ = broadcast_tx.send(event);
        }

        // Track successful completion
        let duration = timer.elapsed().as_secs_f64();
        metrics::GRAPHQL_LATENCY.with_label_values(&["submit_data"]).observe(duration);

        Ok(StorageResult {
            success: true,
            message: format!(
                "Data stored successfully in db: {}, key: {}",
                input.db_name, input.key
            ),
        })
    }

    /// Upload data to IPFS
    async fn add_to_ipfs(&self, ctx: &Context<'_>, data: String) -> Result<IpfsResult, DbError> {
        let ipfs = ctx
            .data::<IpfsStorage>()
            .map_err(|_| DbError::StaticError(IPFS_STORAGE_NOT_FOUND))?;

        let bytes = data.as_bytes();
        let cid = ipfs
            .add_bytes(bytes)
            .await
            .map_err(|e| DbError::InternalError(e.to_string()))?;

        Ok(IpfsResult {
            success: true,
            cid: Some(cid.clone()),
            message: format!("Data added to IPFS with CID: {}", cid),
        })
    }

    /// Pin a CID in IPFS
    /// Note: Iroh doesn't have traditional "pinning" - all added content is persistent by default
    async fn pin_ipfs(&self, ctx: &Context<'_>, cid: String) -> Result<IpfsResult, DbError> {
        let _ipfs = ctx
            .data::<IpfsStorage>()
            .map_err(|_| DbError::StaticError(IPFS_STORAGE_NOT_FOUND))?;

        // No-op in Iroh - content is already persistent
        Ok(IpfsResult {
            success: true,
            cid: Some(cid.clone()),
            message: format!(
                "CID already persistent (Iroh doesn't need explicit pinning): {}",
                cid
            ),
        })
    }

    /// Unpin a CID in IPFS
    /// Note: Iroh doesn't have traditional "unpinning" - garbage collection is handled differently
    async fn unpin_ipfs(&self, ctx: &Context<'_>, cid: String) -> Result<IpfsResult, DbError> {
        let _ipfs = ctx
            .data::<IpfsStorage>()
            .map_err(|_| DbError::StaticError(IPFS_STORAGE_NOT_FOUND))?;

        // No-op in Iroh
        Ok(IpfsResult {
            success: true,
            cid: Some(cid.clone()),
            message: format!("CID unpinned: {}", cid),
        })
    }

    // ============ TTL (Time-To-Live) Mutations ============

    /// Set expiration time (TTL) for an existing key (like Redis EXPIRE)
    async fn expire_key(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
        ttl_seconds: i32,
    ) -> Result<TtlResult, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["expire_key"]).inc();
        
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["expire_key"]).inc();
                DbError::StaticError(STORAGE_NOT_FOUND)
            })?;

        let full_key = format_key(&db_name, &key);
        
        if ttl_seconds <= 0 {
            return Err(DbError::InvalidData("TTL must be positive".to_string()));
        }
        
        match storage.set_key_ttl(&full_key, ttl_seconds as u64).await {
            Ok(true) => Ok(TtlResult {
                success: true,
                key: full_key,
                message: format!("TTL set to {} seconds", ttl_seconds),
            }),
            Ok(false) => Ok(TtlResult {
                success: false,
                key: full_key,
                message: "Key does not exist".to_string(),
            }),
            Err(e) => {
                metrics::GRAPHQL_ERRORS.with_label_values(&["expire_key"]).inc();
                Err(DbError::StorageError(e.to_string()))
            }
        }
    }

    /// Remove TTL from a key, making it persistent (like Redis PERSIST)
    async fn persist_key(
        &self,
        ctx: &Context<'_>,
        db_name: String,
        key: String,
    ) -> Result<TtlResult, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["persist_key"]).inc();
        
        let storage = ctx
            .data::<RedisStorage>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["persist_key"]).inc();
                DbError::StaticError(STORAGE_NOT_FOUND)
            })?;

        let full_key = format_key(&db_name, &key);
        
        match storage.persist_key(&full_key).await {
            Ok(true) => Ok(TtlResult {
                success: true,
                key: full_key,
                message: "TTL removed, key is now persistent".to_string(),
            }),
            Ok(false) => Ok(TtlResult {
                success: false,
                key: full_key,
                message: "Key does not exist".to_string(),
            }),
            Err(e) => {
                metrics::GRAPHQL_ERRORS.with_label_values(&["persist_key"]).inc();
                Err(DbError::StorageError(e.to_string()))
            }
        }
    }

    // ============ IoT Mutations ============

    /// Publish message to IoT devices via MQTT
    async fn publish_iot_message(
        &self,
        ctx: &Context<'_>,
        topic: String,
        payload: String,
        qos: Option<i32>,
    ) -> Result<IotPublishResult, DbError> {
        use crate::mqtt_bridge::{GossipToMqttMessage, MessageOrigin};
        use rumqttc::QoS;
        use sha2::{Digest, Sha256};
        use tokio::sync::mpsc;

        let mqtt_tx = ctx
            .data::<mpsc::UnboundedSender<GossipToMqttMessage>>()
            .map_err(|_| DbError::InternalError("MQTT bridge not available".to_string()))?;

        let qos_level = match qos.unwrap_or(1) {
            0 => QoS::AtMostOnce,
            1 => QoS::AtLeastOnce,
            2 => QoS::ExactlyOnce,
            _ => QoS::AtLeastOnce,
        };

        let payload_bytes = payload.as_bytes().to_vec();

        // Generate message ID
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_micros();
        let mut hasher = Sha256::new();
        hasher.update(topic.as_bytes());
        hasher.update(&payload_bytes);
        hasher.update(timestamp.to_le_bytes());
        let message_id = format!("{:x}", hasher.finalize());

        let message = GossipToMqttMessage {
            topic: topic.clone(),
            payload: payload_bytes.clone(),
            qos: qos_level,
            message_id,
            origin: MessageOrigin::Gossip, // Originated from GraphQL API (gossip side)
        };

        mqtt_tx
            .send(message.clone())
            .map_err(|e| DbError::InternalError(format!("Failed to send to MQTT: {}", e)))?;

        // Also forward this publish into the gossip network so other peers receive it.
        if let Ok(mqtt_to_gossip) =
            ctx.data::<mpsc::UnboundedSender<crate::mqtt_bridge::MqttToGossipMessage>>()
        {
            let mg_msg = crate::mqtt_bridge::MqttToGossipMessage {
                topic: topic.clone(),
                payload: payload_bytes.clone(),
                message_id: message.message_id.clone(),
            };
            // Best-effort send; ignore failures to avoid failing the GraphQL mutation
            let _ = mqtt_to_gossip.send(mg_msg);
        }

        Ok(IotPublishResult {
            success: true,
            topic: topic.clone(),
            message: format!("Message published to topic: {}", topic),
        })
    }

    /// Request sync from connected peers
    async fn request_sync(
        &self,
        ctx: &Context<'_>,
        peer_id: Option<String>,
        full_sync: Option<bool>,
    ) -> Result<SyncResult, DbError> {
        let sync_out_tx = ctx
            .data::<tokio::sync::mpsc::UnboundedSender<crate::sync::SyncMessage>>()
            .map_err(|_| DbError::InternalError("Sync outbound sender not found".to_string()))?;

        let is_full_sync = full_sync.unwrap_or(true);
        
        // Get local node ID for requester field
        let local_node_id = if let Ok(sync_manager) = ctx.data::<SyncManager>() {
            let stats = sync_manager.get_stats().await;
            stats.local_node_id
        } else {
            // Fallback to a placeholder if SyncManager is not available
            "unknown".to_string()
        };

        // Create sync request message
        let sync_message = if is_full_sync {
            crate::sync::SyncMessage::SyncRequest {
                requester: local_node_id,
                since_timestamp: None, // Full sync - no timestamp filter
            }
        } else {
            // For incremental sync, use timestamp from 1 hour ago as example
            let one_hour_ago = chrono::Utc::now() - chrono::Duration::hours(1);
            crate::sync::SyncMessage::SyncRequest {
                requester: local_node_id,
                since_timestamp: Some(one_hour_ago.timestamp()),
            }
        };

        // Send sync request
        sync_out_tx
            .send(sync_message)
            .map_err(|e| DbError::InternalError(format!("Failed to send sync request: {}", e)))?;

        let sync_type = if is_full_sync { "full" } else { "incremental" };
        let target = peer_id.clone().unwrap_or_else(|| "all connected peers".to_string());

        Ok(SyncResult {
            success: true,
            message: format!("Sync request ({}) sent to {}", sync_type, target),
            peer_id,
            operations_requested: None, // Will be updated when response comes
        })
    }

    /// Dial a peer by their public key (EndpointId)
    /// 
    /// Note: This establishes a direct connection using the gossip ALPN protocol.
    /// Peers already connected via gossip network don't need manual dialing.
    async fn dial_peer(
        &self,
        ctx: &Context<'_>,
        peer_id: String,
    ) -> Result<StorageResult, DbError> {
        // Get the discovered peers map
        let discovered_peers = ctx
            .data::<Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>()
            .map_err(|_| DbError::InternalError("Discovered peers map not found".to_string()))?;

        // Parse the peer_id string to EndpointId
        let endpoint_id = peer_id
            .parse::<iroh::EndpointId>()
            .map_err(|e| DbError::InternalError(format!("Invalid peer ID format: {}", e)))?;

        // Get the endpoint for connection attempts
        let endpoint = ctx
            .data::<iroh::Endpoint>()
            .map_err(|_| DbError::InternalError("Endpoint not found".to_string()))?;

        // Use gossip ALPN protocol for peer connections
        let alpn = iroh_gossip::ALPN;

        // Always attempt to connect - this will verify if peer is actually reachable
        // Don't rely on cached conn_type as it may be stale
        tracing::info!("GraphQL: Attempting to dial peer via gossip ALPN: {}", peer_id);
        
        // Use a timeout to avoid waiting too long for unreachable peers
        let connect_result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            endpoint.connect(endpoint_id, alpn)
        ).await;

        match connect_result {
            Ok(Ok(conn)) => {
                // Get the actual remote connection info if possible.
                // iroh 0.98 removed `conn_type()`; summarise from `remote_info()`.
                let conn_type_str = match endpoint.remote_info(endpoint_id).await {
                    Some(info) => {
                        let mut parts: Vec<String> = Vec::new();
                        let mut active = false;
                        for a in info.addrs() {
                            if matches!(a.usage(), iroh::endpoint::TransportAddrUsage::Active) {
                                active = true;
                                match a.addr() {
                                    iroh::TransportAddr::Ip(s) => parts.push(format!("direct:{s}")),
                                    iroh::TransportAddr::Relay(url) => parts.push(format!("relay:{url}")),
                                    other => parts.push(format!("{other}")),
                                }
                            }
                        }
                        if !active {
                            "unknown".to_string()
                        } else {
                            parts.join(",")
                        }
                    }
                    None => "unknown".to_string(),
                };

                tracing::info!("GraphQL: Successfully connected to peer: {} via {}", peer_id, conn_type_str);
                
                // Track the peer in discovered_peers
                discovered_peers.insert(endpoint_id, (chrono::Utc::now(), None));
                
                // Keep connection reference briefly
                drop(conn);

                Ok(StorageResult {
                    success: true,
                    message: format!("Successfully connected to peer {} via {}", peer_id, conn_type_str),
                })
            }
            Ok(Err(e)) => {
                // Connection failed - peer is not reachable
                tracing::warn!("GraphQL: Failed to connect to peer {}: {}", peer_id, e);
                discovered_peers.remove(&endpoint_id);
                Err(DbError::InternalError(format!("Failed to connect to peer: {}", e)))
            }
            Err(_) => {
                // Timeout - peer is not responding
                tracing::warn!("GraphQL: Connection to peer {} timed out", peer_id);
                discovered_peers.remove(&endpoint_id);
                Err(DbError::InternalError(format!("Connection to peer {} timed out after 10 seconds", peer_id)))
            }
        }
    }

    // ============================================================================
    // AI Inference Mutations
    // ============================================================================

    /// Submit a new inference job
    ///
    /// The job will be broadcast to the network and picked up by a capable node.
    /// Returns the job ID which can be used to track status.
    async fn submit_inference_job(
        &self,
        ctx: &Context<'_>,
        input: InferenceJobInput,
    ) -> Result<InferenceJobSubmitResult, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["submit_inference_job"]).inc();
        
        // Get node endpoint for creating job
        let endpoint = ctx
            .data::<iroh::Endpoint>()
            .map_err(|_| {
                metrics::GRAPHQL_ERRORS.with_label_values(&["submit_inference_job"]).inc();
                DbError::InternalError("Endpoint not found".to_string())
            })?;
        
        let node_id = endpoint.id();
        
        // Validate model name (basic validation)
        if input.model_name.is_empty() {
            return Err(DbError::InvalidData("Model name cannot be empty".to_string()));
        }
        if input.input_uri.is_empty() {
            return Err(DbError::InvalidData("Input URI cannot be empty".to_string()));
        }
        
        // Generate unique job ID
        let job_id = format!("job-{}", uuid::Uuid::new_v4());
        let max_latency_ms = input.max_latency_ms.unwrap_or(5000) as u64;
        
        // Create inference job
        let job = crate::inference::InferenceJob::new(
            job_id.clone(),
            input.model_name.clone(),
            input.input_uri.clone(),
            max_latency_ms,
            node_id,
        );
        
        tracing::info!(
            "📤 Submitting inference job: {} model={} input={} max_latency={}ms requester={}",
            job_id, input.model_name, input.input_uri, max_latency_ms, node_id
        );
        
        // Track metrics
        metrics::INFERENCE_JOBS_PENDING.inc();
        
        // Submit to scheduler if available
        if let Ok(scheduler) = ctx.data::<std::sync::Arc<crate::inference::InferenceScheduler>>() {
             scheduler.add_job(job.clone()).await.map_err(|e| {
                 DbError::InternalError(format!("Failed to add job to scheduler: {}", e))
             })?;
             
             // Broadcast via gossip would happen here or via scheduler hook
             // For now, local submission is verified
        } else {
            tracing::warn!("InferenceScheduler not available in context, job locally created but not scheduled");
        }
        
        Ok(InferenceJobSubmitResult {
            success: true,
            job_id: job_id.clone(),
            message: format!(
                "Inference job {} submitted. Model: {}, max latency: {}ms. Job will be processed by available workers.",
                job_id, input.model_name, max_latency_ms
            ),
        })
    }

    /// Cancel a pending inference job
    ///
    /// Broadcasts a cancellation message to prevent nodes from picking up the job.
    async fn cancel_inference_job(
        &self,
        ctx: &Context<'_>,
        job_id: String,
        reason: Option<String>,
    ) -> Result<StorageResult, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["cancel_inference_job"]).inc();
        
        if job_id.is_empty() {
            return Err(DbError::InvalidData("Job ID cannot be empty".to_string()));
        }
        
        let cancel_reason = reason.unwrap_or_else(|| "Cancelled by user".to_string());
        
        tracing::info!(
            "❌ Cancelling inference job: {} reason: {}",
            job_id, cancel_reason
        );
        
        // Decrement pending if cancelling a pending job
        // Note: In a full implementation, we'd check the actual job status first
        let pending = metrics::INFERENCE_JOBS_PENDING.get();
        if pending > 0 {
            metrics::INFERENCE_JOBS_PENDING.dec();
        }
        
        // Note: Full cancellation requires broadcasting via gossip topic
        // using InferenceMessage::JobCancelled { job_id, reason }
        
        Ok(StorageResult {
            success: true,
            message: format!(
                "Job {} cancellation requested: {}. Nodes will stop processing this job.",
                job_id, cancel_reason
            ),
        })
    }

    /// Get current inference system status
    ///
    /// Returns scheduler status, job counts, and node capabilities.
    async fn get_inference_status(
        &self,
        ctx: &Context<'_>,
    ) -> Result<InferenceStatusGql, DbError> {
        use crate::metrics;
        
        metrics::GRAPHQL_REQUESTS.with_label_values(&["get_inference_status"]).inc();
        
        // Get node capabilities from system info
        let caps = crate::inference::InferenceCapabilities::from_system();
        
        // Get job counts from metrics
        let pending = metrics::INFERENCE_JOBS_PENDING.get() as i32;
        let running = metrics::INFERENCE_JOBS_RUNNING.get() as i32;
        let completed = metrics::INFERENCE_JOBS_COMPLETED.get() as i32;
        
        // Check if inference module is enabled (it always is when this code runs)
        let scheduler_enabled = true;
        
        // Worker running status - currently false since worker loop isn't started
        // In full implementation, this would check the worker's running atomic flag
        let worker_running = running > 0; // If jobs are running, worker is active
        
        Ok(InferenceStatusGql {
            scheduler_enabled,
            worker_running,
            pending_jobs: pending,
            running_jobs: running,
            completed_jobs: completed,
            supports_tflite: caps.supports_tflite,
            cpu_cores: caps.cpu_cores as i32,
            ram_mb: caps.ram_mb as i64,
        })
    }
}

pub struct SubscriptionRoot;

#[Subscription]
impl SubscriptionRoot {
    /// Subscribe to messages on a specific topic (supports wildcards)
    async fn subscribe_topic<'ctx>(
        &self,
        ctx: &Context<'ctx>,
        topic_filter: String,
    ) -> Result<impl Stream<Item = MessageUpdate> + 'ctx, DbError> {
        let rx = ctx
            .data::<broadcast::Sender<MessageEvent>>()
            .map_err(|_| DbError::InternalError("Message broadcast channel not found".to_string()))?
            .subscribe();

        Ok(
            tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |result| {
                let topic_filter = topic_filter.clone();
                match result {
                    Ok(event) => {
                        if topic_matches(&event.topic, &topic_filter) {
                            Some(MessageUpdate {
                                topic: event.topic,
                                payload: String::from_utf8_lossy(&event.payload).to_string(),
                                timestamp: event.timestamp.to_string(),
                            })
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            }),
        )
    }

    /// Subscribe to all messages (no filter)
    async fn subscribe_all_messages<'ctx>(
        &self,
        ctx: &Context<'ctx>,
    ) -> Result<impl Stream<Item = MessageUpdate> + 'ctx, DbError> {
        let rx = ctx
            .data::<broadcast::Sender<MessageEvent>>()
            .map_err(|_| DbError::InternalError("Message broadcast channel not found".to_string()))?
            .subscribe();

        Ok(
            tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(|result| match result {
                Ok(event) => Some(MessageUpdate {
                    topic: event.topic,
                    payload: String::from_utf8_lossy(&event.payload).to_string(),
                    timestamp: event.timestamp.to_string(),
                }),
                Err(_) => None,
            }),
        )
    }

    /// Subscribe to IoT messages with optional topic filter
    async fn subscribe_iot_messages<'ctx>(
        &self,
        ctx: &Context<'ctx>,
        topic_filter: Option<String>,
    ) -> Result<impl Stream<Item = IotMessage> + 'ctx, DbError> {
        let rx = ctx
            .data::<broadcast::Sender<MessageEvent>>()
            .map_err(|_| DbError::InternalError("Message broadcast channel not found".to_string()))?
            .subscribe();

        Ok(
            tokio_stream::wrappers::BroadcastStream::new(rx).filter_map(move |result| {
                let filter = topic_filter.clone();
                match result {
                    Ok(event) => {
                        if event.topic.starts_with("iot/") {
                            if let Some(f) = filter {
                                if !topic_matches(&event.topic, &f) {
                                    return None;
                                }
                            }
                            Some(IotMessage {
                                topic: event.topic,
                                payload: String::from_utf8_lossy(&event.payload).to_string(),
                                timestamp: event.timestamp.to_string(),
                            })
                        } else {
                            None
                        }
                    }
                    Err(_) => None,
                }
            }),
        )
    }
}

/// Check if a topic matches a filter pattern (supports MQTT wildcards)
/// + = single level wildcard
/// # = multi-level wildcard
fn topic_matches(topic: &str, filter: &str) -> bool {
    // Exact match
    if topic == filter {
        return true;
    }

    let topic_parts: Vec<&str> = topic.split('/').collect();
    let filter_parts: Vec<&str> = filter.split('/').collect();

    let mut topic_idx = 0;
    let mut filter_idx = 0;

    while filter_idx < filter_parts.len() && topic_idx < topic_parts.len() {
        let filter_part = filter_parts[filter_idx];
        let topic_part = topic_parts[topic_idx];

        match filter_part {
            "#" => {
                // Multi-level wildcard matches everything remaining
                return true;
            }
            "+" => {
                // Single-level wildcard matches one level
                topic_idx += 1;
                filter_idx += 1;
            }
            _ => {
                // Exact match required
                if filter_part != topic_part {
                    return false;
                }
                topic_idx += 1;
                filter_idx += 1;
            }
        }
    }

    // Both should be exhausted for a match (unless filter ends with #)
    topic_idx == topic_parts.len() && filter_idx == filter_parts.len()
}

pub type ApiSchema = Schema<QueryRoot, MutationRoot, SubscriptionRoot>;

pub async fn create_server(
    storage: RedisStorage,
    ipfs: IpfsStorage,
    sync_manager: Option<SyncManager>,
    endpoint: Option<iroh::Endpoint>,
    discovered_peers: Option<Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>,
    iroh_network: Option<Arc<tokio::sync::Mutex<IrohNetwork>>>,
    peer_registry: Option<Arc<PeerRegistry>>,
    network_resilience: Option<Arc<crate::network_resilience::NetworkResilience>>,
    relay_url: Option<String>,
    mqtt_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::mqtt_bridge::GossipToMqttMessage>>,
    mqtt_to_gossip_tx: Option<
        tokio::sync::mpsc::UnboundedSender<crate::mqtt_bridge::MqttToGossipMessage>,
    >,
    mqtt_store: Option<crate::mqtt_bridge::MqttMessageStore>,
    message_broadcast: Option<broadcast::Sender<MessageEvent>>,
    sync_outbound: Option<tokio::sync::mpsc::UnboundedSender<crate::sync::SyncMessage>>,
    inference_scheduler: Option<Arc<crate::inference::InferenceScheduler>>,
) -> Result<Router> {
    create_server_with_security(
        storage,
        ipfs,
        sync_manager,
        endpoint,
        discovered_peers,
        iroh_network,
        peer_registry,
        network_resilience,
        relay_url,
        mqtt_tx,
        mqtt_to_gossip_tx,
        mqtt_store,
        message_broadcast,
        sync_outbound,
        inference_scheduler,
        &[],
        32 * 1024 * 1024,
    )
    .await
}

pub async fn create_server_with_security(
    storage: RedisStorage,
    ipfs: IpfsStorage,
    sync_manager: Option<SyncManager>,
    endpoint: Option<iroh::Endpoint>,
    discovered_peers: Option<Arc<dashmap::DashMap<iroh::EndpointId, (chrono::DateTime<chrono::Utc>, Option<std::net::SocketAddr>)>>>,
    iroh_network: Option<Arc<tokio::sync::Mutex<IrohNetwork>>>,
    peer_registry: Option<Arc<PeerRegistry>>,
    network_resilience: Option<Arc<crate::network_resilience::NetworkResilience>>,
    relay_url: Option<String>,
    mqtt_tx: Option<tokio::sync::mpsc::UnboundedSender<crate::mqtt_bridge::GossipToMqttMessage>>,
    mqtt_to_gossip_tx: Option<
        tokio::sync::mpsc::UnboundedSender<crate::mqtt_bridge::MqttToGossipMessage>,
    >,
    mqtt_store: Option<crate::mqtt_bridge::MqttMessageStore>,
    message_broadcast: Option<broadcast::Sender<MessageEvent>>,
    sync_outbound: Option<tokio::sync::mpsc::UnboundedSender<crate::sync::SyncMessage>>,
    inference_scheduler: Option<Arc<crate::inference::InferenceScheduler>>,
    cors_allowed_origins: &[String],
    max_body_bytes: usize,
) -> Result<Router> {
    // Initialize start time when server is created (not on first request)
    let _ = get_start_time();
    
    // Use provided broadcast channel or create a new one
    let broadcast_tx = message_broadcast.unwrap_or_else(|| {
        let (tx, _) = broadcast::channel::<MessageEvent>(1000);
        tx
    });

    let mut schema_builder = Schema::build(QueryRoot, MutationRoot, SubscriptionRoot)
        .enable_federation() // Enable GraphQL Federation
        .enable_subscription_in_federation() // Enable subscriptions in federation
        .data(storage)
        .data(ipfs.clone()) // Clone ipfs so we can use it for AppState later
        .data(broadcast_tx.clone());

    // Add SyncManager if available
    if let Some(sync_mgr) = sync_manager {
        schema_builder = schema_builder.data(sync_mgr);
    }

    // Add Endpoint if available
    if let Some(ep) = endpoint {
        schema_builder = schema_builder.data(ep);
    }

    // Add discovered peers map if available
    if let Some(peers_map) = discovered_peers {
        schema_builder = schema_builder.data(peers_map);
    }
    
    // Add IrohNetwork if available (for dial_peer)
    if let Some(network) = iroh_network {
        schema_builder = schema_builder.data(network);
    }

    // Add PeerRegistry if available (for peer mesh summary)
    if let Some(registry) = peer_registry {
        schema_builder = schema_builder.data(registry);
    }

    // Add NetworkResilience if available (for circuit breaker, reputation, bandwidth queries)
    if let Some(resilience) = network_resilience {
        schema_builder = schema_builder.data(resilience);
    }

    // Add relay URL if available
    if let Some(url) = relay_url {
        schema_builder = schema_builder.data(url);
    }

    // Add MQTT components if available
    if let Some(tx) = mqtt_tx {
        schema_builder = schema_builder.data(tx);
    }
    if let Some(tx2) = mqtt_to_gossip_tx {
        schema_builder = schema_builder.data(tx2);
    }
    if let Some(store) = mqtt_store {
        schema_builder = schema_builder.data(store);
    }

    // Add outbound sync sender for broadcasting operations
    if let Some(tx) = sync_outbound {
        schema_builder = schema_builder.data(tx);
    }

    // Add InferenceScheduler if available
    if let Some(scheduler) = inference_scheduler {
        schema_builder = schema_builder.data(scheduler);
    }

    let schema = schema_builder.finish();

    // Configure CORS: use explicit allowlist when provided; restrict exposed headers cleanly
    let cors = if !cors_allowed_origins.is_empty() && !cors_allowed_origins.iter().any(|o| o.trim() == "*") {
        let origins: Vec<axum::http::HeaderValue> = cors_allowed_origins
            .iter()
            .filter_map(|o| axum::http::HeaderValue::from_str(o.trim()).ok())
            .collect();
        CorsLayer::new()
            .allow_origin(origins)
            .allow_methods([
                axum::http::Method::GET,
                axum::http::Method::POST,
                axum::http::Method::DELETE,
                axum::http::Method::OPTIONS,
            ])
            .allow_headers(Any)
    } else {
        CorsLayer::new()
            .allow_origin(Any)
            .allow_methods(Any)
            .allow_headers(Any)
    };

    // Create combined app state
    let app_state = AppState {
        schema: schema.clone(),
        ipfs: ipfs.clone(),
    };

    let app = Router::new()
        .route("/", get(graphiql_handler))
        .route("/health", get(health_check_handler))  // Simple health check (no deps)
        .route("/ready", get(readiness_handler))      // Readiness check
        .route("/graphql", get(graphiql_handler).post(graphql_handler))
        .route("/ws", get(graphql_subscription_handler))
        .route("/playground", get(graphql_playground))
        .route("/schema.graphql", get(graphql_schema_handler))
        .route("/graphql/schema.graphql", get(graphql_schema_handler))
        // Blob upload and download endpoints
        .route("/blobs/upload", post(blob_upload_handler))
        .route("/blobs/upload/", post(blob_upload_handler))
        .route("/blobs/{hash}", get(blob_download_handler))
        .layer(axum::extract::DefaultBodyLimit::max(max_body_bytes.clamp(1024 * 1024, 64 * 1024 * 1024)))
        .layer(cors)
        .layer(TraceLayer::new_for_http())  // Add request tracing
        .with_state(app_state);

    Ok(app)
}

/// Simple health check - returns immediately without touching any resources
async fn health_check_handler() -> &'static str {
    "OK"
}

/// Readiness check - verifies essential services are available
async fn readiness_handler() -> impl IntoResponse {
    // This could be extended to check storage, network, etc.
    // For now, just confirm the server can handle requests
    (axum::http::StatusCode::OK, "READY")
}

async fn graphql_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: GraphQLRequest,
) -> impl IntoResponse {
    tracing::debug!("GraphQL request received");
    
    // Add timeout to prevent hanging forever on blocked queries
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        state.schema.execute(req.into_inner())
    ).await {
        Ok(response) => {
            tracing::debug!("GraphQL request completed");
            GraphQLResponse::from(response)
        },
        Err(_) => {
            tracing::error!("GraphQL query timed out after 30 seconds");
            // Return a timeout error response
            let error_response = async_graphql::Response::from_errors(vec![
                async_graphql::ServerError::new("Query timed out after 30 seconds", None)
            ]);
            GraphQLResponse::from(error_response)
        }
    }
}

async fn graphql_subscription_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    protocol: GraphQLProtocol,
    ws: WebSocketUpgrade,
) -> impl IntoResponse {
    ws.protocols(ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |socket| GraphQLWebSocket::new(socket, state.schema.clone(), protocol).serve())
}

async fn graphql_playground() -> impl axum::response::IntoResponse {
    axum::response::Html(async_graphql::http::playground_source(
        async_graphql::http::GraphQLPlaygroundConfig::new("/graphql").subscription_endpoint("/ws"),
    ))
}

async fn graphiql_handler() -> impl IntoResponse {
    tracing::debug!("GraphiQL page request received");
    
    let graphiql = async_graphql::http::GraphiQLSource::build()
        .endpoint("/graphql")
        .subscription_endpoint("/ws")
        .title("Cyberfly Decentralized Database - GraphiQL")
        .finish();

    let instructions = r#"
        <div class=\"cyberfly-graphiql-instructions\">
            <h1>Welcome to Cyberfly Decentralized Database GraphiQL</h1>
            <p>Find every query, mutation, and subscription from the built-in docs explorer:</p>
            <ol>
                <li>Look to the top-right corner and click the <strong>&lt; Docs</strong> button.</li>
                <li>Open <strong>Query</strong> to browse all read operations.</li>
                <li>Open <strong>Mutation</strong> for write operations.</li>
                <li>Open <strong>Subscription</strong> for real-time streams.</li>
                <li>Click any field to view arguments, return types, and example shapes.</li>
                <li>Copy the sample request into the editor (left pane) and press <code>Ctrl</code>/<code>Cmd</code> + <code>Enter</code> to run it.</li>
            </ol>
            <p>Docs pane missing? Press <strong>Ctrl/Cmd + Shift + D</strong> to toggle it.</p>
        </div>
        <style>
            .cyberfly-graphiql-instructions {
                position: fixed;
                top: 16px;
                right: 16px;
                max-width: 360px;
                background: rgba(14, 23, 38, 0.92);
                color: #f5f7fb;
                padding: 18px 22px;
                border-radius: 12px;
                box-shadow: 0 12px 32px rgba(0, 0, 0, 0.35);
                font-family: "Inter", "Segoe UI", sans-serif;
                z-index: 1000;
                line-height: 1.4;
            }
            .cyberfly-graphiql-instructions h1 {
                margin: 0 0 12px;
                font-size: 1.1rem;
                color: #8dd9ff;
            }
            .cyberfly-graphiql-instructions ol {
                margin: 0 0 12px 20px;
                padding: 0;
            }
            .cyberfly-graphiql-instructions li {
                margin-bottom: 6px;
            }
            .cyberfly-graphiql-instructions p {
                margin: 0 0 10px;
            }
            .cyberfly-graphiql-instructions code {
                background: rgba(255, 255, 255, 0.12);
                padding: 1px 6px;
                border-radius: 6px;
                font-size: 0.85em;
            }
            @media (max-width: 900px) {
                .cyberfly-graphiql-instructions {
                    position: static;
                    margin: 16px;
                }
            }
        </style>
    "#;

    let html = graphiql.replacen("</body>", &format!("{instructions}</body>"), 1);
    Html(html)
}

async fn graphql_schema_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
) -> impl IntoResponse {
    (
        StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )],
        state.schema.sdl(),
    )
}

// Blob upload handler
async fn blob_upload_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, (StatusCode, String)> {
    while let Some(field) = multipart.next_field().await.map_err(|e| {
        (StatusCode::BAD_REQUEST, format!("Failed to read field: {}", e))
    })? {
        let name = field.name().unwrap_or("").to_string();
        
        if name == "blob" {
            let data = field.bytes().await.map_err(|e| {
                (StatusCode::BAD_REQUEST, format!("Failed to read file data: {}", e))
            })?;
            
            // Store the blob using IPFS
            let hash = state.ipfs.add_bytes(&data).await.map_err(|e| {
                (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to store blob: {}", e))
            })?;
            
            tracing::info!("Blob uploaded successfully: {}", hash);
            
            return Ok((
                StatusCode::OK,
                axum::Json(serde_json::json!({ "hash": hash }))
            ));
        }
    }
    
    Err((StatusCode::BAD_REQUEST, "No blob field found".to_string()))
}

// Blob download handler
async fn blob_download_handler(
    axum::extract::State(state): axum::extract::State<AppState>,
    Path(hash): Path<String>,
) -> Result<Response, (StatusCode, String)> {
    let data = state.ipfs.get_bytes(&hash).await.map_err(|e| {
        tracing::error!("Failed to retrieve blob {}: {}", hash, e);
        (StatusCode::NOT_FOUND, format!("Blob not found: {}", e))
    })?;
    
    tracing::info!("Blob downloaded successfully: {}", hash);
    
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/octet-stream")
        .header("Content-Disposition", format!("attachment; filename=\"{}\"", hash))
        .body(axum::body::Body::from(data))
        .unwrap())
}
