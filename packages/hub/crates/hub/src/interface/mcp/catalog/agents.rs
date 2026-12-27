//! The `agent_*` tools. Each lists only the arguments its handler reads, and
//! every argument carries the description of the matching CLI option.

use super::{AGENT_RUN, tool};
use canonic_mcp_kit::Tool;
use serde_json::{Value, json};

const TOOLS: &[(&str, &str, &[&str], &[&str])] = &[
    (
        "agent_start",
        "Start an agent only on explicit user request; supervised terminal launches expose observations through hub agent watch EXECUTION --json and agent_wait.",
        &[
            "workspace",
            "kind",
            "prompt",
            "model",
            "host",
            "resume",
            "end_on_done",
            "request_id",
            "tags",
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
        AGENT_RUN,
        "On explicit user request, start one foreground agent turn on macOS; ordinary MCP clients receive the result with supported approvals relayed through their client; calls declaring Tasks support receive a Task handle for tasks/get and tasks/update.",
        &[
            "workspace",
            "kind",
            "prompt",
            "model",
            "resume",
            "request_id",
            "measure",
            "evidence",
            "tags",
        ],
        &["kind", "prompt"],
    ),
    (
        "agent_show",
        "Show one or more host-thread agents with their capabilities, or agent terminals with their execution state, attach command while live and reason once ended.",
        &["workspace", "agent", "agents", "refresh"],
        &[],
    ),
    (
        "agent_message",
        "Send an agent the exact explicit prompt, only on an explicit user request; a host-thread agent starts a turn or, where its host supports it, joins the active one, a terminal agent receives it only while waiting for input, and an unknown outcome is never resent.",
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
        "agent_interrupt",
        "End the running turn of a Claude Code or Codex terminal and keep its session, so agent_message can redirect it, or do nothing if it is idle; returns the state it settles in.",
        &["execution"],
        &["execution"],
    ),
    (
        "agent_answer",
        "Choose one option of the question a Claude Code terminal is asking, by the question id and label agent_wait returned, only when the user's request covers that choice; permission prompts are not questions and are refused.",
        &["execution", "question", "option"],
        &["execution", "question", "option"],
    ),
    (
        "agent_report",
        "Post a workspace agent report to task messages and notify the subscribed MCP connection that started its terminal, without granting approval.",
        &["workspace", "kind", "text"],
        &["kind", "text"],
    ),
    (
        "agent_stop",
        "Stop terminals this connection started, return process_stop actions for other terminals, or end host threads and archive them where supported.",
        &[
            "workspace",
            "agent",
            "agents",
            "if_operation_sequence",
            "request_id",
        ],
        &[],
    ),
    (
        "agent_terminal_read",
        "Read a terminal started by this connection without sending input: its current screen or last lines as plain text with rendered or tail, otherwise a page of raw PTY output, with capture status, attach command while open and execution state once closed.",
        &["execution", "rendered", "tail", "cursor", "limit"],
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

#[expect(
    clippy::too_many_lines,
    reason = "All agent MCP parameter schemas stay in one lookup table"
)]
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
            "Workspace ID or name; defaults to the workspace checkout given as project, otherwise the one containing the server's working directory.",
        ),
        "kind" if tool == AGENT_RUN => json!({
            "enum": crate::features::agents::relay_kinds(),
            "description": "Choose the installed native or ACP relay host."
        }),
        "kind" => text(
            "Agent kind: codex, claude, gemini, agy, copilot-cli, opencode or another agent ID Hub supports.",
        ),
        "agent" if tool == "agent_message" => text(
            "Agent ID, or the execution ID of a Claude Code or Codex terminal started by this connection or by hub agent start.",
        ),
        "agent" if tool == "agent_show" => {
            text("Agent ID or terminal execution ID; give this or agents.")
        }
        "agent" if tool == "agent_stop" => {
            text("Agent ID or terminal execution ID; give this or agents.")
        }
        "agent" => text("Agent ID."),
        "agents" if tool == "agent_show" => super::batch_strings(
            "Agent IDs or terminal execution IDs to inspect in parallel; excludes agent.",
        ),
        "agents" if tool == "agent_stop" => super::batch_strings(
            "Agent IDs or terminal execution IDs to stop in parallel; excludes agent, if_operation_sequence and request_id.",
        ),
        "execution" if tool == "agent_wait" => text(
            "Execution ID of any same-user agent terminal or agent_run turn in this project, from its start, agent_list or a milestone.",
        ),
        "execution" if matches!(tool, "agent_interrupt" | "agent_answer") => {
            text("Execution ID of a terminal started by this connection or by hub agent start.")
        }
        "question" => text("ID of the question to answer; another question on screen refuses."),
        "option" => text("Exact label of one of the question's options."),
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
            "description":"Milestone types that also end the wait. agent.message is text a Claude Code terminal's agent wrote."}),
        "since" => json!({"type":"string","minLength":1,"maxLength":256,
            "description":"Count milestones after this cursor or milestone ID, such as a previous result's cursor; by default, from now, with a still-pending needs-input first."}),
        "cursor" => crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take(),
        "limit" => {
            let mut limit =
                crate::features::agents::api::TERMINAL_PAGE_LIMITS.properties()[field].take();
            limit["minimum"] = json!(crate::features::agents::api::TERMINAL_PAGE_MIN);
            limit["description"] =
                json!("Maximum raw source bytes to read, from 4 to 8192, default 8192.");
            limit
        }
        "rendered" => json!({"type":"boolean",
            "description":"Return the current screen as plain text; excludes cursor and limit."}),
        "tail" => json!({"type":"integer","minimum":1,
            "maximum":crate::features::agents::api::TERMINAL_TAIL_MAX,
            "description":"Return this many of the last lines as plain text, including lines that scrolled off the screen; excludes cursor and limit."}),
        "prompt" if tool == "agent_message" => text(
            "The exact prompt, up to 128 KiB, or 32 KiB with no control characters other than newlines and tabs for a terminal; it is never passed through a shell.",
        ),
        "prompt" if tool == AGENT_RUN => {
            text("The exact prompt for the single turn, up to 128 KiB.")
        }
        "resume" if tool == AGENT_RUN => text(
            "Single-use token from a completed resumable relay turn on this connection. Use the same workspace and kind with a new prompt.",
        ),
        "resume" => text(
            "Continue the conversation of an ended Claude Code terminal, by its execution ID, or a Claude Code session ID saved for this workspace's folder.",
        ),
        "end_on_done" => json!({"type":"boolean",
            "description":"End the terminal once the agent's own done report is saved and that turn settles, unless someone attaches or sends new input first; the terminal stays open by default."}),
        "measure" if tool == AGENT_RUN => json!({
            "type":"boolean","description":"Save a project report for this foreground turn. Omit to inherit from the verified caller relay or use the project default."
        }),
        "tags" => {
            let mut tags = super::traces::tags();
            tags["description"] =
                json!("Local trace tags. Use up to 16 short identifier keys and values.");
            tags
        }
        "evidence" if tool == AGENT_RUN => {
            let label = json!({"type":"string","pattern":crate::features::reporting::LABEL_PATTERN,"maxLength":64});
            json!({
                "type":"object","additionalProperties":false,
                "description":"Optional caller-supplied public identifiers for reporting. Give a task step ID only when it belongs to the selected task.",
                "properties":{
                    "category":label,"role":label,"skill":label,
                    "step":{"type":"string","pattern":"^[0-9a-f]{32}$"}
                }
            })
        }
        "prompt" => text(
            "The exact prompt, up to 128 KiB; it is never passed through a shell. A terminal launch returns it as pending_prompt if the user must enter it.",
        ),
        "model" => text("Model for the host to use; the host's default when omitted."),
        "host" => text(
            "Explicit non-secret locator of a running host, such as unix:///path/to/control.sock.",
        ),
        "request_id" if tool == AGENT_RUN => json!({"type":"string","pattern":"^[0-9a-f]{32}$",
            "description":"Optional secret, randomly generated 32 lowercase hex digits. Task ID is agent- followed by this value. Use it to recover a lost reply with tasks/get."}),
        "request_id" => {
            json!({"type":"string","minLength":32,"maxLength":32,"pattern":"^[0-9a-f]{32}$",
            "description":"32 lowercase hexadecimal digits; a retry with the same input returns the same request."})
        }
        "if_operation_sequence" => json!({"type":"integer","minimum":0,
            "description":"Refuse unless the agent's operation sequence still has this value from agent_show or agent_list."}),
        "refresh" => {
            json!({"type":"boolean","description":"Ask the agents' hosts for current status."})
        }
        _ => unreachable!("agent tools list only described fields: {field}"),
    }
}
