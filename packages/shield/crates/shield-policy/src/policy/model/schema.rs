//! Source shape definitions reused by agent proposal schemas. They use only
//! keywords the MCP argument validator accepts. Known formats are enforced;
//! annotations carry no constraints. Admission adds semantic checks, including
//! expiry timestamps, unique list members, rule
//! identifiers and method names.
use crate::policy::rules::{
    VERIFIED_MAIN_CHECKOUT, VERIFIED_SESSION_TEMP, command_environment, executable_blake3,
    git_fast_import_pipeline,
};
use serde_json::{Value, json};

fn reference(name: &str) -> Value {
    json!({"$ref":format!("#/$defs/{name}")})
}
fn object(properties: Value, required: &[&str]) -> Value {
    let mut value = json!({"type":"object","required":required,"additionalProperties":false});
    value["properties"] = properties;
    value
}
fn string(max: usize) -> Value {
    json!({"type":"string","maxLength":max})
}
fn nonempty(max: usize) -> Value {
    json!({"type":"string","minLength":1,"maxLength":max})
}
fn list(items: Value, min: usize) -> Value {
    let mut value = json!({"type":"array","minItems":min,"maxItems":256});
    value["items"] = items;
    value
}
fn names() -> Value {
    list(nonempty(128), 0)
}
fn one_of(values: Vec<Value>) -> Value {
    let mut value = json!({});
    value["oneOf"] = Value::Array(values);
    value
}
fn count() -> Value {
    json!({"type":"integer","minimum":0,"maximum":256})
}
fn enum_text(values: &[&str]) -> Value {
    one_of(vec![
        json!({"enum":values}),
        object(
            json!({"one_of":{"type":"array","minItems":1,"maxItems":256,"items":{"enum":values}}}),
            &["one_of"],
        ),
    ])
}
fn fields() -> Value {
    json!({"type":"object","minProperties":1,"maxProperties":256,"additionalProperties":{"oneOf":[object(json!({"exact":{}}),&["exact"]),object(json!({"text":reference("text")}),&["text"]),object(json!({"not":object(json!({"exact":{}}),&["exact"])}),&["not"])]}})
}
fn context() -> Value {
    object(
        json!({"cwd":nonempty(4096),"environment":{"oneOf":[{"type":"null"},{"type":"object","additionalProperties":{"type":"string"}}]}}),
        &["cwd", "environment"],
    )
}

fn base() -> Value {
    let mut text = one_of(vec![
        string(4096),
        object(json!({"exact":string(4096)}), &["exact"]),
        object(json!({"prefix":nonempty(4096)}), &["prefix"]),
        object(
            json!({"one_of":{"type":"array","minItems":1,"maxItems":256,"items":string(4096)}}),
            &["one_of"],
        ),
        object(json!({"glob":string(4096)}), &["glob"]),
        object(json!({"regex":string(4096)}), &["regex"]),
        object(json!({"not":reference("text")}), &["not"]),
        object(json!({"ignore_case":reference("text")}), &["ignore_case"]),
    ]);
    text["description"] = json!(
        "Text matcher: a literal string or an exact, prefix, one_of, glob, regex, not or ignore_case object. not matches a present value that its inner matcher does not match. ignore_case compares a literal string, exact, prefix or one_of without regard to ASCII letter case. This is not a filesystem path predicate."
    );
    let mut path_ref = one_of(vec![
        object(
            json!({"root":{"enum":["project","read","write","session_temp"]},"path":nonempty(4096)}),
            &["root"],
        ),
        object(
            json!({"root":{"const":"absolute"},"path":nonempty(4096)}),
            &["root", "path"],
        ),
    ]);
    path_ref["description"] = json!(
        "Path-reference object, never a string. Use {\"root\":\"project\"} for the checkout root; add a relative path for a child. read/write select approved access roots. session_temp selects temporary folders verified as owned by the requesting session. absolute requires path and is not portable in project rule proposals."
    );
    let mut path = one_of(vec![
        object(json!({"exact":reference("path_reference")}), &["exact"]),
        object(json!({"outside":reference("path_reference")}), &["outside"]),
        object(json!({"reaches":reference("path_reference")}), &["reaches"]),
        object(
            json!({"within":reference("path_reference"),"exclude":list(reference("path_reference"),0),"match":reference("text")}),
            &["within"],
        ),
    ]);
    path["description"] = json!(
        "Filesystem predicate. exact matches the reference, within tests containment, outside tests its complement, and reaches also matches a recursive effect that covers the reference. Each value is a path-reference object."
    );
    path["examples"] = json!([
        {"exact":{"root":"project"}},
        {"within":{"root":"project","path":"src"}}
    ]);
    let quantified = one_of(vec![
        object(json!({"all":reference("path")}), &["all"]),
        object(json!({"any":reference("path")}), &["any"]),
    ]);
    let target = one_of(vec![
        object(
            json!({"action":{"enum":["read","write","remove"]},"all":reference("path")}),
            &["action", "all"],
        ),
        object(
            json!({"action":{"enum":["read","write","remove"]},"any":reference("path")}),
            &["action", "any"],
        ),
    ]);
    let environment = one_of(vec![
        object(
            json!({"exact":{"type":"object","maxProperties":256,"additionalProperties":string(4096)}}),
            &["exact"],
        ),
        object(
            json!({"fields":{"type":"object","minProperties":1,"maxProperties":256,"additionalProperties":reference("text")}}),
            &["fields"],
        ),
        object(
            json!({"unset_or_empty":list(nonempty(256), 1)}),
            &["unset_or_empty"],
        ),
    ]);
    json!({"text":text,"path_reference":path_ref,"path":path,"quantified":quantified,"target":target,"environment":environment,"field_map":fields(),"method":one_of(vec![json!({"type":"string"}),object(json!({"one_of":{"type":"array","minItems":1,"maxItems":256,"items":{"type":"string"}}}),&["one_of"])])})
}
fn arguments() -> Value {
    let operand = object(
        json!({"match":reference("text"),"min":count(),"max":count()}),
        &["match"],
    );
    let valued = one_of(vec![
        nonempty(128),
        object(
            json!({"name":nonempty(128),"match":reference("text"),"repeat":{"enum":["all","forbid","last"]}}),
            &["name"],
        ),
    ]);
    let grammar = json!({"flags":names(),"values":list(valued.clone(),0),"optional_values":list(valued,0),"short_clusters":{"type":"boolean","default":true},"long_equals":{"type":"boolean","default":true},"short_attached":{"type":"boolean","default":true},"long_abbreviations":{"type":"boolean","default":false}});
    let mut leading = grammar.clone();
    leading["interleaved"] = json!({"type":"boolean","default":false});
    let leading = object(leading, &["flags", "values"]);
    let mut options = grammar;
    options["kind"] = json!({"const":"options"});
    options["unknown_options"] = json!({"enum":["refuse","skip"],"default":"refuse"});
    options["prefix"] = list(reference("text"), 0);
    options["leading"] = reference("leading");
    options["operands"] = one_of(vec![json!({"type":"boolean"}), operand.clone()]);
    for key in ["require_all", "require_any", "forbid"] {
        options[key] = names();
    }
    options["parse"] = json!({"enum":["intermixed","stop_at_operand"],"default":"intermixed"});
    let rest = one_of(vec![
        object(json!({"kind":{"const":"none"}}), &["kind"]),
        object(json!({"kind":{"const":"any"}}), &["kind"]),
        object(
            json!({"kind":{"const":"each"},"match":reference("text"),"min":count(),"max":count()}),
            &["kind", "match"],
        ),
    ]);
    let mut arguments = one_of(vec![
        object(json!({"kind":{"const":"any"}}), &["kind"]),
        object(
            json!({"kind":{"const":"exact"},"values":list(string(4096),0)}),
            &["kind", "values"],
        ),
        object(
            json!({"kind":{"const":"prefix"},"values":list(reference("text"),1),"leading":reference("leading")}),
            &["kind", "values"],
        ),
        object(
            json!({"kind":{"const":"sequence"},"prefix":list(reference("text"),0),"rest":rest}),
            &["kind", "prefix", "rest"],
        ),
        reference("options_arguments"),
        object(
            json!({"kind":{"const":"risk_tokens"},"prefix":list(reference("text"),0),"any_of":list(reference("text"),1),
                "except_options":{"type":"array","minItems":1,"maxItems":8,"items":{"allOf":[reference("options_arguments"),{"not":{"required":["unknown_options"],"properties":{"unknown_options":{"const":"skip"}}}}]}}}),
            &["kind", "prefix", "any_of"],
        ),
    ]);
    arguments["description"] = json!(
        "Command argument grammar, excluding the executable. options requires kind, prefix, flags, values and operands. For a base-command-only rule use empty flags/values, operands=false and no optional_values. After --, flags are operands. Review forwarded flags before allowing them; any and prefix permit broader command families."
    );
    arguments["examples"] = json!([
        {"kind":"options","prefix":["verify"],"flags":["--verbose"],
            "values":[{"name":"--format","match":{"one_of":["text","json"]}}],"operands":false}
    ]);
    let options = object(options, &["kind", "prefix", "flags", "values", "operands"]);
    json!({"leading":leading,"options_arguments":options,"arguments":arguments})
}

fn argument_paths() -> Value {
    let selection = object(
        json!({"path":reference("path"),"recursive":{"type":"boolean"},"kind":{"const":"file"},"accept":{"enum":[VERIFIED_MAIN_CHECKOUT,VERIFIED_SESSION_TEMP]},
            "relative_to":{"type":"array","minItems":1,"maxItems":256,"uniqueItems":true,"items":nonempty(4096),
                "description":"Options naming the folder the tool resolves this path from, such as --cwd and its short form. Without one of them, the path resolves from the request's folder."}}),
        &["path"],
    );
    let mut paths = object(
        json!({
            "grammar":reference("options_arguments"),
            "options":{"type":"object","maxProperties":256,"additionalProperties":selection},
            "operands":selection,
            "operand_indices":{"type":"array","minItems":1,"maxItems":256,"uniqueItems":true,"items":{"type":"integer","minimum":0,"maximum":255}}
        }),
        &["grammar"],
    );
    paths["anyOf"] = json!([
        {"required":["options"],"properties":{"options":{"minProperties":1}}},
        {"required":["operands"]}
    ]);
    paths["dependentRequired"] = json!({"operand_indices":["operands"]});
    paths
}
fn executable_location() -> Value {
    let mut location = object(
        json!({
            "path":object(
                json!({"within":object(json!({"root":{"enum":["project","read","write"]}}),&["root"]),
                    "exclude":list(reference("path_reference"),0),"match":reference("text")}),
                &["within"],
            ),
            "marker":object(
                json!({"file":nonempty(255),"levels_above":{"type":"integer","minimum":1,"maximum":16}}),
                &["file", "levels_above"],
            ),
            "resolve":{"const":"folder","description":"Check the folder that holds the executable, which may itself link to a program elsewhere, as a virtual environment's Python does. Omit to check the file the links lead to."}
        }),
        &["path"],
    );
    location["description"] = json!(
        "Checks where an executable named by a path is. An Allow rule needs root project or write."
    );
    location
}
fn domains() -> Value {
    let url = object(
        json!({"schemes":{"type":"array","minItems":1,"items":{"enum":["http","https"]}},"hosts":{"type":"array","minItems":1,"maxItems":256,"items":nonempty(4096)},"ports":{"type":"array","minItems":1,"maxItems":256,"items":{"type":"integer","minimum":1,"maximum":65535}},"path":reference("text"),"subdomains":{"type":"boolean"}}),
        &["schemes", "hosts"],
    );
    let common = json!({"cwd":reference("path"),"environment":reference("environment")});
    let argv = json!({"arguments":reference("arguments"),"argument_paths":argument_paths(),"executable_location":executable_location(),"graphql":reference("graphql"),"targets":one_of(vec![reference("target"),list(reference("target"),1)]),"possible_effects":{"type":"array","minItems":1,"maxItems":11,"items":{"enum":["repository-write","worktree-write","data-removal","history-rewrite","network","code-execution","daemon-write","image-build","host-exposure","privileged-runtime","configuration"]}}});
    let shell = json!({"source":reference("text"),"dialect_version":one_of(vec![nonempty(4096),object(json!({"exact":nonempty(4096)}),&["exact"])])});
    let file = json!({"sources":reference("quantified"),"destination":reference("path"),"recursive":{"type":"boolean"},"targets":one_of(vec![reference("target"),list(reference("target"),1)])});
    let web = json!({"query":reference("text"),"url":reference("url"),"method":reference("method"),"request_fields":reference("field_map")});
    let mcp = json!({"arguments":{"type":"object"},"fields":reference("field_map"),"connection":reference("field_map"),"field_paths":{"type":"object","minProperties":1,"maxProperties":256,"additionalProperties":object(json!({"path":reference("path"),"recursive":{"type":"boolean"},"absolute":{"type":"boolean"},"relative_to":{"enum":["cwd","project"]},"each":string(1024),"accept":{"const":VERIFIED_MAIN_CHECKOUT}}),&["path"])}});
    let mut conditions = Vec::new();
    let mut requirements = Vec::new();
    for (domain, predicates, identity, required) in [
        (
            "argv",
            argv,
            json!({"executable":one_of(vec![reference("text"),reference("path_reference")])}),
            vec!["domain", "executable"],
        ),
        (
            "shell",
            shell,
            json!({"dialect":enum_text(&["posix","bash","powershell","cmd","unsupported"])}),
            vec!["domain", "source", "dialect"],
        ),
        (
            "file",
            file,
            json!({"action":enum_text(&["read","write","copy","move","remove"])}),
            vec!["domain", "action"],
        ),
        (
            "web",
            web,
            json!({"action":{"enum":["search","fetch","request"]}}),
            vec!["domain", "action"],
        ),
        (
            "mcp",
            mcp,
            json!({"server":reference("text"),"tool":reference("text")}),
            vec!["domain", "server", "tool"],
        ),
    ] {
        let mut fields = common.clone();
        fields
            .as_object_mut()
            .expect("schema object")
            .extend(predicates.as_object().expect("schema object").clone());
        let mut req = object(fields.clone(), &[]);
        if domain == "argv" {
            req["properties"][command_environment::KEY] = json!({
                "type":"object",
                "minProperties":1,
                "maxProperties":command_environment::MAX_ASSIGNMENTS,
                "propertyNames":{"pattern":"^[A-Za-z_][A-Za-z_0-9]*$","maxLength":command_environment::MAX_NAME_LENGTH},
                "additionalProperties":one_of(vec![
                    object(json!({"exact":string(4096)}), &["exact"]),
                    object(json!({"within":object(json!({"root":{"const":"read"}}), &["root"])}), &["within"]),
                ]),
            });
            req["properties"][executable_blake3::KEY] = json!({
                "type":"string",
                "pattern":"^[0-9a-fA-F]{64}$",
                "description":"Pin a canonical absolute project executable by its 64-character hexadecimal BLAKE3 digest; requires exact arguments and exact project cwd."
            });
            req["properties"]["docker_isolated_bind"] = object(
                json!({"context":nonempty(128),"image":nonempty(4096),"command":list(nonempty(4096),1),"source":reference("path"),"target":nonempty(4096),"environment":list(nonempty(4096),1)}),
                &["context", "image", "command", "source", "target"],
            );
            req["properties"][git_fast_import_pipeline::KEY] = object(
                json!({
                    "producer":{"const":git_fast_import_pipeline::LOCAL_GIT_FAST_EXPORT},
                    "destination":object(
                        json!({
                            "within":reference("path_reference"),
                            "exclude":list(reference("path_reference"),0),
                            "match":reference("text")
                        }),
                        &["within"],
                    ),
                }),
                &["producer", "destination"],
            );
        }
        req["minProperties"] = json!(1);
        requirements.push(req);
        fields
            .as_object_mut()
            .expect("schema object")
            .extend(identity.as_object().expect("schema object").clone());
        fields["domain"] = json!({"const":domain});
        conditions.push(object(fields, &required));
    }
    conditions.push(object(json!({"domain":{"const":"exact_request"},"input":reference("normalized_input"),"context":context(),"executable":{"oneOf":[nonempty(4096),{"type":"null"}]}}),&["domain","input","context","executable"]));
    json!({"url":url,"conditions":one_of(conditions),"requirements":{"anyOf":requirements}})
}
fn agent_outputs() -> Value {
    use crate::policy::rules::agent_outputs::{MAX_PREFIXES, MAX_TOKENS};
    let literal = json!({"type":"string","minLength":1});
    let token = one_of(vec![
        literal.clone(),
        json!({"type":"array","minItems":1,"maxItems":MAX_TOKENS,"items":literal}),
    ]);
    let prefix = json!({"type":"array","minItems":1,"maxItems":MAX_TOKENS,"items":token});
    let codex = object(
        json!({"prefixes":{"type":"array","minItems":1,"maxItems":MAX_PREFIXES,"items":prefix}, "trust_project_node_tests":{"type":"boolean"}, "trust_project_node_scripts":{"type":"boolean"}}),
        &["prefixes"],
    );
    object(json!({"codex":codex}), &["codex"])
}

fn rule() -> Value {
    let message = nonempty(512);
    let alternatives = json!({"type":"array","minItems":1,"maxItems":3,"items":nonempty(256)});
    let mut guidance = object(
        json!({"message":message.clone(),"alternatives":alternatives.clone()}),
        &[],
    );
    guidance["minProperties"] = json!(1);
    let mut rule = object(
        json!({"id":{"type":"string","minLength":1,"maxLength":128},"decision":{"enum":["allow","ask","deny"]},"conditions":{"anyOf":[reference("conditions"),reference("historical_conditions")]},"requirements":reference("requirements"),"on_unmet":object(json!({"decision":{"enum":["ask","deny"]},"message":message,"alternatives":alternatives}),&["decision"]),"reason":string(4096),"guidance":reference("guidance"),"agents":agent_outputs(),"expires_at":{"type":"string"},"historical_matcher":reference("historical_matcher"),"historical_normalized":reference("historical_normalized")}),
        &["id", "decision", "conditions"],
    );
    rule["properties"]["trust_execution"] = json!({"const":true,"description":"On a bounded argv rule, trust the code its command runs. On a web fetch rule that names its hosts, trust code from them that is piped straight into a shell or interpreter. Grants no host access."});
    rule["properties"]["agent_review"] = json!({"const":true,"description":"On an argv Allow rule, have Shield pre-evaluate the command and any referenced script with the configured reviewer agent before allowing execution. Fails closed to Ask if no reviewer is configured or evaluation fails."});
    rule["properties"]["trust_inline_code"] = json!({"const":true,"description":"On a bounded argv rule, trust directly supplied literal inline code passed to the matched command (such as python3 -c or node -e). Grants no host access."});
    rule["if"] = json!({"required":["historical_normalized"]});
    rule["then"] = json!({"properties":{"conditions":reference("historical_conditions")},"not":{"anyOf":[{"required":["historical_matcher"]},{"required":["requirements"]},{"required":["on_unmet"]},{"required":["guidance"]},{"required":["agents"]}]}});
    rule["else"] = json!({"properties":{"conditions":reference("conditions"),"reason":nonempty(4096),"expires_at":{"type":"string","format":"date-time"}}});
    rule["allOf"] = Value::Array(
        [
            command_environment::KEY,
            executable_blake3::KEY,
            git_fast_import_pipeline::KEY,
        ]
        .into_iter()
            .map(|key| {
                json!({
                    "if":{"required":["requirements"],"properties":{"requirements":{"required":[key]}}},
                    "then":{"required":["on_unmet"],"properties":{"conditions":{"properties":{"domain":{"const":"argv"}},"required":["domain"]}}}
                })
            })
            .collect(),
    );
    json!({"guidance":guidance,"rule_custom":rule})
}

fn historical_arguments(prefix_min: usize) -> Value {
    one_of(vec![
        object(json!({"kind":{"const":"any"}}), &["kind"]),
        object(
            json!({"kind":{"const":"exact"},"values":list(string(4096),0)}),
            &["kind", "values"],
        ),
        object(
            json!({"kind":{"const":"prefix"},"values":list(string(4096),prefix_min)}),
            &["kind", "values"],
        ),
    ])
}

fn historical_effects() -> Value {
    json!({"type":"array","minItems":1,"maxItems":11,"items":{"enum":["repository-write","worktree-write","data-removal","history-rewrite","network","code-execution","daemon-write","image-build","host-exposure","privileged-runtime","configuration"]}})
}

fn historical() -> Value {
    let matcher = object(
        json!({"executable":nonempty(4096),"arguments":historical_arguments(1),"cwd":nonempty(4096),"project":nonempty(4096),"possible_effects":historical_effects()}),
        &["executable", "arguments"],
    );
    let authority = object(
        json!({"matcher":matcher,"scope":{"const":"project"},"mandatory":{"const":false}}),
        &["matcher", "scope", "mandatory"],
    );
    let nullable = |value| one_of(vec![json!({"type":"null"}), value]);
    let normalized = object(
        json!({"schema_version":{"const":1},"id":nonempty(128),"decision":{"enum":["allow","ask","deny"]},"conditions":reference("historical_conditions"),"reason":nullable(string(4096)),"expires_at":nullable(string(20))}),
        &[
            "schema_version",
            "id",
            "decision",
            "conditions",
            "reason",
            "expires_at",
        ],
    );
    json!({"historical_matcher":authority,"historical_normalized":normalized,"historical_conditions":historical_conditions(),"historical_input":historical_input(),"policy_capabilities":{"type":"array","maxItems":crate::policy::CAPABILITIES.len(),"uniqueItems":true,"items":{"enum":crate::policy::CAPABILITIES}}})
}

fn historical_normalized_arguments() -> Value {
    let values = json!({"type":"array","maxItems":50_000,"items":string(1_048_576)});
    one_of(vec![
        object(json!({"kind":{"const":"any"},"values":{}}), &["kind"]),
        object(
            json!({"kind":{"const":"exact"},"values":values.clone()}),
            &["kind", "values"],
        ),
        object(
            json!({"kind":{"const":"prefix"},"values":values}),
            &["kind", "values"],
        ),
    ])
}

fn historical_input() -> Value {
    let nullable = |value| one_of(vec![json!({"type":"null"}), value]);
    let strings = json!({"type":"array","maxItems":256,"items":string(1_048_576)});
    let mut inputs = Vec::new();
    for (kind, fields, mut required) in [
        (
            "argv",
            json!({"executable":nonempty(4096),"arguments":list(string(4096),0)}),
            vec!["executable", "arguments"],
        ),
        (
            "shell",
            json!({"source":string(65536),"dialect":{"enum":["bash","posix","powershell","cmd","unsupported"]},"dialect_version":nullable(string(1_048_576))}),
            vec!["source", "dialect"],
        ),
        (
            "file",
            json!({"action":{"enum":["read","write","copy","move","remove"]},"sources":strings,"destination":nullable(string(1_048_576)),"recursive":{"type":"boolean"}}),
            vec!["action", "sources", "recursive"],
        ),
        (
            "web",
            json!({"action":{"enum":["search","fetch","request"]},"query":nullable(string(1_048_576)),"url":nullable(string(1_048_576)),"method":nullable(string(1_048_576)),"conditions":{"type":"object"}}),
            vec!["action", "conditions"],
        ),
        (
            "mcp",
            json!({"server":nonempty(1_048_576),"tool":nonempty(1_048_576),"arguments":{"type":"object"}}),
            vec!["server", "tool", "arguments"],
        ),
        (
            "unknown",
            json!({"host_tool":nonempty(1_048_576)}),
            vec!["host_tool"],
        ),
    ] {
        let mut fields = fields;
        fields["kind"] = json!({"const":kind});
        fields["original_input"] = json!({"type":"object"});
        required.extend(["kind", "original_input"]);
        inputs.push(object(fields, &required));
    }
    one_of(inputs)
}

fn historical_conditions() -> Value {
    let nullable = |value| one_of(vec![json!({"type":"null"}), value]);
    let path = object(
        json!({"kind":{"enum":["exact","within"]},"path":nonempty(4096)}),
        &["kind", "path"],
    );
    let common = json!({"cwd":nullable(path.clone()),"environment":nullable(json!({"type":"object","additionalProperties":{"type":"string"}}))});
    let mut conditions = Vec::new();
    for (domain, predicates, required) in [
        (
            "argv",
            json!({"executable":nonempty(1_048_576),"arguments":historical_normalized_arguments(),"possible_effects":historical_effects()}),
            vec!["domain", "executable", "arguments"],
        ),
        (
            "shell",
            json!({"source":string(1_048_576),"dialect":{"enum":["bash","posix","powershell","cmd"]},"dialect_version":nullable(string(1_048_576))}),
            vec!["domain", "source", "dialect"],
        ),
        (
            "file",
            json!({"action":{"enum":["read","write","copy","move","remove"]},"sources":nullable(list(path.clone(),0)),"destination":nullable(path),"recursive":{"type":"boolean"}}),
            vec!["domain", "action"],
        ),
        (
            "web",
            json!({"action":{"enum":["fetch","search","request"]},"url":nullable(string(1_048_576)),"query":nullable(string(1_048_576)),"method":nullable(string(1_048_576)),"conditions":{"type":"object"}}),
            vec!["domain", "action"],
        ),
        (
            "mcp",
            json!({"server":string(1_048_576),"tool":string(1_048_576),"arguments":{"type":"object"}}),
            vec!["domain", "server", "tool"],
        ),
    ] {
        let mut properties = common.clone();
        properties
            .as_object_mut()
            .expect("schema object")
            .extend(predicates.as_object().expect("schema object").clone());
        properties["domain"] = json!({"const":domain});
        conditions.push(object(properties, &required));
    }
    let context = object(
        json!({"cwd":nonempty(4096),"environment":nullable(json!({"type":"object","additionalProperties":{"type":"string"}}))}),
        &["cwd"],
    );
    conditions.push(object(json!({"domain":{"const":"exact_request"},"input":reference("historical_input"),"context":context,"executable":nullable(nonempty(4096))}), &["domain","input","context","executable"]));
    one_of(conditions)
}
///
/// # Panics
/// Panics if the built-in schema cannot be serialized.
#[must_use]
pub fn definitions() -> Value {
    let mut value = base();
    for section in [arguments(), domains(), historical(), rule()] {
        if let Value::Object(fields) = section {
            value.as_object_mut().expect("schema object").extend(fields);
        }
    }
    value.as_object_mut().expect("schema object").extend(
        crate::graphql::schema()
            .as_object()
            .expect("schema object")
            .clone(),
    );
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule_schema() -> Value {
        let mut schema = json!({"$defs":definitions(),"$ref":"#/$defs/rule_custom"});
        schema["$defs"]["normalized_input"] = json!({"type":"object"});
        schema
    }

    #[test]
    fn pack_prefix_v2_capability_keeps_the_rule_schema_limit_at_sixteen() {
        let schema = object(
            json!({"capabilities":definitions()["policy_capabilities"]}),
            &["capabilities"],
        );
        canonic_mcp_kit::schema::validate(
            &schema,
            &json!({"capabilities":["codex-executable-prefixes-v2"]}),
        )
        .unwrap();
        let mut row = json!({"id":"launch","decision":"allow",
            "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}});
        for (count, accepted) in [(16, true), (17, false)] {
            row["agents"] = json!({"codex":{"prefixes":vec![vec!["acme"];count]}});
            assert_eq!(
                canonic_mcp_kit::schema::validate(&rule_schema(), &row).is_ok(),
                accepted
            );
        }
    }

    #[test]
    fn codex_rule_executable_prefix_schema_and_saved_capabilities_agree() {
        use crate::policy::{CustomRules, normalize_retained_custom, rules::document};

        let schema = rule_schema();
        let mut row = json!({"id":"launch","decision":"allow",
            "conditions":{"domain":"argv","executable":{"one_of":["acme","~/bin/acme"]},
                "arguments":{"kind":"any"}}});
        for (prefixes, accepted) in [
            (json!([["acme"]]), true),
            (json!([[["acme", "~/bin/acme"]]]), true),
            (json!([]), false),
            (json!([[]]), false),
            (json!([[[]]]), false),
            (json!([[""]]), false),
        ] {
            row["agents"] = json!({"codex":{"prefixes":prefixes}});
            assert_eq!(
                canonic_mcp_kit::schema::validate(&schema, &row).is_ok(),
                accepted
            );
            let result = document(std::slice::from_ref(&row));
            assert_eq!(result.is_ok(), accepted, "{result:?}");
            if !accepted {
                continue;
            }
            let mut saved = result.unwrap();
            let source = saved.to_string();
            assert_eq!(normalize_retained_custom(&source).unwrap(), saved);
            CustomRules::from_yaml(&source).unwrap();
            let mut capabilities = definitions()["policy_capabilities"].take();
            canonic_mcp_kit::schema::validate(&capabilities, &saved["capabilities"]).unwrap();
            // A reader advertising only the prior set must reject the new document.
            let feature = "codex-rule-executable-prefixes-v1";
            capabilities["items"]["enum"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v != feature);
            assert!(
                canonic_mcp_kit::schema::validate(&capabilities, &saved["capabilities"]).is_err()
            );
            saved["capabilities"]
                .as_array_mut()
                .unwrap()
                .retain(|v| v != feature);
            assert!(CustomRules::from_yaml(&saved.to_string()).is_err());
            assert!(normalize_retained_custom(&saved.to_string()).is_err());
        }
    }

    #[test]
    fn reviewed_historical_rows_pass_closed_proposal_schemas() {
        for row in [
            json!({"id":"read","scope":"project","decision":"allow","reason":"Acme read",
                "matcher":{"executable":"acme","arguments":{"kind":"exact","values":["read"]},"project":crate::test_support::absolute("/project")}}),
            json!({"schema_version":1,"id":"Acme read rule","decision":"allow","reason":null,"expires_at":null,
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":[]},"cwd":null}}),
        ] {
            let source = json!({"schema_version":1,"rules":[row]}).to_string();
            let normalized = crate::policy::normalize_retained_custom(&source).unwrap();
            let row = &normalized["rules"][0];
            canonic_mcp_kit::schema::validate(&rule_schema(), row).unwrap();
            let mut unknown = row.clone();
            unknown["rank"] = json!(255);
            assert!(canonic_mcp_kit::schema::validate(&rule_schema(), &unknown).is_err());
            let mut nested = row.clone();
            let field = if row.get("historical_matcher").is_some() {
                "historical_matcher"
            } else {
                "historical_normalized"
            };
            nested[field]["tier"] = json!(0);
            assert!(canonic_mcp_kit::schema::validate(&rule_schema(), &nested).is_err());
        }
    }

    #[test]
    fn historical_shell_versions_keep_empty_and_long_retained_values() {
        for version in [String::new(), "v".repeat(65), "v".repeat(4096)] {
            let original = json!({"schema_version":1,"rules":[{
                "schema_version":1,"id":"old-shell","decision":"deny","reason":null,"expires_at":null,
                "conditions":{"domain":"exact_request","input":{
                    "kind":"shell","source":"git status","dialect":"powershell","dialect_version":version,"original_input":{}
                },"context":{"cwd":crate::test_support::absolute("/project"),"environment":{}},
                "executable":crate::test_support::absolute("/bin/powershell")}
            }]}).to_string();
            let normalized = crate::policy::normalize_retained_custom(&original).unwrap();
            canonic_mcp_kit::schema::validate(&rule_schema(), &normalized["rules"][0]).unwrap();
            crate::policy::CustomRules::from_yaml(&normalized.to_string()).unwrap();
        }
    }

    #[test]
    fn historical_conditions_require_their_explicit_annotation() {
        let row = json!({"id":"read","decision":"allow","conditions":{"domain":"argv","executable":"acme",
            "arguments":{"kind":"exact","values":["read"]},"cwd":null}});
        assert!(canonic_mcp_kit::schema::validate(&rule_schema(), &row).is_err());
        let mut source = row;
        source["historical_matcher"] = json!({"matcher":{"executable":"acme","arguments":{"kind":"exact","values":["read"]}},"scope":"organization","mandatory":false});
        assert!(canonic_mcp_kit::schema::validate(&rule_schema(), &source).is_err());
    }

    #[test]
    fn historical_normalized_reasons_keep_the_original_four_kib_limit() {
        // The historical normalized rule validator bounds reason bytes at 4096.
        for (length, accepted) in [(4096, true), (4097, false)] {
            let original = json!({"schema_version":1,"rules":[{
                "schema_version":1,"id":"read","decision":"allow",
                "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}},
                "reason":"x".repeat(length),"expires_at":null
            }]})
            .to_string();
            let normalized = crate::policy::normalize_retained_custom(&original);
            assert_eq!(normalized.is_ok(), accepted);
            let mut modern = json!({"id":"read","decision":"allow","conditions":{
                "domain":"argv","executable":"acme","arguments":{"kind":"any"}},
                "reason":"x".repeat(length)});
            assert_eq!(
                canonic_mcp_kit::schema::validate(&rule_schema(), &modern).is_ok(),
                accepted
            );
            if let Ok(normalized) = normalized {
                canonic_mcp_kit::schema::validate(&rule_schema(), &normalized["rules"][0]).unwrap();
                modern = normalized["rules"][0].clone();
                modern["reason"] = json!("x".repeat(4097));
                modern["historical_normalized"]["reason"] = modern["reason"].clone();
                assert!(canonic_mcp_kit::schema::validate(&rule_schema(), &modern).is_err());
            }
        }
    }
}
