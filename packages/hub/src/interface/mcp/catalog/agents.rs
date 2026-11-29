//! The `agent_*` tools. Each lists only the arguments its handler reads, and
//! every argument carries the description of the matching CLI option.

use super::tool;
use canonic_mcp_kit::Tool;
use serde_json::{Value, json};

const TOOLS: &[(&str, &str, &[&str], &[&str])] = &[
    (
        "agent_start",
        "Start an agent in the workspace on explicit user request, using a live terminal for supported local CLI agents on macOS when no host is specified.",
        &["workspace", "kind", "prompt", "model", "host", "request_id"],
        &["kind"],
    ),
    (
        "agent_list",
        "List the agents working in the workspace with their state and capabilities.",
        &["workspace", "refresh"],
        &[],
    ),
    (
        "agent_show",
        "Show one agent with its capabilities.",
        &["workspace", "agent", "refresh"],
        &["agent"],
    ),
    (
        "agent_message",
        "Send an agent the exact explicit prompt, only on an explicit user request; the result says whether it started a turn or reached the active one, and an unknown outcome is never resent.",
        &[
            "workspace",
            "agent",
            "prompt",
            "if_operation_sequence",
            "request_id",
        ],
        &["agent", "prompt"],
    ),
    (
        "agent_stop",
        "End an agent, archiving its host thread where the adapter supports it; workspace processes and other agents keep running.",
        &["workspace", "agent", "if_operation_sequence", "request_id"],
        &["agent"],
    ),
    (
        "agent_terminal_read",
        "Read a bounded page of output from a terminal started by this connection, with its next cursor and whether the user is attached or capture is paused.",
        &["execution", "cursor", "limit"],
        &["execution"],
    ),
];

pub(super) fn tools() -> Vec<Tool> {
    TOOLS
        .iter()
        .map(|(name, description, fields, required)| {
            let properties: Vec<_> = fields.iter().map(|field| (*field, schema(field))).collect();
            tool(name, description, &properties, required)
        })
        .collect()
}

fn text(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn schema(field: &str) -> Value {
    match field {
        "workspace" => text(
            "Workspace ID or name; defaults to the workspace whose checkout contains the server's working directory.",
        ),
        "kind" => text("Agent kind: codex, claude or another agent ID Hub supports."),
        "agent" => text("Agent ID."),
        "execution" => text("Execution ID returned by agent_start for this terminal."),
        "cursor" => crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take(),
        "limit" => {
            let mut limit =
                crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take();
            limit["minimum"] = json!(crate::features::agents::api::TERMINAL_PAGE_MIN);
            limit["description"] =
                json!("Maximum source bytes to read, from 4 to 8192, default 8192.");
            limit
        }
        "prompt" => text(
            "The exact prompt, up to 128 KiB; it is never passed through a shell. A terminal launch returns it as pending_prompt if the user must enter it.",
        ),
        "model" => text("Model for the host to use; the host's default when omitted."),
        "host" => text(
            "Explicit non-secret locator of a running host, such as unix:///path/to/control.sock.",
        ),
        "request_id" => json!({"type":"string","minLength":32,"maxLength":32,
            "description":"32 lowercase hexadecimal digits; a retry with the same input returns the same request."}),
        "if_operation_sequence" => json!({"type":"integer","minimum":0,
            "description":"Refuse unless the agent's operation sequence still has this value from agent_show or agent_list."}),
        "refresh" => {
            json!({"type":"boolean","description":"Ask the agents' hosts for current status."})
        }
        _ => unreachable!("agent tools list only described fields: {field}"),
    }
}
