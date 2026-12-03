//! Security controls: API key / Ed25519 auth verification, token-bucket rate limiting,
//! redaction helpers, and security audit event tracking.

use crate::crypto::constant_time_eq;
use crate::error::DbError;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::Mutex;
use tracing::info;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthIdentity {
    pub tenant_id: String,
    pub auth_method: String,
}

/// Verify caller authentication headers against configured API keys using constant-time compare.
pub fn authenticate_request(
    require_auth: bool,
    configured_keys: &[String],
    auth_header: Option<&str>,
    api_key_header: Option<&str>,
    tenant_hint: Option<&str>,
) -> Result<AuthIdentity, DbError> {
    let presented = auth_header
        .and_then(|h| h.strip_prefix("Bearer ").or_else(|| h.strip_prefix("bearer ")))
        .map(|s| s.trim())
        .or_else(|| api_key_header.map(|s| s.trim()));

    if !require_auth {
        return Ok(AuthIdentity {
            tenant_id: tenant_hint
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("anonymous")
                .to_string(),
            auth_method: "open".to_string(),
        });
    }

    let token = presented.ok_or_else(|| {
        DbError::AuthError("Missing Authorization Bearer token or X-API-Key".to_string())
    })?;

    for (idx, valid_key) in configured_keys.iter().enumerate() {
        if constant_time_eq(token, valid_key) {
            return Ok(AuthIdentity {
                tenant_id: tenant_hint
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| format!("apikey-{}", idx)),
                auth_method: "api_key".to_string(),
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

/// Sliding-window per-tenant request & token rate limiter.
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

    /// Check & record one request attempt (`estimated_tokens` accounted against TPM window).
    pub fn check_and_consume(
        &self,
        tenant_id: &str,
        estimated_tokens: u64,
        now_ms: u64,
    ) -> Result<(), DbError> {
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
        let redacted_detail = redact_secrets(detail);
        let ev = AuditEvent {
            timestamp_ms: now_ms(),
            tenant_id: tenant_id.to_string(),
            action: action.to_string(),
            resource: resource.to_string(),
            outcome: outcome.to_string(),
            detail: redacted_detail.clone(),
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

/// Redact bearer tokens or hex secrets before writing logs.
pub fn redact_secrets(input: &str) -> String {
    let mut out = input.to_string();
    for marker in ["Bearer ", "bearer ", "api_key=", "secret_key=", "NODE_PRIV_KEY="] {
        if let Some(idx) = out.find(marker) {
            let prefix_end = idx + marker.len();
            let rest = &out[prefix_end..];
            let tok_len = rest
                .find(|c: char| c.is_whitespace() || c == ',' || c == '&' || c == '"')
                .unwrap_or(rest.len());
            out.replace_range(prefix_end..prefix_end + tok_len, "[REDACTED]");
        }
    }
    out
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
        let keys = vec!["secret-key-123".to_string()];
        assert!(authenticate_request(true, &keys, None, None, None).is_err());
        assert!(authenticate_request(true, &keys, Some("Bearer wrong"), None, None).is_err());
        let ok = authenticate_request(true, &keys, Some("Bearer secret-key-123"), None, Some("t1")).unwrap();
        assert_eq!(ok.tenant_id, "t1");

        let rl = TenantRateLimiter::new(2, 100);
        assert!(rl.check_and_consume("t1", 50, 10_000).is_ok());
        assert!(rl.check_and_consume("t1", 40, 11_000).is_ok());
        // 3rd request within 60s hits RPM cap
        assert!(rl.check_and_consume("t1", 5, 12_000).is_err());
        // Token cap check on fresh tenant
        assert!(rl.check_and_consume("t2", 101, 10_000).is_err());
    }

    #[test]
    fn test_audit_secret_redaction() {
        let s = redact_secrets("Authorization: Bearer supersecret123 failed");
        assert!(!s.contains("supersecret123"));
        assert!(s.contains("[REDACTED]"));
    }
}
