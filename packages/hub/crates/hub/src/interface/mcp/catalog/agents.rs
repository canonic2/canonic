//! The `agent_*` tools. Each lists only the arguments its handler reads, and
//! every argument carries the description of the matching CLI option.

use super::tool;
use canonic_mcp_kit::Tool;
use serde_json::{Value, json};

const TOOLS: &[(&str, &str, &[&str], &[&str])] = &[
    (
        "agent_start",
        "Start an agent in the workspace on explicit user request, using a live terminal for supported local CLI agents on macOS when no host is specified.",
        &[
            "workspace",
            "kind",
            "prompt",
            "model",
            "shield_mode",
            "host",
            "request_id",
        ],
        &["kind"],
    ),
    (
        "agent_list",
        "List the agents working in the workspace with their state and capabilities, including live agent terminals with their execution ID and attach command.",
        &["workspace", "refresh"],
        &[],
    ),
    (
        "agent_run_relay",
        "On explicit user request, run a Codex or Claude Code turn in a macOS workspace and relay its human input to this MCP client.",
        &["workspace", "kind", "prompt", "model", "resume"],
        &["kind", "prompt"],
    ),
    (
        "agent_show",
        "Show a host-thread agent with its capabilities, or a live agent terminal with its execution state and attach command.",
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
        "agent_report",
        "Post progress, a question, a blocker or completion from this workspace's agent to the task's messages section and notify the connection that started the agent, without granting approval; report progress as each phase starts and ends, because orchestrators follow reports as milestones.",
        &["workspace", "kind", "text"],
        &["kind", "text"],
    ),
    (
        "agent_stop",
        "End a host-thread agent and archive its thread where supported, or get the process_stop action for a live agent terminal.",
        &["workspace", "agent", "if_operation_sequence", "request_id"],
        &["agent"],
    ),
    (
        "agent_terminal_read",
        "Read a bounded page of raw PTY output, including redraws, from a terminal started by this connection, with its cursor, capture status and attach command while open.",
        &["execution", "cursor", "limit"],
        &["execution"],
    ),
    (
        "agent_wait",
        "Wait without sending input for an agent milestone, with a continuation on timeout and attach guidance when Hub cannot infer turn state.",
        &["execution", "states", "events", "since", "timeout_ms"],
        &["execution"],
    ),
];

pub(super) fn tools() -> Vec<Tool> {
    TOOLS
        .iter()
        .map(|(name, description, fields, required)| {
            let properties: Vec<_> = fields
                .iter()
                .map(|field| (*field, schema(name, field)))
                .collect();
            tool(name, description, &properties, required)
        })
        .collect()
}

fn text(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn schema(tool: &str, field: &str) -> Value {
    match field {
        "kind" if tool == "agent_report" => {
            json!({"enum":crate::features::agents::messages::REPORT_KINDS,
            "description":"Report kind: progress, question, blocked or done."})
        }
        "text" => {
            let max_bytes = crate::features::task::MESSAGE_TEXT_BYTES;
            json!({"type":"string","minLength":1,
            "description":format!("Report text for the orchestrator, up to {max_bytes} UTF-8 bytes. Reports grant no approval.")})
        }
        "workspace" => text(
            "Workspace ID or name; defaults to the workspace whose checkout contains the server's working directory.",
        ),
        "kind" if tool == "agent_run_relay" => json!({"enum":["codex","claude"],
            "description":"Choose the installed Codex or Claude Code native protocol host."}),
        "kind" => text("Agent kind: codex, claude or another agent ID Hub supports."),
        "agent" if tool == "agent_message" => text(
            "Agent ID, or the execution ID agent_start returned for a terminal this connection started.",
        ),
        "agent" if tool == "agent_show" => text("Agent ID or terminal execution ID."),
        "agent" if tool == "agent_stop" => {
            text("Agent ID, or terminal execution ID for stop instructions.")
        }
        "agent" => text("Agent ID."),
        "execution" if tool == "agent_wait" => text(
            "Execution ID returned by agent_start or hub agent start; any same-user terminal of this project.",
        ),
        "execution" => text("Execution ID returned by agent_start for this terminal."),
        "states" => json!({"type":"array","uniqueItems":true,
            "items":{"enum":crate::features::agents::wait::STATES},
            "description":"States that end the wait: attention, idle, done or exited; all by default. The terminal exiting always ends it."}),
        "timeout_ms" => json!({"type":"integer","minimum":1,
            "maximum":crate::features::agents::wait::MAX_TIMEOUT_MS,
            "default":crate::features::agents::wait::DEFAULT_TIMEOUT_MS,
            "description":"Longest wait in milliseconds. A timeout returns outcome timeout with the current state, not an error."}),
        "events" => json!({"type":"array","uniqueItems":true,
            "items":{"enum":crate::features::agents::wait::TYPES},
            "description":"Milestone types that also end the wait."}),
        "since" => json!({"type":"string","minLength":1,"maxLength":256,
            "description":"Count milestones after this cursor or milestone ID, such as a previous result's cursor; by default, from now, with a still-pending needs-input first."}),
        "cursor" => crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take(),
        "limit" => {
            let mut limit =
                crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take();
            limit["minimum"] = json!(crate::features::agents::api::TERMINAL_PAGE_MIN);
            limit["description"] =
                json!("Maximum source bytes to read, from 4 to 8192, default 8192.");
            limit
        }
        "prompt" if tool == "agent_message" => text(
            "The exact prompt, up to 128 KiB, or 32 KiB with no control characters other than newlines and tabs for a terminal; it is never passed through a shell.",
        ),
        "prompt" if tool == "agent_run_relay" => {
            text("The exact prompt for the single turn, up to 128 KiB.")
        }
        "resume" if tool == "agent_run_relay" => text(
            "Single-use token from a completed Codex relay turn on this connection. Use the same workspace and kind with a new prompt.",
        ),
        "prompt" => text(
            "The exact prompt, up to 128 KiB; it is never passed through a shell. A terminal launch returns it as pending_prompt if the user must enter it.",
        ),
        "model" => text("Model for the host to use; the host's default when omitted."),
        "shield_mode" => json!({"enum":crate::features::agents::shield::MODES,
            "description":"Omit to use deny-asks on supported Shield-protected launches. Select default for host behavior. deny-asks refuses policy Asks. With allow-asks or allow-all, run the returned terminal command to confirm in Shield."}),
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
