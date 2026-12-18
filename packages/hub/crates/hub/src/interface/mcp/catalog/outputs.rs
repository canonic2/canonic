//! Stable core contracts; additional diagnostics remain extensible.

use serde_json::{Value, json};

pub(super) fn schema(name: &str) -> Option<Value> {
    let data = match name {
        "task_show" => task(),
        "workspace_show" => single_or_batch(&workspace()),
        "status" => status(),
        "operation_show" => single_or_batch(&operation()),
        _ => return None,
    };
    Some(json!({
        "type":"object",
        "properties":{"version":{"const":2},"ok":{"type":"boolean"}},
        "required":["version","ok"],
        "oneOf":[
            {"properties":{"ok":{"const":true},"data":data},"required":["data"],"not":{"required":["error"]}},
            {"properties":{"ok":{"const":false},"error":object(json!({"code":{"type":"string"},"context":{}}), &["code","context"])},"required":["error"],"not":{"required":["data"]}}
        ]
    }))
}

fn single_or_batch(single: &Value) -> Value {
    let item_outcome = json!({
        "type": "object",
        "properties": {
            "item": {"type": "string"},
            "ok": {"type": "boolean"}
        },
        "required": ["item", "ok"],
        "oneOf": [
            {"properties": {"ok": {"const": true}, "data": single}, "required": ["data"]},
            {"properties": {"ok": {"const": false}, "error": {"type": "object"}}, "required": ["error"]}
        ]
    });
    let batch = object(
        json!({
            "batch": {"const": true},
            "total": {"type": "integer", "minimum": 0},
            "succeeded": {"type": "integer", "minimum": 0},
            "failed": {"type": "integer", "minimum": 0},
            "results": {"type": "array", "items": item_outcome}
        }),
        &["batch", "total", "succeeded", "failed", "results"],
    );
    json!({"oneOf": [single, batch]})
}

fn object(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","required":required});
    schema["properties"] = properties;
    schema
}

fn summary() -> Value {
    let mut properties = json!({
        "priority":{"enum":["low","normal","high","urgent"]},
        "labels":{"type":"array","items":{"type":"string"}}
    });
    for name in [
        "revision",
        "done",
        "total",
        "cancelled",
        "parent_steps",
        "obstructed_steps",
        "pending_checks",
        "notes",
    ] {
        properties[name] = json!({"type":"integer","minimum":0});
    }
    object(
        properties,
        &["priority", "revision", "done", "total", "labels"],
    )
}

fn task() -> Value {
    let mut value = object(
        json!({
            "workspace_id":{"type":"string"},"revision":{"type":"integer","minimum":0},
            "goal":{"type":["string","null"]},"description":{"type":"string"},
            "runtime_state":runtime_state(),
            "runtime_observation":{"enum":["live","saved"],"description":"Whether runtime_state comes from the existing manager or the committed workspace record."},
            "summary":summary(),"collection":{"type":"string"},
            "objects":{"type":"array","items":{"type":"object"}},
            "total":{"type":"integer","minimum":0},"next_cursor":{"type":["string","null"]},
            "omissions":{"type":"array","items":{"type":"string"}}
        }),
        &["workspace_id", "revision"],
    );
    value["oneOf"] = json!([
        {"required":["goal","description","priority","summary"],"not":{"required":["omissions"]}},
        {"required":["goal","summary","omissions"]},
        {"required":["collection","objects","total","next_cursor"]}
    ]);
    value["properties"]["priority"] = summary()["properties"]["priority"].clone();
    value
}

fn runtime_state() -> Value {
    json!({"enum":["preparing","stopped","starting","running","paused","degraded","stopping","recovery_required","cleanup_blocked","removed"]})
}

fn workspace() -> Value {
    object(
        json!({
            "id":{"type":"string"},"name":{"type":"string"},
            "state":runtime_state(),
            "base_selection":{"type":"object","additionalProperties":{"type":"object","properties":{"reference":{"type":"string"},"commit":{"type":"string"},"freshness":{"enum":["local","cached","fetched"]},"reason":{"type":"string"}},"required":["reference","commit","freshness","reason"]}},
            "copy_source":{"type":"string"},
            "work":summary(),"live":{"type":"boolean"},
            "executions":{"type":"array","items":execution_record()},
            "instances":{"type":"array","items":{"type":"object"}},
            "agents":{"type":"object"}
        }),
        &["id", "name", "state", "work"],
    )
}

/// The project, its manager, the caller and its workspace (or null) and agent
/// configuration; the caller workspace's task and agents may each be an error.
fn status() -> Value {
    let caller_workspace = object(
        json!({
            "id":{"type":"string"},"selected_by":{"enum":["directory","hosting"]},
            "state":runtime_state(),
            "processes":{"type":"array","items":execution_record()},
            "task":{"type":"object"},"agents":{"type":"object"}
        }),
        &["id", "selected_by"],
    );
    object(
        json!({
            "project":object(json!({"root":{"type":"string"},
                "selected_by":{"enum":["project_option","workspace_link","current_directory"]}}), &["root","selected_by"]),
            "manager":object(json!({"state":{"enum":["running","absent","unknown"]}}), &["state"]),
            "caller":object(json!({"evidence":{"enum":["verified","hinted","unknown"]},
                "hosting":{"type":"array"},"directory_workspaces":{"type":"array"}}), &["evidence","hosting","directory_workspaces"]),
            "workspace":{"oneOf":[{"type":"null"},caller_workspace]},
            "agent_configuration":{"type":"object"}
        }),
        &[
            "project",
            "manager",
            "caller",
            "workspace",
            "agent_configuration",
        ],
    )
}

fn lifecycle_record() -> Value {
    object(
        json!({"id":{"type":"string"},"workspace_id":{"type":"string"},
            "generation_id":{"type":"string"},
            "phase":{"enum":["accepted","effect_pending","succeeded","cancelled","recovery_required","failed"]}
        }),
        &["id", "workspace_id", "generation_id", "phase"],
    )
}

fn execution_record() -> Value {
    object(
        json!({"id":{"type":"string"},"workspace_id":{"type":"string"},
            "phase":{"enum":["accepted","planning","waiting","running","stopping","succeeded","failed","cancelled","recovery_required"]}
        }),
        &["id", "workspace_id", "phase"],
    )
}

fn operation() -> Value {
    let mut value = object(
        json!({
            "operation":lifecycle_record(),"execution":execution_record(),
            "operation_id":{"type":"string"},"admitting_manager_id":{"type":"string"},
            "phase":lifecycle_record()["properties"]["phase"],"live":{"type":"boolean"}
        }),
        &[],
    );
    // Lifecycle views may also contain an execution, so these are overlapping
    // alternatives rather than exclusive variants.
    value["anyOf"] = json!([
        {"required":["operation"]}, {"required":["execution"]},
        {"required":["operation_id","admitting_manager_id","phase"]}
    ]);
    value
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::mcp::{catalog, envelopes};

    #[test]
    fn task_schemas_accept_actual_sections_and_reject_malformed_pages() {
        let catalog = catalog::catalog().unwrap();
        let contract = catalog.result_schema("task_show").unwrap();
        assert!(contract.legacy_compatible());
        let document = crate::features::task::model::Document::default();
        for section in ["", "summary", "steps", "checks", "notes", "messages"] {
            let input = crate::features::task::model::Input {
                section: section.into(),
                ..Default::default()
            };
            let mut data = crate::features::task::read(&document, "task_show", &input).unwrap();
            if section == "summary" {
                data["runtime_state"] = json!("running");
                data["runtime_observation"] = json!("live");
            }
            contract
                .validate(&envelopes::result(envelopes::success(2, data.clone())))
                .unwrap_or_else(|error| panic!("{section}: {error}"));
            let mut invalid = data;
            invalid["revision"] = json!("wrong");
            assert!(
                contract
                    .validate(&envelopes::result(envelopes::success(2, invalid)))
                    .is_err()
            );
        }
        let document = crate::features::task::model::Document {
            description: "long description".repeat(2000),
            ..Default::default()
        };
        let input = crate::features::task::model::Input {
            section: "summary".into(),
            ..Default::default()
        };
        let data = crate::features::task::read(&document, "task_show", &input).unwrap();
        assert!(data.get("description").is_none());
        contract
            .validate(&envelopes::result(envelopes::success(2, data)))
            .unwrap();
    }

    #[test]
    fn workspace_status_and_all_operation_variants_have_checked_core_fields() {
        let catalog = catalog::catalog().unwrap();
        let work =
            crate::features::task::summary(&crate::features::task::model::Document::default());
        let workspace = json!({"id":"ws","name":"feature","state":"stopped","work":work});
        let record =
            json!({"id":"op","workspace_id":"ws","generation_id":"gen","phase":"succeeded"});
        let execution = json!({"id":"exec","workspace_id":"ws","phase":"running"});
        let status = |workspace: Value| {
            json!({"project":{"root":"/acme","selected_by":"current_directory"},
                "manager":{"state":"absent"},
                "caller":{"evidence":"unknown","hosting":[],"directory_workspaces":[]},
                "workspace":workspace,"agent_configuration":{}})
        };
        for (name, data) in [
            ("workspace_show", workspace),
            (
                "workspace_show",
                json!({"id":"ws","name":"feature","state":"paused","work":work,"instances":[{"phase":"paused","containers":{"api":{"state":"paused","paused":true}}}]}),
            ),
            ("status", status(Value::Null)),
            (
                "status",
                status(
                    json!({"id":"ws","selected_by":"directory","state":"running","processes":[execution]}),
                ),
            ),
            ("operation_show", json!({"operation":record,"live":false})),
            (
                "operation_show",
                json!({"operation":record,"closing":true,"state":"awaiting_session_exit"}),
            ),
            ("operation_show", json!({"execution":execution,"live":true})),
            (
                "operation_show",
                json!({"operation":record,"execution":execution}),
            ),
            (
                "operation_show",
                json!({"operation_id":"control","admitting_manager_id":"manager","phase":"recovery_required","live":false}),
            ),
        ] {
            let contract = catalog.result_schema(name).unwrap();
            assert!(contract.legacy_compatible());
            let mut invalid = data.clone();
            if name == "workspace_show" {
                invalid["state"] = json!("invented");
            } else if name == "status" {
                invalid["manager"]["state"] = json!("invented");
            } else if invalid.get("operation").is_some() {
                invalid["operation"]["phase"] = json!("invented");
            } else if invalid.get("execution").is_some() {
                invalid["execution"]["phase"] = json!("invented");
            } else {
                invalid["phase"] = json!("invented");
            }
            assert!(
                contract
                    .validate(&envelopes::result(envelopes::success(2, invalid)))
                    .is_err()
            );
            contract
                .validate(&envelopes::result(envelopes::success(2, data)))
                .unwrap();
            assert!(
                contract
                    .validate(&envelopes::result(envelopes::success(2, json!({}))))
                    .is_err()
            );
            contract
                .validate(&envelopes::result(envelopes::failure(
                    2,
                    "workspace_selection",
                    "select workspace",
                )))
                .unwrap();
            assert!(
                contract
                    .validate(&envelopes::result(envelopes::failure(
                        1,
                        "bad",
                        "wrong version"
                    )))
                    .is_err()
            );
            assert!(
                contract
                    .validate(&envelopes::result(
                        json!({"version":2,"ok":false,"error":{"code":7,"context":{}}})
                    ))
                    .is_err()
            );
        }
    }

    #[test]
    fn checked_legacy_encoding_preserves_envelopes_and_text_fallback() {
        let catalog = catalog::catalog().unwrap();
        let contract = catalog.result_schema("operation_show").unwrap();
        let envelope = envelopes::failure(2, "operation_missing", "operation was not registered");
        let bytes = contract
            .encode_legacy(
                &json!(1),
                &envelopes::result(envelope.clone()),
                65536,
                &|| Ok(()),
            )
            .unwrap();
        let response: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(response["result"]["structuredContent"], envelope);
        assert_eq!(response["result"]["isError"], true);
        let text = response["result"]["content"][0]["text"].as_str().unwrap();
        assert_eq!(serde_json::from_str::<Value>(text).unwrap(), envelope);
        assert!(
            contract
                .encode_legacy(
                    &json!(1),
                    &envelopes::result(envelopes::success(2, json!({}))),
                    65536,
                    &|| Ok(())
                )
                .is_err()
        );
    }

    #[test]
    fn batch_envelopes_satisfy_workspace_show_and_operation_show_output_schemas() {
        let catalog = catalog::catalog().unwrap();
        let work =
            crate::features::task::summary(&crate::features::task::model::Document::default());
        let ws = json!({"id":"ws","name":"feature","state":"stopped","work":work});
        let op = json!({"operation":{"id":"op","workspace_id":"ws","generation_id":"gen","phase":"succeeded"},"live":false});
        for (tool, item_data) in [("workspace_show", ws), ("operation_show", op)] {
            let contract = catalog.result_schema(tool).unwrap();
            let batch_data = json!({
                "batch": true,
                "total": 2,
                "succeeded": 1,
                "failed": 1,
                "results": [
                    {"item": "a", "ok": true, "data": item_data},
                    {"item": "b", "ok": false, "error": {"code": "not_found", "message": "missing"}}
                ]
            });
            contract
                .validate(&envelopes::result(envelopes::success(2, batch_data)))
                .unwrap_or_else(|e| panic!("{tool} batch schema failed: {e}"));
        }
    }
}
