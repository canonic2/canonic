//! Owns bounded literal-request domain comparison and unverified evidence.

use super::{Comparison, Effective, Snapshot, compare, evaluation::Prepared};
use crate::policy::{self, Error, Request, Scope, feedback::Bound, resolution::partition};
use serde::Serialize;
mod bounds;
mod feedback;
mod symbolic;

#[cfg(test)]
mod override_tests;
#[cfg(test)]
mod tests;

/// Relation only within the completed literal request domain described by coverage.
#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Relation {
    /// Both candidates make the same decision for all covered valid argv.
    Equivalent,
    /// At least one decision tightens and none relax in the covered domain.
    Restrictive,
    /// At least one decision relaxes and none tighten in the covered domain.
    Expansive,
    /// The completed domain contains both relaxations and restrictions.
    Mixed,
    /// The model relation is unproved; witnesses alone do not establish its bound.
    Unknown,
}

/// Read-only comparison over the current literal matcher model.
#[derive(Debug, Serialize)]
pub struct DomainComparison {
    /// Selected effective agent feedback, separate from permission decisions.
    feedback_changes: policy::feedback::Summary,
    feedback_permission_identity: serde_json::Value,
    schema_version: u8,
    kind: &'static str,
    mode: &'static str,
    trust: &'static str,
    coverage: &'static str,
    algorithm: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    decision_bound: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    symbolic_regions: Option<usize>,
    limits: partition::Limits,
    host_os: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project: Option<String>,
    /// Whether the reported model relation was established by partitioning or proof.
    pub complete: bool,
    /// Decision relation within this model/context only, never an activation right.
    pub relation: Relation,
    /// Number of evaluated representatives, including any redundant truth vectors.
    pub evaluated_regions: usize,
    incomplete_reason: Option<partition::Incomplete>,
    /// First deterministic relaxation witness, when found.
    pub expansion: Option<Comparison>,
    /// First deterministic restriction witness, when found.
    pub restriction: Option<Comparison>,
    before: Effective,
    after: Effective,
    /// Fingerprint of the complete serialized report with this field empty.
    pub revision: String,
}

/// Compare all current valid literal argv matching regions at one fixed context.
/// A bounded complete result concerns model decisions only. Incomplete results
/// retain any observed witnesses and always report unknown relation.
///
/// # Errors
/// Rejects invalid candidates/context or shared evaluation/serialization failures.
pub fn compare_argv(
    before: &[(Scope, Snapshot)],
    after: &[(Scope, Snapshot)],
    cwd: &str,
    project: &str,
) -> Result<DomainComparison, Error> {
    comparison(before, after, Some((cwd, project)))
}

/// Compare all valid literal executable/argv/cwd/project matching regions on
/// this host. Context representatives are synthetic strings, without filesystem
/// discovery or canonicalization. Completion proves only model decision relation.
///
/// # Errors
/// Rejects invalid candidates or shared evaluation/serialization failures.
pub fn compare_policy(
    before: &[(Scope, Snapshot)],
    after: &[(Scope, Snapshot)],
) -> Result<DomainComparison, Error> {
    comparison(before, after, None)
}

fn comparison(
    before: &[(Scope, Snapshot)],
    after: &[(Scope, Snapshot)],
    fixed: Option<(&str, &str)>,
) -> Result<DomainComparison, Error> {
    let first = Prepared::new(before)?;
    let second = Prepared::new(after)?;
    let (cwd, project) = fixed.unwrap_or((partition::absolute_root(), partition::absolute_root()));
    let context = validation_context(cwd, project)?;
    let feedback =
        policy::feedback::inspect(&first.packs, &first.custom, &second.packs, &second.custom);
    let identity_status = feedback::equivalent(before, after, &feedback);
    if identity_status == "proved" {
        return identity_comparison(
            first.effective,
            second.effective,
            fixed,
            feedback.summary,
            identity_status,
        );
    }
    // Validate both complete selected policies even if construction hits a budget.
    let first_validation = first.policy(&context)?;
    let second_validation = second.policy(&context)?;
    let custom_bound = feedback::custom_decision_bound(before, after, feedback.remaining);
    let packs: Vec<_> = first.packs.iter().chain(&second.packs).copied().collect();
    let customs: Vec<_> = first.custom.iter().chain(&second.custom).copied().collect();
    let normalized = has_normalized(&first, &second);
    if normalized && custom_bound.is_none() {
        return normalized_comparison(
            first.effective,
            second.effective,
            fixed,
            feedback.summary,
            identity_status,
            custom_bound,
        );
    }

    let mut regions = if fixed.is_some() {
        partition::build(&packs, &customs, cwd, project)?
    } else {
        partition::build_all(&packs, &customs)?
    };
    // Equality of every selected artifact byte fingerprint proves
    // the same deterministic decision function without partitioning effects.
    // This is a model proof; it cannot authenticate artifacts or tool semantics.
    let identical = first_validation.revision == second_validation.revision
        && first.effective.access_paths() == second.effective.access_paths()
        && first.effective.explicit_access() == second.effective.explicit_access();
    if first.effective.explicit_access() != second.effective.explicit_access()
        || first.effective.access_paths() != second.effective.access_paths()
    {
        regions.incomplete = Some(partition::Incomplete::UnsupportedSemanticDomain);
    }
    let semantic_identity =
        regions.incomplete == Some(partition::Incomplete::UnsupportedSemanticDomain) && identical;
    if semantic_identity {
        regions.incomplete = None;
    }
    let custom_bound = custom_bound
        .filter(|_| regions.incomplete == Some(partition::Incomplete::UnsupportedSemanticDomain));
    let symbolic = if custom_bound.is_none() {
        symbolic::prepare(&first, &second, fixed, &mut regions)?
    } else {
        None
    };
    let decision_bound = custom_bound.or(symbolic.map(|(bound, _)| bound));
    // Preconditions or other rule domains leave no complete partition; the
    // command rules still give example requests, decided by both full
    // policies, so the review can show real changes. The result stays incomplete.
    if regions.incomplete == Some(partition::Incomplete::UnsupportedSemanticDomain)
        && regions.requests.is_empty()
    {
        regions.requests = examples(&packs, &customs, fixed);
    }
    let (expansion, restriction) = witnesses(&first, &second, before, after, &regions.requests)?;
    if bounds::finish(decision_bound, expansion.is_some(), restriction.is_some())? {
        regions.incomplete = None;
    }
    // Partitions and bounds cover commands as written. A directory option
    // decides some commands as their rewritten form, so only identical
    // policies keep a proved relation; witnesses above still count.
    bound_directory_options(&first, &second, identical, &mut regions);
    if !identical {
        bound_launched_commands(&first, &second, &context, &mut regions)?;
    }
    literal_report(
        first.effective,
        second.effective,
        fixed,
        feedback.summary,
        identity_status,
        Findings {
            regions,
            custom_bound,
            symbolic,
            decision_bound,
            normalized,
            semantic_identity,
            expansion,
            restriction,
        },
    )
}

struct Findings {
    regions: partition::Partition,
    custom_bound: Option<Bound>,
    symbolic: Option<(Bound, usize)>,
    decision_bound: Option<Bound>,
    normalized: bool,
    semantic_identity: bool,
    expansion: Option<Comparison>,
    restriction: Option<Comparison>,
}

fn literal_report(
    before: Effective,
    after: Effective,
    fixed: Option<(&str, &str)>,
    feedback_changes: policy::feedback::Summary,
    identity_status: &'static str,
    findings: Findings,
) -> Result<DomainComparison, Error> {
    let Findings {
        regions,
        custom_bound,
        symbolic,
        decision_bound,
        normalized,
        semantic_identity,
        expansion,
        restriction,
    } = findings;
    let complete = regions.incomplete.is_none();
    let relation = witnessed_relation(complete, expansion.is_some(), restriction.is_some());
    let (coverage, algorithm) = if custom_bound.is_some() {
        (
            if normalized {
                "normalized-request-decision-bound"
            } else {
                "argv-v1-same-condition-decision-bound"
            },
            "selected-condition-decision-bound-v1",
        )
    } else if symbolic.is_some() {
        (
            if fixed.is_some() {
                "argv-v1-symbolic-bound-possible-effects-v2-fixed-context"
            } else {
                "argv-v1-symbolic-bound-possible-effects-v2-all-contexts"
            },
            "argv-symbolic-possible-effects-bound-v1",
        )
    } else {
        report_model(semantic_identity, regions.semantic, fixed.is_some())
    };
    let result = DomainComparison {
        feedback_changes,
        feedback_permission_identity: identity_report(identity_status),
        schema_version: if regions.semantic { 2 } else { 1 },
        kind: if fixed.is_some() {
            "argv-domain-comparison"
        } else {
            "policy-domain-comparison"
        },
        mode: "preview",
        trust: "unverified",
        coverage,
        algorithm,
        limits: partition::limits(),
        decision_bound: decision_bound.map(bounds::label),
        symbolic_regions: symbolic.map(|(_, count)| count),
        host_os: std::env::consts::OS,
        cwd: fixed.map(|(cwd, _)| cwd.into()),
        project: fixed.map(|(_, project)| project.into()),
        complete,
        relation,
        evaluated_regions: regions.requests.len(),
        incomplete_reason: regions.incomplete,
        expansion,
        restriction,
        before,
        after,
        revision: String::new(),
    };
    encode_comparison(result)
}

fn encode_comparison(mut result: DomainComparison) -> Result<DomainComparison, Error> {
    let bytes = serde_json::to_vec(&result)
        .map_err(|_| Error::Contract("domain comparison serialization failed"))?;
    result.revision = policy::fingerprint(&bytes);
    Ok(result)
}

fn bound_directory_options(
    first: &Prepared<'_>,
    second: &Prepared<'_>,
    identical: bool,
    regions: &mut partition::Partition,
) {
    if regions.incomplete.is_none()
        && !identical
        && !(first.directory_options.is_empty() && second.directory_options.is_empty())
    {
        regions.incomplete = Some(partition::Incomplete::DirectoryOptions);
    }
}

/// An unmatched `env` yields to the command it launches, while a rule for
/// `env` keeps its decision. Between policies that differ in that, or in the
/// variables `env` may set, the written decisions prove no relation: even an
/// Ask that becomes the unmatched Deny can allow the launched command.
fn bound_launched_commands(
    first: &Prepared<'_>,
    second: &Prepared<'_>,
    context: &Request,
    regions: &mut partition::Partition,
) -> Result<(), Error> {
    if regions.incomplete.is_some() {
        return Ok(());
    }
    let variables = |policy: &Prepared<'_>| -> std::collections::BTreeSet<String> {
        policy
            .packs
            .iter()
            .flat_map(|pack| pack.code_variable_names())
            .map(str::to_owned)
            .collect()
    };
    let mut differs = variables(first) != variables(second);
    let names = ["env", "/usr/bin/env"];
    // Rules that name no `env` arguments have no representative of their own.
    let launches = names.map(|name| Request {
        executable: name.into(),
        arguments: vec!["ACME=1".into(), "acme".into()],
        ..context.clone()
    });
    for request in regions
        .requests
        .iter()
        .filter(|request| names.contains(&request.executable.as_str()))
        .chain(&launches)
    {
        if differs {
            break;
        }
        let (before, after) = (first.policy(request)?, second.policy(request)?);
        differs = before.trusted_exec_fallback() != after.trusted_exec_fallback();
    }
    if differs {
        regions.incomplete = Some(partition::Incomplete::LaunchedCommands);
    }
    Ok(())
}

fn validation_context(cwd: &str, project: &str) -> Result<Request, Error> {
    let context = Request {
        executable: "shield-context-validation".into(),
        arguments: Vec::new(),
        cwd: cwd.into(),
        project: project.into(),
    };
    context.validate()?;
    Ok(context)
}

fn witnessed_relation(complete: bool, expansion: bool, restriction: bool) -> Relation {
    if !complete {
        return Relation::Unknown;
    }
    match (expansion, restriction) {
        (false, false) => Relation::Equivalent,
        (false, true) => Relation::Restrictive,
        (true, false) => Relation::Expansive,
        (true, true) => Relation::Mixed,
    }
}

fn identity_comparison(
    before: Effective,
    after: Effective,
    fixed: Option<(&str, &str)>,
    feedback: policy::feedback::Summary,
    status: &'static str,
) -> Result<DomainComparison, Error> {
    let mut result = normalized_comparison(before, after, fixed, feedback, status, None)?;
    result.complete = true;
    result.relation = Relation::Equivalent;
    result.coverage = "normalized-request-decision-model";
    result.algorithm = "selected-permission-structure-identity-v1";
    result.incomplete_reason = None;
    result.revision.clear();
    result.revision = policy::fingerprint(
        &serde_json::to_vec(&result).map_err(|_| Error::Contract("comparison encoding"))?,
    );
    Ok(result)
}

/// Example requests from the command rules. Examples prove nothing about
fn has_normalized(first: &Prepared<'_>, second: &Prepared<'_>) -> bool {
    !first.effective.mcp_connections().is_empty()
        || !second.effective.mcp_connections().is_empty()
        || first
            .packs
            .iter()
            .chain(&second.packs)
            .any(|pack| pack.has_mcp_integrations())
        || first
            .custom
            .iter()
            .chain(&second.custom)
            .any(|c| policy::has_normalized(c))
}

/// Example requests from the command rules. Examples prove nothing about
/// completeness, so a small sample keeps a proposal within its tool deadline
/// even with large packs.
fn examples(
    packs: &[&policy::Pack],
    customs: &[&policy::CustomRules],
    fixed: Option<(&str, &str)>,
) -> Vec<Request> {
    const MAX_EXAMPLES: usize = 256;
    let mut requests = partition::examples(packs, customs, fixed);
    requests.truncate(MAX_EXAMPLES);
    let budget = partition::witness_budget(packs, customs).min(MAX_EXAMPLES);
    bounds::augment(&mut requests, budget);
    requests.truncate(MAX_EXAMPLES);
    requests
}

/// The first request each policy decides more permissively than the other.
fn witnesses(
    first: &Prepared<'_>,
    second: &Prepared<'_>,
    before: &[(Scope, Snapshot)],
    after: &[(Scope, Snapshot)],
    requests: &[Request],
) -> Result<(Option<Comparison>, Option<Comparison>), Error> {
    let mut expansion = None;
    let mut restriction = None;
    for request in requests {
        // Later requests cannot change a report that holds both witnesses.
        if expansion.is_some() && restriction.is_some() {
            break;
        }
        let previous = first.policy(request)?.decision;
        let next = second.policy(request)?.decision;
        if next < previous && expansion.is_none() {
            expansion = Some(compare(before, after, request)?);
        } else if next > previous && restriction.is_none() {
            restriction = Some(compare(before, after, request)?);
        }
    }
    Ok((expansion, restriction))
}

fn report_model(identity: bool, semantic: bool, fixed: bool) -> (&'static str, &'static str) {
    match (identity, semantic, fixed) {
        (true, _, true) => (
            "argv-v1-identical-selected-policy-possible-effects-v2-fixed-context",
            "selected-artifact-identity-v1",
        ),
        (true, _, false) => (
            "argv-v1-identical-selected-policy-possible-effects-v2-all-contexts",
            "selected-artifact-identity-v1",
        ),
        (_, true, true) => (
            "argv-v1-exact-possible-effects-v2-fixed-context",
            "argv-exact-effects-trie-v2",
        ),
        (_, true, false) => (
            "argv-v1-exact-possible-effects-v2-all-contexts",
            "context-argv-exact-effects-trie-v2",
        ),
        (_, _, true) => ("argv-v1-fixed-context", "argv-trie-v1"),
        _ => ("argv-v1-all-contexts", "context-argv-trie-v1"),
    }
}

fn identity_report(status: &'static str) -> serde_json::Value {
    serde_json::json!({"status":status,"aggregate_work_budget_bytes":policy::feedback::WORK_BYTES,"entry_budget_bytes":2*1024*1024,"authorization":"none"})
}

fn normalized_comparison(
    before: Effective,
    after: Effective,
    fixed: Option<(&str, &str)>,
    feedback_changes: policy::feedback::Summary,
    identity_status: &'static str,
    bound: Option<Bound>,
) -> Result<DomainComparison, Error> {
    let mut result = DomainComparison {
        feedback_changes,
        feedback_permission_identity: identity_report(identity_status),
        schema_version: 1,
        kind: "policy-domain-comparison",
        mode: "preview",
        trust: "unverified",
        coverage: "normalized-request-conditions",
        algorithm: if bound.is_some() {
            "selected-condition-decision-bound-v1"
        } else {
            "unsupported-normalized-domain"
        },
        decision_bound: bound.map(bounds::label),
        symbolic_regions: None,
        limits: partition::limits(),
        host_os: std::env::consts::OS,
        cwd: fixed.map(|(cwd, _)| cwd.into()),
        project: fixed.map(|(_, project)| project.into()),
        complete: false,
        relation: Relation::Unknown,
        evaluated_regions: 0,
        incomplete_reason: Some(partition::Incomplete::UnsupportedSemanticDomain),
        expansion: None,
        restriction: None,
        before,
        after,
        revision: String::new(),
    };
    result.revision = policy::fingerprint(
        serde_json::to_vec(&result)
            .map_err(|_| Error::Contract("comparison encoding"))?
            .as_slice(),
    );
    Ok(result)
}
