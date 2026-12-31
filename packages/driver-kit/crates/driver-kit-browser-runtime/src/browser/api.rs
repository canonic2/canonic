//! Shared public verbs translated once into the retained browser runtime.
use crate::error::{Error, Result};
use serde_json::{Value, json};
mod certificate_paths;
mod tags;

pub fn launch_options_error(code: &'static str) -> Error {
    let message = match code {
        "MEDIA_FIXTURES_UNSUPPORTED" => "mediaFixtures require engine chrome",
        "MEDIA_FIXTURE_PATH_INVALID" => "Media fixtures require a bounded host file path",
        "BACKEND_UNAVAILABLE" => "Unsupported browser engine",
        "BROWSER_CHANNEL_UNSUPPORTED" => "Installed Chrome and Edge channels require engine chrome",
        "PROFILE_SELECTION_INVALID" => {
            "Use a retained profile name or absolute borrowed directory path"
        }
        "DISPOSABLE_PROFILE_UNSUPPORTED" => {
            "The disposable regular profile requires the Testrun-managed Chrome for Testing build"
        }
        "PROFILE_MEDIA_FIXTURES_UNSUPPORTED" => "Media fixtures require an isolated launch",
        "PROFILE_INITIAL_STORAGE_UNSUPPORTED" => {
            "Use an explicit storage_apply after connecting to the regular profile context"
        }
        "PROFILE_CONTEXT_NETWORK_UNSUPPORTED" => {
            "A Chrome profile supports launch proxy defaults; context proxy and client certificates require an isolated context"
        }
        "ATTACHMENT_LAUNCH_OPTIONS_UNSUPPORTED" => {
            "Attachment selects a running browser; use only attachment and new-context options"
        }
        "ATTACHMENT_ADOPTED_CONTEXT_OPTIONS_UNSUPPORTED" => {
            "Creation options require an isolated context created by this connection"
        }
        "ATTACHMENT_CONTEXT_HOST_RESOURCES_UNSUPPORTED" => {
            "Attached contexts cannot use a host download directory or Chrome's host client-certificate tunnel"
        }
        "ATTACHMENT_ENDPOINT_INVALID" => {
            "Use a loopback ws or an authenticated wss endpoint without credentials, queries or fragments"
        }
        "ATTACHMENT_ADOPTION_UNSUPPORTED" => {
            "Only Chrome CDP can adopt an existing isolated context"
        }
        _ => "Unsupported browser launch options",
    };
    Error::new(code, message)
}

/// Pinned `recordHar.path` is written relative to the caller. The archive
/// export refuses `..`, so relative paths resolve lexically like trace exports.
fn bind_record_har(
    options: Option<&mut Value>,
    base: &mut Option<std::path::PathBuf>,
    cwd: &mut impl FnMut() -> std::io::Result<std::path::PathBuf>,
) -> Result<()> {
    let Some(field) = options
        .and_then(|options| options.get_mut("recordHar"))
        .and_then(|record| record.get_mut("path"))
    else {
        return Ok(());
    };
    let Some(path) = field.as_str() else {
        return Ok(());
    };
    if std::path::Path::new(path).is_absolute() {
        return Ok(());
    }
    let directory = match base {
        Some(directory) => directory,
        None => base.insert(cwd().map_err(|_| {
            Error::new("HOST_IO", "Cannot bind the relative recordHar path")
                .details(json!({"admitted":false,"dispatched":false}))
        })?),
    };
    let absolute =
        crate::browser::tracing::export::client_absolute(path, directory).map_err(|_| {
            Error::new(
                "HAR_EXPORT_PATH_INVALID",
                "recordHar path requires a bounded host file path",
            )
            .details(json!({"admitted":false,"dispatched":false}))
        })?;
    *field = json!(absolute);
    Ok(())
}
/// Bind selected host paths before crossing into the detached manager.
/// Application values and unrelated calls never require a working-directory read.
pub fn prepare_host_paths(name: &str, args: &mut Value) -> Result<()> {
    prepare_host_paths_with(name, args, std::env::current_dir)
}
fn prepare_host_paths_with(
    name: &str,
    args: &mut Value,
    mut cwd: impl FnMut() -> std::io::Result<std::path::PathBuf>,
) -> Result<()> {
    let mut base = None;
    if name == "browser_connect" {
        if let Some(profile) = args.get_mut("profile") {
            bind_file_path(
                profile.get_mut("path"),
                &mut base,
                &mut cwd,
                HostFile::Profile,
            )?;
        }
        if let Some(attachment) = args.get_mut("attachment") {
            for key in ["credentialPath", "caPath"] {
                bind_file_path(
                    attachment.get_mut(key),
                    &mut base,
                    &mut cwd,
                    HostFile::Attachment,
                )?;
            }
        }
        if let Some(fixtures) = args.get_mut("mediaFixtures") {
            for key in ["microphonePath", "cameraPath"] {
                bind_file_path(fixtures.get_mut(key), &mut base, &mut cwd, HostFile::Media)?;
            }
        }
        bind_record_har(args.get_mut("context"), &mut base, &mut cwd)?;
        bind_file_path(
            args.get_mut("context")
                .and_then(|options| options.get_mut("storageState")),
            &mut base,
            &mut cwd,
            HostFile::StorageState,
        )?;
        return certificate_paths::bind(args.get_mut("context"), &mut base, &mut cwd);
    }
    if name != "browser_send" {
        return Ok(());
    }
    let Some(request) = args.get_mut("request") else {
        return Ok(());
    };
    if request["operation"] == "batch" {
        if let Some(requests) = request.get_mut("requests").and_then(Value::as_array_mut) {
            // Invalid batches retain their normal schema refusal without host reads.
            if requests.len() > 8 {
                return Ok(());
            }
            for request in requests {
                prepare_request_paths(request, &mut base, &mut cwd)?;
            }
        }
        Ok(())
    } else {
        prepare_request_paths(request, &mut base, &mut cwd)
    }
}

#[derive(Clone, Copy)]
enum HostFile {
    Media,
    StorageState,
    RouteFulfill,
    Certificate,
    Attachment,
    Profile,
    CaptureOutput,
}

/// Bind a host filename without collapsing parent components across symlinks.
fn bind_file_path(
    field: Option<&mut Value>,
    base: &mut Option<std::path::PathBuf>,
    cwd: &mut impl FnMut() -> std::io::Result<std::path::PathBuf>,
    kind: HostFile,
) -> Result<()> {
    let Some(field) = field else {
        return Ok(());
    };
    let Some(path) = field.as_str() else {
        return Ok(());
    };
    let (code, invalid, cwd_failure) = match kind {
        HostFile::Media => (
            "MEDIA_FIXTURE_PATH_INVALID",
            "Media fixtures require a bounded host file path",
            "Cannot bind the relative media fixture path",
        ),
        HostFile::StorageState => (
            "HTTP_STORAGE_STATE_PATH_INVALID",
            "storageState path requires a bounded host file path",
            "Cannot bind the relative storageState path",
        ),
        HostFile::RouteFulfill => (
            "ROUTE_FILE_PATH_INVALID",
            "route_fulfill path requires a bounded host file path",
            "Cannot bind the relative route_fulfill path",
        ),
        HostFile::Certificate => (
            "HTTP_CLIENT_CERTIFICATE_PATH_INVALID",
            "Certificate files require a bounded host path",
            "Cannot bind the selected certificate file",
        ),
        HostFile::Attachment => (
            "ATTACHMENT_FILE_PATH_INVALID",
            "Attachment files require a bounded host path",
            "Cannot bind the selected attachment file",
        ),
        HostFile::Profile => (
            "PROFILE_SELECTION_INVALID",
            "The borrowed profile requires a bounded host path",
            "Cannot bind the selected borrowed profile",
        ),
        HostFile::CaptureOutput => (
            "CAPTURE_OUTPUT_PATH_INVALID",
            "Screenshot output requires a bounded local file path",
            "Cannot bind the relative screenshot output path",
        ),
    };
    let error = |code, message| {
        Error::new(code, message).details(json!({"admitted":false,"dispatched":false}))
    };
    if path.is_empty()
        || path.len() > 4096
        || path.contains('\0')
        || matches!(kind, HostFile::CaptureOutput)
            && (path.contains("://") || path.chars().any(char::is_control))
    {
        return Err(error(code, invalid));
    }
    if std::path::Path::new(path).is_absolute() {
        return Ok(());
    }
    let directory = match base {
        Some(directory) => directory,
        None => base.insert(cwd().map_err(|_| error("HOST_IO", cwd_failure))?),
    };
    let absolute = directory.join(path);
    *field = json!(
        absolute
            .to_str()
            .filter(|absolute| absolute.len() <= 4096)
            .ok_or_else(|| error(code, invalid))?
    );
    Ok(())
}

fn prepare_request_paths(
    request: &mut Value,
    base: &mut Option<std::path::PathBuf>,
    cwd: &mut impl FnMut() -> std::io::Result<std::path::PathBuf>,
) -> Result<()> {
    if request["operation"] == "page_screenshot" {
        return bind_file_path(
            request
                .get_mut("capture")
                .and_then(|options| options.get_mut("outputPath")),
            base,
            cwd,
            HostFile::CaptureOutput,
        );
    }
    if matches!(
        request["operation"].as_str(),
        Some("http_context_create" | "context_create")
    ) {
        certificate_paths::bind(request.get_mut("options"), base, cwd)?;
    }
    if request["operation"] == "context_create" {
        bind_record_har(request.get_mut("options"), base, cwd)?;
        bind_file_path(
            request
                .get_mut("options")
                .and_then(|options| options.get_mut("storageState")),
            base,
            cwd,
            HostFile::StorageState,
        )?;
    }
    if matches!(
        request["operation"].as_str(),
        Some("page_add_script_tag" | "page_add_style_tag")
    ) {
        return tags::rewrite(request, base, cwd);
    }
    if matches!(
        request["operation"].as_str(),
        Some("http_context_create" | "http_context_storage_state" | "storage_export")
    ) {
        let name = if request["operation"] == "http_context_create" {
            "storageState"
        } else {
            "path"
        };
        let field = request
            .get_mut("options")
            .and_then(|options| options.get_mut(name));
        return bind_file_path(field, base, cwd, HostFile::StorageState);
    }
    let field = match request["operation"].as_str() {
        Some("trace_start") => request
            .get_mut("options")
            .and_then(|options| options.get_mut("filePath")),
        Some("trace_stop") => request.get_mut("filePath"),
        Some("callback_resolve") => {
            let field = request
                .get_mut("response")
                .filter(|response| response["kind"] == "route_fulfill")
                .and_then(|response| response.get_mut("path"));
            return bind_file_path(field, base, cwd, HostFile::RouteFulfill);
        }
        _ => None,
    };
    let Some(field) = field else {
        return Ok(());
    };
    let Some(path) = field.as_str() else {
        return Ok(());
    };
    if std::path::Path::new(path).is_absolute() {
        return Ok(());
    }
    let directory = match base {
        Some(directory) => directory,
        None => base.insert(cwd().map_err(|_| {
            Error::new("HOST_IO", "Cannot bind the relative trace export path")
                .details(json!({"admitted":false,"dispatched":false}))
        })?),
    };
    let absolute =
        crate::browser::tracing::export::client_absolute(path, directory).map_err(|code| {
            Error::new(code, "Trace export requires a bounded host file path")
                .details(json!({"admitted":false,"dispatched":false}))
        })?;
    *field = json!(absolute);
    Ok(())
}

fn rename(value: &mut Value, from: &str, to: &str) {
    if let Some(fields) = value.as_object_mut()
        && let Some(field) = fields.remove(from)
    {
        fields.insert(to.into(), field);
    }
}

fn schema_rename(schema: &mut Value, from: &str, to: &str) {
    rename(&mut schema["properties"], from, to);
    if let Some(required) = schema["required"].as_array_mut() {
        for field in required {
            if field.as_str() == Some(from) {
                *field = json!(to);
            }
        }
    }
}

/// Only executable discriminators change; locators, conditions and serialized
/// application values retain their own types and never undergo recursive edits.
fn action_schema(mut schema: Value) -> Value {
    let operation = schema["properties"]["operation"]["const"]
        .as_str()
        .unwrap()
        .to_owned();
    if matches!(
        operation.as_str(),
        "page_action"
            | "context_clock"
            | "context_credentials"
            | "page_clipboard"
            | "page_debugger"
            | "web_mcp_debug"
            | "web_mcp"
            | "browser_extension"
            | "browser_pwa"
            | "context_debugger"
            | "network_route"
    ) {
        schema_rename(&mut schema, "action", "input");
        for variant in schema["properties"]["input"]["oneOf"]
            .as_array_mut()
            .unwrap()
        {
            if operation == "page_action" && variant["properties"]["kind"]["const"] == "at_source" {
                schema_rename(variant, "action", "input");
                for input in variant["properties"]["input"]["oneOf"]
                    .as_array_mut()
                    .expect("Wrapped page input variants")
                {
                    schema_rename(input, "kind", "action");
                }
            }
            schema_rename(variant, "kind", "action");
        }
    }
    if operation == "page_input" {
        for variant in schema["properties"]["actions"]["items"]["oneOf"]
            .as_array_mut()
            .unwrap()
        {
            schema_rename(variant, "kind", "action");
        }
    }
    schema_rename(&mut schema, "operation", "action");
    schema
}

fn request(mut action: Value) -> Result<Value> {
    if action.get("operation").is_some() {
        return Err(Error::invalid("Use action, not operation, inside actions"));
    }
    let kind = action["action"].as_str().unwrap_or_default().to_owned();
    rename(&mut action, "action", "operation");
    if matches!(
        kind.as_str(),
        "page_action"
            | "context_clock"
            | "context_credentials"
            | "page_clipboard"
            | "page_debugger"
            | "web_mcp_debug"
            | "web_mcp"
            | "browser_extension"
            | "browser_pwa"
            | "context_debugger"
            | "network_route"
    ) {
        rename(&mut action, "input", "action");
        if kind == "page_action" && action["action"]["action"] == "at_source" {
            rename(&mut action["action"], "input", "action");
            rename(&mut action["action"]["action"], "action", "kind");
            // Move the wrapper discriminator only after preserving its command.
            action["action"]["kind"] = json!("at_source");
        } else {
            rename(&mut action["action"], "action", "kind");
        }
    }
    if kind == "page_input"
        && let Some(actions) = action["actions"].as_array_mut()
    {
        for action in actions {
            rename(action, "action", "kind");
        }
    }
    Ok(action)
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

// Keep only the transitive local references needed by this request.
fn add_references(schema: &mut Value, definitions: &Value) {
    fn collect(node: &Value, definitions: &Value, used: &mut serde_json::Map<String, Value>) {
        match node {
            Value::Object(fields) => {
                if let Some(name) = node["$ref"]
                    .as_str()
                    .and_then(|s| s.strip_prefix("#/$defs/"))
                    && !used.contains_key(name)
                    && let Some(definition) = definitions.get(name)
                {
                    used.insert(name.to_owned(), definition.clone());
                    collect(definition, definitions, used);
                }
                for value in fields.values() {
                    collect(value, definitions, used);
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, definitions, used);
                }
            }
            _ => {}
        }
    }
    let mut used = serde_json::Map::new();
    collect(schema, definitions, &mut used);
    if !used.is_empty() {
        schema["$defs"] = Value::Object(used);
    }
}

/// Dispatch selects a platform branch using the explicit target. Union schemas
/// describe both branches; runtime validation enforces that selection too.
pub fn extend(tools: &mut Vec<Value>) {
    for definition in crate::catalog::tools() {
        let name = &definition["name"];
        if name == "cancel" {
            tools.push(definition.clone());
            continue;
        }
        let tool = tools
            .iter_mut()
            .find(|tool| &tool["name"] == name)
            .expect("Shared tools have a device branch");
        let mobile = tool["inputSchema"].take();
        let mut browser = definition["inputSchema"].clone();
        let definitions = browser.as_object_mut().unwrap().remove("$defs");
        let mut union = json!({"type":"object","anyOf":[mobile,browser]});
        if let Some(definitions) = definitions {
            union["$defs"] = definitions;
        }
        tool["inputSchema"] = union;
        if let Some(description) = definition.get("description") {
            tool["description"] = description.clone();
        }
        if name == "connect" {
            tool["annotations"]["idempotentHint"] = json!(false);
        }
    }
}

/// Describe list paging and compact single-browser summaries on a status schema.
pub fn describe_status_limit(browser_schema: &mut Value) {
    let limit = browser_schema["properties"]["limit"]
        .as_object_mut()
        .unwrap();
    limit.remove("default");
    limit.insert("description".into(), json!(
                    "Maximum items per browser list or history page (default 50, maximum 100). A compact snapshot of one browser uses a summary limit (default 3, maximum 16)."
                ));
}

pub(crate) fn browser_tools() -> Vec<Value> {
    let schemas = super::contract::schemas();
    let target = json!({"type":"string","minLength":1,"description":"Explicit browser: targetId from connect; browser commands never open one-shot targets"});
    let requests = schemas["request"]["$defs"]["browserRequest"]["oneOf"]
        .as_array()
        .unwrap();
    let mut definitions = schemas["request"]["$defs"].clone();
    definitions
        .as_object_mut()
        .unwrap()
        .remove("browserRequest");
    let screenshot = requests
        .iter()
        .find(|schema| schema["properties"]["operation"]["const"] == "page_screenshot")
        .unwrap();
    let actions: Vec<Value> = requests
        .iter()
        .filter(|schema| {
            !matches!(
                schema["properties"]["operation"]["const"].as_str(),
                Some("input_release" | "batch")
            )
        })
        .cloned()
        .map(action_schema)
        .collect();
    let variants = [
        (
            "connect",
            schemas["launch"].clone(),
            "Connect a device, launch a browser or attach to an explicit endpoint, then use status to watch browser preparation",
        ),
        (
            "act",
            object(
                json!({"targetId":target,"actions":{"type":"array","minItems":1,"maxItems":8,"items":{"oneOf":actions}},"actionId":{"type":"string","format":"uuid"},"timeoutMs":{"type":"integer","minimum":1,"maximum":900000,"default":30000}}),
                &["targetId", "actions"],
            ),
            "Perform ordered mobile actions or submit an ordered browser batch; inspect status before repeating uncertain work",
        ),
        (
            "observe",
            object(
                json!({"targetId":target,"page":screenshot["properties"]["page"],"capture":screenshot["properties"]["capture"]}),
                &["targetId", "page"],
            ),
            "Return a fresh device screenshot or submit a browser screenshot for an explicit page",
        ),
        (
            "status",
            object(
                json!({"targetId":target,"actionId":{"type":"string","format":"uuid"},"waitMs":{"type":"integer","minimum":0,"maximum":30000,"default":0,"description":"Wait up to this long for the selected operation, or for preparation and then the oldest pending operation. With nothing pending, status returns at once with waitSkipped; send page_wait to wait for a page change."},"includeDetails":{"type":"boolean","default":false},"history":{"type":"boolean","default":false}}),
                &["targetId"],
            ),
            "Inspect device or compact browser state. For a browser, use actionId for one full result, history to page retained operations, or includeDetails for resources.",
        ),
    ];
    let mut tools = Vec::new();
    for (name, mut browser, description) in variants {
        if name == "act" {
            browser["$defs"] = definitions.clone();
        } else {
            add_references(&mut browser, &definitions);
        }
        let mut tool = json!({"name":name,"inputSchema":browser,"description":description});
        if name == "status" {
            crate::pagination::declare(&mut tool, canonic_mcp_kit::page::Limits::STANDARD);
            describe_status_limit(&mut tool["inputSchema"]);
        }
        tools.push(tool);
    }
    append_control_tools(&mut tools, &target, &definitions);
    tools.push(cancel_tool(target));
    tools
}

fn append_control_tools(tools: &mut Vec<Value>, target: &Value, definitions: &Value) {
    for (name, mut browser) in [
        ("control_status", object(json!({}), &[])),
        (
            "control_acquire",
            object(
                json!({"owner":{"enum":["agent","viewer"]},"viewerId":{"type":"string","minLength":1,"maxLength":128},"expectedVersion":{"type":"integer","minimum":1}}),
                &["owner", "expectedVersion"],
            ),
        ),
        (
            "control_release",
            object(
                json!({"expectedVersion":{"type":"integer","minimum":1}}),
                &["expectedVersion"],
            ),
        ),
    ] {
        browser["properties"]["targetId"] = target.clone();
        browser["required"]
            .as_array_mut()
            .unwrap()
            .push(json!("targetId"));
        if name == "control_acquire" {
            // This branch is also extracted as a standalone owner-control schema.
            browser["properties"]["page"] = definitions["browserReference"].clone();
            browser["properties"]["page"]["description"] = json!(
                "Required for a browser viewer; exact owned page to control. Omit for agent ownership."
            );
            browser["if"] = json!({"properties":{"owner":{"const":"viewer"}}});
            browser["then"] = json!({"required":["page","viewerId"]});
            browser["else"] =
                json!({"not":{"anyOf":[{"required":["page"]},{"required":["viewerId"]}]}});
        }
        tools.push(json!({"name":name,"inputSchema":browser}));
    }
}

fn cancel_tool(target: Value) -> Value {
    let mut schema = object(
        json!({
            "targetId": target,
            "actionId": {"type": "string", "format": "uuid"},
            "actionIds": {
                "type": "array",
                "minItems": 1,
                "maxItems": 64,
                "uniqueItems": true,
                "items": {"type": "string", "format": "uuid"}
            }
        }),
        &["targetId"],
    );
    schema["if"] = json!({"required": ["actionId"]});
    schema["then"] = json!({"not": {"required": ["actionIds"]}});
    schema["else"] = json!({"required": ["actionIds"]});
    json!({
        "name": "cancel",
        "description": "Request cancellation of a retained browser action; dispatched effects are never undone or replayed",
        "inputSchema": schema,
        "annotations": {
            "readOnlyHint": false,
            "destructiveHint": true,
            "idempotentHint": false,
            "openWorldHint": true
        }
    })
}

pub fn selected(name: &str, args: &Value) -> bool {
    (name == "connect" && args.get("engine").is_some())
        || (matches!(
            name,
            "act"
                | "observe"
                | "status"
                | "cancel"
                | "control_status"
                | "control_acquire"
                | "control_release"
        ) && args["targetId"]
            .as_str()
            .is_some_and(|target| target.starts_with("browser:")))
}

/// Negotiate new workflows before owner admission. Application JSON inside
/// evaluation/fixture values never selects capabilities.
pub fn requires_workflows(args: &Value) -> bool {
    fn options(options: &Value) -> bool {
        options.as_object().is_some_and(|options| {
            options.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "viewport" | "deviceScaleFactor" | "acceptDownloads" | "hasTouch"
                )
            })
        })
    }
    fn workflow(value: &Value) -> bool {
        match value["operation"].as_str() {
            Some("batch") => value["requests"]
                .as_array()
                .is_some_and(|requests| requests.iter().any(workflow)),
            Some(
                "storage_register" | "storage_export" | "storage_apply" | "storage_forget"
                | "diagnostics_wait" | "events_read" | "events_wait",
            ) => true,
            Some("context_create") => options(&value["options"]),
            _ => false,
        }
    }
    args.get("engine").is_some() && options(&args["context"]) || workflow(&args["request"])
}

/// A shared tool's browser argument schema, with its definitions, prepared
/// once per process.
pub fn browser_arguments(name: &str) -> Result<Value> {
    let definition =
        crate::catalog::tool_named(name).ok_or_else(|| Error::invalid("Unknown shared tool"))?;
    Ok(definition["inputSchema"].clone())
}

/// Whether `name` is an action a browser target's `act` accepts.
pub fn browser_action(name: &str) -> bool {
    static NAMES: std::sync::LazyLock<std::collections::BTreeSet<String>> =
        std::sync::LazyLock::new(|| {
            browser_arguments("act")
                .ok()
                .and_then(|schema| {
                    schema["properties"]["actions"]["items"]["oneOf"]
                        .as_array()
                        .cloned()
                })
                .into_iter()
                .flatten()
                .filter_map(|action| {
                    action["properties"]["action"]["const"]
                        .as_str()
                        .map(str::to_owned)
                })
                .collect()
        });
    NAMES.contains(name)
}

/// Names an action no browser target accepts, which the schema could only
/// report as matching none of its variants.
fn known_actions(args: &Value) -> Result<()> {
    for (index, action) in args["actions"].as_array().into_iter().flatten().enumerate() {
        let Some(name) = action["action"].as_str() else {
            continue;
        };
        if !browser_action(name) {
            let kind = if canonic_driver_kit_device::batch::action_fields(name).is_some() {
                "a mobile action"
            } else {
                "not a browser action"
            };
            return Err(Error::invalid(format!(
                "arguments.actions[{index}].action {name} is {kind}; a browser: target takes browser_send operation names, such as page_action, page_input or page_wait"
            )));
        }
    }
    Ok(())
}

/// Validates a shared tool's arguments against its browser branch.
pub fn validate(name: &str, args: &Value) -> Result<()> {
    static SCHEMAS: std::sync::LazyLock<crate::schema::PreparedTools> =
        std::sync::LazyLock::new(Default::default);
    if name == "act" {
        known_actions(args)?;
    }
    SCHEMAS
        .get(name, super::transfer::argument_byte_limit(name), || {
            browser_arguments(name)
        })?
        .validate(args)
}

/// Validate before translating; unknown or conflicting fields cannot disappear.
pub fn translate(name: &str, mut args: Value) -> Result<(String, Value)> {
    super::transfer::fixture_path_guidance(name, &args)?;
    validate(name, &args)?;
    if name != "connect" {
        canonic_driver_kit_core::browser_target::connection(args["targetId"].as_str().unwrap())?;
    }
    let destination = match name {
        "connect" => "browser_connect",
        "status" => "browser_status",
        "cancel" => "browser_cancel",
        "control_status" => "browser_control_status",
        "control_acquire" => "browser_control_acquire",
        "control_release" => "browser_control_release",
        "act" => {
            let actions = args.as_object_mut().unwrap().remove("actions").unwrap();
            let requests = actions
                .as_array()
                .unwrap()
                .iter()
                .cloned()
                .map(request)
                .collect::<Result<Vec<_>>>()?;
            args["request"] = json!({"operation":"batch","requests":requests});
            "browser_send"
        }
        "observe" => {
            let page = args.as_object_mut().unwrap().remove("page").unwrap();
            let capture = args
                .as_object_mut()
                .unwrap()
                .remove("capture")
                .unwrap_or(json!({}));
            args["request"] = json!({"operation":"page_screenshot","page":page,"capture":capture});
            "browser_send"
        }
        _ => return Err(Error::invalid("Unknown shared browser verb")),
    };
    rename(&mut args, "actionId", "operationId");
    Ok((destination.into(), args))
}

pub fn result(mut value: Value) -> Value {
    // Keep the complete retained record; expose its public polling identity too.
    if value["operation"]["id"].is_string() {
        value["actionId"] = value["operation"]["id"].clone();
    }
    value
}

#[cfg(test)]
mod tests;
