//! Shared multi-item validation, bounded async parallel execution, schema helpers
//! and batch envelopes for Testrun CLI and MCP commands.
pub(crate) mod mobile;
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::{collections::BTreeSet, fmt::Write as _, future::Future, sync::Arc};
use tokio::sync::Semaphore;

/// Maximum items accepted in one multi-item call.
pub(crate) const MAX_ITEMS: usize = 64;
/// Maximum concurrent async operations for a single batch call.
pub(crate) const MAX_WORKERS: usize = 8;

/// Outcome of one item inside a multi-item call.
pub(crate) struct ItemOutcome {
    pub(crate) item: String,
    pub(crate) result: Result<Value>,
}

/// Validate a non-empty, bounded, duplicate-free list of item identifiers.
pub(crate) fn validate_items(items: &[String]) -> Result<Vec<String>> {
    if items.is_empty() {
        return Err(Error::invalid("Supply at least one item"));
    }
    if items.len() > MAX_ITEMS {
        return Err(Error::invalid(format!(
            "At most {MAX_ITEMS} items are supported in one call"
        )));
    }
    let mut seen = BTreeSet::new();
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let trimmed = item.trim();
        if trimmed.is_empty() || trimmed.len() > 4096 || trimmed.contains('\0') {
            return Err(Error::invalid("Batch item must be non-empty text"));
        }
        if !seen.insert(trimmed) {
            return Err(Error::invalid(format!(
                "Duplicate item `{trimmed}` in batch"
            )));
        }
        out.push(trimmed.to_owned());
    }
    Ok(out)
}

/// Extract either a singular string field or a plural string array from MCP arguments.
/// Returns `Ok(None)` when neither is present, or `Ok(Some((items, is_plural)))`.
pub(crate) fn extract_targets(
    args: &Value,
    singular: &str,
    plural: &str,
) -> Result<Option<(Vec<String>, bool)>> {
    let one = args.get(singular).filter(|v| !v.is_null());
    let many = args.get(plural).filter(|v| !v.is_null());
    if one.is_some() && many.is_some() {
        return Err(Error::invalid(format!(
            "Supply either `{singular}` or `{plural}`, not both"
        )));
    }
    if let Some(value) = one {
        let text = value
            .as_str()
            .filter(|s| !s.is_empty() && !s.contains('\0'))
            .ok_or_else(|| Error::invalid(format!("`{singular}` must be non-empty text")))?;
        return Ok(Some((vec![text.to_owned()], false)));
    }
    if let Some(value) = many {
        let array = value
            .as_array()
            .ok_or_else(|| Error::invalid(format!("`{plural}` must be an array of strings")))?;
        let mut raw = Vec::with_capacity(array.len());
        for entry in array {
            let text = entry
                .as_str()
                .ok_or_else(|| Error::invalid(format!("`{plural}` items must be strings")))?;
            raw.push(text.to_owned());
        }
        return Ok(Some((validate_items(&raw)?, true)));
    }
    Ok(None)
}

/// Run an async operation across `items` with bounded concurrency while
/// preserving exact input order in the returned outcomes.
pub(crate) async fn parallel_map<T, F, Fut>(
    items: Vec<(String, T)>,
    operation: F,
) -> Vec<ItemOutcome>
where
    F: Fn(T) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let semaphore = Arc::new(Semaphore::new(MAX_WORKERS));
    let futures = items.into_iter().map(|(label, payload)| {
        let semaphore = semaphore.clone();
        let fut = operation(payload);
        async move {
            let _permit = semaphore.acquire_owned().await.ok();
            ItemOutcome {
                item: label,
                result: fut.await,
            }
        }
    });
    futures_util::future::join_all(futures).await
}

/// Build the canonical batch envelope shared by CLI `--json` and MCP.
pub(crate) fn envelope(outcomes: Vec<ItemOutcome>) -> Value {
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
                    "error": error,
                }));
            }
        }
    }
    json!({
        "batch": true,
        "total": total,
        "succeeded": succeeded,
        "failed": total - succeeded,
        "results": results,
    })
}

/// Concise human-readable output for a batch result envelope.
pub(crate) fn render(title: &str, value: &Value) -> String {
    let total = value["total"].as_u64().unwrap_or(0);
    let succeeded = value["succeeded"].as_u64().unwrap_or(0);
    let failed = value["failed"].as_u64().unwrap_or(0);
    let mut out = if failed == 0 {
        format!("{title}: {succeeded}/{total} succeeded.\n")
    } else {
        format!("{title}: {succeeded}/{total} succeeded, {failed} failed.\n")
    };
    for row in value["results"].as_array().into_iter().flatten() {
        let item = canonic_tui_kit::output::sanitize(row["item"].as_str().unwrap_or_default());
        if row["ok"] == true {
            let status = row["data"]["state"]
                .as_str()
                .or_else(|| row["data"]["status"].as_str())
                .unwrap_or("ok");
            let status = canonic_tui_kit::output::sanitize(status);
            let _ = writeln!(out, "  ok    {item}  ({status})");
        } else {
            let code =
                canonic_tui_kit::output::sanitize(row["error"]["code"].as_str().unwrap_or("ERROR"));
            let message = canonic_tui_kit::output::sanitize(
                row["error"]["message"].as_str().unwrap_or("failed"),
            );
            let _ = writeln!(out, "  fail  {item}  {code}: {message}");
        }
    }
    out
}

/// Whether `args` selects a multi-item MCP batch for `name`.
pub(crate) fn is_mcp_batch(name: &str, args: &Value) -> bool {
    let has = |key: &str| args.get(key).is_some_and(|v| !v.is_null());
    match name {
        "doctor"
        | "developer_mode_reveal"
        | "developer_support_install"
        | "connect"
        | "disconnect"
        | "browser_disconnect"
        | "network_set"
        | "preview_start"
        | "recording_start"
        | "project_open" => has("targetIds"),
        "app_install" => has("targetIds") || has("paths"),
        "app_uninstall" => has("targetIds") || has("appIds"),
        "preview_status" | "preview_stop" => has("previewIds"),
        "recording_status" | "recording_stop" => has("recordingIds"),
        "cancel" => has("actionIds"),
        "browser_cancel" => has("operationIds"),
        "browser_doctor" => has("engines"),
        "build_cancel" => has("operationIds") || has("submissionIds"),
        "project_show" => has("projects"),
        "diagnostics_prepare" => has("components"),
        "diagnostics_status" | "diagnostics_close" | "diagnostics_remove" => {
            has("investigationIds")
        }
        "diagnostics_stop" => has("collectorIds"),
        _ => false,
    }
}

/// Expand a multi-item MCP tool call into ordered `(item_label, single_item_args)` pairs.
/// Returns `Ok(None)` when the call is a single-item call.
pub(crate) fn expand_mcp(name: &str, args: &Value) -> Result<Option<Vec<(String, Value)>>> {
    if !is_mcp_batch(name, args) {
        return Ok(None);
    }
    match name {
        "doctor"
        | "developer_mode_reveal"
        | "developer_support_install"
        | "connect"
        | "disconnect"
        | "browser_disconnect"
        | "network_set"
        | "preview_start"
        | "recording_start"
        | "project_open" => {
            if name == "connect" && (args.get("engine").is_some() || args.get("kind").is_some()) {
                return Err(Error::invalid(
                    "`targetIds` applies only to mobile targets, not browser or program connects",
                ));
            }
            if name == "disconnect" && args.get("saveGoal").is_some() {
                return Err(Error::invalid(
                    "`saveGoal` applies only to a single program target",
                ));
            }
            expand_single_axis(args, "targetId", "targetIds")
        }
        "preview_status" | "preview_stop" => expand_single_axis(args, "previewId", "previewIds"),
        "recording_status" | "recording_stop" => {
            expand_single_axis(args, "recordingId", "recordingIds")
        }
        "cancel" => expand_single_axis(args, "actionId", "actionIds"),
        "browser_cancel" => expand_single_axis(args, "operationId", "operationIds"),
        "browser_doctor" => expand_single_axis(args, "engine", "engines"),
        "project_show" => expand_single_axis(args, "project", "projects"),
        "diagnostics_prepare" => expand_single_axis(args, "component", "components"),
        "diagnostics_status" | "diagnostics_close" | "diagnostics_remove" => {
            expand_single_axis(args, "investigationId", "investigationIds")
        }
        "diagnostics_stop" => expand_single_axis(args, "collectorId", "collectorIds"),
        "build_cancel" => {
            let has_ops = args.get("operationId").is_some() || args.get("operationIds").is_some();
            let has_subs =
                args.get("submissionId").is_some() || args.get("submissionIds").is_some();
            if has_ops && has_subs {
                return Err(Error::invalid(
                    "Supply operation IDs or submission IDs, not both",
                ));
            }
            if args.get("operationIds").is_some() {
                expand_single_axis(args, "operationId", "operationIds")
            } else {
                expand_single_axis(args, "submissionId", "submissionIds")
            }
        }
        "app_install" => expand_two_axis(args, "targetId", "targetIds", "path", "paths"),
        "app_uninstall" => expand_two_axis(args, "targetId", "targetIds", "appId", "appIds"),
        _ => Ok(None),
    }
}

fn expand_single_axis(
    args: &Value,
    singular: &str,
    plural: &str,
) -> Result<Option<Vec<(String, Value)>>> {
    let Some((items, true)) = extract_targets(args, singular, plural)? else {
        return Ok(None);
    };
    let mut base = args.clone();
    if let Some(map) = base.as_object_mut() {
        map.remove(plural);
    }
    let expanded = items
        .into_iter()
        .map(|item| {
            let mut single = base.clone();
            single[singular] = json!(item);
            (item, single)
        })
        .collect();
    Ok(Some(expanded))
}

fn expand_two_axis(
    args: &Value,
    target_singular: &str,
    target_plural: &str,
    item_singular: &str,
    item_plural: &str,
) -> Result<Option<Vec<(String, Value)>>> {
    if item_singular == "path"
        && args.get("artifactRef").is_some()
        && args.get(item_plural).is_some()
    {
        return Err(Error::invalid("Supply `paths` or `artifactRef`, not both"));
    }
    let targets = extract_targets(args, target_singular, target_plural)?;
    let items = extract_targets(args, item_singular, item_plural)?;
    let target_plural_used = targets.as_ref().is_some_and(|(_, p)| *p);
    let item_plural_used = items.as_ref().is_some_and(|(_, p)| *p);
    if !target_plural_used && !item_plural_used {
        return Ok(None);
    }
    let mut base = args.clone();
    if let Some(map) = base.as_object_mut() {
        map.remove(target_plural);
        map.remove(item_plural);
    }
    let target_list: Vec<Option<String>> = match targets {
        Some((list, _)) => list.into_iter().map(Some).collect(),
        None => vec![None],
    };
    let item_list: Vec<Option<String>> = match items {
        Some((list, _)) => list.into_iter().map(Some).collect(),
        None => vec![None],
    };
    if target_list.len().saturating_mul(item_list.len()) > MAX_ITEMS {
        return Err(Error::invalid(format!(
            "Combined batch exceeds {MAX_ITEMS} items"
        )));
    }
    let mut out = Vec::with_capacity(target_list.len() * item_list.len());
    for target in &target_list {
        for item in &item_list {
            let mut single = base.clone();
            if let Some(target) = target {
                single[target_singular] = json!(target);
            }
            if let Some(item) = item {
                single[item_singular] = json!(item);
            }
            let label = match (target_plural_used, item_plural_used, target, item) {
                (true, true, Some(t), Some(i)) => format!("{t}:{i}"),
                (true, _, Some(t), _) => t.clone(),
                (_, true, _, Some(i)) => i.clone(),
                (_, _, Some(t), _) => t.clone(),
                (_, _, _, Some(i)) => i.clone(),
                _ => "item".into(),
            };
            out.push((label, single));
        }
    }
    Ok(Some(out))
}

/// Add an optional plural array property alongside `singular` on a JSON Schema object
/// without introducing any top-level `oneOf`/`anyOf`/`allOf`.
pub(crate) fn add_plural_schema(
    schema: &mut Value,
    singular: &str,
    plural: &str,
    item_schema: Value,
    require_one: bool,
) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if let Some(props) = object.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert(
            plural.into(),
            json!({
                "type": "array",
                "minItems": 1,
                "maxItems": MAX_ITEMS,
                "uniqueItems": true,
                "items": item_schema
            }),
        );
    }
    if require_one {
        if let Some(required) = object.get_mut("required").and_then(Value::as_array_mut) {
            required.retain(|v| v.as_str() != Some(singular));
        }
        object.insert("if".into(), json!({"required": [singular]}));
        object.insert("then".into(), json!({"not": {"required": [plural]}}));
        object.insert("else".into(), json!({"required": [plural]}));
    } else if !object.contains_key("if") {
        object.insert("if".into(), json!({"required": [singular]}));
        object.insert("then".into(), json!({"not": {"required": [plural]}}));
    }
}

/// Apply plural schema extensions to the composed Testrun MCP tool catalog.
pub(crate) fn extend_catalog(tools: &mut [Value]) {
    let text = || json!({"type": "string", "minLength": 1});
    for tool in tools {
        let name = tool["name"].as_str().unwrap_or_default().to_owned();
        let schema = &mut tool["inputSchema"];
        match name.as_str() {
            "doctor" | "network_set" | "preview_start" | "recording_start" => {
                add_plural_schema(schema, "targetId", "targetIds", text(), false);
            }
            "developer_mode_reveal" | "developer_support_install" | "project_open" => {
                add_plural_schema(schema, "targetId", "targetIds", text(), true);
            }
            "connect" => {
                // Add targetIds to the mobile branch of the connect union.
                if let Some(mobile) = schema["anyOf"].as_array_mut().and_then(|v| v.first_mut()) {
                    add_plural_schema(mobile, "targetId", "targetIds", text(), true);
                }
            }
            "disconnect" => {
                // Add targetIds to the mobile branch of the disconnect union (or root if not union).
                if let Some(mobile) = schema["anyOf"].as_array_mut().and_then(|v| v.first_mut()) {
                    add_plural_schema(mobile, "targetId", "targetIds", text(), false);
                } else {
                    add_plural_schema(schema, "targetId", "targetIds", text(), false);
                }
            }
            "app_install" => {
                // Both targetIds and paths are optional alongside targetId/path/artifactRef.
                if let Some(props) = schema["properties"].as_object_mut() {
                    props.insert(
                        "targetIds".into(),
                        json!({"type":"array","minItems":1,"maxItems":MAX_ITEMS,"uniqueItems":true,"items":text()}),
                    );
                    props.insert(
                        "paths".into(),
                        json!({"type":"array","minItems":1,"maxItems":MAX_ITEMS,"uniqueItems":true,"items":text()}),
                    );
                }
            }
            "app_uninstall" => {
                if let Some(props) = schema["properties"].as_object_mut() {
                    props.insert(
                        "targetIds".into(),
                        json!({"type":"array","minItems":1,"maxItems":MAX_ITEMS,"uniqueItems":true,"items":text()}),
                    );
                }
                add_plural_schema(schema, "appId", "appIds", text(), true);
            }
            "preview_status" | "preview_stop" => {
                add_plural_schema(schema, "previewId", "previewIds", text(), true);
            }
            "recording_status" | "recording_stop" => {
                add_plural_schema(schema, "recordingId", "recordingIds", text(), true);
            }
            "build_cancel" => {
                if let Some(props) = schema["properties"].as_object_mut() {
                    props.insert(
                        "operationIds".into(),
                        json!({"type":"array","minItems":1,"maxItems":MAX_ITEMS,"uniqueItems":true,"items":json!({"type":"string","minLength":1,"maxLength":16384})}),
                    );
                    props.insert(
                        "submissionIds".into(),
                        json!({"type":"array","minItems":1,"maxItems":MAX_ITEMS,"uniqueItems":true,"items":json!({"type":"string","minLength":1,"maxLength":128})}),
                    );
                }
            }
            "project_show" => {
                add_plural_schema(
                    schema,
                    "project",
                    "projects",
                    json!({"type":"string","minLength":1,"maxLength":16384}),
                    true,
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::CommandLine;
    use clap::Parser;

    #[test]
    fn validate_items_rejects_empty_duplicates_and_overflow() {
        assert!(validate_items(&[]).is_err());
        assert!(validate_items(&["a".into(), "a".into()]).is_err());
        assert!(validate_items(&[" ".into()]).is_err());
        let overflow: Vec<String> = (0..=MAX_ITEMS).map(|i| format!("t-{i}")).collect();
        assert!(validate_items(&overflow).is_err());
        assert_eq!(
            validate_items(&["a".into(), "b".into()]).unwrap(),
            vec!["a", "b"]
        );
    }

    #[tokio::test]
    async fn parallel_map_preserves_order_and_collects_mixed_outcomes() {
        let items: Vec<(String, usize)> = (0..10).map(|i| (format!("target:{i}"), i)).collect();
        let outcomes = parallel_map(items, |i| async move {
            if i == 4 {
                Err(Error::invalid("simulated failure"))
            } else {
                Ok(json!({"index": i, "state": "ready"}))
            }
        })
        .await;
        let value = envelope(outcomes);
        assert_eq!(value["batch"], true);
        assert_eq!(value["total"], 10);
        assert_eq!(value["succeeded"], 9);
        assert_eq!(value["failed"], 1);
        let rows = value["results"].as_array().unwrap();
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(row["item"], format!("target:{i}"));
            assert_eq!(row["ok"], i != 4);
        }
        let text = render("Connect", &value);
        assert!(text.contains("9/10 succeeded, 1 failed."));
    }

    #[test]
    fn cli_parses_multi_target_and_multi_id_commands() {
        for args in [
            vec![
                "testrun",
                "connect",
                "--target",
                "simulator:A",
                "--target",
                "simulator:B",
            ],
            vec![
                "testrun",
                "disconnect",
                "--target",
                "simulator:A",
                "--target",
                "simulator:B",
            ],
            vec![
                "testrun",
                "doctor",
                "--target",
                "simulator:A",
                "--target",
                "device:B",
            ],
            vec![
                "testrun",
                "app",
                "install",
                "/a.app",
                "/b.app",
                "--target",
                "simulator:A",
                "--target",
                "simulator:B",
            ],
            vec![
                "testrun",
                "app",
                "uninstall",
                "com.acme.a",
                "com.acme.b",
                "--target",
                "simulator:A",
            ],
            vec!["testrun", "preview", "stop", "p-1", "p-2"],
            vec!["testrun", "recording", "stop", "r-1", "r-2"],
            vec![
                "testrun", "browser", "doctor", "--engine", "chrome", "--engine", "firefox",
            ],
            vec![
                "testrun",
                "browser",
                "cancel",
                "--operation-id",
                "00000000-0000-4000-8000-000000000001",
                "--operation-id",
                "00000000-0000-4000-8000-000000000002",
            ],
            vec!["testrun", "build", "cancel", "op-1", "op-2"],
            vec!["testrun", "project", "show", "app-a", "app-b"],
            vec!["testrun", "diagnostics", "status", "inv-1", "inv-2"],
            vec!["testrun", "diagnostics", "close", "inv-1", "inv-2"],
            vec!["testrun", "diagnostics", "remove", "inv-1", "inv-2"],
            vec![
                "testrun",
                "diagnostics",
                "stop",
                "inv-1",
                "--collector-id",
                "c-1",
                "--collector-id",
                "c-2",
            ],
            vec!["testrun", "diagnostics", "prepare", "parser-a", "parser-b"],
            vec![
                "testrun", "manager", "retry", "--target", "device:A", "--target", "device:B",
            ],
            vec!["testrun", "manager", "operation", "show", "op-1", "op-2"],
        ] {
            CommandLine::try_parse_from(&args)
                .unwrap_or_else(|e| panic!("failed to parse {args:?}: {e}"));
        }
    }

    #[test]
    fn mcp_schemas_and_expansion_support_plural_arrays_and_reject_conflicts() {
        let catalog = crate::protocol::tools();
        let uuid1 = "00000000-0000-4000-8000-000000000001";
        let uuid2 = "00000000-0000-4000-8000-000000000002";
        for (tool, singular, plural) in [
            (
                "doctor",
                json!({"targetId":"sim:1"}),
                json!({"targetIds":["sim:1","sim:2"]}),
            ),
            (
                "connect",
                json!({"targetId":"sim:1"}),
                json!({"targetIds":["sim:1","sim:2"]}),
            ),
            (
                "disconnect",
                json!({"targetId":"sim:1"}),
                json!({"targetIds":["sim:1","sim:2"]}),
            ),
            (
                "app_uninstall",
                json!({"appId":"com.acme.a"}),
                json!({"appIds":["com.acme.a","com.acme.b"]}),
            ),
            (
                "preview_stop",
                json!({"previewId":"p-1"}),
                json!({"previewIds":["p-1","p-2"]}),
            ),
            (
                "recording_stop",
                json!({"recordingId":"r-1"}),
                json!({"recordingIds":["r-1","r-2"]}),
            ),
            (
                "browser_doctor",
                json!({"engine":"chrome"}),
                json!({"engines":["chrome","firefox"]}),
            ),
            (
                "browser_cancel",
                json!({"operationId":uuid1}),
                json!({"operationIds":[uuid1,uuid2]}),
            ),
            (
                "browser_disconnect",
                json!({"targetId":"browser:1"}),
                json!({"targetIds":["browser:1","browser:2"]}),
            ),
            (
                "project_show",
                json!({"root":"/tmp","project":"a"}),
                json!({"root":"/tmp","projects":["a","b"]}),
            ),
            (
                "project_open",
                json!({"project":"/tmp","profile":"ios","targetId":"sim:1"}),
                json!({"project":"/tmp","profile":"ios","targetIds":["sim:1","sim:2"]}),
            ),
            (
                "diagnostics_status",
                json!({"investigationId":"inv-1"}),
                json!({"investigationIds":["inv-1","inv-2"]}),
            ),
            (
                "diagnostics_close",
                json!({"investigationId":"inv-1"}),
                json!({"investigationIds":["inv-1","inv-2"]}),
            ),
            (
                "diagnostics_remove",
                json!({"investigationId":"inv-1"}),
                json!({"investigationIds":["inv-1","inv-2"]}),
            ),
            (
                "diagnostics_prepare",
                json!({"component":"parser"}),
                json!({"components":["parser","symbolicator"]}),
            ),
        ] {
            let def = catalog
                .get(tool)
                .unwrap_or_else(|| panic!("missing {tool}"));
            canonic_mcp_kit::schema::validate(&def.input_schema, &singular)
                .unwrap_or_else(|e| panic!("{tool} singular failed: {e}"));
            canonic_mcp_kit::schema::validate(&def.input_schema, &plural)
                .unwrap_or_else(|e| panic!("{tool} plural failed: {e}"));
            let expanded = expand_mcp(tool, &plural).unwrap().expect("expanded");
            assert_eq!(expanded.len(), 2, "{tool}");
        }
        // Two-axis Cartesian expansion for app_install.
        let expanded = expand_mcp(
            "app_install",
            &json!({"targetIds":["sim:1","sim:2"],"paths":["/a.app","/b.app"],"replace":true}),
        )
        .unwrap()
        .unwrap();
        assert_eq!(expanded.len(), 4);
        assert_eq!(expanded[0].0, "sim:1:/a.app");
        assert_eq!(expanded[0].1["replace"], true);
        // Mixing singular and plural fails cleanly.
        assert!(expand_mcp("doctor", &json!({"targetId":"sim:1","targetIds":["sim:2"]})).is_err());
    }
}
