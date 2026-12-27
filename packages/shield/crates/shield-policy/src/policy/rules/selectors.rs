//! Strict, reusable selectors. Patterns are prepared by the owning policy snapshot.
use crate::policy::{Error, Mismatch, rules::patterns::Provider};
use serde_json::Value;
use std::{collections::BTreeSet, path::Path};

pub(crate) fn fields(value: &Value, allowed: &[&str]) -> Result<(), Error> {
    let object = value.as_object().ok_or(Error::Syntax)?;
    if object.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(Error::Schema(Mismatch::unknown_field()));
    }
    Ok(())
}

/// The selector values of an `environment` predicate. Tree walkers descend
/// only into these: `fields` keys are variable names, never predicate keys,
/// and `exact` holds literal data.
pub(in crate::policy) fn environment_selectors(
    environment: &Value,
) -> impl Iterator<Item = &Value> {
    environment
        .get("fields")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(serde_json::Map::values)
}

/// [`environment_selectors`] for walkers that rewrite selectors in place.
pub(in crate::policy) fn environment_selectors_mut(
    environment: &mut Value,
) -> impl Iterator<Item = &mut Value> {
    environment
        .get_mut("fields")
        .and_then(Value::as_object_mut)
        .into_iter()
        .flat_map(serde_json::Map::values_mut)
}

pub(crate) fn text(value: &Value, nonempty: bool) -> Result<(), Error> {
    if let Some(s) = value.as_str() {
        return literal(s, nonempty);
    }
    fields(
        value,
        &[
            "exact",
            "prefix",
            "one_of",
            "regex",
            "glob",
            "not",
            "ignore_case",
        ],
    )?;
    let object = value.as_object().ok_or(Error::Syntax)?;
    if object.len() != 1 {
        return Err(Error::Contract("one text selector required"));
    }
    let (kind, operand) = object.iter().next().ok_or(Error::Syntax)?;
    if kind == "not" {
        if operand.get("not").is_some() {
            return Err(Error::Contract("not cannot contain another not"));
        }
        text(operand, nonempty)?;
    } else if kind == "ignore_case" {
        if ["regex", "glob", "not", "ignore_case"]
            .iter()
            .any(|kind| operand.get(kind).is_some())
        {
            return Err(Error::Contract(
                "ignore_case takes literal text, exact, prefix or one_of",
            ));
        }
        text(operand, nonempty)?;
    } else if kind == "one_of" {
        strings(operand, true, nonempty)?;
    } else {
        literal(
            operand.as_str().ok_or(Error::Syntax)?,
            nonempty || kind == "prefix",
        )?;
    }
    Ok(())
}

pub(in crate::policy) fn literal(value: &str, nonempty: bool) -> Result<(), Error> {
    if value.len() > 4096 {
        return Err(Error::Limit);
    }
    if value.contains('\0') || (nonempty && value.is_empty()) {
        return Err(Error::Contract("invalid selector text"));
    }
    Ok(())
}

pub(in crate::policy) fn strings(
    value: &Value,
    nonempty: bool,
    members_nonempty: bool,
) -> Result<(), Error> {
    let values = value.as_array().ok_or(Error::Syntax)?;
    if values.len() > 256 {
        return Err(Error::Limit);
    }
    if nonempty && values.is_empty() {
        return Err(Error::Contract("nonempty list required"));
    }
    let mut seen = BTreeSet::new();
    for v in values {
        let s = v.as_str().ok_or(Error::Syntax)?;
        literal(s, members_nonempty)?;
        if !seen.insert(s) {
            return Err(Error::Contract("duplicate selector member"));
        }
    }
    Ok(())
}

pub(in crate::policy) fn exact(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.get("exact").and_then(Value::as_str))
}

/// The portable suffix of a home-relative executable. Require normal path
/// components so joining it cannot escape or replace the home directory.
pub(super) fn home_executable_suffix(token: &str) -> Option<&str> {
    token
        .strip_prefix("~/")
        .filter(|suffix| normal_components(suffix))
}

/// Whether a token names an executable by its path from the working folder,
/// such as `./vendor/bin/phpunit` or `vendor/bin/phpunit`. A leading `~` or
/// `$` would name another folder once a shell expands it.
pub(super) fn relative_executable(token: &str) -> bool {
    token.contains('/')
        && !token.starts_with(['~', '$'])
        && normal_components(token.strip_prefix("./").unwrap_or(token))
}

fn normal_components(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|component| !matches!(component, "" | "." | ".."))
}

pub(super) fn expand_home_executable(suffix: &str, home: &Path) -> Option<String> {
    if !home.is_absolute() {
        return None;
    }
    let mut resolved = home.to_path_buf();
    resolved.extend(suffix.split('/'));
    let resolved = resolved.into_os_string().into_string().ok()?;
    (!resolved.chars().any(char::is_control)).then_some(resolved)
}

pub(in crate::policy) fn executable_literal_matches(literal: &str, value: &str) -> bool {
    executable_literal_is(literal, value, str::eq)
}

/// Compare a tool call's arguments with the ones a rule lists. They match
/// exactly, except that a listed `~/` path also stands for the same path in
/// the home folder, so shared policy need not hold one person's.
pub(super) fn arguments_match(listed: &Value, value: &Value) -> bool {
    match (listed, value) {
        (Value::Object(listed), Value::Object(value)) => {
            listed.len() == value.len()
                && listed.iter().all(|(name, listed)| {
                    value
                        .get(name)
                        .is_some_and(|value| arguments_match(listed, value))
                })
        }
        (Value::Array(listed), Value::Array(value)) => {
            listed.len() == value.len()
                && listed
                    .iter()
                    .zip(value)
                    .all(|(listed, value)| arguments_match(listed, value))
        }
        (Value::String(listed), Value::String(value)) => {
            listed == value || executable_literal_matches(listed, value)
        }
        _ => listed == value,
    }
}

/// Compare a value with a literal executable, expanding `~/` first.
fn executable_literal_is(literal: &str, value: &str, same: fn(&str, &str) -> bool) -> bool {
    let Some(suffix) = home_executable_suffix(literal) else {
        return same(literal, value);
    };
    std::env::home_dir()
        .and_then(|home| expand_home_executable(suffix, &home))
        .is_some_and(|absolute| same(&absolute, value))
}

/// Decide a literal executable selector (a string, `exact` or an all-string
/// `one_of`) without patterns, expanding `~/` as rules do. `None` means the
/// selector needs the pattern-aware matcher.
pub(in crate::policy) fn executable_literal_decision(
    selector: &Value,
    value: &str,
) -> Option<bool> {
    executable_decision(selector, value, str::eq)
}

fn executable_decision(
    selector: &Value,
    value: &str,
    same: fn(&str, &str) -> bool,
) -> Option<bool> {
    if let Some(literal) = exact(selector) {
        return Some(executable_literal_is(literal, value, same));
    }
    let items = selector["one_of"].as_array()?;
    items.iter().all(Value::is_string).then(|| {
        items
            .iter()
            .filter_map(Value::as_str)
            .any(|literal| executable_literal_is(literal, value, same))
    })
}

pub(in crate::policy) fn executable_matches(
    selector: &Value,
    value: &str,
    patterns: &dyn Provider,
) -> Result<bool, Error> {
    if let Some(decision) = executable_literal_decision(selector, value) {
        return Ok(decision);
    }
    if let Some(inner) = selector.get("not") {
        return Ok(!executable_matches(inner, value, patterns)?);
    }
    if let Some(inner) = selector.get("ignore_case")
        && let Some(decision) = executable_decision(inner, value, str::eq_ignore_ascii_case)
    {
        return Ok(decision);
    }
    matches(selector, value, patterns)
}

pub(crate) fn matches(
    selector: &Value,
    value: &str,
    patterns: &dyn Provider,
) -> Result<bool, Error> {
    // A negation decides only a present value; missing evidence never reaches
    // here, so `not` cannot turn an unknown field into a match.
    if let Some(inner) = selector.get("not") {
        return Ok(!matches(inner, value, patterns)?);
    }
    if let Some(inner) = selector.get("ignore_case") {
        return matches_ignoring_case(inner, value);
    }
    if let Some(literal) = exact(selector) {
        return Ok(literal == value);
    }
    if let Some(prefix) = selector["prefix"].as_str() {
        return Ok(value.starts_with(prefix));
    }
    if let Some(items) = selector["one_of"].as_array() {
        return Ok(items.iter().any(|v| v.as_str() == Some(value)));
    }
    for kind in ["regex", "glob"] {
        if let Some(source) = selector[kind].as_str() {
            return patterns.matches(&format!("{kind}:{source}"), value);
        }
    }
    Err(Error::Contract("invalid prepared text selector"))
}

/// Compare a literal selector without regard to the case of ASCII letters.
/// Other characters compare exactly, so no Unicode folding widens a match.
fn matches_ignoring_case(selector: &Value, value: &str) -> Result<bool, Error> {
    if let Some(literal) = exact(selector) {
        return Ok(literal.eq_ignore_ascii_case(value));
    }
    if let Some(prefix) = selector["prefix"].as_str() {
        return Ok(value
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix)));
    }
    if let Some(items) = selector["one_of"].as_array() {
        return Ok(items
            .iter()
            .filter_map(Value::as_str)
            .any(|literal| literal.eq_ignore_ascii_case(value)));
    }
    Err(Error::Contract("invalid prepared text selector"))
}

pub(in crate::policy) fn field_map(value: &Value) -> Result<(), Error> {
    let fields = value.as_object().ok_or(Error::Syntax)?;
    if fields.is_empty() || fields.len() > 256 {
        return Err(Error::Limit);
    }
    for (pointer, predicate) in fields {
        pointer_validate(pointer)?;
        self::fields(predicate, &["exact", "text", "not"])?;
        if predicate.as_object().is_none_or(|v| v.len() != 1) {
            return Err(Error::Syntax);
        }
        if let Some(selector) = predicate.get("text") {
            text(selector, false)?;
        }
        if let Some(inner) = predicate.get("not") {
            self::fields(inner, &["exact"])?;
            if inner.as_object().is_none_or(|fields| fields.len() != 1) {
                return Err(Error::Contract("field not requires one exact predicate"));
            }
        }
    }
    Ok(())
}

pub(in crate::policy) fn pointer_validate(pointer: &str) -> Result<(), Error> {
    if pointer.len() > 1024 {
        return Err(Error::Limit);
    }
    if (!pointer.is_empty() && !pointer.starts_with('/')) || pointer.contains('\0') {
        return Err(Error::Contract("invalid JSON pointer"));
    }
    for part in pointer.split('/').skip(1) {
        let mut chars = part.chars();
        while let Some(c) = chars.next() {
            if c == '~' && !matches!(chars.next(), Some('0' | '1')) {
                return Err(Error::Contract("invalid JSON pointer escape"));
            }
        }
    }
    Ok(())
}

pub(in crate::policy) fn fields_match(
    fields: &Value,
    input: &Value,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    for (pointer, predicate) in fields.as_object().ok_or(Error::Syntax)? {
        let Some(value) = input.pointer(pointer) else {
            return Ok(Some("field_missing"));
        };
        if let Some(expected) = predicate.get("exact") {
            if expected != value {
                return Ok(Some("predicate_mismatch"));
            }
        } else if let Some(expected) = predicate.get("not").and_then(|inner| inner.get("exact")) {
            // The pointer lookup above is deliberate: negation cannot turn a
            // missing field into evidence that an override was supplied.
            if expected == value {
                return Ok(Some("predicate_mismatch"));
            }
        } else if let Some(selector) = predicate.get("text") {
            let Some(value) = value.as_str() else {
                return Ok(Some("predicate_mismatch"));
            };
            if !matches(selector, value, patterns)? {
                return Ok(Some("predicate_mismatch"));
            }
        } else {
            return Err(Error::Syntax);
        }
    }
    Ok(None)
}
