//! Frozen codecs for authenticated, retained prerelease custom-rule sources,
//! and the refusal of pack sources in formats this Shield no longer reads.
//!
//! The historical documents are validated before translation. Their source bytes
//! remain the digest identity; these codecs do not acquire or rewrite policy.
use crate::policy::{Decision, Error, Scope, model, rules};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod normalized;
#[cfg(test)]
mod tests;
pub(in crate::policy) use normalized::{NormalizedAuthority, validate_normalized_authority};

/// Matching semantics authenticated alongside a compiled historical rule.
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::policy) struct Authority {
    pub(in crate::policy) matcher: model::Matcher,
    pub(in crate::policy) scope: Option<Scope>,
    pub(in crate::policy) mandatory: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Custom {
    schema_version: u8,
    rules: Vec<CustomRule>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomRule {
    id: String,
    scope: Scope,
    #[serde(default)]
    mandatory: bool,
    decision: Decision,
    matcher: model::Matcher,
    reason: String,
}

fn source(input: &str) -> Result<(Value, bool), Error> {
    if input.len() > crate::policy::MAX_DOCUMENT_BYTES {
        return Err(Error::Limit);
    }
    if input.len() > 1_048_576 {
        // Inspect only the envelope before allocating the full rule tree. Modern
        // documents have a larger budget and may put `kind` after their rules.
        #[derive(Deserialize)]
        struct Header {
            kind: Option<String>,
        }
        let header: Header = serde_json::from_str(input)
            .map_err(|_| Error::Syntax)
            .or_else(|_| crate::policy::parse_yaml(input))?;
        if header.kind.is_none() {
            return Err(Error::Limit);
        }
    }
    let value: Value = crate::policy::parse(input)?;
    let historical = value.is_object() && value.get("kind").is_none();
    Ok((value, historical))
}

fn decode<T: serde::de::DeserializeOwned>(value: Value, input: &str) -> Result<T, Error> {
    // YAML's typed String decoder preserves plain scalar text (for example
    // `reason: true`). The common value path must retain that compatibility.
    serde_json::from_value(value)
        .map_err(|_| Error::Syntax)
        .or_else(|_| crate::policy::parse(input))
}

/// Decode a retained pack source in the current pack format. Prerelease packs
/// without a `kind`, and every earlier `schema_version`, carried profiles and
/// variables; they are refused with the recovery instead of being translated.
pub(in crate::policy) fn pack(input: &str) -> Result<model::PackDocument, Error> {
    let (value, historical) = source(input)?;
    let found = value["schema_version"].as_u64();
    if historical
        || (value["kind"] == "pack"
            && found.is_some_and(|found| found != u64::from(crate::policy::PACK_FORMAT)))
    {
        return Err(Error::Format {
            what: "pack",
            found: found.unwrap_or(0),
        });
    }
    decode(value, input)
}

pub(in crate::policy) fn custom(input: &str) -> Result<model::CustomDocument, Error> {
    let (value, historical) = source(input)?;
    if !historical {
        let mut document: model::CustomDocument = decode(value, input)?;
        document
            .validate()
            .map_err(|error| model::at_rule(error, input))?;
        return Ok(document);
    }
    // A document without `kind` that is no historical one either is a current
    // document missing it, so the refusal names the current format's fields.
    historical_custom(value, input).map_err(|error| {
        if error.is_mismatch() {
            crate::policy::parse::<model::CustomDocument>(input)
                .err()
                .unwrap_or(error)
        } else {
            error
        }
    })
}

fn historical_custom(value: Value, input: &str) -> Result<model::CustomDocument, Error> {
    if value["rules"]
        .as_array()
        .is_some_and(|rows| rows.iter().any(|row| row.get("conditions").is_some()))
    {
        return normalized::document(value, input);
    }
    let source: Custom = decode(value, input)?;
    if !matches!(source.schema_version, 1 | 2) {
        return Err(Error::Contract("unsupported historical custom schema"));
    }
    let mut ids = BTreeSet::new();
    rule_count(source.rules.len())?;
    let mut rules = Vec::with_capacity(source.rules.len());
    for row in source.rules {
        if row.mandatory || row.scope != Scope::Project {
            return Err(Error::Contract("unsupported retained custom authority"));
        }
        validate_rule(&row.id, &row.reason, &row.matcher, &mut ids)?;
        if source.schema_version == 1 && row.matcher.semantic() {
            return Err(Error::Contract(
                "effect predicates require schema version 2",
            ));
        }
        rules.push(translate(
            &row.id,
            row.matcher,
            &row.reason,
            row.decision,
            Some(row.scope),
        )?);
    }
    model::CustomDocument::from_rules(rules)
}

fn translate(
    id: &str,
    matcher: model::Matcher,
    reason: &str,
    decision: Decision,
    scope: Option<Scope>,
) -> Result<rules::Rule, Error> {
    let value = serde_json::to_value(&matcher).map_err(|_| Error::Syntax)?;
    let mut conditions = json!({
        "domain":"argv","executable":value["executable"],"arguments":value["arguments"]
    });
    if let Some(effects) = value.get("possible_effects") {
        conditions["possible_effects"] = effects.clone();
    }
    let mut rule: rules::Rule = serde_json::from_value(json!({
        "id":id,"decision":decision,"conditions":conditions,"reason":reason
    }))
    .map_err(|_| Error::Syntax)?;
    rule.legacy = Some(Authority {
        matcher,
        scope,
        mandatory: false,
    });
    Ok(rule)
}

/// The source feature carries a matcher, never a caller-chosen rank or tier.
/// Only retained custom rules carry one.
pub(in crate::policy) fn validate_authority(rule: &rules::Rule, pack: bool) -> Result<(), Error> {
    let Some(authority) = &rule.legacy else {
        return Ok(());
    };
    if pack || authority.mandatory || authority.scope != Some(Scope::Project) {
        return Err(Error::Contract("unsupported historical matcher authority"));
    }
    let reason = rule.reason.as_deref().ok_or(Error::Contract(
        "historical matcher requires its original reason",
    ))?;
    let mut ids = BTreeSet::new();
    validate_rule(&rule.id, reason, &authority.matcher, &mut ids)?;
    let expected = translate(
        &rule.id,
        authority.matcher.clone(),
        reason,
        rule.decision,
        authority.scope,
    )?;
    if serde_json::to_value(rule).map_err(|_| Error::Syntax)?
        != serde_json::to_value(expected).map_err(|_| Error::Syntax)?
    {
        return Err(Error::Contract(
            "historical matcher must preserve its exact rule",
        ));
    }
    Ok(())
}

fn validate_rule(
    id: &str,
    reason: &str,
    matcher: &model::Matcher,
    ids: &mut BTreeSet<String>,
) -> Result<(), Error> {
    if !identifier(id) || !ids.insert(id.to_owned()) {
        return Err(Error::Contract(
            "rule IDs must be unique lowercase identifiers",
        ));
    }
    text(reason)?;
    matcher.validate()
}

fn rule_count(count: usize) -> Result<(), Error> {
    if count > 1024 {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn text(value: &str) -> Result<(), Error> {
    if value.trim().is_empty() || value.contains('\0') {
        Err(Error::Contract("nonempty text required"))
    } else if value.len() > 4096 {
        Err(Error::Limit)
    } else {
        Ok(())
    }
}
