//! Retains unverified project artifact bytes with a recomputable lock, never approval.

use super::{Candidate, LockDocument, Snapshot, layers};
use crate::{
    policy::{self, Error},
    policy_files,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::VecDeque, sync::Mutex};

/// Maximum encoded retained artifact size, including JSON escaping.
pub const MAX_BUNDLE_BYTES: usize = 512 * 1024 * 1024;
const MAX_CONTENT_BYTES: usize = crate::policy::MAX_DOCUMENT_BYTES;

/// Snapshots validated in this process, newest last, keyed by the digest of
/// their exact sources. One request follows the files, compares them and
/// rebuilds a proposal's two sides from the same bytes; validation depends on
/// those bytes alone, so each set is validated once instead of every time.
static VALIDATED: Mutex<VecDeque<(String, Snapshot)>> = Mutex::new(VecDeque::new());
/// A base, a candidate and the sides of the proposal being shown.
const VALIDATED_SETS: usize = 4;
/// Source sets larger than this are validated each time rather than retained,
/// so the memo holds at most a few project-sized snapshots, never full bundles.
const VALIDATED_SOURCE_BYTES: usize = 16 * 1024 * 1024;

/// Validate sources into a snapshot, reusing one already validated from the
/// same bytes. `previous` only lets unchanged packs reuse compiled patterns.
fn validate(
    merged: &str,
    packs: &[String],
    rules: Option<&str>,
    local_rules: Option<&str>,
    disabled: &[String],
    previous: Option<&Snapshot>,
) -> Result<Snapshot, Error> {
    let key = sources_key(merged, packs, rules, local_rules, disabled);
    let memo = || {
        VALIDATED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if let Some((_, snapshot)) = memo().iter().find(|(known, _)| *known == key) {
        shield_trace::count("policy.source_capture_reuses", 1);
        return Ok(snapshot.clone());
    }
    // Merged text is usually Shield's own, so its positions would mislead.
    let snapshot = Candidate::from_yaml(merged)
        .map_err(Error::unplaced)?
        .capture_reusing(packs, rules, local_rules, disabled, previous)?;
    let size = merged.len()
        + packs.iter().map(String::len).sum::<usize>()
        + rules.map_or(0, str::len)
        + local_rules.map_or(0, str::len);
    if size > VALIDATED_SOURCE_BYTES {
        return Ok(snapshot);
    }
    let mut memo = memo();
    if memo.len() == VALIDATED_SETS {
        memo.pop_front();
    }
    memo.push_back((key, snapshot.clone()));
    Ok(snapshot)
}

/// The digest of one exact set of sources, each part in its own position.
fn sources_key(
    merged: &str,
    packs: &[String],
    rules: Option<&str>,
    local_rules: Option<&str>,
    disabled: &[String],
) -> String {
    let part = |text: Option<&str>| {
        text.map_or_else(
            || "-".to_owned(),
            |text| policy::fingerprint(text.as_bytes()),
        )
    };
    let mut key = String::new();
    for text in [Some(merged), rules, local_rules] {
        key.push_str(&part(text));
        key.push(';');
    }
    for list in [packs, disabled] {
        for text in list {
            key.push_str(&part(Some(text)));
            key.push(',');
        }
        key.push(';');
    }
    policy::fingerprint(key.as_bytes())
}

/// Retained project source bytes and their artifact lock. All fields remain untrusted.
///
/// Each configuration layer keeps its own file's source; the merged
/// configuration is derived from them and never retained.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    schema_version: u8,
    kind: String,
    trust: String,
    config: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_config: Option<String>,
    packs: Vec<String>,
    #[serde(deserialize_with = "nullable_string")]
    rules: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    local_rules: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    disabled: Vec<String>,
    lock: LockDocument,
}

fn nullable_string<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(input)
}

impl Bundle {
    /// Capture validated source bytes and their reproducible lock without filesystem I/O.
    ///
    /// # Errors
    /// Rejects invalid configs/artifacts, mismatched identities, and aggregate limits.
    pub fn capture(config: &str, packs: &[String], rules: Option<&str>) -> Result<Self, Error> {
        Self::capture_layers(config, None, packs, rules, None, &[])
    }

    /// Capture both configuration layers' sources with their local custom rules
    /// and the retained artifacts of shared selections the local layer disables.
    /// Pack and disabled artifacts follow the merged configuration's order.
    ///
    /// # Errors
    /// Rejects invalid configs/artifacts, mismatched identities, and aggregate limits.
    pub fn capture_layers(
        config: &str,
        local_config: Option<&str>,
        packs: &[String],
        rules: Option<&str>,
        local_rules: Option<&str>,
        disabled: &[String],
    ) -> Result<Self, Error> {
        Self::capture_prepared(
            config,
            local_config,
            packs,
            rules,
            local_rules,
            disabled,
            None,
        )
        .map(|(bundle, _)| bundle)
    }

    /// [`Self::capture_layers`] that also returns the snapshot its validation
    /// produced, so callers needing both validate the sources once.
    ///
    /// # Errors
    /// Returns an error if the sources cannot be captured and prepared.
    pub fn capture_with_snapshot(
        config: &str,
        local_config: Option<&str>,
        packs: &[String],
        rules: Option<&str>,
        local_rules: Option<&str>,
        disabled: &[String],
    ) -> Result<(Self, Snapshot), Error> {
        Self::capture_prepared(
            config,
            local_config,
            packs,
            rules,
            local_rules,
            disabled,
            None,
        )
    }

    fn capture_prepared(
        config: &str,
        local_config: Option<&str>,
        packs: &[String],
        rules: Option<&str>,
        local_rules: Option<&str>,
        disabled: &[String],
        previous: Option<&Snapshot>,
    ) -> Result<(Self, Snapshot), Error> {
        let merged = layers::merge(config, local_config)?;
        let snapshot = validate(&merged, packs, rules, local_rules, disabled, previous)?;
        let bundle = Self {
            schema_version: 1,
            kind: "candidate-bundle".into(),
            trust: "unverified".into(),
            config: config.into(),
            local_config: local_config.map(str::to_owned),
            packs: packs.to_vec(),
            rules: rules.map(str::to_owned),
            local_rules: local_rules.map(str::to_owned),
            disabled: disabled.to_vec(),
            lock: snapshot.lock.document.clone(),
        };
        bundle.content_limit()?;
        Ok((bundle, snapshot))
    }

    /// Capture a changed candidate whose files are `previous`'s sources edited
    /// to their new documents, keeping each file's comments and layout where
    /// the edit allows. `merged` is the complete new merged configuration;
    /// `rules` and `local_rules` are the new custom-rule documents' sources.
    ///
    /// # Errors
    /// Rejects invalid documents, configs and artifacts, mismatched identities,
    /// and aggregate limits.
    pub fn revise(
        previous: &Value,
        merged: &Value,
        packs: &[String],
        rules: Option<&str>,
        local_rules: Option<&str>,
        disabled: &[String],
    ) -> Result<Self, Error> {
        Self::revise_prepared(previous, merged, packs, rules, local_rules, disabled, None)
            .map(|(bundle, _)| bundle)
    }

    /// Keep the validated snapshot captured from these exact edited sources.
    ///
    /// # Errors
    /// Returns an error if the candidate sources cannot produce a valid revised snapshot.
    pub fn revise_prepared(
        previous: &Value,
        merged: &Value,
        packs: &[String],
        rules: Option<&str>,
        local_rules: Option<&str>,
        disabled: &[String],
        patterns: Option<&Snapshot>,
    ) -> Result<(Self, Snapshot), Error> {
        let (shared, local) = layers::split(
            &merged.to_string(),
            (
                previous["config"].as_str(),
                previous["local_config"].as_str(),
            ),
        )?;
        let config = edited(previous, "config", Some(&shared))?
            .ok_or(Error::Contract("candidate configuration missing"))?;
        Self::capture_prepared(
            &config,
            edited(previous, "local_config", local.as_deref())?.as_deref(),
            packs,
            edited(previous, "rules", rules)?.as_deref(),
            edited(previous, "local_rules", local_rules)?.as_deref(),
            disabled,
            patterns,
        )
    }

    /// Parse strict JSON and recompute all embedded contents against the captured lock.
    ///
    /// # Errors
    /// Rejects malformed/unknown/duplicate fields, incompatible metadata, tampering,
    /// invalid policy contents, and encoded/decoded resource limits.
    pub fn from_json(bytes: &[u8]) -> Result<Self, Error> {
        let bundle = Self::decode(bytes)?;
        bundle.snapshot()?;
        Ok(bundle)
    }

    /// Reconstruct the snapshot while validating retained bytes once. Callers
    /// needing the snapshot do not need to validate and discard it first.
    ///
    /// # Errors
    /// Returns an error if the serialized bundle fails decoding or validation.
    pub fn snapshot_from_json(bytes: &[u8]) -> Result<Snapshot, Error> {
        Self::decode(bytes)?.snapshot()
    }

    fn decode(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() > MAX_BUNDLE_BYTES {
            return Err(Error::Limit);
        }
        serde_json::from_slice(bytes).map_err(|_| Error::Syntax)
    }

    /// Reconstruct a validated in-memory preview snapshot; this creates no active state.
    ///
    /// # Errors
    /// Rejects incompatible metadata, altered source/lock bytes, invalid policy, and limits.
    pub fn snapshot(&self) -> Result<Snapshot, Error> {
        if self.schema_version != 1 || self.kind != "candidate-bundle" || self.trust != "unverified"
        {
            return Err(Error::Contract("invalid candidate bundle metadata"));
        }
        self.content_limit()?;
        let merged = layers::merge(&self.config, self.local_config.as_deref())?;
        let snapshot = validate(
            &merged,
            &self.packs,
            self.rules.as_deref(),
            self.local_rules.as_deref(),
            &self.disabled,
            None,
        )?;
        if snapshot.lock.document != self.lock {
            return Err(Error::Contract(
                "candidate bundle lock differs from retained bytes",
            ));
        }
        Ok(snapshot)
    }
}

/// One file's new source: the previous candidate's source for `field` edited
/// to the document `target` holds, or `target`'s bytes when they are the
/// previous source itself.
fn edited(previous: &Value, field: &str, target: Option<&str>) -> Result<Option<String>, Error> {
    let Some(target) = target else {
        return Ok(None);
    };
    let source = previous[field].as_str();
    if source == Some(target) {
        return Ok(Some(target.to_owned()));
    }
    let document: Value = policy::parse(target)?;
    Ok(Some(policy_files::write(source, &document)?.text))
}

impl Bundle {
    fn content_limit(&self) -> Result<(), Error> {
        let artifacts = self.packs.iter().chain(&self.disabled);
        if self.packs.len() + self.disabled.len() > 64
            || artifacts.map(String::len).sum::<usize>()
                + self.config.len()
                + self.local_config.as_ref().map_or(0, String::len)
                + self.rules.as_ref().map_or(0, String::len)
                + self.local_rules.as_ref().map_or(0, String::len)
                > MAX_CONTENT_BYTES
        {
            return Err(Error::Limit);
        }
        Ok(())
    }
}
