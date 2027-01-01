//! Canonical tool inventory and strict wire schemas, independent of operator authority.
use super::super::changes::{MAX_COMMAND_CHECKS, MAX_REVIEW_IDS};
use serde_json::{Value, json};
fn object(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","required":required,"additionalProperties":false});
    schema["properties"] = properties;
    schema
}
fn string() -> Value {
    json!({"type":"string","minLength":1,"maxLength":4096})
}
fn id() -> Value {
    json!({"type":"string","minLength":1,"maxLength":128})
}
fn nullable(value: Value) -> Value {
    let mut schema = json!({});
    schema["anyOf"] = Value::Array(vec![value, json!({"type":"null"})]);
    schema
}
fn arbitrary() -> Value {
    json!({"type":"object"})
}
fn strings() -> Value {
    json!({"type":"array","maxItems":256,"items":{"type":"string","maxLength":4096}})
}
fn context() -> Value {
    object(
        json!({"cwd":string(),"environment":nullable(json!({"type":"object","additionalProperties":{"type":"string"}}))}),
        &["cwd"],
    )
}
fn variant(kind: &str, mut properties: Value, required: &[&str]) -> Value {
    properties["kind"] = json!({"const":kind});
    properties["original_input"] = arbitrary();
    let mut keys = vec!["kind", "original_input"];
    keys.extend_from_slice(required);
    object(properties, &keys)
}
fn argv_input() -> Value {
    variant(
        "argv",
        json!({"executable":string(),"arguments":strings()}),
        &["executable", "arguments"],
    )
}
fn shell_input(dialects: &[&str]) -> Value {
    variant(
        "shell",
        json!({"source":{"type":"string","maxLength":65536},"dialect":{"enum":dialects},"dialect_version":nullable(json!({"type":"string","minLength":1,"maxLength":64}))}),
        &["source", "dialect"],
    )
}
fn input() -> Value {
    json!({"oneOf":[
        argv_input(),
        shell_input(&["bash","posix","powershell","cmd","unsupported"]),
        variant("file",json!({"action":{"enum":["read","write","copy","move","remove"]},"sources":strings(),"destination":nullable(string()),"recursive":{"type":"boolean"}}),&["action","sources","recursive"]),
        variant("web",json!({"action":{"enum":["search","fetch"]},"query":nullable(string()),"url":nullable(string()),"method":nullable(string()),"conditions":arbitrary()}),&["action","conditions"]),
        variant("mcp",json!({"server":string(),"tool":string(),"arguments":arbitrary()}),&["server","tool","arguments"]),
        variant("unknown",json!({"host_tool":string()}),&["host_tool"])
    ]})
}
fn rule_ref() -> Value {
    json!({"oneOf":[object(json!({"scope":{"const":"custom"},"rule_id":id()}),&["scope","rule_id"]),object(json!({"scope":{"const":"pack"},"pack_selector":id(),"rule_id":id()}),&["scope","pack_selector","rule_id"])]})
}
fn rule() -> Value {
    json!({"$ref":"#/$defs/rule_custom"})
}
fn layer() -> Value {
    json!({"enum":["project","local"]})
}
fn change() -> Value {
    let mut variants = vec![];
    for (kind, mut fields, mut required) in [
        (
            "rule_add",
            json!({"rule":rule(),"layer":layer()}),
            vec!["rule"],
        ),
        (
            "rule_edit",
            json!({"rule_id":id(),"rule":rule(),"layer":layer()}),
            vec!["rule_id", "rule"],
        ),
        (
            "rule_remove",
            json!({"rule_id":id(),"layer":layer()}),
            vec!["rule_id"],
        ),
        (
            "pack_add",
            json!({"reference":string(),"layer":layer()}),
            vec!["reference"],
        ),
        ("pack_update", json!({"reference":string()}), vec![]),
        (
            "pack_remove",
            json!({"reference":string(),"layer":layer()}),
            vec!["reference"],
        ),
        (
            "pack_configure",
            json!({"reference":string(),"set":{"type":"object","maxProperties":64},"unset":{"type":"array","maxItems":64,"items":string()},"override":{"type":"object","maxProperties":1024},"clear_override":{"type":"array","maxItems":1024,"items":string()},"layer":layer()}),
            vec!["reference"],
        ),
        (
            "access_path_add",
            json!({"access":{"enum":["read","write","deny_read","deny_write"]},"path":string(),"layer":layer()}),
            vec!["access", "path"],
        ),
        (
            "access_path_remove",
            json!({"access":{"enum":["read","write","deny_read","deny_write"]},"path":string(),"layer":layer()}),
            vec!["access", "path"],
        ),
    ] {
        fields["kind"] = json!({"const":kind});
        required.push("kind");
        variants.push(object(fields, &required));
    }
    json!({"oneOf":variants})
}
fn paging(properties: Value) -> Value {
    paging_with(properties, canonic_mcp_kit::page::Limits::STANDARD)
}
fn paging_with(mut properties: Value, limits: canonic_mcp_kit::page::Limits) -> Value {
    properties
        .as_object_mut()
        .expect("schema properties")
        .extend(
            limits
                .properties()
                .as_object()
                .expect("page properties")
                .clone(),
        );
    properties
}
fn xor_selector(
    mut properties: Value,
    singular: &str,
    singular_schema: Value,
    plural: &str,
    item_schema: Value,
    max_items: usize,
) -> Value {
    properties[singular] = singular_schema;
    let mut plural_schema = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": max_items,
        "uniqueItems": true
    });
    plural_schema["items"] = item_schema;
    properties[plural] = plural_schema;
    let mut schema = object(properties, &[]);
    schema["if"] = json!({"required":[singular]});
    schema["then"] = json!({"not":{"required":[plural]}});
    schema["else"] = json!({"required":[plural]});
    schema
}
fn optional_xor_selector(
    mut properties: Value,
    singular: &str,
    singular_schema: Value,
    plural: &str,
    item_schema: Value,
    max_items: usize,
) -> Value {
    properties[singular] = singular_schema;
    let mut plural_schema = json!({
        "type": "array",
        "minItems": 1,
        "maxItems": max_items,
        "uniqueItems": true
    });
    plural_schema["items"] = item_schema;
    properties[plural] = plural_schema;
    let mut schema = object(properties, &[]);
    schema["if"] = json!({"required":[singular]});
    schema["then"] = json!({"not":{"required":[plural]}});
    schema
}
fn selectable(selector: &str, properties: Value, selector_type: Value) -> Value {
    let mut properties = paging(properties);
    let cursor = properties["cursor"]["description"]
        .as_str()
        .unwrap_or_default();
    properties["cursor"]["description"] = json!(format!("{cursor} Omit when {selector} is set."));
    properties["limit"]["description"] = json!(format!("Omit when {selector} is set."));
    properties[selector] = selector_type;
    let mut schema = object(properties, &[]);
    // Claude omits tools with a top-level oneOf/anyOf/allOf. Keep the same
    // selector exclusivity without a union at the tool schema's root.
    schema["if"] = json!({"required":[selector]});
    schema["then"] = json!({"maxProperties":1});
    schema
}
fn rules_selection() -> Value {
    let mut pack_selector = id();
    pack_selector["description"] = json!(
        "List-only: installed pack:<uuid> selector from pack_list. Filters rules, preconditions or shared definitions to that pack; required for invocations and command_sets."
    );
    let mut candidate_id = id();
    candidate_id["description"] = json!(
        "Policy snapshot to read: candidate_id from policy_evaluate, policy_candidate_id from status, or a proposal's before/after handle. Omit for the current policy files."
    );
    let mut exact = rule_ref();
    exact["description"] = json!(
        "Exact single-rule lookup ({scope: \"custom\", rule_id} or {scope: \"pack\", pack_selector, rule_id}). Accepts only optional candidate_id; omit limit, cursor, section, pack_selector, scope and query."
    );
    let mut schema = selectable(
        "rule_ref",
        json!({"candidate_id":candidate_id,"section":{"enum":["shared","invocations","command_sets"],"description":"List-only section; invocations and command_sets require pack_selector."},"pack_selector":pack_selector,
            "scope":{"enum":["custom","pack"],"description":"List-only: custom for project rules, or pack for pack rules."},
            "query":{"type":"string","minLength":1,"maxLength":256,"description":"List-only: case-insensitive text matched against each rule's ID, executable and reason."}}),
        exact,
    );
    schema["then"] = object(json!({"rule_ref":rule_ref(),"candidate_id":id()}), &[]);
    schema["else"] = json!({
        "if":{"required":["section"],"properties":{"section":{"enum":["invocations","command_sets"]}}},
        "then":{"required":["pack_selector"]}
    });
    schema
}
/// Shared by catalog annotations and connection ownership.
pub(super) fn mutates(name: &str) -> bool {
    writes_review_state(name) || matches!(name, "pack_restore" | "session_mode_set")
}
/// Mutating tools that use the project's review state, so they need its
/// runtime and may resume confirmed setup. `pack_restore` writes only the
/// local pack cache.
pub(super) fn writes_review_state(name: &str) -> bool {
    super::super::admin::supports(name)
        || super::prepares_review(name)
        || [
            "policy_defer",
            "policy_draft_remove",
            "policy_withdraw",
            "policy_apply",
            "policy_review",
            "review_defer",
            "request_approve",
            "request_deny",
            "session_grant_propose",
            "session_grant_reconsider",
            "session_grant_approve",
            "session_grant_revoke",
        ]
        .contains(&name)
}

pub(super) fn tools(agent: Option<&str>) -> Value {
    let output = object(
        json!({"schema_version":{"const":1},"project_id":string(),"policy_revision":nullable(string()),"data":{},"missing":{"type":"array"},"truncated":{"type":"boolean"},"redacted":{"type":"boolean"},"error":nullable(object(json!({"code":string(),"message":string(),"operator_route":nullable(string()),"alternatives":{"type":"array","maxItems":crate::review::MAX_ALTERNATIVES,"items":string()},"alternatives_total":{"type":"integer","minimum":0},"pack":string(),"dependents":{"type":"array","maxItems":crate::review::MAX_ALTERNATIVES,"items":string()},"dependents_total":{"type":"integer","minimum":0},"retry_arguments":{"oneOf":[object(json!({"request_ids":{"type":"array","minItems":1,"maxItems":8,"uniqueItems":true,"items":id()}}), &["request_ids"]),object(json!({"agents":{"type":"array","minItems":1,"maxItems":2,"uniqueItems":true,"items":{"enum":["claude","codex"]}},"repair":{"const":true}}), &["agents","repair"])]},"remaining_request_ids":{"type":"array","minItems":1,"maxItems":7,"uniqueItems":true,"items":id()}}),&["code","message","operator_route"]))}),
        &[
            "schema_version",
            "project_id",
            "policy_revision",
            "data",
            "missing",
            "truncated",
            "error",
        ],
    );
    let tools=inventory().into_iter().map(|(name,description,schema)|{
        let mut schema = schema();
        if super::supports_guided_review(name) {
            let description = if name == "registry_add" {
                "After collecting missing details, continue to the separate registry trust review."
            } else {
                "Ask for human confirmation of the exact prepared change. Omit for preparation only."
            };
            schema["properties"]["review"] = json!({"type":"boolean","description":description});
        }
        if name == "policy_apply" {
            if let Some(agent) = agent {
                schema = crate::agents::review::resolve(Some(agent)).apply_schema().unwrap_or(schema);
            } else {
                // Client identity is negotiated after this catalog is built.
                // Validation still accepts only the eventual resolved adapter.
                let mut variants = vec![schema];
                for adapter in crate::agents::ADAPTERS {
                    if let Some(schema) = adapter.review().apply_schema() {
                        variants.push(schema);
                    }
                }
                schema = json!({"type":"object","oneOf":variants});
            }
        }
        if ["policy_propose","rule_add","rule_edit","session_grant_propose"].contains(&name) { let mut definitions = crate::policy::model::schema::definitions(); definitions["normalized_input"] = input(); schema["$defs"] = definitions; }
        let mutation=mutates(name);
        let mut result_schema = output.clone();
        #[cfg(unix)]
        if name == super::patch_prepare::TOOL {
            result_schema["properties"]["data"] = nullable(object(json!({
                "target_root":string(),
                "apply_patch":object(json!({"command":{"type":"string","minLength":1}}), &["command"])
            }), &["target_root", "apply_patch"]));
        }
        if super::super::admin::supports(name) {
            result_schema["properties"]["error"]["anyOf"][0]["properties"]["operator_action"] = object(json!({"command":{"const":"shield"},"argv":strings(),"choices":arbitrary()}), &["command","argv"]);
        }
        if ["status", "pack_list", "pack_show"].contains(&name) {
            result_schema["properties"]["data"] = nullable(json!({"type":"object","properties":{
                "pack_updates":pack_updates_schema(),
                "pack_update_notice":{"type":"object","properties":{"items":{"type":"array","maxItems":3},"remaining":{"type":"integer","minimum":0},"truncated":{"type":"boolean"},"message":string(),"instruction":string()},"required":["items","remaining","truncated","message","instruction"]}
            }}));
        }
        if schema["properties"].get("cursor").is_some() {
            let properties=canonic_mcp_kit::page::output_properties(canonic_mcp_kit::page::Casing::Snake);
            if let Some(data)=result_schema["properties"]["data"]["anyOf"].as_array_mut() {
                data[0]["properties"]["next_cursor"]=properties["next_cursor"].clone();
            } else {
                result_schema["properties"]["data"]=nullable(json!({"type":"object","properties":properties}));
            }
        }
        json!({"name":name,"description":description,"inputSchema":schema,"outputSchema":result_schema,"annotations":{"readOnlyHint":!mutation,"destructiveHint":(["policy_withdraw","policy_apply","disable","registry_remove","history_configure","policy_reject","mcp_setup"].contains(&name)),"idempotentHint":!["pack_configure","pack_add"].contains(&name),"openWorldHint":(["pack_search","pack_info","pack_add","pack_update","pack_restore","policy_propose","registry_add","registry_trust","mcp_setup"].contains(&name))}})
    }).chain(super::documentation::tools().into_iter().map(|mut tool| {
        // The shared definitions carry their own schemas and annotations;
        // results arrive in Shield's envelope.
        let payload_schema=tool.get("outputSchema").cloned().unwrap_or_else(|| json!({"type":"object","properties":canonic_mcp_kit::page::output_properties(canonic_mcp_kit::page::Casing::Snake)}));
        let mut envelope=output.clone();
        envelope["properties"]["data"]=nullable(payload_schema);
        tool["outputSchema"] = envelope;
        tool
    })).collect::<Vec<_>>();
    json!({"tools":tools})
}

fn pack_updates_schema() -> Value {
    let count = json!({"type":"integer","minimum":0,"maximum":64});
    object(
        json!({
            "availability":{"enum":["available","none","partial","unknown"]},
            "items":{"type":"array","maxItems":64,"items":object(json!({
                "selector":string(),"id":string(),"source_identity":string(),"reference":string(),
                "installed_version":string(),"available_version":string(),"observed_at":string(),
                "expires_at":nullable(string()),"freshness":{"enum":["fresh","stale","expired","unavailable"]},
                "compatibility":{"const":"unchecked"}
            }), &["selector","id","source_identity","reference","installed_version","available_version","observed_at","expires_at","freshness","compatibility"])},
            "sources":{"type":"array","maxItems":64,"items":object(json!({"source_identity":string(),"freshness":{"enum":["fresh","stale","expired","unavailable"]},"observed_at":nullable(string()),"reason":nullable(string())}), &["source_identity","freshness","observed_at","reason"])},
            "items_total":count,"sources_total":count,
            "items_list":{"type":"object"},"sources_list":{"type":"object"},
            "direct_total":count,"excluded_dependencies":count,"total":count,"fresh_total":count,
            "truncated":{"type":"boolean"},"next_action":string()
        }),
        &[
            "availability",
            "items",
            "sources",
            "direct_total",
            "excluded_dependencies",
            "total",
            "fresh_total",
            "truncated",
            "next_action",
        ],
    )
}
/// One change, or 1–16 to approve together.
fn policy_propose() -> Definition {
    (
        "policy_propose",
        "Prepare an inactive proposal for human approval. Supplied command_checks require 3-33 examples within 16 KiB: two different allowed argument vectors (one when every Allow rule has exact arguments and no pack is added, updated or configured) and one Ask or Deny boundary. Modern Tasks-capable calls may return a preparation task inspected through tasks/get; its continuation accepts only preparation_task_id. pack_add provides guided settings. Identical arguments recover uncertain delivery. Never retry cancellation automatically.",
        || {
            let mut schema = object(
                json!({"preparation_task_id":id(),"change":change(),"changes":{"type":"array","minItems":1,"maxItems":16,"items":change()},"idempotency_key":id(),"agent_reason":string(),"source_entry_id":id(),"review_ids":{"type":"array","maxItems":MAX_REVIEW_IDS,"items":{"type":"string","minLength":64,"maxLength":64}},"command_checks":command_checks(),"supersedes_proposal_id":id()}),
                &[],
            );
            schema["if"] = json!({"required":["preparation_task_id"]});
            schema["then"] = json!({"maxProperties":1});
            schema["else"] = json!({"if":{"required":["change"]},"then":{"not":{"required":["changes"]}},"else":{"required":["changes"]}});
            schema["examples"] = proposal_examples();
            schema
        },
    )
}

fn command_checks() -> Value {
    let check = object(
        json!({
            "input":{"oneOf":[argv_input(), shell_input(&["bash","posix"])]},
            "context":context(),"expected":{"enum":["allow","ask","deny"]}
        }),
        &["input", "context", "expected"],
    );
    json!({"type":"array","minItems":3,"maxItems":MAX_COMMAND_CHECKS,"items":check})
}

/// In-session approval of one refused request, or up to eight from one
/// session in one form; the person answers Shield's form.
fn request_approve() -> Definition {
    (
        "request_approve",
        "Request user approval for native-hook, SDK-read or checked-execution requests from this session. Supply exactly one of request_id (one request) or request_ids (1-8 distinct requests). Forms are limited to 12,000 bytes; oversized groups return retry_arguments and remaining_request_ids. Each grant's next_action identifies its original consumer; checked commands need --approval-request when retried.",
        || {
            let mut single = id();
            single["description"] = json!("ID of one refused request. Supply this or request_ids.");
            let mut schema = object(
                json!({"request_id":single,"request_ids":{"type":"array","description":"IDs of refused requests to review together. Supply this or request_id.","minItems":1,"maxItems":8,"uniqueItems":true,"items":id()}}),
                &[],
            );
            schema["if"] = json!({"required":["request_id"]});
            schema["then"] = json!({"not":{"required":["request_ids"]}});
            schema["else"] = json!({"required":["request_ids"]});
            schema["examples"] = json!([
                {"request_id":"hook-request-acme-1"},
                {"request_ids":["hook-request-acme-1","hook-request-acme-2"]}
            ]);
            schema
        },
    )
}

pub(super) fn proposal_examples() -> Value {
    let check = |arguments: &[&str], expected| {
        json!({
        "input":{"kind":"argv","executable":"acme-check","arguments":arguments,"original_input":{}},
        "context":{"cwd":"/workspace/acme"},"expected":expected})
    };
    json!([
        {"change":{"kind":"rule_add","rule":{
            "id":"acme-check-verify","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme-check",
                "arguments":{"kind":"options","prefix":["verify"],"flags":["--verbose"],
                    "values":[{"name":"--format","match":{"one_of":["text","json"]}}],"operands":false},
                "cwd":{"within":{"root":"project"}}}}},
            "command_checks":[check(&["verify","--verbose"], "allow"),
                check(&["verify","--format=json"], "allow"), check(&["verify","--write"], "ask")],
            "agent_reason":"Verified that both reporting options preserve the operation's effects. Use this project's actual cwd and preview the boundary against its policy."},
        {"change":crate::proposal_draft::web_fetch("http://localhost:3000/health").expect("valid example URL"),
            "agent_reason":"Allow recurring GET/HEAD requests to local servers on any port, without following redirects."},
        {"changes":[
            {"kind":"pack_add","reference":"acme/git","layer":"local"},
            {"kind":"pack_add","reference":"acme/node","layer":"local"}
        ],"agent_reason":"Example only: inspect both packs before proposing them together. Use guided pack_add when settings need user input."}
    ])
}

type Definition = (&'static str, &'static str, fn() -> Value);

pub(super) fn metadata() -> impl Iterator<Item = (&'static str, &'static str)> {
    inventory()
        .into_iter()
        .map(|(name, description, _)| (name, description))
}

fn inventory() -> Vec<Definition> {
    let mut inventory = [
        admin_inventory(),
        policy_inventory(),
        request_inventory(),
        rule_inventory(),
    ]
    .concat();
    inventory.push(("mcp_setup_preview", "Inspect agent registration changes without approval or publication; use mcp_setup to apply.", setup_preview_schema));
    #[cfg(unix)]
    inventory.push((super::patch_prepare::TOOL,
        "Prepare one guarded native Codex apply_patch payload from an inline Git diff. This read-only tool is for local Codex sessions.",
        || object(json!({
            "patch":{"type":"string","minLength":1,"maxLength":super::patch_prepare::MAX_BYTES,"description":"Inline Git diff text, at most 128 KiB of UTF-8."},
            "checkout":{"type":"string","minLength":1,"maxLength":4096,"description":"Absolute verified Hub checkout root. Omit to use the enrolled project root."}
        }), &["patch"])));
    inventory
}

fn setup_preview_schema() -> Value {
    let (_, description, schema) = admin_inventory()
        .into_iter()
        .find(|(name, _, _)| *name == "mcp_setup")
        .expect("setup definition");
    let mut schema = schema();
    // The shared helper derives previews from an internal dry-run handler.
    // The public setup definition exposes only the applying tool's arguments.
    schema["properties"]["dry_run"] = json!({"type":"boolean","default":false});
    let mut tools = vec![canonic_mcp_kit::Tool::new("mcp_setup", description, schema)];
    canonic_mcp_kit::tool::preview::append(&mut tools, super::PREVIEWS)
        .expect("setup supports dry-run inspection");
    tools.pop().expect("setup preview").input_schema
}

fn admin_inventory() -> Vec<Definition> {
    vec![
        (
            crate::review::setup::TOOL,
            crate::review::setup::DESCRIPTION,
            crate::review::setup::schema,
        ),
        (
            "enable",
            "Ask the user to turn this project's native Shield checks back on; requires human confirmation",
            || object(json!({}), &[]),
        ),
        (
            "disable",
            "Ask the user to turn off project policy checks and session modes while keeping protected-file and operator guards; requires human confirmation",
            || object(json!({}), &[]),
        ),
        (
            "registry_add",
            "Discover and review trust in a local or HTTPS registry. Omit name or location to collect that detail and set review: true to continue to a separate trust form. Follow review_action when a separate call is needed, or pass discard: true with review_ref to release it. Scope defaults to project.",
            || {
                let mut schema = object(
                    json!({"name":string(),"location":string(),"scope":{"enum":["project","user"],"default":"project"},"review_ref":id(),"discard":{"const":true}}),
                    &[],
                );
                schema["if"] = json!({"required":["review_ref"]});
                schema["then"] = json!({"propertyNames":{"enum":["review_ref","discard"]}});
                schema["dependentRequired"] = json!({"discard":["review_ref"]});
                schema
            },
        ),
        (
            "registry_trust",
            "Ask the person to trust a custom HTTPS registry's signing keys for all projects; this grants no policy permissions.",
            || object(json!({"name":string()}), &["name"]),
        ),
        (
            "registry_remove",
            "Ask the user to remove one or more registry registrations while preserving installed policy",
            || {
                xor_selector(
                    json!({"scope":{"enum":["project","user"],"default":"project"}}),
                    "name",
                    string(),
                    "names",
                    string(),
                    16,
                )
            },
        ),
        (
            "registry_default",
            "Ask the user to select the default registry for future discovery and installation",
            || {
                object(
                    json!({"name":string(),"scope":{"enum":["project","user"],"default":"project"}}),
                    &["name"],
                )
            },
        ),
        (
            "history_configure",
            "Ask the user to change history retention or clear retained history",
            || {
                object(
                    json!({"enabled":{"type":"boolean"},"limit":{"type":"integer","minimum":1,"maximum":10000},"purge":{"type":"boolean","default":false}}),
                    &[],
                )
            },
        ),
        (
            "policy_reject",
            "Ask the user to reject one or more pending proposals; distinct from withdrawing your own proposal",
            || {
                xor_selector(
                    json!({"reason":string()}),
                    "proposal_id",
                    id(),
                    "proposal_ids",
                    id(),
                    16,
                )
            },
        ),
        (
            "mcp_setup",
            "Review agent registration changes; repair with explicit agents may name another enrolled project without rebinding this connection; use mcp_setup_preview for read-only inspection; pending review/cancel handles interrupted setup",
            || {
                object(
                    json!({"project":{"type":"string","minLength":1,"maxLength":4096,"description":"Absolute enrolled project root for explicit registration repair only; requires repair: true and agents. The review names this target; ordinary tools remain bound to this connection's project."},"agents":{"type":"array","maxItems":64,"uniqueItems":true,"items":string()},"remove":{"type":"boolean","default":false},"repair":{"type":"boolean","default":false,"description":"Review reconciliation of conflicting Shield hooks and native MCP registration for explicitly selected Claude/Codex targets, or of Shield's own files when Hub publishes the hooks (hub is accepted); other hooks and servers are preserved"},"pending":{"enum":["review","cancel"],"description":"Request a new human review of a conflicting confirmed setup, or cancel that interrupted publication"},"scope":{"enum":["project"],"default":"project"}}),
                    &[],
                )
            },
        ),
    ]
}

fn inspection_page_schema() -> Value {
    object(
        paging(
            json!({"section":{"type":"string","minLength":1,"maxLength":1024,"description":"JSON Pointer from a returned collection preview."}}),
        ),
        &[],
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "Policy inventory tool definitions stay grouped in one schema table"
)]
fn policy_inventory() -> Vec<Definition> {
    let mut tools: Vec<Definition> = vec![
        (
            "status",
            "Check this project's configuration with compact: true or one agent with readiness_agent. Omit for policy, coverage, review handles and cached pack updates.",
            || {
                let mut schema = inspection_page_schema();
                schema["properties"]["readiness_agent"] = string();
                schema["properties"]["compact"] = json!({"type":"boolean"});
                schema
            },
        ),
        (
            "doctor",
            "Diagnose this project's setup; compact: true returns a short clean result, and next identifies an available repair route, its server and project.",
            || {
                let mut schema = inspection_page_schema();
                schema["properties"]["compact"] = json!({"type":"boolean"});
                schema
            },
        ),
        (
            "pack_list",
            "List installed packs, or show one, with update availability from cached metadata up to 24 hours old; does not check registries or prepare updates",
            || selectable("reference", json!({}), string()),
        ),
        (
            "pack_show",
            "Show one or more installed packs' selections, rules and sources; accepts pack:<uuid> selectors returned by pack_list",
            || xor_selector(json!({}), "reference", string(), "references", string(), 64),
        ),
        (
            "pack_restore",
            "Restore missing artifacts at the exact versions and digests in this project's pack locks. Writes only the local artifact store.",
            || object(json!({}), &[]),
        ),
        (
            "registry_list",
            "List the project's effective pack registries, or with scope user the user's own",
            || {
                object(
                    paging(json!({"scope":{"enum":["project","user"],"default":"project"}})),
                    &[],
                )
            },
        ),
        (
            "pack_search",
            "Search available pack IDs in the default or named registry; inspect a match with pack_info",
            pack_search_schema,
        ),
        pack_info(),
        pack_add(),
        pack_configure(),
        (
            "pack_update",
            "Prepare an update of one installed pack, 1-16 selected packs, or all direct packs, including pins. Preserve pin mode. Append @version for an exact release. Set review: true to request human confirmation.",
            || {
                optional_xor_selector(
                    json!({"idempotency_key":id(),"agent_reason":string()}),
                    "reference",
                    string(),
                    "references",
                    string(),
                    16,
                )
            },
        ),
        pack_remove(),
        (
            "policy_show",
            "List live proposal summaries, or select a proposal by proposal_id for its status, collection previews and apply_arguments or review_action; section pages authorization_events",
            || {
                object(
                    paging(
                        json!({"proposal_id":id(),"section":{"enum":["authorization_events"]},"agent":string(),"session_id":string(),"status":{"enum":["pending","applied","rejected","withdrawn","stale","failed"]}}),
                    ),
                    &[],
                )
            },
        ),
        (
            "rule_list",
            "List project and pack rules, or fetch one exact rule with rule_ref",
            rules_selection,
        ),
        policy_propose(),
    ];
    tools.extend(draft_inventory());
    tools.extend([
        suggestions_tool(),
        defer_tool(),
        (
            "policy_withdraw",
            "Withdraw one or more of your own pending proposals",
            || xor_selector(json!({}), "proposal_id", id(), "proposal_ids", id(), 16),
        ),
        (
            "policy_review",
            "Ask the person to approve one owned proposal in Shield's form. Use its opaque proposal_id. The server retains the reviewed data. The tool returns the applied outcome or refusal.",
            || object(json!({"proposal_id":id()}), &["proposal_id"]),
        ),
        policy_apply(),
    ]);
    tools
}

fn policy_apply() -> Definition {
    (
        "policy_apply",
        "Write a proposal to the policy files with per-call user approval. Copy its returned apply_arguments unchanged.",
        || {
            object(
                json!({"proposal_id":id(),"candidate_digest":string(),"changes":{"type":"array","maxItems":4096,"items":{"type":"object"}},"review":object(json!({"packs":{"type":"object"},"comparison":{"type":"object"}}), &["packs", "comparison"])}),
                &["proposal_id", "candidate_digest", "changes", "review"],
            )
        },
    )
}

fn pack_remove() -> Definition {
    (
        "pack_remove",
        "Prepare removal of one or 1-16 packs with dependency checks. Supply reference or references for local removal, or omit both to let the person select project removals. Set review: true to continue to human confirmation.",
        || {
            let mut schema = optional_xor_selector(
                json!({"layer":layer(),"idempotency_key":id(),"agent_reason":string()}),
                "reference",
                string(),
                "references",
                string(),
                16,
            );
            schema["else"] = json!({
                "if": {"required":["layer"],"properties":{"layer":{"const":"local"}}},
                "then": {"required":["references"]}
            });
            schema
        },
    )
}

fn pack_search_schema() -> Value {
    object(
        paging(
            json!({"query":{"type":"string","minLength":1,"maxLength":4096,"description":"Pack ID substring, optionally prefixed by a registry alias and slash; main/ lists the main registry. Matches pack names, not rules or commands within a pack."}}),
        ),
        &["query"],
    )
}

fn draft_inventory() -> Vec<Definition> {
    vec![
        (
            "policy_defer",
            "Save intent only when the user explicitly asks to decide later; withdraw an optional owned proposal. To resume, prepare fresh; a draft grants no authority.",
            || {
                object(
                    json!({"intent":string(),"constraints":string(),"proposal_id":id(),"idempotency_key":id()}),
                    &["intent", "idempotency_key"],
                )
            },
        ),
        (
            "policy_draft_list",
            "Inspect explicitly deferred intent; drafts have no apply arguments and require fresh preparation.",
            || selectable("draft_id", json!({}), id()),
        ),
        (
            "policy_draft_remove",
            "Remove one or more deferred intents; does not change policy or any committed receipt.",
            || xor_selector(json!({}), "draft_id", id(), "draft_ids", id(), 64),
        ),
    ]
}

fn request_inventory() -> Vec<Definition> {
    vec![
        (
            "request_list",
            "List recent requests first. Filter by exact session_id or set approvable_only for pending requests this connection can submit for user review.",
            || {
                selectable(
                    "request_id",
                    json!({"session_id":id(),"approvable_only":{"type":"boolean"}}),
                    id(),
                )
            },
        ),
        request_approve(),
        (
            "request_show",
            "Inspect one or more stored requests without changing their authority",
            || xor_selector(json!({}), "request_id", id(), "request_ids", id(), 64),
        ),
        (
            "request_deny",
            "Ask the user to deny one or 1-8 pending requests or revoke unused grants",
            || xor_selector(json!({}), "request_id", id(), "request_ids", id(), 8),
        ),
        (
            "history_show",
            "Inspect one or more retained history entries; optional project selects an exact enrolled root inside this connection's project for this read only",
            || {
                let mut schema = xor_selector(
                    paging(json!({"project":string(),"section":{"enum":["observations"]}})),
                    "entry_id",
                    id(),
                    "entry_ids",
                    id(),
                    64,
                );
                schema["else"] = json!({
                    "required": ["entry_ids"],
                    "not": {"anyOf": [{"required":["section"]},{"required":["cursor"]},{"required":["limit"]}]}
                });
                schema
            },
        ),
        (
            "session_grant_list",
            "List retained session grants and candidates. For explicit policy, inspection uses the host's conversation or its hook-issued session_ref.",
            || object(paging(json!({"session_ref":session_ref()})), &[]),
        ),
        session_grant_show(),
        session_grant_propose(),
        (
            "session_grant_reconsider",
            "Only when the person explicitly asks to reconsider a declined legacy argv grant: prepare a fresh candidate with unchanged scope, duration and Deny overrides. Copy the declined proposal_id and candidate_digest and supply a fresh idempotency_key. The returned apply_arguments open a fresh human form in session_grant_approve. Never invoke automatically or to bypass a decline.",
            || {
                object(
                    json!({"proposal_id":id(),"candidate_digest":string(),"idempotency_key":id()}),
                    &["proposal_id", "candidate_digest", "idempotency_key"],
                )
            },
        ),
        (
            "session_grant_approve",
            "Ask the user to issue a retained conversation grant; copy apply_arguments unchanged",
            || {
                object(
                    json!({"proposal_id":id(),"candidate_digest":string()}),
                    &["proposal_id", "candidate_digest"],
                )
            },
        ),
        (
            "session_mode_show",
            "Show this session's Shield mode: how its policy Asks and Denies are handled.",
            || object(json!({"session_ref":session_ref()}), &[]),
        ),
        (
            "session_mode_set",
            "Change this conversation's Shield mode. A stricter mode applies at once. A looser one opens the user's confirmation form. Fixed protections and host restrictions still apply.",
            || {
                object(
                    json!({"session_ref":session_ref(),"mode":{"enum":["default","deny-asks","allow-asks","allow-all"],"description":"default prompts on Asks; deny-asks refuses them; allow-asks runs them; allow-all also runs Denies."}}),
                    &["mode"],
                )
            },
        ),
    ]
}

fn session_ref() -> Value {
    let mut schema = id();
    schema["description"] = json!(
        "The value Shield's hook reports beside each session tool call as \"Shield conversation reference: session-...\". A call without it works only when the host identifies the conversation."
    );
    schema
}

fn rule_inventory() -> Vec<Definition> {
    vec![
        (
            "rule_add",
            "Prepare a custom rule addition. For recurring command permission, use policy_propose with command_checks and prefer editing a related rule. Set review: true to request human confirmation.",
            || {
                object(
                    json!({"rule":rule(),"layer":layer(),"idempotency_key":id(),"agent_reason":string()}),
                    &["rule"],
                )
            },
        ),
        (
            "rule_edit",
            "Prepare a custom rule edit. Set review: true to request human confirmation.",
            || {
                object(
                    json!({"rule_id":id(),"rule":rule(),"layer":layer(),"idempotency_key":id(),"agent_reason":string()}),
                    &["rule_id", "rule"],
                )
            },
        ),
        (
            "rule_remove",
            "Prepare removal of one or 1-16 custom rules. Set review: true to request human confirmation.",
            || {
                xor_selector(
                    json!({"layer":layer(),"idempotency_key":id(),"agent_reason":string()}),
                    "rule_id",
                    id(),
                    "rule_ids",
                    id(),
                    16,
                )
            },
        ),
        (
            "session_grant_revoke",
            "Revoke one or more session grants or withdraw pending proposals. Revoking an issued temporary policy batch asks for human confirmation before restoring the underlying policy. Another connection's grant needs the operator route.",
            || {
                let ids = json!({"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,"items":id()});
                let mut schema = object(
                    json!({"grant_id":id(),"proposal_id":id(),"grant_ids":ids.clone(),"proposal_ids":ids}),
                    &[],
                );
                schema["minProperties"] = json!(1);
                schema["maxProperties"] = json!(1);
                schema
            },
        ),
        (
            "history_list",
            "List past requests as compact rows with their decisions, or show one with entry_id; history_show returns full evaluations. Optional project selects an exact enrolled root inside this connection's project for this read only",
            || {
                selectable(
                    "entry_id",
                    json!({"project":string(),"denied":{"type":"boolean"},"approved":{"type":"boolean"},"decision":{"enum":["allow","ask","deny"]},"agent":string(),"session_id":id(),"authorization_kind":{"enum":["session_grant"]},"grant_id":id()}),
                    id(),
                )
            },
        ),
        (
            "policy_evaluate",
            "Preview what a hook would decide for a request, without executing or authorizing it",
            || {
                object(
                    json!({"input":input(),"context":context(),"candidate_id":id(),
                        "details":{"type":"boolean","description":"Return the full evaluation, with pack inventory and shell analysis"}}),
                    &["input", "context"],
                )
            },
        ),
        (
            "policy_compare",
            "Compare two policy snapshots without authorizing execution; sample results list each side's decision, deciding rules and unmet requirements",
            comparison,
        ),
    ]
}

fn pack_add() -> Definition {
    (
        "pack_add",
        "Prepare 1-16 packs and their dependencies. Supply known typed settings through set or collect required and requested values. Keep saved choices. Set review: true to request human confirmation.",
        || {
            let settings =
                json!({"type":"array","minItems":1,"maxItems":16,"uniqueItems":true,"items":id()});
            let selection = json!({"reference":string(),"settings":settings,"set":{"type":"object","maxProperties":64}});
            let mut properties = selection.clone();
            properties["layer"] = layer();
            properties["layer"]["description"] = json!(
                "Storage layer for all selections; defaults to project. Local storage does not restrict remote targets."
            );
            properties["packs"] = json!({"type":"array","minItems":1,"maxItems":16,"items":object(selection, &["reference"])});
            let mut schema = object(properties, &[]);
            schema["if"] = json!({"required":["packs"]});
            schema["then"] = json!({"not":{"anyOf":[{"required":["reference"]},{"required":["settings"]},{"required":["set"]}]}});
            schema["else"] = json!({"required":["reference"]});
            schema["examples"] = json!([{"packs":[{"reference":"acme/git"},{"reference":"acme/node","settings":["manager"]}],"layer":"local"}]);
            schema
        },
    )
}

fn session_grant_show() -> Definition {
    (
        "session_grant_show",
        "Inspect reusable session grants, pending proposals, expiry and capability. For explicit policy, inspection uses the host's conversation or its hook-issued session_ref. Include that reference with an ID when the host does not identify the conversation.",
        || {
            let mut schema = object(
                paging(json!({"session_ref":session_ref(),"proposal_id":id(),"grant_id":id()})),
                &[],
            );
            schema["if"] =
                json!({"anyOf":[{"required":["proposal_id"]},{"required":["grant_id"]}]});
            schema["then"] = json!({"maxProperties":2,"not":{"anyOf":[{"required":["cursor"]},{"required":["limit"]},{"required":["proposal_id","grant_id"]}]}});
            schema
        },
    )
}

fn session_grant_propose() -> Definition {
    (
        "session_grant_propose",
        "Prepare temporary policy for one explicit-policy conversation with change or changes, using the same changes as policy_propose. To update an active batch, pass its ID as replaces_grant_id and include every change to keep. Supply the hook's session_ref if the host did not identify the conversation. Legacy policy accepts scope, session_ref, idempotency_key and optional override_denies for an argv grant. Default duration is two hours. Pass apply_arguments unchanged to session_grant_approve for human confirmation. Do not repeat declined offers.",
        || {
            let definitions = crate::policy::model::schema::definitions();
            let conditions = definitions["conditions"].clone();
            let requirements = definitions["rule_custom"]["properties"]["requirements"].clone();
            let selector = object(
                json!({"conditions":{"allOf":[conditions,{"type":"object","properties":{"domain":{"const":"argv"}}}]},"requirements":requirements,
                    "executable_blake3":{"type":"string","pattern":"^[0-9a-fA-F]{64}$","description":"For verified local builds, pin the absolute project binary and exact cwd. Use one exact argv per authorized action including target and temporary state root."}}),
                &["conditions"],
            );
            let mut schema = object(
                json!({"session_ref":session_ref(),"idempotency_key":id(),"scope":{"type":"array","minItems":1,"maxItems":32,"items":selector},
            "change":change(),"changes":{"type":"array","minItems":1,"maxItems":16,"items":change()},"replaces_grant_id":id(),
            "duration_seconds":{"type":"integer","minimum":60,"maximum":28800,"default":7200},"reason":{"type":"string","maxLength":1024},
            "override_denies":{"type":"array","maxItems":32,"uniqueItems":true,"items":object(json!({"rule_ref":rule_ref(),"branch":{"const":"met"},"rule_digest":string()}),&["rule_ref","branch","rule_digest"])}}),
                &[],
            );
            schema["if"] = json!({"required":["scope"]});
            schema["then"] = json!({"required":["session_ref","idempotency_key"],
                "not":{"anyOf":[{"required":["change"]},{"required":["changes"]},{"required":["replaces_grant_id"]}]}});
            schema["else"] = json!({"not":{"required":["override_denies"]},
                "oneOf":[{"required":["change"]},{"required":["changes"]}]});
            schema
        },
    )
}

fn pack_configure() -> Definition {
    (
        "pack_configure",
        "Prepare pack settings with set, unset, override and clear_override, or gather selected settings in a form. Omit edits to use declared executable discovery or guided settings. Discovered exact paths are local. Set review: true to request human confirmation.",
        || {
            let mut schema = object(
                json!({"reference":string(),"settings":{"type":"array","minItems":1,"maxItems":16,"items":id()},"set":{"type":"object","maxProperties":64},"unset":{"type":"array","maxItems":64,"items":string()},"override":{"type":"object","maxProperties":1024},"clear_override":{"type":"array","maxItems":1024,"items":string()},"layer":layer(),"idempotency_key":id(),"agent_reason":string()}),
                &["reference"],
            );
            schema["if"] = json!({"required":["settings"]});
            let direct = [
                "set",
                "unset",
                "override",
                "clear_override",
                "idempotency_key",
                "agent_reason",
            ]
            .map(|key| json!({"required":[key]}));
            schema["then"] = json!({"not":{"anyOf":direct}});
            schema
        },
    )
}

fn pack_info() -> Definition {
    (
        "pack_info",
        "Inspect pack permissions and setup. Summary/settings include declared settings and pack_add arguments. Exact rule_id accepts view=rules or no view, without filters or paging. Installs nothing.",
        || {
            let mut schema = object(
                paging(
                    json!({"reference":string(),"view":{"enum":["summary","rules","settings"],"default":"summary"},"section":{"enum":["settings","preconditions","dependencies","mcp_integrations","invocations","command_sets","permission_groups"]},"query":{"type":"string","minLength":1,"maxLength":4096,"description":"Filter rule IDs and reasons in the rules view."},"rule_id":id()}),
                ),
                &["reference"],
            );
            schema["properties"]["reference"]["description"] = json!(
                "Catalog reference: name, publisher/name or alias/publisher/name, optionally @version; for example main/canonic/node. Use pack_show for an installed pack:<uuid> selector."
            );
            schema["if"] = json!({"required":["rule_id"]});
            schema["then"] = json!({"properties":{"view":{"const":"rules"}},"not":{"anyOf":[{"required":["query"]},{"required":["cursor"]},{"required":["limit"]}]}});
            schema
        },
    )
}

fn comparison() -> Value {
    let mut schema = object(
        json!({"before_candidate_id":id(),"after_candidate_id":id(),"domain":{"enum":["sample","literal_argv","supported_semantic"]},"input":input(),"context":context(),
            "details":{"type":"boolean","description":"Return full sample evaluations, with pack inventory and shell analysis"}}),
        &["before_candidate_id", "after_candidate_id", "domain"],
    );
    schema["if"] = json!({"properties":{"domain":{"const":"sample"}}});
    schema["then"] = json!({"required":["input","context"]});
    schema["else"] = json!({"not":{"anyOf":[{"required":["input"]},{"required":["context"]}]}});
    schema
}

fn suggestions_tool() -> Definition {
    (
        "suggestion_list",
        "Review recorded Ask requests, modeled command families, their variants and related rules. Recheck older evidence against active policy. Listing grants no permission.",
        || {
            object(
                paging_with(json!({"session_id":id()}), crate::review::page::SUGGESTIONS),
                &[],
            )
        },
    )
}
fn defer_tool() -> Definition {
    (
        "review_defer",
        "Defer unchanged reviews for this session; policy and approvals stay unchanged.",
        || {
            object(
                json!({"session_id":id(),"review_ids":{"type":"array","minItems":1,"maxItems":16,"items":{"type":"string","minLength":64,"maxLength":64}}}),
                &["session_id", "review_ids"],
            )
        },
    )
}

#[cfg(test)]
mod metadata_tests {
    #[test]
    fn setup_definition_and_preview_reject_public_execution_flags() {
        let (_, _, definition) = super::admin_inventory()
            .into_iter()
            .find(|(name, _, _)| *name == "mcp_setup")
            .unwrap();
        for schema in [definition(), super::setup_preview_schema()] {
            canonic_mcp_kit::schema::validate(
                &schema,
                &serde_json::json!({"agents":["claude"],"repair":true}),
            )
            .unwrap();
            for value in [true, false] {
                assert!(
                    canonic_mcp_kit::schema::validate(
                        &schema,
                        &serde_json::json!({"agents":["claude"],"dry_run":value}),
                    )
                    .is_err()
                );
            }
        }
    }

    #[test]
    fn shield_mode_tools_use_cli_words_without_repeating_the_binary_name() {
        let catalog = crate::review::mcp::tools_for(Some("claude"));
        for (name, route) in [("enable", "shield enable"), ("disable", "shield disable")] {
            assert_eq!(crate::review::mcp::admin_route(name), Some(route));
            assert!(crate::review::admin::supports(name));
            let tool = catalog["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], false);
        }
        for unknown in ["shield_enable", "shield_disable"] {
            assert!(!crate::review::mcp::is_tool(unknown));
            assert!(!crate::review::admin::supports(unknown));
            assert_eq!(crate::review::mcp::admin_route(unknown), None);
        }
    }

    #[test]
    fn metadata_and_recognition_match_every_negotiated_catalog() {
        let summaries = crate::review::mcp::tool_summaries();
        for agent in std::iter::once(None).chain(
            crate::agents::ADAPTERS
                .iter()
                .map(|adapter| Some(adapter.spec().id)),
        ) {
            let catalog = crate::review::mcp::tools_for(agent);
            let listed: Vec<_> = catalog["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| {
                    let name = tool["name"].as_str().unwrap();
                    assert!(crate::review::mcp::is_tool(name), "{name}");
                    (
                        name.to_owned(),
                        tool["description"].as_str().unwrap().to_owned(),
                    )
                })
                .collect();
            assert_eq!(summaries, listed);
        }
        for unknown in ["unknown", "policy_apply_extra", "docs_unknown"] {
            assert!(!crate::review::mcp::is_tool(unknown));
        }
    }
}
