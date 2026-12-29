//! Dual-signed fixtures for versioned registries.

use super::SigningKey;
use crate::{digest, source::Source};
use aws_lc_rs::signature::{KeyPair as _, ML_DSA_65_SIGNING, PqdsaKeyPair};
use serde_json::json;
use std::collections::BTreeMap;

/// An Ed25519 enrollment key and an independent ML-DSA-65 role key for tests.
pub struct TrustKey {
    ed: SigningKey,
    pq: PqdsaKeyPair,
}

impl TrustKey {
    /// Generates a fresh pair of signers.
    ///
    /// # Panics
    /// Panics if the system cannot generate test keys.
    #[must_use]
    pub fn generate() -> Self {
        Self {
            ed: SigningKey::generate(),
            pq: PqdsaKeyPair::generate(&ML_DSA_65_SIGNING).expect("ML-DSA test key"),
        }
    }

    /// The Ed25519 enrollment key.
    #[must_use]
    pub fn public_hex(&self) -> String {
        self.ed.public_hex()
    }

    /// The ID of the Ed25519 role key.
    ///
    /// # Panics
    /// Panics if the generated enrollment key has an invalid encoding.
    #[must_use]
    pub fn id(&self) -> String {
        digest::sha256_hex(&digest::decode(&self.public_hex(), 32).expect("Ed25519 test key"))
    }

    fn pq_id(&self) -> String {
        digest::sha256_hex(self.pq.public_key().as_ref())
    }
}

/// A schema 2 root with the same keys on all three roles.
#[must_use]
pub fn payload(source: &Source, version: u64, keys: &[&TrustKey], threshold: usize) -> Vec<u8> {
    let mut public = BTreeMap::new();
    let mut ids = Vec::new();
    for key in keys {
        let pq = digest::encode(key.pq.public_key().as_ref());
        public.insert(key.id(), key.public_hex());
        public.insert(key.pq_id(), format!("ml-dsa-65:{pq}"));
        ids.extend([key.id(), key.pq_id()]);
    }
    let role = json!({"key_ids":ids,"threshold":threshold});
    json!({
        "schema_version":2, "kind":"registry-root", "source_identity":source.identity(),
        "location":source.location(), "registry_id":source.registry_id(), "version":version,
        "expires_at":"2100-01-01T00:00:00Z", "keys":public,
        "roles":{"root":role,"catalog":role,"revocations":role}
    })
    .to_string()
    .into_bytes()
}

/// Both detached signatures from each signer over the supplied bytes.
///
/// # Panics
/// Panics if a generated key fails to sign the supplied test document.
#[must_use]
pub fn signatures(keys: &[&TrustKey], bytes: &[u8]) -> Vec<u8> {
    let mut entries = Vec::new();
    for key in keys {
        let mut sig = vec![0; ML_DSA_65_SIGNING.signature_len()];
        key.pq.sign(bytes, &mut sig).expect("ML-DSA test signature");
        entries.push(json!({"key_id":key.id(),"signature":key.ed.sign_hex(bytes)}));
        entries.push(json!({"key_id":key.pq_id(),"signature":digest::encode(&sig)}));
    }
    json!({"schema_version":2,"kind":"registry-signatures","signatures":entries})
        .to_string()
        .into_bytes()
}
