//! Durable, idempotent usage metering and Ed25519 signed receipt generation.

use crate::error::DbError;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sled::Db;

const USAGE_TREE: &str = "compute_usage_ledger_v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MeteredServiceKind {
    Llm,
    Embedding,
    Ocr,
    Tts,
    ComputeVm,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub usage_id: String,
    pub request_id: String,
    pub lease_id: Option<String>,
    pub tenant_id: String,
    pub worker_node_id: String,
    pub model_id: Option<String>,
    pub service_kind: MeteredServiceKind,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub ocr_pages: u32,
    pub tts_chars: u64,
    pub audio_duration_ms: u64,
    pub vm_vcpu_secs: f64,
    pub compute_latency_ms: u64,
    pub cost_units: f64,
    pub currency: String,
    pub created_at_ms: u64,
    pub signature_hex: Option<String>,
    pub signer_pubkey_hex: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsageAggregateSummary {
    pub total_records: u64,
    pub total_tokens: u64,
    pub total_ocr_pages: u64,
    pub total_tts_chars: u64,
    pub total_vm_vcpu_secs: f64,
    pub total_cost_units: f64,
    pub currency: String,
}

/// Durable Sled-backed ledger recording signed, idempotent compute & AI inference usage receipts.
pub struct MeteringLedger {
    db: Db,
    currency: String,
}

impl MeteringLedger {
    pub fn open(db: Db, currency: impl Into<String>) -> Self {
        Self {
            db,
            currency: currency.into(),
        }
    }

    fn canonical_signing_payload(record: &UsageRecord) -> Result<Vec<u8>, DbError> {
        let vm_micros = (record.vm_vcpu_secs * 1_000_000.0).round() as i64;
        let cost_micros = (record.cost_units * 1_000_000.0).round() as i64;
        serde_json::to_vec(&serde_json::json!({
            "usage_id": record.usage_id,
            "request_id": record.request_id,
            "lease_id": record.lease_id,
            "tenant_id": record.tenant_id,
            "worker_node_id": record.worker_node_id,
            "model_id": record.model_id,
            "service_kind": record.service_kind,
            "prompt_tokens": record.prompt_tokens,
            "completion_tokens": record.completion_tokens,
            "total_tokens": record.total_tokens,
            "ocr_pages": record.ocr_pages,
            "tts_chars": record.tts_chars,
            "audio_duration_ms": record.audio_duration_ms,
            "vm_vcpu_micros": vm_micros,
            "compute_latency_ms": record.compute_latency_ms,
            "cost_micros": cost_micros,
            "currency": record.currency,
            "created_at_ms": record.created_at_ms,
            "signer_pubkey_hex": record.signer_pubkey_hex,
        }))
        .map_err(Into::into)
    }

    pub fn sign_record(record: &mut UsageRecord, signing_key: &SigningKey) -> Result<(), DbError> {
        record.signature_hex = None;
        record.signer_pubkey_hex = Some(hex::encode(signing_key.verifying_key().to_bytes()));
        let bytes = Self::canonical_signing_payload(record)?;
        let sig = signing_key.sign(&bytes);
        record.signature_hex = Some(hex::encode(sig.to_bytes()));
        Ok(())
    }

    pub fn verify_record_signature(record: &UsageRecord) -> Result<(), DbError> {
        let pk_hex = record
            .signer_pubkey_hex
            .as_deref()
            .ok_or_else(|| DbError::SignatureError("Usage receipt missing signer pubkey".into()))?;
        let sig_hex = record
            .signature_hex
            .as_deref()
            .ok_or_else(|| DbError::SignatureError("Usage receipt missing signature".into()))?;
        let pk_arr: [u8; 32] = hex::decode(pk_hex)
            .map_err(|e| DbError::SignatureError(e.to_string()))?
            .try_into()
            .map_err(|_| DbError::SignatureError("Pubkey must be 32 bytes".into()))?;
        let sig_arr: [u8; 64] = hex::decode(sig_hex)
            .map_err(|e| DbError::SignatureError(e.to_string()))?
            .try_into()
            .map_err(|_| DbError::SignatureError("Signature must be 64 bytes".into()))?;

        let vk = VerifyingKey::from_bytes(&pk_arr)
            .map_err(|e| DbError::SignatureError(e.to_string()))?;
        let sig = Signature::from_bytes(&sig_arr);

        let payload = Self::canonical_signing_payload(record)?;
        vk.verify(&payload, &sig)
            .map_err(|e| DbError::SignatureError(format!("Usage receipt signature invalid: {}", e)))
    }
}

const USAGE_DIGEST_TREE: &str = "usage_request_digests";

impl MeteringLedger {
    fn composite_key(tenant_id: &str, request_id: &str) -> String {
        format!("{}::{}", tenant_id, request_id)
    }

    /// Persist a usage record idempotently scoped to `(tenant_id, request_id)` using atomic CAS.
    pub fn record_idempotent(
        &self,
        record: UsageRecord,
        signing_key: &SigningKey,
    ) -> Result<UsageRecord, DbError> {
        self.record_idempotent_with_digest(record, None, signing_key)
    }

    /// Persist a usage record idempotently, rejecting reuse of `(tenant_id, request_id)` with a different payload digest.
    pub fn record_idempotent_with_digest(
        &self,
        mut record: UsageRecord,
        payload_digest: Option<&str>,
        signing_key: &SigningKey,
    ) -> Result<UsageRecord, DbError> {
        let tree = self.db.open_tree(USAGE_TREE)?;
        let digest_tree = self.db.open_tree(USAGE_DIGEST_TREE)?;
        let key = Self::composite_key(&record.tenant_id, &record.request_id);

        if let Some(existing) = tree.get(key.as_bytes())? {
            if let Some(new_d) = payload_digest {
                if let Some(prev_d) = digest_tree.get(key.as_bytes())? {
                    if prev_d.as_ref() != new_d.as_bytes() {
                        return Err(DbError::InvalidData(
                            "Idempotency request_id reused with different payload".into(),
                        ));
                    }
                }
            }
            let parsed: UsageRecord = serde_json::from_slice(&existing)?;
            return Ok(parsed);
        }

        if record.currency.is_empty() {
            record.currency = self.currency.clone();
        }
        Self::sign_record(&mut record, signing_key)?;
        let serialized = serde_json::to_vec(&record)?;

        match tree.compare_and_swap(key.as_bytes(), None as Option<&[u8]>, Some(serialized))? {
            Ok(()) => {
                if let Some(d) = payload_digest {
                    let _ = digest_tree.insert(key.as_bytes(), d.as_bytes());
                }
                Ok(record)
            }
            Err(cas_err) => {
                if let Some(existing) = cas_err.current {
                    if let Some(new_d) = payload_digest {
                        if let Some(prev_d) = digest_tree.get(key.as_bytes())? {
                            if prev_d.as_ref() != new_d.as_bytes() {
                                return Err(DbError::InvalidData(
                                    "Idempotency request_id reused with different payload".into(),
                                ));
                            }
                        }
                    }
                    let parsed: UsageRecord = serde_json::from_slice(&existing)?;
                    return Ok(parsed);
                }
                Err(DbError::InternalError("Unexpected CAS empty state".into()))
            }
        }
    }

    /// Look up an existing receipt for a `(tenant_id, request_id)` pair without executing work.
    pub fn get_idempotent(
        &self,
        tenant_id: &str,
        request_id: &str,
        expected_digest: Option<&str>,
    ) -> Result<Option<UsageRecord>, DbError> {
        let tree = self.db.open_tree(USAGE_TREE)?;
        let digest_tree = self.db.open_tree(USAGE_DIGEST_TREE)?;
        let key = Self::composite_key(tenant_id, request_id);
        match tree.get(key.as_bytes())? {
            Some(bytes) => {
                if let Some(d) = expected_digest {
                    if let Some(prev_d) = digest_tree.get(key.as_bytes())? {
                        if prev_d.as_ref() != d.as_bytes() {
                            return Err(DbError::InvalidData(
                                "Idempotency request_id reused with different payload".into(),
                            ));
                        }
                    }
                }
                Ok(Some(serde_json::from_slice(&bytes)?))
            }
            None => Ok(None),
        }
    }

    pub fn get_by_request_id(&self, request_id: &str) -> Result<Option<UsageRecord>, DbError> {
        let tree = self.db.open_tree(USAGE_TREE)?;
        if let Some(bytes) = tree.get(request_id.as_bytes())? {
            return Ok(Some(serde_json::from_slice(&bytes)?));
        }
        let suffix = format!("::{}", request_id);
        for item in tree.iter() {
            let (k, v) = item?;
            if let Ok(ks) = std::str::from_utf8(&k) {
                if ks.ends_with(&suffix) {
                    return Ok(Some(serde_json::from_slice(&v)?));
                }
            }
        }
        Ok(None)
    }

    pub fn summarize(&self, tenant_filter: Option<&str>) -> Result<(UsageAggregateSummary, Vec<UsageRecord>), DbError> {
        let tree = self.db.open_tree(USAGE_TREE)?;
        let mut summary = UsageAggregateSummary {
            currency: self.currency.clone(),
            ..Default::default()
        };
        let mut recent = Vec::new();
        for item in tree.iter() {
            let (_k, v) = item?;
            let rec: UsageRecord = serde_json::from_slice(&v)?;
            if let Some(t) = tenant_filter {
                if rec.tenant_id != t {
                    continue;
                }
            }
            summary.total_records += 1;
            summary.total_tokens = summary.total_tokens.saturating_add(rec.total_tokens);
            summary.total_ocr_pages = summary.total_ocr_pages.saturating_add(rec.ocr_pages as u64);
            summary.total_tts_chars = summary.total_tts_chars.saturating_add(rec.tts_chars);
            summary.total_vm_vcpu_secs += rec.vm_vcpu_secs;
            summary.total_cost_units += rec.cost_units;
            if recent.len() < 100 {
                recent.push(rec);
            }
        }
        Ok((summary, recent))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_idempotent_signed_usage_ledger() {
        let dir = tempfile::tempdir().unwrap();
        let db = sled::open(dir.path().join("usage_db")).unwrap();
        let ledger = MeteringLedger::open(db, "CFLY-u");
        let mut kb = [0u8; 32];
        rand::fill(&mut kb);
        let sk = SigningKey::from_bytes(&kb);

        let rec = UsageRecord {
            usage_id: "u1".into(),
            request_id: "req-dup-check".into(),
            lease_id: None,
            tenant_id: "t1".into(),
            worker_node_id: "node1".into(),
            model_id: Some("gemma-4-e4b-it-qat".into()),
            service_kind: MeteredServiceKind::Llm,
            prompt_tokens: 100,
            completion_tokens: 50,
            total_tokens: 150,
            ocr_pages: 0,
            tts_chars: 0,
            audio_duration_ms: 0,
            vm_vcpu_secs: 0.0,
            compute_latency_ms: 320,
            cost_units: 0.15,
            currency: "CFLY-u".into(),
            created_at_ms: 1000,
            signature_hex: None,
            signer_pubkey_hex: None,
        };

        let first = ledger.record_idempotent(rec.clone(), &sk).unwrap();
        MeteringLedger::verify_record_signature(&first).unwrap();

        // Duplicate request_id must not double-count or rewrite
        let mut dupe = rec;
        dupe.total_tokens = 9999;
        let second = ledger.record_idempotent(dupe, &sk).unwrap();
        assert_eq!(second.total_tokens, 150);

        let (sum, _) = ledger.summarize(None).unwrap();
        assert_eq!(sum.total_records, 1);
        assert_eq!(sum.total_tokens, 150);
    }
}
