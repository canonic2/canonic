//! Generates base and partial-local editor schemas from the typed recipe model.

use super::{
    MAX_COMPOSE_PROJECT_PREFIX, MAX_OPERATION_TIMEOUT_MS, MAX_READINESS_TIMEOUT_MS, model::Recipe,
};
use serde_json::{Value, json};
use std::sync::OnceLock;

/// Return the shared or local schema, built once per process for each variant.
pub(crate) fn document(local: bool) -> Value {
    cached(local).clone()
}

fn cached(local: bool) -> &'static Value {
    static SHARED: OnceLock<Value> = OnceLock::new();
    static LOCAL: OnceLock<Value> = OnceLock::new();
    let cell = if local { &LOCAL } else { &SHARED };
    cell.get_or_init(|| build(local))
}

fn build(local: bool) -> Value {
    let mut schema = serde_json::to_value(schemars::schema_for!(Recipe))
        .expect("schema serialization is infallible");
    decorate(&mut schema);
    schema["properties"]["services"]["maxProperties"] = json!(128);
    schema["properties"]["commands"]["maxProperties"] = json!(128);
    let defs = &mut schema["$defs"];
    defs["Retention"]["properties"]["max_age_days"]["maximum"] = json!(u32::MAX);
    defs["Compose"]["properties"]["project_prefix"]["maxLength"] =
        json!(MAX_COMPOSE_PROJECT_PREFIX);
    for field in ["lifecycle", "timeout_ms"] {
        defs["Service"]["properties"]
            .as_object_mut()
            .expect("service properties")
            .remove(field);
    }
    defs["NamedCommand"]["properties"]
        .as_object_mut()
        .expect("command properties")
        .remove("requires");
    defs.as_object_mut()
        .expect("definitions")
        .remove("Lifecycle");
    defs["Ready"]["oneOf"] = json!([
        {"required":["http"]}, {"required":["tcp"]},
        {"required":["exec"]}, {"required":["compose"]}
    ]);
    defs["Ready"]["properties"]["timeout_ms"]["maximum"] = json!(MAX_READINESS_TIMEOUT_MS);
    defs["NamedCommand"]["oneOf"] = json!([{"required":["command"]},{"required":["compose"]}]);
    defs["Service"]
        .as_object_mut()
        .expect("service schema")
        .remove("required");
    let ready = defs["Service"]["properties"]["ready"].clone();
    defs["Service"]["properties"]["ready"] = json!({"anyOf":[ready,{"const":false}]});
    defs["Service"]["allOf"] = json!([
        {"if":{"properties":{"kind":{"const":"process"}}},
         "then":{"required":["command"],
                 "not":{"anyOf":[{"required":["files"]},{"required":["profiles"]},{"required":["startup_timeout_ms"]},{"required":["compose_env_file"]},{"required":["compose_external"]}]},
                 "dependentSchemas":{"docker_context":{"required":["ports"],"properties":{"ports":{
                     "not":{"additionalProperties":{"not":{"required":["listener"]}}}
                 }}}}}},
        {"if":{"properties":{"kind":{"const":"compose"}},"required":["kind"]},
         "then":{"required":["files"],"not":{"anyOf":[{"required":["command"]},{"required":["cwd"]},{"required":["sandbox"]},{"required":["process_groups"]},{"required":["env_file"]}]}}},
        {"if":{"properties":{"kind":{"const":"borrowed"}},"required":["kind"]},
         "then":{"required":["ready"],"properties":{"ready":{"required":["exec"],"type":"object"},"ports":{"maxProperties":0}},
                 "not":{"anyOf":[{"required":["command"]},{"required":["files"]},{"required":["profiles"]},{"required":["route"]},{"required":["routes"]},{"required":["docker_context"]},{"required":["process_groups"]},{"required":["ownership"]},{"required":["startup_timeout_ms"]},{"required":["compose_env_file"]},{"required":["compose_external"]}]}}}
    ]);
    if local {
        partial(&mut schema);
        schema["required"] = json!(["version"]);
        schema["properties"]
            .as_object_mut()
            .expect("recipe properties")
            .shift_remove("secret_grants");
        let defs = schema["$defs"].as_object_mut().expect("definitions");
        for name in ["Suggestion", "ProviderSource", "Destination"] {
            defs.shift_remove(name);
        }
    }
    if !local {
        schema["$defs"]["Hooks"]["properties"]
            .as_object_mut()
            .expect("hook properties")
            .remove("allow_commands");
        schema["$defs"]["Checkout"]["if"] =
            json!({"properties":{"location":{"const":"gate"}},"required":["location"]});
        schema["$defs"]["Checkout"]["then"] =
            json!({"properties":{"provider":{"const":"gate"}},"required":["provider"]});
    }
    schema["title"] = json!(if local {
        "Hub local overrides"
    } else {
        "Hub project configuration"
    });
    schema["description"] = json!(
        "Hub project configuration version 2. Declare dependencies as target lists or condition maps. Hub also validates graph, references, bounds and resource relationships. No commands run during validation."
    );
    schema
}

fn decorate(value: &mut Value) {
    if let Some(properties) = value.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, property) in properties {
            match key.as_str() {
                "services" | "commands" => {
                    property["propertyNames"] = json!({"pattern":"^[a-z][a-z0-9-]{0,63}$"});
                }
                "env" => {
                    property["propertyNames"] = json!({"pattern":"^[A-Za-z_][A-Za-z0-9_]{0,127}$"});
                }
                "ports" => {
                    property["propertyNames"] = json!({"pattern":"^(auto|[A-Z][A-Z0-9_]{0,63})$"});
                }
                "depends_on" => {
                    property["propertyNames"] = json!({"pattern":"^[a-z][a-z0-9-]{0,63}$"});
                    *property = json!({"oneOf":[property.clone(), {
                        "type":"array","uniqueItems":true,
                        "items":{"type":"string","pattern":"^[a-z][a-z0-9-]{0,63}$"}
                    }]});
                }
                "command" => {
                    property["minItems"] = json!(1);
                    property["maxItems"] = json!(1024);
                    property["items"]["maxLength"] = json!(32768);
                }
                "files" => {
                    property["minItems"] = json!(1);
                    property["maxItems"] = json!(128);
                }
                "docker_context" => {
                    property["minLength"] = json!(1);
                    property["maxLength"] = json!(128);
                    property["pattern"] = json!("^[A-Za-z0-9_.-]+$");
                }
                "timeout_ms" | "startup_timeout_ms" => {
                    property["minimum"] = json!(1);
                    if property.get("maximum").is_none() {
                        property["maximum"] = json!(MAX_OPERATION_TIMEOUT_MS);
                    }
                }
                _ => {}
            }
        }
    }
    match value {
        Value::Object(map) => {
            for value in map.values_mut() {
                decorate(value);
            }
        }
        Value::Array(values) => {
            for value in values {
                decorate(value);
            }
        }
        _ => {}
    }
}

fn partial(value: &mut Value) {
    if let Some(map) = value.as_object_mut() {
        map.remove("required");
        map.remove("allOf");
        // Alternatives that only require one of several keys constrain a whole
        // document and are dropped; alternatives that define a value's type
        // describe a complete value even in a layer, so they stay intact.
        let presence = map
            .get("oneOf")
            .and_then(Value::as_array)
            .is_some_and(|branches| {
                branches.iter().all(|branch| {
                    branch
                        .as_object()
                        .is_some_and(|branch| branch.keys().all(|key| key == "required"))
                })
            });
        if presence {
            map.remove("oneOf");
        }
        if let Some(env) = map
            .get_mut("properties")
            .and_then(|properties| properties.get_mut("env"))
        {
            env["additionalProperties"] = json!({"type":["string","null"]});
        }
        for (key, value) in map.iter_mut() {
            if key != "oneOf" {
                partial(value);
            }
        }
    } else if let Some(values) = value.as_array_mut() {
        for value in values {
            partial(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{build, cached, document};

    #[test]
    fn each_schema_variant_is_built_once_and_matches_a_fresh_build() {
        for local in [false, true] {
            assert!(std::ptr::eq(cached(local), cached(local)));
            assert_eq!(document(local), build(local));
        }
        assert_ne!(cached(false), cached(true));
    }
}
