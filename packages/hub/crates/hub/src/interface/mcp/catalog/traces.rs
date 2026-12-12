//! Project-local inspection of retained agent trace spans.

use crate::features::reporting::{LABEL_PATTERN, MODEL_PATTERN};
use canonic_mcp_kit::{Tool, page::Limits};
use serde_json::{Value, json};

/// The tags accepted at launch and by trace queries.
pub(super) fn tags() -> Value {
    json!({"type":"object","description":"Trace tags as key/value labels.","maxProperties":16,"propertyNames":{"pattern":LABEL_PATTERN},
        "additionalProperties":{"type":"string","pattern":LABEL_PATTERN}})
}

pub(super) fn tools() -> Vec<Tool> {
    let page = Limits::STANDARD.properties();
    let id = |description: &str| json!({"type":"string","pattern":"^[0-9a-f]{32}$","description":description});
    let label = |description: &str| json!({"type":"string","pattern":MODEL_PATTERN,"description":description});
    let time = |description: &str| json!({"type":"integer","minimum":0,"maximum":super::super::commands::REPORT_TIME_MAX,"description":description});
    vec![
        super::tool(
            "trace_list",
            "List private trace spans across workspaces in the selected project.",
            &[
                ("since", time("Start at or after this Unix second.")),
                ("before", time("Start before this Unix second.")),
                ("project_id", id("Registered project ID.")),
                ("workspace_id", id("Workspace ID.")),
                ("task", id("Task ID.")),
                ("model", label("Observed model ID.")),
                ("skill", label("Observed skill name.")),
                ("server", label("Observed MCP server name.")),
                ("tool", label("Observed MCP tool name.")),
                ("tags", tags()),
                (
                    "outcome",
                    json!({"enum":["incomplete","completed","failed","interrupted","cancelled"],"description":"Filter by the span outcome."}),
                ),
                ("cursor", page["cursor"].clone()),
                ("limit", page["limit"].clone()),
            ],
            &[],
        ),
        super::tool(
            "trace_show",
            "Read a trace tree or one span by stable ID in the selected project.",
            &[
                ("id", id("Trace or span ID.")),
                (
                    "span",
                    json!({"type":"boolean","description":"Select one span by its ID."}),
                ),
                ("cursor", page["cursor"].clone()),
                ("limit", page["limit"].clone()),
            ],
            &["id"],
        ),
    ]
}
