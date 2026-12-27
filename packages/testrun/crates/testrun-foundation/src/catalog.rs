//! Shared verb definitions and paging contracts, below product catalog composition.
use serde_json::{Value, json};
pub mod managed;
pub use canonic_driver_kit_device::batch::DELAY_MAX_MS;
pub const ACTION_PACING: &str = "A batch executes its supplied actions without an intermediate caller decision. Delay actions (durationMs) provide pacing, not readiness evidence. Returned images and observe expose screen state between calls.";
pub fn string() -> Value {
    json!({"type":"string","minLength":1})
}
pub fn key_schema() -> Value {
    json!({"type":"string","minLength":1,"description":"enter, escape, backspace, tab, space, delete, home/end (line navigation), page_up, page_down, arrow_left, arrow_right, arrow_up, arrow_down or a-z. Android: home_screen, back, app_switch, volume_up, volume_down, power. Physical iPhone HID Home Screen: h with modifiers [\"meta\"] (Command-H). XCTest has no chords; see the target's key capability for modifiers."})
}
pub fn schema(properties: Value, required: Vec<&str>) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
pub fn tool(name: &str, description: &str, input: Value, read_only: bool) -> Value {
    let mut tool = json!({"name":name,"description":description,"inputSchema":input,"annotations":{"readOnlyHint":read_only,"destructiveHint":!read_only,"idempotentHint":read_only,"openWorldHint":true}});
    match name {
        "target_list" | "app_list" | "status" | "ui_find" => {
            crate::pagination::declare(&mut tool, canonic_mcp_kit::page::Limits::STANDARD)
        }
        "ui_snapshot" => crate::pagination::declare(&mut tool, crate::pagination::BYTES),
        _ => {}
    }
    tool
}
pub fn element_query() -> Value {
    let text = schema(
        json!({"text":{"type":"string","maxLength":8192},"mode":{"enum":["exact","substring","regex"]},"caseSensitive":{"type":"boolean","default":false}}),
        vec!["text", "mode"],
    );
    let mut query = schema(
        json!({"identifier":string(),"role":string(),"label":text,"value":text}),
        vec![],
    );
    query["minProperties"] = json!(1);
    query
}
pub fn element() -> Value {
    schema(
        json!({"query":element_query(),"snapshotId":string(),"elementId":string()}),
        vec![],
    )
}
pub fn readiness() -> Value {
    let mut value = schema(
        json!({"element":element_query(),"timeoutMs":{"type":"integer","minimum":100,"maximum":30000,"default":10000}}),
        vec![],
    );
    value["description"] = json!(
        "Wait until the app's window is in the foreground and, with element, a matching accessibility element is shown"
    );
    value
}
pub fn declare_pages(tools: &mut [Value]) {
    for tool in tools {
        match tool["name"].as_str().unwrap_or_default() {
            "target_list"
            | "app_list"
            | "project_list"
            | "browser_list"
            | "ui_find"
            | "build_status"
            | "project_discover"
            | "diagnostics_query"
            | "diagnostics_project" => {
                crate::pagination::declare(tool, canonic_mcp_kit::page::Limits::STANDARD)
            }
            "status" | "browser_status" => {
                let shared = tool["name"] == "status";
                crate::pagination::declare(tool, canonic_mcp_kit::page::Limits::STANDARD);
                let browser_schema = if shared {
                    &mut tool["inputSchema"]["anyOf"][1]
                } else {
                    &mut tool["inputSchema"]
                };
                let limit = browser_schema["properties"]["limit"]
                    .as_object_mut()
                    .unwrap();
                limit.remove("default");
                limit.insert("description".into(), json!(
                    "Maximum items per browser list or history page (default 50, maximum 100). A compact snapshot of one browser uses a summary limit (default 3, maximum 16)."
                ));
            }
            "ui_snapshot" | "diagnostics_read" | "build_log" => {
                crate::pagination::declare(tool, crate::pagination::BYTES)
            }
            _ => {}
        }
    }
}
/// Add the common optional device selector before platform branches are composed.
pub fn held_targets(tools: &mut [Value]) {
    for tool in tools {
        if takes_held_target(tool["name"].as_str().unwrap_or_default()) {
            tool["inputSchema"]["properties"]["targetId"] = json!({
                "type":"string","minLength":1,
                "description":"Device to use; may be omitted while one device is connected"
            });
        }
    }
}

fn takes_held_target(name: &str) -> bool {
    !matches!(
        name,
        "target_list"
            | "doctor"
            | "developer_mode_reveal"
            | "developer_support_install"
            | "connect"
            | "app_install"
            | "app_uninstall"
            | "preview_status"
            | "preview_stop"
            | "recording_status"
            | "recording_stop"
    )
}
