//! Catalog schema, exact-byte authentication and release lookups.
//!
//! A catalog is `catalog.json`, version 1, 2 or 3. Signed sources also serve a
//! detached hexadecimal Ed25519 `catalog.sig` over the exact catalog bytes;
//! the signature is checked before the bytes are parsed.

use crate::{
    digest,
    names::{self, PackId},
    source::Source,
    timestamp,
};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::SystemTime,
};

pub mod history;
pub mod page;
pub use page::{EntryPosition, InvalidPageLimit, Page, PageLimit};

/// Maximum releases a flat version-1/2 catalog may list.
pub const MAX_ENTRIES: usize = 64;
/// Maximum current heads in an indexed discovery catalog, within its byte bound.
pub const MAX_HEADS: usize = 4096;
/// Maximum command basenames advertised by one pack.
pub const MAX_COMMANDS: usize = 16;
/// Maximum size of a catalog document, enforced before it is verified or parsed.
pub const MAX_CATALOG_BYTES: u64 = 1_048_576;

/// One immutable release listed by a catalog.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Fully qualified publisher/name.
    pub id: PackId,
    /// Exact release version.
    pub version: Version,
    /// Safe relative artifact path inside the source.
    pub path: String,
    /// Lowercase SHA-256 of the artifact bytes.
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    schema_version: u8,
    packs: Vec<Entry>,
    #[serde(default)]
    registry_id: Option<String>,
    #[serde(default)]
    sequence: Option<u64>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default, deserialize_with = "present_commands")]
    commands: Option<BTreeMap<PackId, Vec<String>>>,
    #[serde(default, deserialize_with = "present_histories")]
    histories: Option<BTreeMap<PackId, history::Reference>>,
}

/// A parsed catalog whose bytes were authenticated against its source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    source: String,
    digest: String,
    entries: Vec<Entry>,
    heads: Vec<Entry>,
    entries_by_id: page::Index,
    heads_by_id: page::Index,
    registry_id: Option<String>,
    sequence: Option<u64>,
    expires_at: Option<String>,
    commands: BTreeMap<PackId, Vec<String>>,
    histories: BTreeMap<PackId, history::Reference>,
    loaded: BTreeSet<PackId>,
}

/// Why catalog bytes were refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CatalogError {
    /// Explicit versioned role authentication failed.
    #[error(transparent)]
    Trust(#[from] crate::trust::TrustError),
    /// A signed source served no signature.
    #[error("registry signature missing")]
    SignatureMissing,
    /// The signature does not verify against the enrolled key.
    #[error("registry catalog signature invalid")]
    SignatureInvalid,
    /// The bytes are not a supported catalog document.
    #[error("invalid registry catalog")]
    Malformed,
    /// The catalog exceeds its byte, flat-release or history query bounds.
    #[error("registry catalog exceeds limits")]
    Limit,
    /// A signed catalog names another registry.
    #[error("registry identity does not match its enrollment")]
    Identity,
    /// A signed catalog has no sequence number.
    #[error("signed registry catalog has no sequence")]
    SequenceMissing,
    /// The expiry is missing or not a whole-second UTC timestamp.
    #[error("registry catalog expiry is missing or invalid")]
    ExpiryInvalid,
    /// The signed catalog has expired.
    #[error("registry catalog has expired")]
    Expired,
    /// The same publisher/name and version appear twice.
    #[error("registry catalog repeats a release")]
    DuplicateRelease,
    /// A release has an unsafe path or malformed digest.
    #[error("registry release has an invalid path or digest")]
    InvalidEntry,
}

/// Lookup failure for a pack name within one catalog.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LookupError {
    /// No listed pack matches.
    #[error("pack not found in registry")]
    Missing,
    /// Several publishers list the name; the alternatives are fully qualified.
    #[error("pack name is ambiguous; use one of {0:?}")]
    Ambiguous(Vec<PackId>),
}

impl Catalog {
    /// Authenticates and parses catalog bytes for `source` at time `now`.
    ///
    /// Signed sources require a valid signature, their enrolled registry ID,
    /// a sequence and an unexpired `expires_at`. Local sources need none of
    /// them; a present expiry must still be well formed.
    ///
    /// # Errors
    /// Returns [`CatalogError`] for any authentication, schema or limit failure.
    pub fn verify(
        source: &Source,
        bytes: &[u8],
        signature: Option<&[u8]>,
        now: SystemTime,
    ) -> Result<Self, CatalogError> {
        // Bound the work before hashing or parsing, whoever supplied the bytes.
        if bytes.len() as u64 > MAX_CATALOG_BYTES {
            return Err(CatalogError::Limit);
        }
        if let Some(key) = source.key() {
            verify_signature(key, bytes, signature.ok_or(CatalogError::SignatureMissing)?)?;
        }
        Self::parse_authenticated(source, bytes, now)
    }

    /// Authenticates exact catalog bytes using an explicitly adopted root's
    /// current catalog role, retaining the original enrolled source identity.
    ///
    /// # Errors
    /// Returns [`CatalogError`] for trust, schema, identity, size or expiry failure.
    pub fn verify_versioned(
        root: &crate::trust::TrustedRoot,
        bytes: &[u8],
        signatures: &[u8],
        now: SystemTime,
    ) -> Result<Self, CatalogError> {
        root.verify_catalog(bytes, signatures, now)?;
        Self::parse_authenticated(root.source(), bytes, now)
    }

    fn parse_authenticated(
        source: &Source,
        bytes: &[u8],
        now: SystemTime,
    ) -> Result<Self, CatalogError> {
        let document: Document =
            serde_json::from_slice(bytes).map_err(|_| CatalogError::Malformed)?;
        if !matches!(document.schema_version, 1..=3)
            || (document.schema_version == 1 && document.commands.is_some())
            || (document.schema_version != 3 && document.histories.is_some())
            || (document.schema_version == 3 && document.histories.is_none())
        {
            return Err(CatalogError::Malformed);
        }
        if (document.schema_version != 3 && document.packs.len() > MAX_ENTRIES)
            || (document.schema_version == 3 && document.packs.len() > MAX_HEADS)
        {
            return Err(CatalogError::Limit);
        }
        if let Some(expiry) = &document.expires_at
            && !timestamp::is_utc_seconds(expiry)
        {
            return Err(CatalogError::ExpiryInvalid);
        }
        if source.is_signed() {
            if document.registry_id.as_deref() != source.registry_id() {
                return Err(CatalogError::Identity);
            }
            if document.sequence.is_none() {
                return Err(CatalogError::SequenceMissing);
            }
            let expiry = document
                .expires_at
                .as_deref()
                .ok_or(CatalogError::ExpiryInvalid)?;
            if timestamp::is_expired(expiry, now).ok_or(CatalogError::ExpiryInvalid)? {
                return Err(CatalogError::Expired);
            }
        }
        let mut seen = BTreeSet::new();
        let mut entries = document.packs;
        for entry in &mut entries {
            if !seen.insert((entry.id.clone(), entry.version.clone())) {
                return Err(CatalogError::DuplicateRelease);
            }
            if !names::is_artifact_path(&entry.path) {
                return Err(CatalogError::InvalidEntry);
            }
            entry.sha256 =
                digest::normalize_sha256(&entry.sha256).ok_or(CatalogError::InvalidEntry)?;
        }
        let commands = document.commands.unwrap_or_default();
        if document.schema_version != 3 && commands.len() > MAX_ENTRIES {
            return Err(CatalogError::Limit);
        }
        validate_commands(&entries, &commands)?;
        let histories = document.histories.unwrap_or_default();
        if document.schema_version == 3 {
            let heads: BTreeSet<_> = entries.iter().map(|entry| &entry.id).collect();
            if heads.len() != entries.len() || heads.len() != histories.len() {
                return Err(CatalogError::InvalidEntry);
            }
            for entry in &entries {
                let reference = histories.get(&entry.id).ok_or(CatalogError::InvalidEntry)?;
                reference.validate()?;
                if entry.version < reference.first
                    || entry.version > reference.last
                    || (reference.last.pre.is_empty() && entry.version != reference.last)
                    || (!entry.version.pre.is_empty() && entry.version != reference.last)
                {
                    return Err(CatalogError::InvalidEntry);
                }
            }
        }
        let entries_by_id = page::index(&entries);
        Ok(Self {
            source: source.identity().to_owned(),
            digest: digest::sha256_hex(bytes),
            heads: entries.clone(),
            heads_by_id: entries_by_id.clone(),
            entries_by_id,
            entries,
            registry_id: document.registry_id,
            sequence: document.sequence,
            expires_at: document.expires_at,
            commands,
            histories,
            loaded: BTreeSet::new(),
        })
    }

    /// Authenticated history root for a pack; flat catalogs have none.
    #[must_use]
    pub fn history(&self, id: &PackId) -> Option<&history::Reference> {
        self.histories.get(id)
    }

    pub(crate) fn history_loaded(&self, id: &PackId) -> bool {
        self.loaded.contains(id)
    }

    pub(crate) fn extend_history(
        &mut self,
        id: &PackId,
        entries: Vec<Entry>,
        complete: bool,
    ) -> Result<(), CatalogError> {
        let existing: BTreeMap<_, _> = self
            .entries
            .iter()
            .filter(|entry| entry.id == *id)
            .map(|entry| (&entry.version, entry))
            .collect();
        let head = self
            .heads
            .iter()
            .find(|entry| entry.id == *id)
            .ok_or(CatalogError::InvalidEntry)?;
        for entry in &entries {
            if entry.id != *id
                || (entry.version.pre.is_empty()
                    && (!head.version.pre.is_empty() || entry.version > head.version))
                || existing
                    .get(&entry.version)
                    .is_some_and(|old| **old != *entry)
            {
                return Err(CatalogError::InvalidEntry);
            }
        }
        if complete {
            let latest = entries
                .iter()
                .filter(|entry| entry.version.pre.is_empty())
                .max_by(|a, b| a.version.cmp(&b.version))
                .or_else(|| entries.iter().max_by(|a, b| a.version.cmp(&b.version)));
            if latest != Some(head) {
                return Err(CatalogError::InvalidEntry);
            }
        }
        let added: Vec<_> = entries
            .into_iter()
            .filter(|entry| !existing.contains_key(&entry.version))
            .collect();
        if existing.len().saturating_add(added.len()) > history::MAX_RELEASES {
            return Err(CatalogError::Limit);
        }
        for entry in added {
            self.entries_by_id
                .entry(entry.id.clone())
                .or_default()
                .insert(entry.version.clone(), self.entries.len());
            self.entries.push(entry);
        }
        if complete {
            self.loaded.insert(id.clone());
        }
        Ok(())
    }

    /// Advisory command basenames by pack ID from this authenticated catalog.
    /// These associations carry no permission authority.
    #[must_use]
    pub fn commands(&self) -> &BTreeMap<PackId, Vec<String>> {
        &self.commands
    }

    /// Identity of the source this catalog was authenticated against.
    #[must_use]
    pub fn source_identity(&self) -> &str {
        &self.source
    }

    /// SHA-256 of the exact authenticated catalog bytes.
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Listed releases in catalog order.
    ///
    /// Whole access remains public for consumer integrity checks and resolution
    /// across already loaded history. Consumer listings use [`Self::entries_page`].
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// Entries authenticated directly by discovery, excluding loaded history.
    ///
    /// Whole access remains public for consumer checkpoint and update comparison
    /// workflows. Consumer listings use [`Self::heads_page`].
    #[must_use]
    pub fn heads(&self) -> &[Entry] {
        &self.heads
    }

    /// The registry ID, required for signed sources.
    #[must_use]
    pub fn registry_id(&self) -> Option<&str> {
        self.registry_id.as_deref()
    }

    /// Monotonic publication sequence, required for signed sources.
    #[must_use]
    pub fn sequence(&self) -> Option<u64> {
        self.sequence
    }

    /// Whole-second UTC expiry, required for signed sources.
    #[must_use]
    pub fn expires_at(&self) -> Option<&str> {
        self.expires_at.as_deref()
    }

    /// Rechecks this catalog's expiry at `now`, for a catalog retained after
    /// verification. A local catalog without an expiry is always fresh.
    ///
    /// # Errors
    /// Returns [`CatalogError::Expired`] once the expiry has passed.
    pub fn check_fresh(&self, now: SystemTime) -> Result<(), CatalogError> {
        match self.expires_at.as_deref() {
            None => Ok(()),
            Some(expiry) => match timestamp::is_expired(expiry, now) {
                Some(false) => Ok(()),
                Some(true) => Err(CatalogError::Expired),
                None => Err(CatalogError::ExpiryInvalid),
            },
        }
    }

    /// Releases of one pack, highest version first.
    ///
    /// Whole access remains public for dependency resolution and exact-pin
    /// recovery. This allocates up to [`history::MAX_RELEASES`] references;
    /// consumer listings use [`Self::releases_page`].
    #[must_use]
    pub fn releases(&self, id: &PackId) -> Vec<&Entry> {
        let mut releases: Vec<_> = self.entries.iter().filter(|e| e.id == *id).collect();
        releases.sort_by(|a, b| b.version.cmp(&a.version));
        releases
    }

    /// The exact release of `id` at `version`.
    #[must_use]
    pub fn release(&self, id: &PackId, version: &Version) -> Option<&Entry> {
        self.entries
            .iter()
            .find(|e| e.id == *id && e.version == *version)
    }

    /// The release an operator selection means: the exact `version` when
    /// given, otherwise the highest stable (non-prerelease) version.
    #[must_use]
    pub fn select(&self, id: &PackId, version: Option<&Version>) -> Option<&Entry> {
        match version {
            Some(version) => self.release(id, version),
            None => self
                .entries
                .iter()
                .filter(|e| e.id == *id && e.version.pre.is_empty())
                .max_by(|a, b| a.version.cmp(&b.version)),
        }
    }

    /// Releases whose `publisher/name` contains `query`, in catalog order.
    ///
    /// Whole access remains public for callers requiring catalog-order results.
    /// Consumer listings use [`Self::search_page`] for bounded results and stable
    /// identity ordering.
    #[must_use]
    pub fn search(&self, query: &str) -> Vec<&Entry> {
        self.entries
            .iter()
            .filter(|e| e.id.to_string().contains(query))
            .collect()
    }

    /// Resolves `publisher/name` or a bare name to exactly one listed pack.
    ///
    /// # Errors
    /// Returns [`LookupError::Missing`] when nothing matches and
    /// [`LookupError::Ambiguous`] when a bare name has several publishers.
    pub fn lookup(&self, reference: &str) -> Result<PackId, LookupError> {
        let matches: BTreeSet<_> = self
            .entries
            .iter()
            .filter(|e| {
                if reference.contains('/') {
                    e.id.to_string() == reference
                } else {
                    e.id.name() == reference
                }
            })
            .map(|e| e.id.clone())
            .collect();
        let mut matches = matches.into_iter();
        match (matches.next(), matches.len()) {
            (None, _) => Err(LookupError::Missing),
            (Some(id), 0) => Ok(id),
            (Some(first), _) => Err(LookupError::Ambiguous(
                std::iter::once(first).chain(matches).collect(),
            )),
        }
    }
}

/// Checks command associations against stable pack IDs prepared once per catalog.
fn validate_commands(
    entries: &[Entry],
    commands: &BTreeMap<PackId, Vec<String>>,
) -> Result<(), CatalogError> {
    let stable_ids: BTreeSet<_> = entries
        .iter()
        .filter(|entry| entry.version.pre.is_empty())
        .map(|entry| &entry.id)
        .collect();
    for (id, names) in commands {
        if names.len() > MAX_COMMANDS {
            return Err(CatalogError::Limit);
        }
        if names.is_empty()
            || !stable_ids.contains(id)
            || names.iter().collect::<BTreeSet<_>>().len() != names.len()
            || names.iter().any(|name| !is_command(name))
        {
            return Err(CatalogError::InvalidEntry);
        }
    }
    Ok(())
}

fn is_command(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._+-".contains(&byte))
}

fn present_commands<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<BTreeMap<PackId, Vec<String>>>, D::Error> {
    BTreeMap::deserialize(input).map(Some)
}

fn present_histories<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<BTreeMap<PackId, history::Reference>>, D::Error> {
    BTreeMap::deserialize(input).map(Some)
}

pub(crate) const ML_DSA_RAW_BYTES: usize = 1952;
pub(crate) const ML_DSA_SPKI_BYTES: usize = 1974;
pub(crate) const ML_DSA_SIGNATURE_BYTES: usize = 3309;

pub(crate) fn verify_ml_dsa(
    public_hex: &str,
    bytes: &[u8],
    signature: &[u8],
) -> Result<(), CatalogError> {
    use aws_lc_rs::signature::{ML_DSA_65, UnparsedPublicKey};
    if ![ML_DSA_RAW_BYTES * 2, ML_DSA_SPKI_BYTES * 2].contains(&public_hex.len()) {
        return Err(CatalogError::SignatureInvalid);
    }
    let key =
        digest::decode(public_hex, public_hex.len() / 2).ok_or(CatalogError::SignatureInvalid)?;
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(|value| digest::decode(value, ML_DSA_SIGNATURE_BYTES))
        .ok_or(CatalogError::SignatureInvalid)?;
    UnparsedPublicKey::new(&ML_DSA_65, key)
        .verify(bytes, &signature)
        .map_err(|_| CatalogError::SignatureInvalid)
}

/// Verifies a hexadecimal Ed25519 `signature` over the exact `bytes`.
pub(crate) fn verify_signature(
    key: &str,
    bytes: &[u8],
    signature: &[u8],
) -> Result<(), CatalogError> {
    let signature = std::str::from_utf8(signature)
        .ok()
        .and_then(|s| digest::decode(s, 64))
        .ok_or(CatalogError::SignatureInvalid)?;
    let key = digest::decode(key, 32).ok_or(CatalogError::SignatureInvalid)?;
    ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, key)
        .verify(bytes, &signature)
        .map_err(|_| CatalogError::SignatureInvalid)
}

#[cfg(test)]
mod tests;
