//! Whether a decision holds whatever the unknown arguments of a request are.
use super::{Plan, executable_candidate, policy_time, query};
use crate::policy::{
    Error, Request,
    rules::{Rule, patterns::Provider},
    selectors,
};
use serde_json::Value;

/// Fields that decide a request without looking at the text of an argument.
/// `targets` reads the paths a command names, so the caller must know that no
/// unknown argument is one.
const INDEPENDENT: [&str; 9] = [
    "domain",
    "executable",
    "targets",
    "cwd",
    "environment",
    "command_environment",
    "executable_location",
    "executable_blake3",
    "possible_effects",
];

impl Plan {
    /// Whether every rule decides `request` the same for any value of the
    /// arguments at `unknown`, none of which names a path. A rule whose
    /// arguments cannot be compared by position counts as depending on them.
    pub(crate) fn ignores_values(
        &self,
        request: &Request,
        unknown: &[usize],
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let independent = |fields: &Value| -> Result<bool, Error> {
            for (key, value) in fields.as_object().ok_or(Error::Syntax)? {
                let holds = if key == "arguments" {
                    ignores_arguments(value, &request.arguments, unknown, self)?
                } else {
                    INDEPENDENT.contains(&key.as_str())
                };
                if !holds {
                    return Ok(false);
                }
            }
            Ok(true)
        };
        for gate in self
            .metadata
            .packs
            .iter()
            .flat_map(|pack| &pack.document.preconditions)
            .filter(|gate| gate.domain() == "argv")
        {
            if !self.names_executable(&gate.conditions, request)? {
                continue;
            }
            for fields in std::iter::once(&gate.conditions).chain(&gate.requires_any) {
                if !independent(fields)? {
                    return Ok(false);
                }
            }
        }
        // Exact, prefix, then the shared invocations of this executable.
        for kind in 0..=4 {
            let first = query(kind, &request.executable);
            let mut end = first.clone();
            *end.last_mut().ok_or(Error::Syntax)? = 1;
            let rows = self.bound(&first, false)?..self.bound(&end, false)?;
            if kind > 1 {
                if !rows.is_empty() {
                    return Ok(false);
                }
                continue;
            }
            for position in rows {
                checkpoint()?;
                let entry = self.entry(position)?;
                if !rule_ignores_values(
                    &decode(&self.bytes[entry.key_end..entry.end])?,
                    &independent,
                )? {
                    return Ok(false);
                }
            }
        }
        let broad = query(8, "argv");
        for position in self.bound(&broad, false)?..self.bound(&broad, true)? {
            checkpoint()?;
            let entry = self.entry(position)?;
            let row = &self.bytes[entry.key_end..entry.end];
            if !executable_candidate(row, &request.executable)? {
                continue;
            }
            let rule = decode(row)?;
            if self.names_executable(&rule.conditions, request)?
                && !rule_ignores_values(&rule, &independent)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// A location selector such as `root` is resolved per request, so it may
    /// name any executable.
    fn names_executable(&self, conditions: &Value, request: &Request) -> Result<bool, Error> {
        if conditions["executable"].get("root").is_some() {
            return Ok(true);
        }
        self.could_match_executable(conditions, &request.executable)
    }
}

fn decode(row: &[u8]) -> Result<Rule, Error> {
    serde_json::from_slice(row).map_err(|_| Error::Syntax)
}

fn rule_ignores_values(
    rule: &Rule,
    independent: &dyn Fn(&Value) -> Result<bool, Error>,
) -> Result<bool, Error> {
    if let Some(expiry) = &rule.expires_at {
        let expiry = canonic_registry_kit::timestamp::parse(expiry).ok_or(Error::Syntax)?;
        // An expired rule decides nothing.
        if expiry <= policy_time()? {
            return Ok(true);
        }
    }
    Ok(rule.legacy.is_none()
        && rule.legacy_normalized.is_none()
        && independent(&rule.conditions)?
        && rule.requirements.as_ref().map_or(Ok(true), independent)?)
}

/// Whether an argument grammar gives one answer for every value at `unknown`:
/// it reads no argument there, or the known ones already rule it out.
fn ignores_arguments(
    grammar: &Value,
    arguments: &[String],
    unknown: &[usize],
    patterns: &dyn Provider,
) -> Result<bool, Error> {
    let kind = grammar["kind"].as_str().unwrap_or_default();
    if kind == "any" {
        return Ok(true);
    }
    if !matches!(kind, "exact" | "prefix") || grammar.get("leading").is_some() {
        return Ok(false);
    }
    let values = grammar["values"].as_array().ok_or(Error::Syntax)?;
    if values.len() > arguments.len() || kind == "exact" && values.len() != arguments.len() {
        return Ok(true);
    }
    let mut reads_unknown = false;
    for (index, (value, argument)) in values.iter().zip(arguments).enumerate() {
        if unknown.contains(&index) {
            reads_unknown = true;
        } else if !selectors::matches(value, argument, patterns)? {
            return Ok(true);
        }
    }
    Ok(!reads_unknown)
}
