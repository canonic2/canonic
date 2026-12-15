//! Session-selector admission and matching through the shared prepared policy engine.
use super::{Error, Value, json};
use crate::policy::{CustomRules, Decision, Request};
use std::path::Path;

/// Inspect only an exact executable, argv and cwd. A family or a not-yet-created
/// cwd cannot establish a current Git footprint and keeps runtime-only checks.
pub(super) fn check_git(context: &super::Context, scope: &Value) -> Result<Vec<Value>, Error> {
    crate::diagnostics::trace::count("session_grants.git_preparations", 1);
    let root = Path::new(&context.project_root);
    let mut allow = None;
    let mut checks = Vec::new();
    for (index, selector) in scope.as_array().into_iter().flatten().enumerate() {
        let conditions = &selector["conditions"];
        let Some(executable) = conditions["executable"].as_str() else {
            continue;
        };
        if Path::new(executable).file_name().and_then(|s| s.to_str()) != Some("git") {
            continue;
        }
        if conditions["arguments"]["kind"] != "exact"
            || conditions["cwd"]["exact"]["root"] != "project"
        {
            continue;
        }
        let allow = if let Some(allow) = allow {
            allow
        } else {
            let current = crate::review::path_access::current(root)?;
            allow = Some(current);
            current
        };
        let arguments: Vec<String> = conditions["arguments"]["values"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        let cwd = root.join(conditions["cwd"]["exact"]["path"].as_str().unwrap_or(""));
        let status = cwd
            .canonicalize()
            .ok()
            .filter(|cwd| cwd.is_dir() && cwd.starts_with(root))
            .map_or("context_unavailable", |cwd| {
                crate::enforcement::protocol::git_scope_check(root, &cwd, &arguments, allow)
            });
        checks.push(json!({"alternative":index+1,"check":"git_protected_files",
            "status":status}));
    }
    Ok(checks)
}

pub(super) struct Selector {
    rules: CustomRules,
    executable_blake3: Option<blake3::Hash>,
}

/// A scope is an OR of closed, individually validated positive argv selectors.
pub(super) fn prepare(value: &Value) -> Result<Vec<Selector>, Error> {
    let selectors = value
        .as_array()
        .filter(|s| !s.is_empty() && s.len() <= 32)
        .ok_or(Error::Invalid(
            "unsupported_scope: select 1-32 argv alternatives",
        ))?;
    let mut rules = Vec::new();
    for (index, selector) in selectors.iter().enumerate() {
        let fields = selector
            .as_object()
            .ok_or(Error::Invalid("invalid scope selector"))?;
        if fields
            .keys()
            .any(|k| !["conditions", "requirements", "executable_blake3"].contains(&k.as_str()))
        {
            return Err(Error::Invalid(
                "unsupported_scope: expected conditions, requirements or executable_blake3",
            ));
        }
        let c = &selector["conditions"];
        let executable = &c["executable"];
        let literal = |v: &Value| {
            v.as_str()
                .is_some_and(|s| !s.is_empty() && !s.contains('\0'))
        };
        let finite = literal(executable)
            || executable.as_object().is_some_and(|o| o.len() == 1)
                && executable["one_of"]
                    .as_array()
                    .is_some_and(|xs| !xs.is_empty() && xs.len() <= 32 && xs.iter().all(literal));
        let cwd = &c["cwd"];
        let rooted = cwd["exact"]["root"] == "project" || cwd["within"]["root"] == "project";
        let arguments = &c["arguments"];
        if c["domain"] != "argv"
            || !finite
            || !rooted
            || !["exact", "options"].iter().any(|k| arguments["kind"] == *k)
            || c.get("possible_effects").is_some()
            || !crate::json::fits(selector, 10_000)
        {
            return Err(Error::Invalid(
                "unsupported_scope: use literal executables, project cwd and exact argv or a closed options grammar",
            ));
        }
        // Unknown options can execute a different operation; a session grant
        // never opts into forward-compatible argument acceptance.
        if arguments["kind"] == "options"
            && (arguments["operands"] == true
                || arguments["parse"] == "stop_at_operand"
                || arguments["leading"]["parse"] == "stop_at_operand"
                || arguments
                    .get("unknown_options")
                    .is_some_and(|v| v != "refuse")
                || arguments
                    .get("long_abbreviations")
                    .is_some_and(|v| v != false)
                || arguments["leading"]
                    .get("long_abbreviations")
                    .is_some_and(|v| v != false))
        {
            return Err(Error::Invalid(
                "unsupported_scope: use bounded operands and intermixed parsing; unknown options and abbreviations are refused",
            ));
        }
        let mut rule = json!({"id":format!("session-{index}"),"decision":"allow","conditions":c});
        if let Some(requirements) = selector.get("requirements") {
            rule["requirements"] = requirements.clone();
            rule["on_unmet"] = json!({"decision":"deny"});
        }
        let executable_blake3 = if let Some(pin) = fields.get("executable_blake3") {
            if !executable
                .as_str()
                .is_some_and(|s| Path::new(s).is_absolute())
                || arguments["kind"] != "exact"
                || cwd["exact"]["root"] != "project"
            {
                return Err(Error::Invalid(
                    "executable_blake3 needs an absolute executable, exact argv and exact project cwd",
                ));
            }
            Some(
                pin.as_str()
                    .and_then(|s| blake3::Hash::from_hex(s).ok())
                    .ok_or(Error::Invalid("expected a BLAKE3 digest"))?,
            )
        } else {
            None
        };
        rules.push(Selector {
            rules: CustomRules::from_rule_values(&[rule])?,
            executable_blake3,
        });
    }
    Ok(rules)
}

// A hook verifies the file at decision time. It cannot hold the host's
// executable open through exec. Never follow a redirected build path.
fn build_digest(request: &Request) -> Option<blake3::Hash> {
    use std::io::Read as _;
    const LIMIT: u64 = 512 * 1024 * 1024;
    let path = Path::new(&request.executable);
    let root = Path::new(&request.project).canonicalize().ok()?;
    if !path.starts_with(root) || path.canonicalize().ok()? != path {
        return None;
    }
    let metadata = path.symlink_metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LIMIT {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?.take(LIMIT + 1);
    let mut hash = blake3::Hasher::new();
    let bytes = std::io::copy(&mut file, &mut hash).ok()?;
    (bytes == metadata.len()).then(|| hash.finalize())
}

pub(super) fn matches(prepared: &[Selector], request: &Request) -> Result<bool, Error> {
    let digest = std::cell::OnceCell::new();
    for selector in prepared {
        if selector.rules.evaluate_observed(request)?.decision == Decision::Allow
            && selector.executable_blake3.is_none_or(|expected| {
                *digest.get_or_init(|| build_digest(request)) == Some(expected)
            })
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Resolve every claimed Deny override against the active, instance-qualified rule.
pub(super) fn overrides(value: &Value, rules: &Value) -> Result<Value, Error> {
    let references = value
        .as_array()
        .filter(|a| a.len() <= 32)
        .ok_or(Error::Invalid("invalid override_denies"))?;
    let mut seen = std::collections::BTreeSet::new();
    let mut evidence = Vec::new();
    for reference in references {
        if reference.as_object().is_none_or(|o| o.len() != 3)
            || reference["branch"] != "met"
            || !seen.insert(reference.to_string())
        {
            return Err(Error::Invalid(
                "unsupported_scope: overrides require distinct rule_ref, branch met and rule_digest",
            ));
        }
        let rule = rules["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["rule_ref"] == reference["rule_ref"])
            .ok_or(Error::Missing)?;
        if rule["kind"] == "precondition"
            || rule["decision"] != "deny"
            || rule["rule_digest"] != reference["rule_digest"]
        {
            return Err(Error::Invalid(
                "unsupported_scope: override must identify a current met Deny rule and its rule_digest",
            ));
        }
        let source = if rule["source"].is_string() {
            rule["source"].clone()
        } else {
            let pack = rule["source"]["id"].as_str().ok_or(Error::Invalid(
                "unsupported_scope: pack identity unavailable",
            ))?;
            let identity = rule["source"]["source_identity"]
                .as_str()
                .ok_or(Error::Invalid(
                    "unsupported_scope: registry identity unavailable",
                ))?;
            json!(format!("{identity}/{pack}"))
        };
        evidence.push(json!({"rule_ref":reference["rule_ref"],"source":source,"reason":rule["reason"],"rule_digest":reference["rule_digest"]}));
    }
    Ok(json!(evidence))
}

pub(super) fn covered_denies(overrides: &Value, evaluation: &Value) -> bool {
    let explanation = evaluation.get("explanation").unwrap_or(evaluation);
    if explanation["requirement_checks"]
        .as_array()
        .is_some_and(|a| {
            a.iter()
                .any(|c| c["status"] != "met" && c["applied"] != false)
        })
    {
        return false;
    }
    let denies: Vec<_> = explanation["matches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["applied"] != false && m["decision"] == "deny")
        .collect();
    !denies.is_empty()
        && denies.iter().all(|m| {
            m["branch"] == "met"
                && m["precondition"] != true
                && overrides.as_array().into_iter().flatten().any(|r| {
                    let rr = &r["rule_ref"];
                    rr["rule_id"] == m["rule_id"] && r["source"] == m["source"]
                })
        })
}
