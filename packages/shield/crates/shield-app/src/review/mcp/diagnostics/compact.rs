//! Reduces redacted evaluations to what an agent or reviewer acts on.
use serde_json::{Value, json};

/// Most rules, requirements, guidance items or shell commands one list repeats.
const ROWS: usize = 8;

/// One evaluation without its request echo, pack inventory or shell analysis:
/// the decision, the rules that competed for it, what it still needs and, for a
/// shell source, each command's decision. `details: true` returns the rest.
pub(super) fn evaluation(value: &Value) -> Value {
    let mut compact = side(value, explained);
    for key in [
        "directory_request",
        "mcp_match",
        "left_to_agent",
        "candidate_id",
        "policy_revision",
        "temporary_roots_observed",
        "protection",
        "working_directory",
        "next_action",
        "summary",
    ] {
        if let Some(found) = value.get(key) {
            compact[key] = found.clone();
        }
    }
    compact["details_available"] = json!(true);
    compact
}

/// The full evaluation with the policy it selected stated once instead of again
/// for every shell command.
pub(super) fn deduplicate(value: &mut Value) {
    let analysis = &mut value["analysis_coverage"];
    if !analysis["operations"].is_array() {
        return;
    }
    if let Some(fields) = analysis.as_object_mut() {
        // A single command's evaluation repeats its operation's.
        fields.remove("evaluation");
    }
    let mut effective = None;
    for operation in analysis["operations"].as_array_mut().into_iter().flatten() {
        let Some(candidate) = operation["evaluation"].as_object_mut() else {
            continue;
        };
        effective = candidate.remove("effective").or(effective);
        if let Some(evaluation) = candidate
            .get_mut("evaluation")
            .and_then(Value::as_object_mut)
        {
            evaluation.remove("packs");
        }
    }
    if let Some(effective) = effective {
        value["effective"] = effective;
    }
}

/// A sample comparison reduced to what a reviewer compares: each side's
/// decision, deciding rules and unmet requirements, without the pack inventory
/// or shell analysis. `details: true` returns the full evaluations.
pub(super) fn sample(mut value: Value) -> Value {
    for witness in value["witnesses"].as_array_mut().into_iter().flatten() {
        let compact = json!({"relation":witness["relation"],"input":witness["input"],
            "before":side(&witness["before"], decision),"after":side(&witness["after"], decision)});
        *witness = compact;
    }
    if let Some(fields) = value.as_object_mut() {
        fields.remove("context");
    }
    value["details_available"] = json!(true);
    value
}

/// An evaluation as `summarize` states it and, for a shell source, each
/// command's in the same form.
fn side(evaluation: &Value, summarize: fn(&Value) -> Value) -> Value {
    let mut side = summarize(evaluation);
    side["disposition"] = evaluation["disposition"].clone();
    let commands = evaluation["analysis_coverage"]["operations"].as_array();
    if let Some(commands) = commands.filter(|commands| !commands.is_empty()) {
        let mut listed: Vec<_> = commands.iter().collect();
        if listed.len() > ROWS {
            // Keep the operations that decided in the rows that fit.
            let decision = &evaluation["analysis_coverage"]["decision"];
            listed.sort_by_key(|command| command["decision"] != *decision);
        }
        side["commands"] = listed
            .into_iter()
            .take(ROWS)
            .map(|command| {
                let mut row = summarize(&command["evaluation"]);
                row["coverage"] = command["coverage"].clone();
                let file = &command["normalized_request"];
                row["request"] = if file.is_object() {
                    json!({"action":file["action"],"sources":file["sources"],
                        "destination":file["destination"]})
                } else {
                    json!({"executable":command["request"]["executable"],
                        "arguments":command["request"]["arguments"]})
                };
                if row["decision"].is_null() {
                    row["decision"] = command["decision"].clone();
                }
                row
            })
            .collect();
        side["commands_total"] = json!(commands.len());
    }
    side
}

/// A decision with the matching rules that lost to the applied ones and the
/// guidance for its next step.
fn explained(evaluation: &Value) -> Value {
    let explanation = explanation(evaluation);
    let mut summary = decision(evaluation);
    let (competing, total) = rules(explanation, false);
    summary["competing_rules"] = competing;
    summary["competing_rules_total"] = json!(total);
    summary["guidance_total"] = json!(rows(&explanation["guidance"]).len());
    summary["guidance"] = rows(&explanation["guidance"])
        .iter()
        .take(ROWS)
        .map(|item| {
            json!({"message":item["message"],"alternatives":item["alternatives"],
                "rule_ref":item["rule_ref"]})
        })
        .collect();
    summary
}

/// A decision with its reason, applied rules and unmet requirement checks.
fn decision(evaluation: &Value) -> Value {
    let explanation = explanation(evaluation);
    // Applied rules' checks are listed here too, so their own copies add nothing.
    let unmet: Vec<Value> = rows(&explanation["requirement_checks"])
        .iter()
        .filter(|check| check["applied"] == true && check["status"] != "met")
        .map(|check| {
            json!({"rule_ref":check["rule_ref"],"predicate_path":check["predicate_path"],
                "status":check["status"],"code":check["code"]})
        })
        .collect();
    let decision = if evaluation["decision"].is_null() {
        &explanation["decision"]
    } else {
        &evaluation["decision"]
    };
    let (applied, total) = rules(explanation, true);
    json!({"decision":decision,"reason":explanation["reason"],"rules":applied,"rules_total":total,
        "unmet_requirements":unmet.iter().take(ROWS).collect::<Vec<_>>(),
        "unmet_requirements_total":unmet.len()})
}

/// The first matching rules that did or did not decide, and how many there are.
fn rules(explanation: &Value, applied: bool) -> (Value, usize) {
    let found: Vec<_> = rows(&explanation["matches"])
        .iter()
        .filter(|matched| (matched["applied"] == true) == applied)
        .collect();
    let listed = found
        .iter()
        .take(ROWS)
        .map(|matched| {
            json!({"rule_id":matched["rule_id"],"rule_ref":matched["rule_ref"],
                "decision":matched["decision"],"reason":matched["reason"]})
        })
        .collect();
    (listed, found.len())
}

/// A normalized evaluation keeps the policy evaluation under `explanation`, a
/// shell command's candidate evaluation under `evaluation`.
fn explanation(evaluation: &Value) -> &Value {
    [&evaluation["explanation"], &evaluation["evaluation"]]
        .into_iter()
        .find(|inner| inner.is_object())
        .unwrap_or(evaluation)
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}
