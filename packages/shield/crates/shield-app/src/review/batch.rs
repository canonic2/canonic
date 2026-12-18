//! Shared multi-item validation, bounded parallel execution and batch envelopes.
use super::Error;
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write as _, sync::Mutex};

/// Maximum items accepted by a general multi-item inspection or removal call.
pub(crate) const MAX_ITEMS: usize = 64;
/// Maximum packs, rules, registries or proposals handled in one combined review.
pub(crate) const MAX_REVIEW_ITEMS: usize = 16;
/// Maximum stored action requests handled in one approval or denial review.
pub(crate) const MAX_REQUEST_ITEMS: usize = 8;
/// Maximum concurrent worker threads for parallel multi-item execution.
pub(crate) const MAX_WORKERS: usize = 8;

/// Outcome of one item inside a multi-item operation.
pub(crate) struct ItemOutcome {
    pub(crate) item: String,
    pub(crate) result: Result<Value, Error>,
}

/// Validate a non-empty, bounded, duplicate-free list of item identifiers.
pub(crate) fn validate_items(items: &[String], max: usize) -> Result<Vec<String>, Error> {
    if items.is_empty() {
        return Err(Error::Invalid("supply at least one item"));
    }
    if items.len() > max {
        return Err(Error::Invalid("too many items in one batch"));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains('\0') {
            return Err(Error::Invalid("item identifier must be non-empty text"));
        }
        if !seen.insert(trimmed) {
            return Err(Error::Invalid("duplicate item in batch"));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

/// Extract either one singular string field or a plural string array from MCP arguments.
/// Returns `Ok(None)` when neither field is present, or `Ok(Some((items, is_plural)))`.
pub(crate) fn extract_targets(
    args: &Value,
    singular: &str,
    plural: &str,
    max: usize,
) -> Result<Option<(Vec<String>, bool)>, Error> {
    let one = args.get(singular);
    let many = args.get(plural);
    if one.is_some() && many.is_some() {
        return Err(Error::Invalid(
            "supply either the singular selector or the plural list, not both",
        ));
    }
    if let Some(value) = one {
        let text = value
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.contains('\0'))
            .ok_or(Error::Invalid("invalid text field"))?;
        return Ok(Some((vec![text.to_owned()], false)));
    }
    if let Some(value) = many {
        let array = value
            .as_array()
            .ok_or(Error::Invalid("plural selector must be a string array"))?;
        let mut raw = Vec::with_capacity(array.len());
        for entry in array {
            let text = entry
                .as_str()
                .ok_or(Error::Invalid("batch items must be strings"))?;
            raw.push(text.to_owned());
        }
        let items = validate_items(&raw, max)?;
        return Ok(Some((items, true)));
    }
    Ok(None)
}

/// Execute `operation` across `items` using a bounded thread pool while
/// preserving exact input order in the returned outcomes.
pub(crate) fn parallel_map<F>(items: &[String], operation: F) -> Vec<ItemOutcome>
where
    F: Fn(&str) -> Result<Value, Error> + Sync,
{
    if items.len() <= 1 {
        return items
            .iter()
            .map(|item| ItemOutcome {
                item: item.clone(),
                result: operation(item),
            })
            .collect();
    }
    let workers = items.len().min(MAX_WORKERS);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<ItemOutcome>>> =
        (0..items.len()).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let outcome = ItemOutcome {
                        item: item.clone(),
                        result: operation(item),
                    };
                    if let Ok(mut slot) = slots[index].lock() {
                        *slot = Some(outcome);
                    }
                }
            });
        }
    });
    slots
        .into_iter()
        .zip(items)
        .map(|(slot, item)| {
            slot.into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| ItemOutcome {
                    item: item.clone(),
                    result: Err(Error::Invalid("batch worker terminated unexpectedly")),
                })
        })
        .collect()
}

/// Build the canonical batch result envelope shared by CLI `--json` and MCP.
pub(crate) fn envelope(outcomes: Vec<ItemOutcome>, policy_revision: Option<Value>) -> Value {
    let total = outcomes.len();
    let mut succeeded = 0usize;
    let mut results = Vec::with_capacity(total);
    for outcome in outcomes {
        match outcome.result {
            Ok(data) => {
                succeeded += 1;
                results.push(json!({
                    "item": outcome.item,
                    "ok": true,
                    "data": data,
                }));
            }
            Err(error) => {
                results.push(json!({
                    "item": outcome.item,
                    "ok": false,
                    "error": {
                        "code": error.code(),
                        "message": error.to_string(),
                    }
                }));
            }
        }
    }
    let mut body = json!({
        "batch": true,
        "total": total,
        "succeeded": succeeded,
        "failed": total - succeeded,
        "results": results,
    });
    if let Some(revision) = policy_revision.filter(|v| !v.is_null()) {
        body["policy_revision"] = revision;
    }
    body
}

/// Concise human-readable output for a batch result envelope.
pub(crate) fn render(value: &Value) -> String {
    let total = value["total"].as_u64().unwrap_or(0);
    let succeeded = value["succeeded"].as_u64().unwrap_or(0);
    let failed = value["failed"].as_u64().unwrap_or(0);
    let mut out = if failed == 0 {
        format!("{succeeded}/{total} succeeded.\n")
    } else {
        format!("{succeeded}/{total} succeeded, {failed} failed.\n")
    };
    for row in value["results"].as_array().into_iter().flatten() {
        let item = super::operator::label(&row["item"]);
        if row["ok"] == true {
            let summary = row["data"]["status"]
                .as_str()
                .or_else(|| row["data"]["proposal_status"].as_str())
                .or_else(|| row["data"]["pack"]["id"].as_str())
                .or_else(|| row["data"]["decision"].as_str())
                .unwrap_or("ok");
            let _ = writeln!(out, "  ok    {item}  ({summary})");
        } else {
            let message = super::operator::label(&row["error"]["message"]);
            let _ = writeln!(out, "  fail  {item}  {message}");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Cli, PublicCommand, public};
    use clap::Parser;

    #[test]
    fn validate_items_rejects_empty_duplicates_and_overflow() {
        assert!(validate_items(&[], MAX_ITEMS).is_err());
        assert!(validate_items(&["a".into(), "a".into()], MAX_ITEMS).is_err());
        assert!(validate_items(&[" ".into()], MAX_ITEMS).is_err());
        let too_many: Vec<String> = (0..=MAX_REVIEW_ITEMS)
            .map(|i| format!("item-{i}"))
            .collect();
        assert!(validate_items(&too_many, MAX_REVIEW_ITEMS).is_err());
        let ok = validate_items(&["a".into(), "b".into()], MAX_REVIEW_ITEMS).unwrap();
        assert_eq!(ok, vec!["a", "b"]);
    }

    #[test]
    fn parallel_map_preserves_input_order_and_collects_mixed_outcomes() {
        let items: Vec<String> = (0..12).map(|i| format!("item-{i}")).collect();
        let outcomes = parallel_map(&items, |item| {
            if item.ends_with('3') {
                Err(Error::Missing)
            } else {
                Ok(json!({"id": item}))
            }
        });
        let value = envelope(outcomes, None);
        assert_eq!(value["batch"], true);
        assert_eq!(value["total"], 12);
        assert_eq!(value["succeeded"], 11);
        assert_eq!(value["failed"], 1);
        let rows = value["results"].as_array().unwrap();
        for (index, row) in rows.iter().enumerate() {
            assert_eq!(row["item"], format!("item-{index}"));
            assert_eq!(row["ok"], index != 3);
        }
    }

    #[test]
    fn cli_parses_multi_item_shield_commands_and_keeps_single_item_compatible() {
        let add = Cli::try_parse_from(["shield", "pack", "add", "acme/a", "acme/b", "--defaults"])
            .unwrap();
        assert!(matches!(
            add.command,
            PublicCommand::Pack(public::Pack {
                command: public::PackCommand::Add { ref references, defaults: true, .. }
            }) if references == &["acme/a", "acme/b"]
        ));

        let remove =
            Cli::try_parse_from(["shield", "pack", "remove", "acme/a", "acme/b", "--local"])
                .unwrap();
        assert!(matches!(
            remove.command,
            PublicCommand::Pack(public::Pack {
                command: public::PackCommand::Remove { ref references, local: true }
            }) if references == &["acme/a", "acme/b"]
        ));

        let update_all = Cli::try_parse_from(["shield", "pack", "update"]).unwrap();
        assert!(matches!(
            update_all.command,
            PublicCommand::Pack(public::Pack {
                command: public::PackCommand::Update { ref references }
            }) if references.is_empty()
        ));

        let update_many =
            Cli::try_parse_from(["shield", "pack", "update", "acme/a", "acme/b"]).unwrap();
        assert!(matches!(
            update_many.command,
            PublicCommand::Pack(public::Pack {
                command: public::PackCommand::Update { ref references }
            }) if references == &["acme/a", "acme/b"]
        ));

        let approve =
            Cli::try_parse_from(["shield", "request", "approve", "req-1", "req-2"]).unwrap();
        assert!(matches!(
            approve.command,
            PublicCommand::Request(public::Request {
                command: public::RequestCommand::Approve { ref requests }
            }) if requests == &["req-1", "req-2"]
        ));

        let rule_remove =
            Cli::try_parse_from(["shield", "rule", "remove", "r-1", "r-2", "--local"]).unwrap();
        assert!(matches!(
            rule_remove.command,
            PublicCommand::Rule(public::Rule {
                command: public::RuleCommand::Remove { ref ids, local: true }
            }) if ids == &["r-1", "r-2"]
        ));

        let reg_remove =
            Cli::try_parse_from(["shield", "registry", "remove", "alpha", "beta"]).unwrap();
        assert!(matches!(
            reg_remove.command,
            PublicCommand::Registry(public::Registry {
                command: public::RegistryCommand::Remove { ref names },
                ..
            }) if names == &["alpha", "beta"]
        ));

        let reject = Cli::try_parse_from([
            "shield",
            "policy",
            "reject",
            "prop-1",
            "prop-2",
            "--reason",
            "superseded",
        ])
        .unwrap();
        assert!(matches!(
            reject.command,
            PublicCommand::Policy(public::Policy {
                command: public::PolicyCommand::Reject { ref proposal_ids, reason: Some(_) }
            }) if proposal_ids == &["prop-1", "prop-2"]
        ));

        // Still no --yes confirmation bypass on Shield.
        assert!(Cli::try_parse_from(["shield", "pack", "remove", "acme/a", "--yes"]).is_err());
        assert!(Cli::try_parse_from(["shield", "request", "approve", "req-1", "--yes"]).is_err());
    }

    #[test]
    fn mcp_schemas_accept_plural_selectors_and_reject_mixing_singular_and_plural() {
        let catalog = crate::review::mcp::tools_for(Some("claude"));
        let tools = catalog["tools"].as_array().unwrap();
        let schema_of = |name: &str| {
            tools
                .iter()
                .find(|t| t["name"] == name)
                .unwrap_or_else(|| panic!("missing tool {name}"))["inputSchema"]
                .clone()
        };

        for (tool, singular, plural) in [
            (
                "pack_show",
                json!({"reference":"acme/a"}),
                json!({"references":["acme/a","acme/b"]}),
            ),
            (
                "pack_remove",
                json!({"reference":"acme/a"}),
                json!({"references":["acme/a","acme/b"]}),
            ),
            (
                "pack_update",
                json!({"reference":"acme/a"}),
                json!({"references":["acme/a","acme/b"]}),
            ),
            (
                "rule_remove",
                json!({"rule_id":"r-1"}),
                json!({"rule_ids":["r-1","r-2"]}),
            ),
            (
                "registry_remove",
                json!({"name":"alpha"}),
                json!({"names":["alpha","beta"]}),
            ),
            (
                "policy_reject",
                json!({"proposal_id":"p-1"}),
                json!({"proposal_ids":["p-1","p-2"]}),
            ),
            (
                "policy_withdraw",
                json!({"proposal_id":"p-1"}),
                json!({"proposal_ids":["p-1","p-2"]}),
            ),
            (
                "policy_draft_remove",
                json!({"draft_id":"d-1"}),
                json!({"draft_ids":["d-1","d-2"]}),
            ),
            (
                "request_show",
                json!({"request_id":"req-1"}),
                json!({"request_ids":["req-1","req-2"]}),
            ),
            (
                "request_deny",
                json!({"request_id":"req-1"}),
                json!({"request_ids":["req-1","req-2"]}),
            ),
            (
                "history_show",
                json!({"entry_id":"h-1"}),
                json!({"entry_ids":["h-1","h-2"]}),
            ),
            (
                "session_grant_revoke",
                json!({"grant_id":"g-1"}),
                json!({"grant_ids":["g-1","g-2"]}),
            ),
        ] {
            let schema = schema_of(tool);
            // No top-level union at schema root.
            for forbidden in ["oneOf", "anyOf", "allOf"] {
                assert!(
                    schema.get(forbidden).is_none(),
                    "{tool} must not have top-level {forbidden}"
                );
            }
            canonic_mcp_kit::schema::validate(&schema, &singular)
                .unwrap_or_else(|e| panic!("{tool} singular failed: {e}"));
            canonic_mcp_kit::schema::validate(&schema, &plural)
                .unwrap_or_else(|e| panic!("{tool} plural failed: {e}"));
            let mut both = singular.as_object().unwrap().clone();
            both.extend(plural.as_object().unwrap().clone());
            assert!(
                canonic_mcp_kit::schema::validate(&schema, &Value::Object(both)).is_err(),
                "{tool} must reject mixing singular and plural"
            );
        }
        // history_show rejects section when entry_ids is supplied.
        let history_schema = schema_of("history_show");
        assert!(
            canonic_mcp_kit::schema::validate(
                &history_schema,
                &json!({"entry_ids":["h-1","h-2"],"section":"observations"})
            )
            .is_err()
        );
    }
}
