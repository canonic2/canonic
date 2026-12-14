//! Compact approval evidence from retained pack artifacts and policy comparisons.
use serde_json::{Value, json};

pub(super) fn summary(proposal: &super::Proposal) -> Value {
    captured(
        &proposal.base_candidate,
        &proposal.candidate,
        &proposal.comparison,
    )
}
pub(super) fn captured(base: &Value, candidate: &Value, comparison: &Value) -> Value {
    let before = packs(base);
    let after = if base["packs"] == candidate["packs"] {
        before.clone()
    } else {
        packs(candidate)
    };
    let mut summary = json!({"packs":{"before":before,"after":after},
        "comparison":{"relation":comparison["relation"],"complete":comparison["complete"],
            "coverage":comparison["coverage"],"incomplete_reason":comparison["incomplete_reason"],
            "expansion":witness(&comparison["expansion"]),"restriction":witness(&comparison["restriction"])}});
    // Prefixes let Codex skip its sandbox, so a proposal that changes them says so.
    if !comparison["codex_prefixes"].is_null() {
        summary["comparison"]["codex_prefixes"] = json!({
            "added":prefix_groups(&comparison["codex_prefixes"]["added"]),
            "removed":prefix_groups(&comparison["codex_prefixes"]["removed"]),
        });
    }
    // Files that lose their comments or layout are named before confirmation.
    if !comparison["formatting"].is_null() {
        summary["comparison"]["formatting"] = comparison["formatting"].clone();
    }
    if let Some(checks) = comparison.get("command_checks") {
        summary["comparison"]["command_checks"] = checks.clone();
    }
    summary
}

/// Share repeated provenance without omitting any added or removed pattern.
/// Rule trust flags remain part of the key, so distinct grants never merge.
pub(in crate::review) fn prefix_groups(rows: &Value) -> Vec<Value> {
    let mut groups = std::collections::BTreeMap::<String, Value>::new();
    for row in rows.as_array().into_iter().flatten() {
        let mut metadata = row.clone();
        let Some(fields) = metadata.as_object_mut() else {
            continue;
        };
        fields.remove("pattern");
        fields.remove("patterns");
        let key = metadata.to_string();
        let group = groups.entry(key).or_insert_with(|| {
            metadata["patterns"] = json!([]);
            metadata
        });
        group["patterns"]
            .as_array_mut()
            .expect("pattern group")
            .extend(prefix_patterns(row).cloned());
    }
    groups.into_values().collect()
}

/// Readers also accept individual rows in retained comparisons and reports.
pub(in crate::review) fn prefix_patterns(row: &Value) -> std::slice::Iter<'_, Value> {
    row["patterns"]
        .as_array()
        .map_or_else(|| std::slice::from_ref(&row["pattern"]), Vec::as_slice)
        .iter()
}

fn witness(value: &Value) -> Value {
    if value.is_null() {
        return Value::Null;
    }
    json!({"request":value["request"],"before":value["before"]["decision"],"after":value["after"]["decision"]})
}

fn packs(candidate: &Value) -> Vec<Value> {
    candidate["packs"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|source| crate::policy::parse::<Value>(source.as_str()?).ok())
        .map(|pack| {
            let command_members: usize = pack["command_sets"]
                .as_object()
                .into_iter()
                .flat_map(serde_json::Map::values)
                .filter_map(Value::as_object)
                .map(serde_json::Map::len)
                .sum();
            json!({"id":pack["id"],"version":pack["version"],
                "rule_count":pack["rules"].as_array().map_or(0, Vec::len),
                "invocation_groups":pack["invocations"].as_object().map_or(0, serde_json::Map::len),
                "command_members":command_members})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_reviews_grouping_preserves_added_removed_patterns_and_trust() {
        let rows = json!([
            {"owner":"acme/node","rule":"scripts","pattern":[["node"],["tools/one.mjs"]],"trust_project_node_scripts":true},
            {"owner":"acme/node","rule":"scripts","pattern":[["node"],["tools/two.mjs"]],"trust_project_node_scripts":true},
            {"owner":"acme/node","rule":"scripts","pattern":[["node","nodejs"],["--test"]],"trust_project_node_tests":true}
        ]);
        let summary = captured(
            &json!({}),
            &json!({}),
            &json!({"codex_prefixes":{"added":rows,"removed":rows}}),
        );
        for side in ["added", "removed"] {
            let groups = &summary["comparison"]["codex_prefixes"][side];
            assert_eq!(groups.as_array().unwrap().len(), 2);
            let mut restored = std::collections::BTreeSet::new();
            for group in groups.as_array().unwrap() {
                for pattern in prefix_patterns(group) {
                    let mut row = group.clone();
                    row.as_object_mut().unwrap().remove("patterns");
                    row["pattern"] = pattern.clone();
                    restored.insert(row.to_string());
                }
            }
            assert_eq!(
                restored,
                rows.as_array()
                    .unwrap()
                    .iter()
                    .map(Value::to_string)
                    .collect()
            );
        }
    }
}
