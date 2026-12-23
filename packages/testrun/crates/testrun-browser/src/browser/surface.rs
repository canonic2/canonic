//! Public browser tool definitions and strict envelopes above lifecycle models.
use serde::Deserialize;
use serde_json::{Value, json};

const PUBLIC_TOOLS: [&str; 7] = [
    "browser_list",
    "browser_doctor",
    "browser_connect",
    "browser_status",
    "browser_send",
    "browser_cancel",
    "browser_disconnect",
];

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EngineInput {
    pub engine: super::contract::Engine,
    #[serde(default)]
    pub include_details: bool,
}

pub fn handles(name: &str) -> bool {
    matches!(
        name,
        "browser_list"
            | "browser_doctor"
            | "browser_connect"
            | "browser_status"
            | "browser_send"
            | "browser_cancel"
            | "browser_disconnect"
            | "browser_control_status"
            | "browser_control_acquire"
            | "browser_control_release"
    )
}
/// Owner-only routes behind shared tools, not additional MCP tools.
pub fn definition(name: &str) -> Option<Value> {
    if let Some(public) = name.strip_prefix("browser_control_") {
        let tool = crate::catalog::tool_named(&format!("control_{public}"))?;
        let schema = tool["inputSchema"]["anyOf"][1].clone();
        return Some(json!({"name":name,"inputSchema":schema}));
    }
    build(name)
}
/// Validates `args` for browser tool `name`, whose schema is prepared once
/// per process: every browser call takes this path.
pub fn validate(name: &str, args: &Value) -> crate::error::Result<()> {
    super::transfer::fixture_path_guidance(name, args)?;
    static SCHEMAS: std::sync::LazyLock<crate::schema::PreparedTools> =
        std::sync::LazyLock::new(Default::default);
    SCHEMAS
        .get(name, super::transfer::argument_byte_limit(name), || {
            let mut tool = definition(name)
                .ok_or_else(|| crate::error::Error::invalid("Unknown browser tool"))?;
            Ok(tool["inputSchema"].take())
        })?
        .validate(args)
}
pub fn tools() -> Vec<Value> {
    static TOOLS: std::sync::LazyLock<Vec<Value>> = std::sync::LazyLock::new(|| {
        PUBLIC_TOOLS
            .into_iter()
            .map(|name| build(name).expect("public browser tool"))
            .collect()
    });
    TOOLS.clone()
}

fn build(name: &str) -> Option<Value> {
    static CONTRACT: std::sync::LazyLock<Value> =
        std::sync::LazyLock::new(super::contract::schemas);
    let target = || json!({"type":"string","minLength":1,"description":"Browser to use, as browser_connect returned it; may be omitted while one browser is connected or a reference or operation names it"});
    let (description, input, read) = match name {
        "browser_list" => (
            "List browser readiness and missing dependencies. Use includeDetails for the complete engine capabilities.",
            object(
                json!({"includeDetails":{"type":"boolean","default":false}}),
                &[],
            ),
            true,
        ),
        "browser_doctor" => {
            let mut input = object(
                json!({"engine":{"enum":["chrome","firefox","webkit"]},"engines":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":{"enum":["chrome","firefox","webkit"]}},"includeDetails":{"type":"boolean","default":false}}),
                &[],
            );
            input["if"] = json!({"required":["engine"]});
            input["then"] = json!({"not":{"required":["engines"]}});
            input["else"] = json!({"required":["engines"]});
            (
                "Check one or more browsers' host readiness and private dependencies. Use includeDetails for complete capabilities.",
                input,
                true,
            )
        }
        "browser_connect" => (
            "Launch a browser with an isolated or selected profile, or attach to an explicit running browser endpoint",
            CONTRACT["launch"].clone(),
            false,
        ),
        "browser_status" => (
            "Get compact browser status. Use activeOnly to omit lost, closing and failed preparations from the connection list. Use operationId for one full result, history with targetId to page retained operations, or includeDetails for resources.",
            object(
                json!({"targetId":target(),"operationId":{"type":"string","format":"uuid"},"waitMs":{"type":"integer","minimum":0,"maximum":30000,"default":0,"description":"Wait up to this long for the selected operation, or for preparation and then the oldest pending operation. With nothing pending, status returns at once with waitSkipped; send page_wait to wait for a page change."},"includeDetails":{"type":"boolean","default":false},"history":{"type":"boolean","default":false},"activeOnly":{"type":"boolean","default":false,"description":"Filter a connection list to browsers still preparing, starting or usable."}}),
                &[],
            ),
            true,
        ),
        "browser_send" => {
            let mut request = CONTRACT["request"].clone();
            let definitions = request.as_object_mut().unwrap().remove("$defs");
            let mut input = object(
                json!({"targetId":target(),"request":request,"operationId":{"type":"string","format":"uuid"},"timeoutMs":{"type":"integer","minimum":1,"maximum":900000,"default":30000}}),
                &["request"],
            );
            input["$defs"] = definitions.unwrap_or(Value::Null);
            (
                "Submit browser lifecycle, page control, environment settings, evaluation, diagnostics, previews, recordings, screenshots or registered transfers; return an operation ID",
                input,
                false,
            )
        }
        "browser_cancel" => {
            let mut input = object(
                json!({"targetId":target(),"operationId":{"type":"string","format":"uuid"},"operationIds":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":{"type":"string","format":"uuid"}}}),
                &[],
            );
            input["if"] = json!({"required":["operationId"]});
            input["then"] = json!({"not":{"required":["operationIds"]}});
            input["else"] = json!({"required":["operationIds"]});
            (
                "Request cancellation of one or more browser operations without replaying or undoing dispatched work",
                input,
                false,
            )
        }
        "browser_disconnect" => {
            let mut input = object(
                json!({"targetId":target(),"targetIds":{"type":"array","minItems":1,"maxItems":64,"uniqueItems":true,"items":{"type":"string","minLength":1}}}),
                &[],
            );
            input["if"] = json!({"required":["targetId"]});
            input["then"] = json!({"not":{"required":["targetIds"]}});
            (
                "Close one or more browsers for every client, keeping the other browsers and devices",
                input,
                false,
            )
        }
        _ => return None,
    };
    let mut tool = json!({"name":name,"description":description,"inputSchema":input,"annotations":{"readOnlyHint":read,"destructiveHint":!read,"idempotentHint":read,"openWorldHint":true}});
    if matches!(name, "browser_list" | "browser_status") {
        crate::pagination::declare(&mut tool, canonic_mcp_kit::page::Limits::STANDARD);
    }
    Some(tool)
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

#[cfg(test)]
#[test]
fn browser_control_envelopes_validate_status_and_cancel() {
    let operation = "00000000-0000-4000-8000-000000000001";
    assert!(
        validate(
            "browser_status",
            &json!({"operationId": operation, "waitMs": 30000})
        )
        .is_ok()
    );
    assert!(validate("browser_status", &json!({"waitMs": 30001})).is_err());
    assert!(validate("browser_cancel", &json!({"operationId": operation})).is_ok());
    assert!(validate("browser_cancel", &json!({"operationId": "not a UUID"})).is_err());
    assert!(
        validate(
            "browser_cancel",
            &json!({"operationId": operation, "waitMs": 0})
        )
        .is_err()
    );
}

#[cfg(test)]
#[test]
fn fixture_path_points_to_cli_without_admitting_a_host_read() {
    let registration = json!({"operation":"fixture_register","fixture":{"path":"private.txt"}});
    let errors = [
        validate("browser_send", &json!({"request":registration})).unwrap_err(),
        validate(
            "browser_send",
            &json!({"request":{"operation":"batch","requests":[registration]}}),
        )
        .unwrap_err(),
        super::api::translate(
            "act",
            json!({"actions":[{"action":"fixture_register","fixture":registration["fixture"]}]}),
        )
        .unwrap_err(),
    ];
    for error in errors {
        assert!(
            error
                .message
                .contains("testrun browser fixture-register PATH")
        );
        assert!(!error.message.contains("private.txt"));
    }
}
