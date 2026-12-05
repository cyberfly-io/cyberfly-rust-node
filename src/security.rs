//! Security controls: credential-bound auth verification, bounded per-tenant rate limiting,
//! SSRF-safe HTTP fetch, bounded image decoding, secret redaction, and audit tracking.

use crate::crypto::constant_time_eq;
use crate::error::DbError;
use dashmap::DashMap;
use image::ImageReader;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::Cursor;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Mutex;
use std::time::Duration;
use tracing::info;

pub const MAX_RATE_LIMIT_BUCKETS: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthIdentity {
    pub tenant_id: String,
    pub auth_method: String,
    pub is_admin: bool,
}

fn parse_configured_key_entry(entry: &str) -> (Option<&str>, &str, bool) {
    if let Some(secret) = entry.strip_prefix("admin:") {
        return (None, secret, true);
    }
    if let Some((tenant, secret)) = entry.split_once(':') {
        if !tenant.trim().is_empty() && !secret.is_empty() {
            return (Some(tenant.trim()), secret, false);
        }
    }
    if let Some((tenant, secret)) = entry.split_once('=') {
        if !tenant.trim().is_empty() && !secret.is_empty() {
            return (Some(tenant.trim()), secret, false);
        }
    }
    (None, entry, false)
}

/// Verify caller authentication headers against configured API keys using constant-time compare.
///
/// Key formats supported:
/// - `<tenant_id>:<secret>` or `<tenant_id>=<secret>`: binds credential to `tenant_id` and rejects
///   any conflicting `X-Tenant-Id` header.
/// - `admin:<secret>`: administrative credential permitted to specify or query any tenant.
/// - `<secret>`: legacy single-tenant key; derives a deterministic non-spoofable tenant ID from
///   `SHA-256(secret)` and rejects conflicting `X-Tenant-Id` spoofing.
pub fn authenticate_request(
    require_auth: bool,
    configured_keys: &[String],
    auth_header: Option<&str>,
    api_key_header: Option<&str>,
    tenant_hint: Option<&str>,
) -> Result<AuthIdentity, DbError> {
    let presented = auth_header
        .and_then(|h| {
            let trimmed = h.trim();
            trimmed.get(..7).filter(|prefix| prefix.eq_ignore_ascii_case("bearer "))
                .and_then(|_| trimmed.get(7..))
        })
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .or_else(|| api_key_header.map(|s| s.trim()).filter(|s| !s.is_empty()));

    if !require_auth {
        return Ok(AuthIdentity {
            tenant_id: tenant_hint
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .unwrap_or("anonymous")
                .to_string(),
            auth_method: "open".to_string(),
            is_admin: false,
        });
    }

    let token = presented.ok_or_else(|| {
        DbError::AuthError("Missing Authorization Bearer token or X-API-Key".to_string())
    })?;

    for valid_entry in configured_keys {
        let (bound_tenant, valid_secret, is_admin) = parse_configured_key_entry(valid_entry);
        if constant_time_eq(token, valid_secret) {
            let hint = tenant_hint.map(|s| s.trim()).filter(|s| !s.is_empty());
            if is_admin {
                return Ok(AuthIdentity {
                    tenant_id: hint.unwrap_or("admin").to_string(),
                    auth_method: "api_key".to_string(),
                    is_admin: true,
                });
            }
            let effective_tenant = if let Some(bt) = bound_tenant {
                bt.to_string()
            } else {
                let digest = hex::encode(Sha256::digest(valid_secret.as_bytes()));
                format!("tenant-{}", &digest[..12])
            };
            if let Some(h) = hint {
                if h != effective_tenant {
                    return Err(DbError::AuthError(
                        "Tenant impersonation rejected: X-Tenant-Id does not match authenticated credential"
                            .to_string(),
                    ));
                }
            }
            return Ok(AuthIdentity {
                tenant_id: effective_tenant,
                auth_method: "api_key".to_string(),
                is_admin: false,
            });
        }
    }

    Err(DbError::AuthError("Invalid API key credential".to_string()))
}

struct BucketState {
    req_timestamps_ms: VecDeque<u64>,
    token_window_start_ms: u64,
    tokens_used: u64,
}

/// Sliding-window per-tenant request & token rate limiter with bounded bucket map.
pub struct TenantRateLimiter {
    max_rpm: u32,
    max_tpm: u64,
    buckets: DashMap<String, BucketState>,
}

impl TenantRateLimiter {
    pub fn new(max_rpm: u32, max_tpm: u64) -> Self {
        Self {
            max_rpm: max_rpm.max(1),
            max_tpm: max_tpm.max(1),
            buckets: DashMap::new(),
        }
    }

    fn prune_stale_buckets(&self, now_ms: u64) {
        if self.buckets.len() < MAX_RATE_LIMIT_BUCKETS {
            return;
        }
        let cutoff = now_ms.saturating_sub(60_000);
        self.buckets.retain(|_, b| {
            let has_recent_req = b.req_timestamps_ms.back().map(|&t| t >= cutoff).unwrap_or(false);
            has_recent_req || b.token_window_start_ms >= cutoff
        });
        if self.buckets.len() >= MAX_RATE_LIMIT_BUCKETS {
            // Hard bound against bucket exhaustion attack
            let victims: Vec<String> = self
                .buckets
                .iter()
                .take(MAX_RATE_LIMIT_BUCKETS / 10)
                .map(|e| e.key().clone())
                .collect();
            for k in victims {
                self.buckets.remove(&k);
            }
        }
    }

    /// Check & record one request attempt (`estimated_tokens` accounted against TPM window).
    pub fn check_and_consume(
        &self,
        tenant_id: &str,
        estimated_tokens: u64,
        now_ms: u64,
    ) -> Result<(), DbError> {
        if !self.buckets.contains_key(tenant_id) {
            self.prune_stale_buckets(now_ms);
        }

        let mut entry = self
            .buckets
            .entry(tenant_id.to_string())
            .or_insert_with(|| BucketState {
                req_timestamps_ms: VecDeque::new(),
                token_window_start_ms: now_ms,
                tokens_used: 0,
            });

        let window_start = now_ms.saturating_sub(60_000);
        while let Some(&ts) = entry.req_timestamps_ms.front() {
            if ts < window_start {
                entry.req_timestamps_ms.pop_front();
            } else {
                break;
            }
        }
        if entry.req_timestamps_ms.len() >= self.max_rpm as usize {
            return Err(DbError::RateLimitError(format!(
                "Tenant '{}' exceeded {} requests/min",
                tenant_id, self.max_rpm
            )));
        }

        if now_ms.saturating_sub(entry.token_window_start_ms) >= 60_000 {
            entry.token_window_start_ms = now_ms;
            entry.tokens_used = 0;
        }
        if entry.tokens_used.saturating_add(estimated_tokens) > self.max_tpm {
            return Err(DbError::RateLimitError(format!(
                "Tenant '{}' exceeded {} tokens/min quota",
                tenant_id, self.max_tpm
            )));
        }

        entry.req_timestamps_ms.push_back(now_ms);
        entry.tokens_used = entry.tokens_used.saturating_add(estimated_tokens);
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp_ms: u64,
    pub tenant_id: String,
    pub action: String,
    pub resource: String,
    pub outcome: String,
    pub detail: String,
}

/// Bounded in-memory + tracing structured audit ring buffer with secret redaction.
pub struct AuditLogger {
    enabled: bool,
    recent: Mutex<VecDeque<AuditEvent>>,
    capacity: usize,
}

impl AuditLogger {
    pub fn new(enabled: bool, capacity: usize) -> Self {
        Self {
            enabled,
            recent: Mutex::new(VecDeque::with_capacity(capacity)),
            capacity: capacity.max(16),
        }
    }

    pub fn record(&self, tenant_id: &str, action: &str, resource: &str, outcome: &str, detail: &str) {
        if !self.enabled {
            return;
        }
        let clean_tenant = sanitize_log_field(tenant_id, 64);
        let clean_resource = sanitize_log_field(resource, 128);
        let redacted_detail = redact_secrets(&sanitize_log_field(detail, 512));
        let ev = AuditEvent {
            timestamp_ms: now_ms(),
            tenant_id: clean_tenant,
            action: action.to_string(),
            resource: clean_resource,
            outcome: outcome.to_string(),
            detail: redacted_detail,
        };
        info!(
            target: "cyberfly_audit",
            tenant = %ev.tenant_id,
            action = %ev.action,
            resource = %ev.resource,
            outcome = %ev.outcome,
            detail = %ev.detail,
            "audit"
        );
        if let Ok(mut guard) = self.recent.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(ev);
        }
    }

    pub fn recent_events(&self) -> Vec<AuditEvent> {
        self.recent
            .lock()
            .map(|g| g.iter().cloned().collect())
            .unwrap_or_default()
    }
}

/// Strip ASCII control characters / newlines to prevent log injection and bound field length.
pub fn sanitize_log_field(input: &str, max_chars: usize) -> String {
    input
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max_chars)
        .collect()
}

/// Redact all occurrences of bearer tokens, API keys, and private keys case-insensitively.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    let markers = [
        "bearer ",
        "basic ",
        "x-api-key:",
        "x-api-key=",
        "authorization:",
        "api_key=",
        "secret_key=",
        "secretkey=",
        "node_priv_key=",
        "kadena_secret_key=",
        "cyberfly_api_keys=",
        "token=",
        "password=",
    ];
    for marker in markers {
        let mut search_from = 0usize;
        while search_from < out.len() {
            let lower_slice = out[search_from..].to_ascii_lowercase();
            let Some(rel_idx) = lower_slice.find(marker) else {
                break;
            };
            let prefix_end = search_from + rel_idx + marker.len();
            // Skip leading spaces after `:` markers
            let ws_skip = out[prefix_end..]
                .bytes()
                .take_while(|b| *b == b' ')
                .count();
            let val_start = prefix_end + ws_skip;
            let rest = &out[val_start..];
            if rest.starts_with("[REDACTED]") {
                search_from = val_start + "[REDACTED]".len();
                continue;
            }
            let tok_len = rest
                .find(|c: char| c.is_whitespace() || matches!(c, ',' | '&' | '"' | '\'' | ';'))
                .unwrap_or(rest.len());
            out.replace_range(val_start..val_start + tok_len, "[REDACTED]");
            search_from = val_start + "[REDACTED]".len();
        }
    }
    out
}

/// Check if an IP address belongs to loopback, private, link-local/cloud-metadata, CGNAT, or reserved ranges.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_forbidden_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_forbidden_ipv4(mapped);
            }
            is_forbidden_ipv6(v6)
        }
    }
}

fn is_forbidden_ipv4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    v4.is_loopback()
        || v4.is_private()
        || v4.is_link_local()
        || v4.is_broadcast()
        || v4.is_documentation()
        || v4.is_unspecified()
        || v4.is_multicast()
        // 0.0.0.0/8 ("this network")
        || o[0] == 0
        // 100.64.0.0/10 Carrier-Grade NAT
        || (o[0] == 100 && (o[1] & 0b1100_0000) == 64)
        // 198.18.0.0/15 benchmarking
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
        // 240.0.0.0/4 reserved
        || o[0] >= 240
}

fn is_forbidden_ipv6(v6: Ipv6Addr) -> bool {
    let s = v6.segments();
    v6.is_loopback()
        || v6.is_unspecified()
        || v6.is_multicast()
        // Unique Local Addresses fc00::/7
        || (s[0] & 0xfe00) == 0xfc00
        // Link-local fe80::/10
        || (s[0] & 0xffc0) == 0xfe80
        // Documentation 2001:db8::/32
        || (s[0] == 0x2001 && s[1] == 0x0db8)
}

/// Fetch a remote HTTP/HTTPS URL with DNS-rebinding protection, private-IP blocking, no redirects,
/// strict timeout, and strict response byte cap.
pub async fn fetch_remote_media_safely(
    url_str: &str,
    max_bytes: usize,
    timeout_secs: u64,
    allow_http: bool,
) -> Result<Vec<u8>, DbError> {
    let parsed = reqwest::Url::parse(url_str)
        .map_err(|e| DbError::InvalidData(format!("Invalid remote media URL: {}", e)))?;
    match parsed.scheme() {
        "https" => {}
        "http" if allow_http => {}
        other => {
            return Err(DbError::AuthError(format!(
                "Disallowed URI scheme '{}' for remote media",
                other
            )));
        }
    }
    let host = parsed
        .host_str()
        .ok_or_else(|| DbError::InvalidData("Remote URL missing hostname".into()))?
        .to_string();
    if host.eq_ignore_ascii_case("localhost") || host.ends_with(".local") || host.ends_with(".internal") {
        return Err(DbError::AuthError("Disallowed internal/localhost target".into()));
    }
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| DbError::InvalidData("Unknown port for URL scheme".into()))?;

    let mut resolved_addrs: Vec<SocketAddr> = Vec::new();
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        if is_forbidden_ip(ip) {
            return Err(DbError::AuthError(format!(
                "SSRF blocked forbidden IP destination {}",
                ip
            )));
        }
        resolved_addrs.push(SocketAddr::new(ip, port));
    } else {
        let lookup = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::net::lookup_host((host.as_str(), port)),
        )
        .await
        .map_err(|_| DbError::TimeoutError("DNS lookup timed out".into()))?
        .map_err(|e| DbError::NetworkError(format!("DNS resolution failed: {}", e)))?;
        for addr in lookup {
            if is_forbidden_ip(addr.ip()) {
                return Err(DbError::AuthError(format!(
                    "SSRF blocked resolved private/internal IP {}",
                    addr.ip()
                )));
            }
            resolved_addrs.push(addr);
        }
    }

    let pinned_addr = resolved_addrs
        .into_iter()
        .next()
        .ok_or_else(|| DbError::NetworkError("DNS returned no usable addresses".into()))?;

    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve(&host, pinned_addr)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(timeout_secs.clamp(2, 60)))
        .build()
        .map_err(|e| DbError::NetworkError(format!("HTTP client build failed: {}", e)))?;

    let mut resp = client
        .get(parsed)
        .send()
        .await
        .map_err(|e| DbError::NetworkError(format!("Remote fetch failed: {}", e)))?;
    if !resp.status().is_success() {
        return Err(DbError::NetworkError(format!(
            "Remote server returned status {}",
            resp.status()
        )));
    }
    if let Some(len) = resp.content_length() {
        if len as usize > max_bytes {
            return Err(DbError::InvalidData(format!(
                "Remote media Content-Length {} exceeds max {} bytes",
                len, max_bytes
            )));
        }
    }
    let mut out = Vec::with_capacity(max_bytes.min(64 * 1024));
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| DbError::NetworkError(format!("Stream read error: {}", e)))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(DbError::InvalidData(format!(
                "Remote media exceeded max {} bytes",
                max_bytes
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Inspect image header dimensions BEFORE decoding pixels to block decompression bombs,
/// then decode with strict allocation limits.
pub fn decode_image_bounded(
    bytes: &[u8],
    max_bytes: usize,
    max_pixels: u64,
    max_dim: u32,
) -> Result<image::DynamicImage, DbError> {
    if bytes.is_empty() {
        return Err(DbError::InvalidData("Empty image payload".into()));
    }
    if bytes.len() > max_bytes {
        return Err(DbError::InvalidData(format!(
            "Encoded image size {} bytes exceeds limit {}",
            bytes.len(),
            max_bytes
        )));
    }
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DbError::InvalidData(format!("Failed inspecting image format: {}", e)))?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|e| DbError::InvalidData(format!("Invalid image dimensions: {}", e)))?;
    if w == 0 || h == 0 || w > max_dim || h > max_dim {
        return Err(DbError::InvalidData(format!(
            "Image dimensions {}x{} exceed max single edge {}",
            w, h, max_dim
        )));
    }
    let pixels = (w as u64).saturating_mul(h as u64);
    if pixels > max_pixels {
        return Err(DbError::InvalidData(format!(
            "Image resolution {}x{} ({} px) exceeds safe limit {} px",
            w, h, pixels, max_pixels
        )));
    }

    let mut decoder = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| DbError::InvalidData(e.to_string()))?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(max_dim);
    limits.max_image_height = Some(max_dim);
    limits.max_alloc = Some(max_pixels.saturating_mul(8).max(16 * 1024 * 1024));
    decoder.limits(limits);

    decoder
        .decode()
        .map_err(|e| DbError::InvalidData(format!("Image decode failed: {}", e)))
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_auth_constant_time_and_rate_limit() {
        let keys = vec![
            "t1:secret-key-123".to_string(),
            "legacy-bare-key".to_string(),
            "admin:root-admin-secret".to_string(),
        ];
        assert!(authenticate_request(true, &keys, None, None, None).is_err());
        assert!(authenticate_request(true, &keys, Some("Bearer wrong"), None, None).is_err());

        // Credential-bound tenant accepts matching hint or no hint
        let ok = authenticate_request(true, &keys, Some("Bearer secret-key-123"), None, Some("t1")).unwrap();
        assert_eq!(ok.tenant_id, "t1");
        assert!(!ok.is_admin);

        // Tenant impersonation via X-Tenant-Id must fail closed
        assert!(
            authenticate_request(true, &keys, Some("Bearer secret-key-123"), None, Some("victim"))
                .is_err()
        );

        // Legacy bare key binds deterministically & rejects conflicting X-Tenant-Id
        let bare = authenticate_request(true, &keys, Some("Bearer legacy-bare-key"), None, None).unwrap();
        assert!(bare.tenant_id.starts_with("tenant-"));
        assert!(
            authenticate_request(true, &keys, Some("Bearer legacy-bare-key"), None, Some("victim"))
                .is_err()
        );

        let rl = TenantRateLimiter::new(2, 100);
        assert!(rl.check_and_consume("t1", 50, 10_000).is_ok());
        assert!(rl.check_and_consume("t1", 40, 11_000).is_ok());
        assert!(rl.check_and_consume("t1", 5, 12_000).is_err());
        assert!(rl.check_and_consume("t2", 101, 10_000).is_err());
    }

    #[test]
    fn test_audit_secret_redaction_all_occurrences() {
        let s = redact_secrets(
            "Authorization: Bearer tok1 failed; retry bearer tok2 X-API-Key: k999 api_key=abc secretKey=xyz",
        );
        assert!(!s.contains("tok1"));
        assert!(!s.contains("tok2"));
        assert!(!s.contains("k999"));
        assert!(!s.contains("abc"));
        assert!(!s.contains("xyz"));
        assert!(s.contains("[REDACTED]"));
    }

    #[test]
    fn test_ssrf_forbidden_ips() {
        assert!(is_forbidden_ip("127.0.0.1".parse().unwrap()));
        assert!(is_forbidden_ip("10.0.0.5".parse().unwrap()));
        assert!(is_forbidden_ip("172.16.4.2".parse().unwrap()));
        assert!(is_forbidden_ip("192.168.1.1".parse().unwrap()));
        assert!(is_forbidden_ip("169.254.169.254".parse().unwrap()));
        assert!(is_forbidden_ip("100.64.0.1".parse().unwrap()));
        assert!(is_forbidden_ip("::1".parse().unwrap()));
        assert!(is_forbidden_ip("fe80::1".parse().unwrap()));
        assert!(is_forbidden_ip("fc00::1".parse().unwrap()));
        assert!(!is_forbidden_ip("1.1.1.1".parse().unwrap()));
    }
}

/// Legacy storage and subscription operations share a global namespace.
pub async fn guard_legacy_routes(
    axum::extract::State((required, keys)): axum::extract::State<(bool, std::sync::Arc<Vec<String>>)>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if required {
        let value = |name| request.headers().get::<&str>(name).and_then(|h| h.to_str().ok());
        match authenticate_request(true, &keys, value("authorization"), value("x-api-key"), None) {
            Ok(identity) if identity.is_admin => {}
            Ok(_) => return axum::http::StatusCode::FORBIDDEN.into_response(),
            Err(_) => return axum::http::StatusCode::UNAUTHORIZED.into_response(),
        }
    }
    next.run(request).await
}
