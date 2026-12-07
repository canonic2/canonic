//! Requirements for explicit assignments on a shell command.
use super::{Error, Facts, Provider, selectors};
use serde_json::{Value, json};

pub(crate) const KEY: &str = "command_environment";
pub(crate) const CAPABILITY: &str = "command-environment-v1";
pub(in crate::policy) const MAX_ASSIGNMENTS: usize = 256;
pub(in crate::policy) const MAX_NAME_LENGTH: usize = 256;

/// Evidence extracted by the shell analyzer, separate from the inherited
/// environment. Keep duplicates so that every submitted value is checked.
#[derive(Clone, Copy)]
pub(crate) struct Assignments<'a> {
    pub(crate) values: &'a [(&'a str, &'a str)],
    pub(crate) launch_cwd: &'a str,
}

pub(super) fn validate(value: &Value) -> Result<(), Error> {
    let declarations = value.as_object().ok_or(Error::Syntax)?;
    if declarations.is_empty() || declarations.len() > MAX_ASSIGNMENTS {
        return Err(Error::Limit);
    }
    for (name, constraint) in declarations {
        if name.is_empty()
            || name.len() > MAX_NAME_LENGTH
            || !name.bytes().enumerate().all(|(index, byte)| {
                byte == b'_' || byte.is_ascii_alphabetic() || (index > 0 && byte.is_ascii_digit())
            })
        {
            return Err(Error::Contract(
                "expected a literal environment variable name",
            ));
        }
        selectors::fields(constraint, &["exact", "within"])?;
        match (constraint.get("exact"), constraint.get("within")) {
            (Some(exact), None) => selectors::literal(exact.as_str().ok_or(Error::Syntax)?, false)?,
            (None, Some(within)) => {
                selectors::fields(within, &["root"])?;
                if within["root"] != "read" {
                    return Err(Error::Contract(
                        "command environment paths require approved read roots",
                    ));
                }
            }
            _ => return Err(Error::Syntax),
        }
    }
    Ok(())
}

pub(super) fn check<'a>(
    declarations: &Value,
    facts: &Facts<'a>,
    patterns: &dyn Provider,
) -> Result<Option<(&'a str, &'static str)>, Error> {
    let Some(assignments) = facts.command_environment else {
        return Ok(None);
    };
    for &(name, value) in assignments.values {
        let Some(constraint) = declarations.get(name) else {
            return Ok(Some((name, "field_missing")));
        };
        let failure = if let Some(exact) = constraint.get("exact") {
            (exact.as_str() != Some(value)).then_some("predicate_mismatch")
        } else {
            match facts.locations {
                Some(locations) => locations.command_environment_path(
                    value,
                    assignments.launch_cwd,
                    constraint,
                    patterns,
                )?,
                None => Some("evidence_unavailable"),
            }
        };
        if let Some(code) = failure {
            return Ok(Some((name, code)));
        }
    }
    Ok(None)
}

pub(super) fn evidence(declarations: &Value, facts: &Facts<'_>, name: &str, code: &str) -> Value {
    let mut evidence = json!({"variable": name});
    if code == "evidence_unavailable" {
        return evidence;
    }
    // Missing declarations are conclusive even after the first failed value check.
    // Do not resume any value or filesystem checks for the remaining assignments.
    let unlisted: std::collections::BTreeSet<_> = facts
        .command_environment
        .into_iter()
        .flat_map(|assignments| assignments.values)
        .map(|&(other, _)| other)
        .filter(|other| {
            *other != name && other.len() <= MAX_NAME_LENGTH && declarations.get(other).is_none()
        })
        .collect();
    if !unlisted.is_empty() {
        evidence["other_unlisted_variables"] = json!(unlisted);
    }
    evidence
}
