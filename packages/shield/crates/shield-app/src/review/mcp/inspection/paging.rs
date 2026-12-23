//! Source-key selection precedes rule projection and resolution. Parsed bodies
//! live only for this request; diagnostic captures retain their existing owner.
use super::{Context, Error, Value, Views, json, text};
use crate::review::inspection::source::{self, RuleScope};
use crate::review::{inspection, page};
use std::collections::BTreeMap;

struct Rule {
    key: Vec<u8>,
    id: String,
    reference: Value,
    pack: Option<usize>,
    custom: Option<usize>,
    precondition: bool,
}
struct Index {
    rules: Vec<Rule>,
    custom: Vec<Value>,
    shared: Vec<usize>,
}

fn pack_bytes(source: &Value, position: usize) -> Result<&str, Error> {
    source["packs"][position]
        .as_str()
        .ok_or(Error::Invalid("pack bytes missing"))
}

fn index(source: &Value, metadata: &Value, scope: RuleScope) -> Result<Index, Error> {
    let mut custom = Vec::new();
    let mut custom_rules = BTreeMap::new();
    for field in ["rules", "local_rules"] {
        let Some(bytes) = source[field].as_str() else {
            continue;
        };
        let mut doc = crate::policy::inspect_retained_custom(bytes)?;
        doc["layer"] = json!(if field == "local_rules" {
            "local"
        } else {
            "project"
        });
        for row in doc["rules"].as_array().into_iter().flatten() {
            let id = row["id"]
                .as_str()
                .ok_or(Error::Invalid("rule ID missing"))?
                .to_owned();
            let reference = json!({"scope":"custom","rule_id":id});
            let key = page::key(&json!([id, Value::Null, reference]));
            custom_rules.insert(
                id.clone(),
                Rule {
                    key,
                    id,
                    reference,
                    pack: None,
                    custom: Some(custom.len()),
                    precondition: false,
                },
            );
        }
        custom.push(doc);
    }
    let mut rules: Vec<_> = custom_rules.into_values().collect();
    let mut shared = Vec::new();
    for (position, pack) in metadata["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|(position, _)| scope.includes_pack(*position))
    {
        let doc: Value = crate::policy::parse(pack_bytes(source, position)?)?;
        if ["invocations", "command_sets"]
            .iter()
            .any(|field| doc[field].as_object().is_some_and(|rows| !rows.is_empty()))
        {
            shared.push(position);
        }
        for (field, precondition) in [("rules", false), ("preconditions", true)] {
            for row in doc[field].as_array().into_iter().flatten() {
                let id = row["id"]
                    .as_str()
                    .ok_or(Error::Invalid("rule ID missing"))?
                    .to_owned();
                let reference =
                    json!({"scope":"pack","pack_selector":pack["selector"],"rule_id":id});
                let key = page::key(&json!([id, pack["id"], reference]));
                rules.push(Rule {
                    key,
                    id,
                    reference,
                    pack: Some(position),
                    custom: None,
                    precondition,
                });
            }
        }
    }
    rules.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(Index {
        rules,
        custom,
        shared,
    })
}

fn definition_route(args: &Value, pack: &Value, field: &str) -> Value {
    let mut route = json!({"tool":"rule_list","section":field,"pack_selector":pack["selector"]});
    if let Some(candidate) = args.get("candidate_id") {
        route["candidate_id"] = candidate.clone();
    }
    route
}

fn shared_row(source: &Value, pack: &Value, position: usize, args: &Value) -> Result<Value, Error> {
    let doc: Value = crate::policy::parse(pack_bytes(source, position)?)?;
    let mut row = json!({"pack_selector":pack["selector"],"source":pack,"invocations":doc["invocations"].as_object().cloned().unwrap_or_default(),"command_sets":doc["command_sets"].as_object().cloned().unwrap_or_default()});
    for field in ["invocations", "command_sets"] {
        page::preview(&mut row, field, definition_route(args, pack, field));
    }
    Ok(row)
}

pub(super) fn rules(context: &Context, views: &mut Views, args: &Value) -> Result<Value, Error> {
    let section = text(args, "section")?;
    let pack_selector = text(args, "pack_selector")?;
    match section {
        Some("invocations" | "command_sets") if pack_selector.is_none() => {
            return Err(Error::Invalid(
                "invocations and command_sets sections require pack_selector from pack_list",
            ));
        }
        None | Some("shared" | "invocations" | "command_sets") => {}
        Some(_) => return Err(Error::Invalid("invalid rule_list section")),
    }
    let owner = text(args, "scope")?;
    let filter = text(args, "query")?.map(str::to_lowercase);
    if filter
        .as_ref()
        .is_some_and(|filter| filter.is_empty() || filter.chars().count() > 256)
    {
        return Err(Error::Invalid("rule_list query must be 1-256 characters"));
    }
    if section.is_some() && (owner.is_some() || filter.is_some()) {
        return Err(Error::Invalid(
            "scope and query filter rule rows; omit section to use them",
        ));
    }
    match (owner, pack_selector) {
        (Some("custom"), Some(_)) => {
            return Err(Error::Invalid(
                "scope custom lists project rules; omit pack_selector",
            ));
        }
        (None | Some("custom" | "pack"), _) => {}
        (Some(_), _) => return Err(Error::Invalid("rule_list scope must be custom or pack")),
    }
    let candidate = text(args, "candidate_id")?;
    let id = candidate.map_or_else(|| views.active_readonly(context), |id| Ok(id.to_owned()))?;
    let captured = views.get(&id).map_err(|error| {
        if args.get("cursor").is_some() && matches!(error, Error::CandidateUnavailable) {
            Error::InvalidCursor
        } else {
            error
        }
    })?;
    let scope = match (pack_selector, owner) {
        (Some(selector), _) => RuleScope::for_pack(&captured.metadata, selector)?,
        (None, Some("custom")) => RuleScope::Custom,
        (None, Some(_)) => RuleScope::Packs,
        (None, None) => RuleScope::All,
    };
    let source = source::scoped_rules(
        &captured.candidate,
        &captured.metadata,
        captured.revision(),
        scope,
    )?;
    let query = page::query(context, "rule_list", args);
    let mut result = json!({"policy_revision":captured.revision()});
    if let Some(section) = section {
        result["section"] = json!(section);
    }
    if candidate.is_some() {
        result["candidate_id"] = json!(id);
    }
    if let Some(selector) = pack_selector {
        result["pack_selector"] = json!(selector);
    }
    if let Some(owner) = owner {
        result["scope"] = json!(owner);
    }
    if let (Some(field @ ("invocations" | "command_sets")), RuleScope::Pack(position)) =
        (section, scope)
    {
        let doc: Value = crate::policy::parse(pack_bytes(&source, position)?)?;
        result[field] = json!(doc[field].as_object().cloned().unwrap_or_default());
        return page::bounded("rule_list", &query, result, field);
    }
    let index = index(&source, &captured.metadata, scope)?;
    if section == Some("shared") {
        return shared_page(&source, &captured.metadata, &index.shared, &query, result);
    }
    rule_page(
        views,
        &id,
        (&source, &captured.metadata),
        &index,
        filter.as_deref(),
        &query,
        result,
    )
}

/// Whether a rule's ID, executable or reason contains the lowercase `filter`.
fn matches_text(rule: &Value, filter: &str) -> bool {
    let contains = |value: &Value| match value {
        Value::String(text) => text.to_lowercase().contains(filter),
        Value::Null => false,
        other => other.to_string().to_lowercase().contains(filter),
    };
    contains(&rule["id"])
        || contains(&rule["reason"])
        || contains(&rule["conditions"]["executable"])
}

/// Whether the lowercase `id` is one that a pack rule with an invocation group
/// decides under, such as `w1-status`. Refusals and previews name those IDs.
fn generates(doc: &Value, rule: &Value, id: &str) -> bool {
    let named = |value: &Value, name: &str| {
        value
            .as_str()
            .is_some_and(|text| text.to_lowercase() == name)
    };
    let Some((head, body)) = id.split_once('-') else {
        return false;
    };
    let group = rule["invocation"]
        .as_str()
        .and_then(|name| doc["invocations"][name]["id_prefix"].as_str());
    let numbered = group.is_some_and(|prefix| {
        head.strip_prefix(&prefix.to_lowercase())
            .is_some_and(|number| number.parse::<u64>().is_ok())
    });
    numbered
        && match rule["command_set"].as_str() {
            Some(set) => doc["command_sets"][set]
                .as_object()
                .is_some_and(|members| members.values().any(|member| named(member, body))),
            None => named(&rule["id"], body),
        }
}

fn shared_page(
    source: &Value,
    metadata: &Value,
    shared: &[usize],
    query: &Value,
    mut result: Value,
) -> Result<Value, Error> {
    let request =
        canonic_mcp_kit::page::Request::from_mcp(query, canonic_mcp_kit::page::Limits::STANDARD)
            .map_err(page::error)?;
    let after = page::after(&page::scope("rule_list", query), &request)?;
    let mut owners: Vec<_> = shared
        .iter()
        .map(|&position| {
            let pack = &metadata["installed"][position];
            (
                page::key(&json!([pack["id"], pack["selector"]])),
                position,
                pack,
            )
        })
        .collect();
    owners.sort_by(|a, b| a.0.cmp(&b.0));
    let rows = owners
        .into_iter()
        .filter(|(key, _, _)| after.as_ref().is_none_or(|last| key > last))
        .map(|(key, position, pack)| {
            shared_row(source, pack, position, query).map(|row| (key, row))
        });
    let page = page::collect_results(
        "rule_list",
        query,
        rows,
        "rule_list with section invocations or command_sets",
    )?;
    result["shared"] = json!(page.items);
    result["next_cursor"] = json!(page.next_cursor);
    result["total"] = json!(shared.len());
    Ok(result)
}

fn rule_page(
    views: &mut Views,
    id: &str,
    (source, metadata): (&Value, &Value),
    index: &Index,
    filter: Option<&str>,
    query: &Value,
    mut result: Value,
) -> Result<Value, Error> {
    let request =
        canonic_mcp_kit::page::Request::from_mcp(query, canonic_mcp_kit::page::Limits::STANDARD)
            .map_err(page::error)?;
    let after = page::after(&page::scope("rule_list", query), &request)?;
    let mut documents = BTreeMap::<usize, Value>::new();
    let selected = |raw: &Value| filter.is_none_or(|filter| matches_text(raw, filter));
    let rows = index
        .rules
        .iter()
        .filter(|rule| after.as_ref().is_none_or(|last| rule.key > *last))
        .map(|rule| {
            let mut row = if let Some(position) = rule.pack {
                let artifact = pack_bytes(source, position)?;
                if let std::collections::btree_map::Entry::Vacant(entry) = documents.entry(position)
                {
                    entry.insert(crate::policy::parse(artifact)?);
                }
                let doc = &documents[&position];
                let field = if rule.precondition {
                    "preconditions"
                } else {
                    "rules"
                };
                let raw = doc[field]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["id"] == rule.id)
                    .ok_or(Error::Missing)?;
                if !selected(raw) && !filter.is_some_and(|filter| generates(doc, raw, filter)) {
                    return Ok(None);
                }
                let pack = &metadata["installed"][position];
                let mut row = inspection::public_pack_rule(raw);
                if rule.precondition {
                    row["kind"] = json!("precondition");
                }
                row["rule_ref"] = rule.reference.clone();
                row["source"] = pack.clone();
                let resolution = views.resolution(id, source, position, artifact)?;
                if let Some(resolved) = resolution.get(&rule.id) {
                    row["resolution"] = resolved.clone();
                }
                row
            } else {
                let raw = index.custom[rule.custom.expect("custom source")]["rules"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|row| row["id"] == rule.id)
                    .ok_or(Error::Missing)?;
                if !selected(raw) {
                    return Ok(None);
                }
                let mut row = raw.clone();
                row["rule_ref"] = rule.reference.clone();
                row["source"] = json!("custom");
                row["layer"] = index.custom[rule.custom.expect("custom source")]["layer"].clone();
                row["policy_schema_version"] = json!(1);
                row
            };
            row["rule_digest"] = json!(crate::policy::fingerprint(row.to_string().as_bytes()));
            Ok(Some((rule.key.clone(), row)))
        })
        .filter_map(Result::transpose);
    let page = page::collect_results("rule_list", query, rows, "rule_list with rule_ref")?;
    result["rules"] = json!(page.items);
    result["next_cursor"] = json!(page.next_cursor);
    // A text filter's match count is unknown without reading every rule.
    if filter.is_none() {
        result["total"] = json!(index.rules.len());
    }
    if !index.shared.is_empty() {
        result["shared"] = json!([]);
        result["shared_total"] = json!(index.shared.len());
        let mut route = json!({"tool":"rule_list","section":"shared"});
        for field in ["candidate_id", "pack_selector"] {
            if let Some(value) = query.get(field) {
                route[field] = value.clone();
            }
        }
        result["shared_list"] = route;
    }
    Ok(result)
}
