//! Argument schemas for program targets: the program branch of the shared
//! `connect`, `act`, `observe`, `status`, `wait` and `disconnect` tools, and
//! the `suite_run` and `snapshot_accept` tools.

use crate::error::{Error, Result};
use serde_json::{Value, json};

const TARGET_PATTERN: &str = "^(command|terminal|mcp):";

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn target() -> Value {
    json!({"type":"string","pattern":TARGET_PATTERN,"description":"Program target from connect, such as terminal:…"})
}

fn strings_map(description: &str) -> Value {
    json!({"type":"object","additionalProperties":{"type":"string"},"description":description})
}

fn timeout() -> Value {
    json!({"type":"integer","minimum":1,"maximum":600_000,"default":30_000})
}

fn limit(maximum: usize) -> Value {
    json!({"type":"integer","minimum":1,"maximum":maximum,"default":super::transcript::READ_DEFAULT,"description":"Most bytes of output to return"})
}

fn action(name: &str, properties: Value, required: &[&str]) -> Value {
    let mut properties = properties;
    properties["action"] = json!({"const":name});
    let mut required = required.to_vec();
    required.insert(0, "action");
    object(properties, &required)
}

fn connect() -> Value {
    object(
        json!({
            "kind":{"enum":["command","terminal","mcp"],"description":"command: pipes, run to completion; terminal: a PTY with an emulated screen; mcp: an MCP client session"},
            "compact":{"type":"boolean","description":"Omit environment, paths and fixture inventory; keep identity, isolation and results"},
            "waitMs":{"type":"integer","minimum":0,"maximum":10000,"description":"Command exit wait. Default 1000 ms. Zero returns immediately."},
            "program":{"type":"string","minLength":1,"description":"A binary declared under cli.binaries, or an absolute path"},
            "args":{"type":"array","items":{"type":"string"},"maxItems":256},
            "url":{"type":"string","format":"uri","description":"Streamable HTTP endpoint of a running MCP server, instead of program"},
            "headers":strings_map("HTTP headers for url, such as Authorization"),
            "root":{"type":"string","minLength":1,"description":"Absolute project directory holding testrun.yml"},
            "config":{"type":"string","minLength":1},
            "project":{"type":"string","minLength":1},
            "fixture":{"type":"string","minLength":1,"description":"A fixture declared under cli.fixtures; its cached tree seeds the run's work directory"},
            "params":strings_map("Fixture parameters"),
            "services":{"type":"array","items":{"type":"string"},"maxItems":8,"description":"Service fixtures to start; their URLs reach the program through environment variables"},
            "env":strings_map("Variables added after the isolated environment"),
            "cwd":{"type":"string","minLength":1,"description":"Working directory relative to the run's work directory"},
            "size":object(json!({"cols":{"type":"integer","minimum":2,"maximum":1000},"rows":{"type":"integer","minimum":2,"maximum":1000}}), &["cols","rows"]),
            "stdin":{"type":"string","description":"command: text written to stdin, which then closes"},
            "build":{"type":"boolean","default":true,"description":"Run a declared binary's build command when its inputs changed"},
            "protocol":{"enum":super::mcp::PROTOCOLS,"description":"mcp: protocol version; by default Testrun negotiates"},
        }),
        &["kind"],
    )
}

fn actions() -> Vec<Value> {
    let text = json!({"type":"string","maxLength":65536});
    vec![
        action("type", json!({"text":text}), &["text"]),
        action("paste", json!({"text":text}), &["text"]),
        action("close_stdin", json!({}), &[]),
        action(
            "press",
            json!({"keys":{"type":"array","minItems":1,"maxItems":64,"items":{"type":"string","minLength":1},"description":"Keys such as Enter, Down, Ctrl-C or F5"}}),
            &["keys"],
        ),
        action(
            "resize",
            json!({"cols":{"type":"integer","minimum":2,"maximum":1000},"rows":{"type":"integer","minimum":2,"maximum":1000}}),
            &["cols", "rows"],
        ),
        action(
            "signal",
            json!({"signal":{"type":"string","minLength":1,"description":"INT, TERM, HUP, …"}}),
            &["signal"],
        ),
        action(
            "click",
            json!({"text":{"type":"string","minLength":1,"description":"Screen text to click"},"nth":{"type":"integer","minimum":1,"default":1}}),
            &["text"],
        ),
        action(
            "mcp_list",
            json!({"what":{"enum":["tools","resources","prompts","templates"]},"timeoutMs":timeout()}),
            &["what"],
        ),
        action(
            "mcp_call",
            json!({"tool":{"type":"string","minLength":1},"arguments":{"type":"object"},"timeoutMs":timeout()}),
            &["tool"],
        ),
        action(
            "mcp_request",
            json!({"method":{"type":"string","minLength":1},"params":{"type":"object"},"timeoutMs":timeout()}),
            &["method"],
        ),
        action(
            "mcp_answer",
            json!({"decision":{"enum":["accept","decline","cancel"]},"content":{"type":"object"}}),
            &["decision"],
        ),
    ]
}

/// The program branch of a shared tool.
pub(crate) fn branch(name: &str) -> Option<Value> {
    let schema = match name {
        "connect" => connect(),
        "act" => object(
            json!({"targetId":target(),"actions":{"type":"array","minItems":1,"maxItems":32,"items":{"oneOf":actions()}}}),
            &["targetId", "actions"],
        ),
        "observe" => object(
            json!({
                "targetId":target(),
                "cursor":{"type":"string","description":"nextCursor of an earlier observation; omit for the newest output"},
                "limit":limit(super::transcript::READ_MAX),
                "screenshot":{"type":"boolean","description":"Also save a PNG and terminal frame. Emulated for terminals, synthetic for pipe commands."},
            }),
            &["targetId"],
        ),
        "status" => object(json!({"targetId":target()}), &["targetId"]),
        "wait" => {
            let mut schema = object(
                json!({
                    "targetId":target(),
                    "text":{"type":"string","minLength":1,"description":"Text on a terminal's screen, or in a command's output"},
                    "regex":{"type":"string","minLength":1},
                    "idleMs":{"type":"integer","minimum":1,"maximum":600_000,"description":"No output for this long"},
                    "exit":{"type":["boolean","integer"],"description":"true for any exit, or the expected code"},
                    "message":{"type":"string","minLength":1,"description":"mcp: a server notification or request method"},
                    "timeoutMs":{"type":"integer","minimum":1,"maximum":600_000,"default":10_000},
                    "cursor":{"type":"string","description":"nextCursor of an earlier observation: the result returns output after it, and command and mcp text or regex waits match only that output; omit for the newest output no earlier connect, observe or wait result returned"},
                    "limit":limit(super::transcript::WAIT_MAX),
                    "compact":{"type":"boolean","description":"Omit a terminal's raw output and styles, or another program's output.entries"},
                }),
                &["targetId"],
            );
            schema["oneOf"] = json!(
                ["text", "regex", "idleMs", "exit", "message"]
                    .iter()
                    .map(|field| json!({"required":[field]}))
                    .collect::<Vec<_>>()
            );
            schema
        }
        "disconnect" => object(
            json!({
                "targetId":target(),
                "saveGoal":{"type":"string","minLength":1,"description":"Write the session as a workflow at this .yml or .yaml path (relative to the project root); never overwrites"},
                "keepRoot":{"type":"boolean","default":false,"description":"Keep the run root for inspection"},
            }),
            &["targetId"],
        ),
        _ => return None,
    };
    Some(schema)
}

/// Validates a program call against its branch.
pub(crate) fn validate(name: &str, args: &Value) -> Result<()> {
    static SCHEMAS: std::sync::LazyLock<crate::schema::PreparedTools> =
        std::sync::LazyLock::new(Default::default);
    if name == "act"
        && let Some(actions) = args["actions"].as_array()
    {
        for (index, action) in actions.iter().enumerate() {
            validate_action(action, &format!("arguments.actions[{index}]"))?;
        }
    }
    SCHEMAS
        .get(name, 1024 * 1024, || {
            branch(name).ok_or_else(|| Error::invalid("Unknown program verb"))
        })?
        .validate(args)
}

/// Validates one `act` action against the variant its `action` names, so an
/// error names the failing field and what it expects. The `oneOf` over every
/// variant can only report that the action matches none of them.
fn validate_action(action: &Value, path: &str) -> Result<()> {
    static ACTIONS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(actions);
    if !action.is_object() {
        return Ok(());
    }
    let variant = ACTIONS
        .iter()
        .find(|variant| variant["properties"]["action"]["const"] == action["action"]);
    let Some(variant) = variant else {
        let names: Vec<&str> = ACTIONS
            .iter()
            .filter_map(|variant| variant["properties"]["action"]["const"].as_str())
            .collect();
        let problem = if action.get("action").is_some() {
            "must be"
        } else {
            "is required; expected"
        };
        return Err(Error::invalid(format!(
            "{path}.action {problem} one of {}",
            names.join(", ")
        )));
    };
    for field in variant["required"].as_array().into_iter().flatten() {
        let Some(field) = field.as_str() else {
            continue;
        };
        if action.get(field).is_none() {
            return Err(Error::invalid(format!(
                "{path}.{field} is required{}",
                expectation(&variant["properties"][field])
            )));
        }
    }
    crate::schema::validate_at(variant, action, path)
}

/// What a field's schema expects, for an error about a missing value.
fn expectation(schema: &Value) -> String {
    if let Some(options) = schema["enum"].as_array() {
        let options: Vec<&str> = options.iter().filter_map(Value::as_str).collect();
        format!("; expected one of {}", options.join(", "))
    } else if let Some(kind) = schema["type"].as_str() {
        format!("; expected {kind}")
    } else {
        String::new()
    }
}

/// Adds the program branch to the shared tools.
pub(crate) fn extend(tools: &mut [Value]) {
    for name in ["connect", "act", "observe", "status", "wait", "disconnect"] {
        let Some(tool) = tools.iter_mut().find(|tool| tool["name"] == name) else {
            continue;
        };
        let program = branch(name).unwrap_or_default();
        // `get_mut`, not indexing: indexing would insert `anyOf: null`.
        if let Some(variants) = tool["inputSchema"]
            .get_mut("anyOf")
            .and_then(Value::as_array_mut)
        {
            variants.push(program);
        } else {
            let existing = tool["inputSchema"].take();
            tool["inputSchema"] = json!({"type":"object","anyOf":[existing,program]});
        }
        let description = tool["description"]
            .as_str()
            .unwrap_or_default()
            .trim_end_matches('.')
            .to_owned();
        let addition = match name {
            "connect" => "; with kind, start a command, terminal or mcp program in an isolated run",
            "act" => {
                "; program targets type, press, paste, resize, signal, click or send MCP calls"
            }
            "observe" => {
                "; program targets return output, terminal screen or MCP state. Set screenshot:true on terminal or command targets for an image"
            }
            "status" => "; program targets report exit, violations and isolation",
            "wait" => {
                "; program targets wait for text, regex, idle, exit or an MCP message and, without cursor, return only output no earlier result returned"
            }
            _ => "; program targets stop, can keep the run root and save the session as a goal",
        };
        tool["description"] = json!(format!("{description}{addition}"));
    }
}

/// The `suite_run` and `snapshot_accept` tools.
pub(crate) fn tools() -> Vec<Value> {
    let location = json!({
        "root":{"type":"string","minLength":1,"description":"Absolute project directory holding testrun.yml"},
        "config":{"type":"string","minLength":1},
        "project":{"type":"string","minLength":1},
        "goals":{"type":"array","items":{"type":"string","minLength":1},"maxItems":256,"description":"Goal files or directories; default: goals.paths in testrun.yml, or goals/"},
    });
    let mut run = location.clone();
    for (field, schema) in [
        (
            "args",
            strings_map(
                "Values for the arguments goals declare, over those in testrun.yml; secrets come only from TESTRUN_SECRET_NAME variables",
            ),
        ),
        (
            "tags",
            json!({"type":"array","items":{"type":"string"},"description":"Run only goals with one of these tags"}),
        ),
        (
            "filter",
            json!({"type":"string","description":"Run only goals whose path contains this text"}),
        ),
        (
            "shard",
            json!({"type":"string","pattern":"^[0-9]+/[0-9]+$","description":"INDEX/TOTAL, 1-based"}),
        ),
        ("jobs", json!({"type":"integer","minimum":1,"maximum":64})),
        ("retries", json!({"type":"integer","minimum":0,"maximum":5})),
        (
            "updateSnapshots",
            json!({"type":"boolean","default":false,"description":"Write pending snapshots in place; refused under CI"}),
        ),
        (
            "reportDir",
            json!({"type":"string","minLength":1,"description":"Write JUnit, CTRF and evidence here"}),
        ),
        (
            "keepFailed",
            json!({"type":"boolean","default":true,"description":"Keep run roots of failed goals"}),
        ),
    ] {
        run[field] = schema;
    }
    // `root` is required because suite::Request::from_args refuses a call
    // without an absolute root; MCP servers have no working directory to infer it from.
    let mut accept = location;
    accept["names"] = json!({"type":"array","items":{"type":"string"},"description":"Snapshot names to accept; default: every pending snapshot"});
    vec![
        json!({
            "name":"suite_run",
            "description":"Run goal files for command, terminal, mcp and browser targets in parallel isolated runs, with retries, sharding and JUnit/CTRF reports",
            "inputSchema":object(run, &["root"]),
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":false,"openWorldHint":true},
        }),
        json!({
            "name":"snapshot_accept",
            "description":"Accept pending snapshots a suite run wrote beside its goals",
            "inputSchema":object(accept, &["root"]),
            "annotations":{"readOnlyHint":false,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false},
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_program_branches() {
        validate(
            "connect",
            &json!({"kind":"terminal","program":"acme","size":{"cols":100,"rows":30}}),
        )
        .unwrap();
        assert!(validate("connect", &json!({"kind":"shell"})).is_err());
        validate("act", &json!({"targetId":"terminal:1","actions":[{"action":"press","keys":["Down","Enter"]}]})).unwrap();
        assert!(
            validate(
                "act",
                &json!({"targetId":"terminal:1","actions":[{"action":"press"}]})
            )
            .is_err()
        );
        validate(
            "wait",
            &json!({"targetId":"mcp:1","message":"notifications/progress"}),
        )
        .unwrap();
        assert!(validate("wait", &json!({"targetId":"mcp:1","text":"a","idleMs":5})).is_err());
        validate(
            "wait",
            &json!({"targetId":"terminal:1","text":"a","limit":1024,"compact":true}),
        )
        .unwrap();
        for limit in [0, super::super::transcript::WAIT_MAX + 1] {
            let args = json!({"targetId":"terminal:1","text":"a","limit":limit});
            assert!(validate("wait", &args).is_err(), "{limit}");
        }
        assert!(validate("observe", &json!({"targetId":"browser:1"})).is_err());
    }

    #[test]
    fn action_errors_name_the_failing_field() {
        let error = |actions: Value| {
            validate("act", &json!({"targetId":"mcp:1","actions":actions}))
                .unwrap_err()
                .to_string()
        };
        let missing = error(json!([{"action":"mcp_list"}]));
        assert!(missing.contains("INVALID_ARGUMENT"), "{missing}");
        assert!(
            missing.contains(
                "arguments.actions[0].what is required; expected one of tools, resources, prompts, templates"
            ),
            "{missing}"
        );
        let wrong = error(
            json!([{"action":"press","keys":["Enter"]},{"action":"mcp_list","what":"widgets"}]),
        );
        assert!(wrong.contains("arguments.actions[1].what"), "{wrong}");
        assert!(wrong.contains("tools"), "{wrong}");
        let keys = error(json!([{"action":"press"}]));
        assert!(
            keys.contains("arguments.actions[0].keys is required; expected array"),
            "{keys}"
        );
        let unknown = error(json!([{"action":"tap"}]));
        assert!(
            unknown.contains("arguments.actions[0].action must be one of type, paste"),
            "{unknown}"
        );
        let unnamed = error(json!([{"text":"a"}]));
        assert!(
            unnamed.contains("arguments.actions[0].action is required; expected one of"),
            "{unnamed}"
        );
        validate(
            "act",
            &json!({"targetId":"mcp:1","actions":[{"action":"mcp_list","what":"tools"}]}),
        )
        .unwrap();
    }

    #[test]
    fn suite_tools_require_the_root_their_handler_requires() {
        for tool in tools() {
            assert_eq!(tool["inputSchema"]["required"], json!(["root"]), "{tool:#}");
        }
    }

    #[test]
    fn extends_shared_tools() {
        let mut tools = vec![
            json!({"name":"connect","description":"Connect.","inputSchema":{"type":"object","anyOf":[{},{}]}}),
            json!({"name":"wait","description":"Wait","inputSchema":{"type":"object","properties":{}}}),
        ];
        extend(&mut tools);
        assert_eq!(
            tools[0]["inputSchema"]["anyOf"].as_array().unwrap().len(),
            3
        );
        assert_eq!(
            tools[1]["inputSchema"]["anyOf"].as_array().unwrap().len(),
            2
        );
        assert!(
            tools[1]["inputSchema"]["anyOf"][0].get("anyOf").is_none(),
            "{:#}",
            tools[1]
        );
        assert!(
            tools[0]["description"]
                .as_str()
                .unwrap()
                .contains("isolated run")
        );
    }
}
