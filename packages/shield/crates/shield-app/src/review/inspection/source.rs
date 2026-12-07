//! Selected raw bytes of a captured candidate, bound to its canonical lock.
use super::{Error, RuleRef};
use serde_json::{Value, json};

struct Source<'a> {
    candidate: &'a Value,
}
impl<'a> Source<'a> {
    fn open(candidate: &'a Value) -> Result<Self, Error> {
        if !candidate.is_object() {
            return Err(Error::CandidateUnavailable);
        }
        Ok(Self { candidate })
    }
    fn field(&self, field: &str, index: Option<usize>) -> Result<Value, Error> {
        Ok(match index {
            Some(index) => self.candidate[field]
                .get(index)
                .ok_or(Error::Missing)?
                .clone(),
            None => self.candidate[field].clone(),
        })
    }
    fn header(&self) -> Result<Value, Error> {
        let mut value = json!({});
        for field in ["schema_version", "kind", "trust", "lock"] {
            value[field] = self.field(field, None)?;
        }
        Ok(value)
    }
}

pub(in crate::review) fn policy(reference: &Value, revision: &str) -> Result<Value, Error> {
    let source = Source::open(reference)?;
    let mut candidate = source.header()?;
    crate::configuration::recorded_effective(&candidate, revision)?;
    candidate["rules"] = source.field("rules", None)?;
    crate::configuration::verify_recorded_fields(&candidate, revision)?;
    Ok(candidate)
}

/// Canonical lock identity only. No body, matcher or whole-bundle claim.
pub(in crate::review) fn revision(
    reference: &Value,
    expected: Option<&str>,
) -> Result<String, Error> {
    let candidate = Source::open(reference)?.header()?;
    match expected {
        Some(expected) => {
            crate::configuration::recorded_effective(&candidate, expected)?;
            Ok(expected.into())
        }
        None => crate::configuration::recorded_revision(&candidate).map_err(Into::into),
    }
}

pub(in crate::review) fn rules(
    reference: &Value,
    metadata: &Value,
    revision: &str,
    selector: Option<&Value>,
) -> Result<Value, Error> {
    let selected: Option<RuleRef> = selector
        .map(|value| {
            serde_json::from_value(value.clone())
                .map_err(|_| Error::Invalid("invalid rule reference"))
        })
        .transpose()?;
    let scope = match selected {
        None => RuleScope::All,
        Some(RuleRef::Custom { .. }) => RuleScope::Custom,
        Some(RuleRef::Pack { pack_selector, .. }) => RuleScope::for_pack(metadata, &pack_selector)?,
    };
    scoped_rules(reference, metadata, revision, scope)
}

#[derive(Clone, Copy)]
pub(in crate::review) enum RuleScope {
    All,
    Custom,
    Pack(usize),
}

impl RuleScope {
    pub(in crate::review) fn for_pack(metadata: &Value, selector: &str) -> Result<Self, Error> {
        metadata["installed"]
            .as_array()
            .into_iter()
            .flatten()
            .position(|pack| pack["selector"] == selector)
            .map(Self::Pack)
            .ok_or(Error::Missing)
    }

    pub(in crate::review) fn includes_pack(self, position: usize) -> bool {
        match self {
            Self::All => true,
            Self::Custom => false,
            Self::Pack(selected) => selected == position,
        }
    }
}

pub(in crate::review) fn scoped_rules(
    reference: &Value,
    metadata: &Value,
    revision: &str,
    scope: RuleScope,
) -> Result<Value, Error> {
    let source = Source::open(reference)?;
    let mut candidate = source.header()?;
    // Validate the canonical lock/revision before using any selected body.
    crate::configuration::recorded_effective(&candidate, revision)?;
    if !matches!(scope, RuleScope::Pack(_)) {
        candidate["rules"] = source.field("rules", None)?;
        candidate["local_rules"] = source.field("local_rules", None)?;
    }
    if !matches!(scope, RuleScope::Custom) {
        candidate["config"] = source.field("config", None)?;
        candidate["local_config"] = source.field("local_config", None)?;
        let count = metadata["installed"].as_array().map_or(0, Vec::len);
        if count > 64 {
            return Err(Error::Invalid("pack selection limit"));
        }
        let mut packs = vec![Value::Null; count];
        for (index, pack) in packs.iter_mut().enumerate() {
            if scope.includes_pack(index) {
                *pack = source.field("packs", Some(index))?;
            }
        }
        candidate["packs"] = json!(packs);
    }
    crate::configuration::verify_recorded_fields(&candidate, revision)?;
    if candidate.get("packs").is_some() {
        let config = crate::configuration::layers::merged(&candidate)?;
        for (index, source) in candidate["packs"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let Some(source) = source.as_str() else {
                continue;
            };
            let selected = &config["packs"][index];
            let row = &metadata["installed"][index];
            if row["id"] != selected["id"]
                || row["version"] != selected["version"]
                || row["profile"].as_str()
                    != Some(selected["profile"].as_str().unwrap_or("recommended"))
                || row["digest"] != crate::policy::fingerprint(source.as_bytes())
            {
                return Err(crate::policy::Error::ArtifactMismatch.into());
            }
        }
    }
    Ok(candidate)
}
