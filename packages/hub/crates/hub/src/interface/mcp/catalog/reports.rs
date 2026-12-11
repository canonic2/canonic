//! The read-only views of project run reports.

use super::super::commands::REPORT_TIME_MAX;
use canonic_mcp_kit::{Tool, page::Limits};
use serde_json::json;

pub(super) fn tools() -> Vec<Tool> {
    let page = Limits::STANDARD.properties();
    let label = |what: &str| {
        json!({
            "type":"string","pattern":crate::features::reporting::LABEL_PATTERN,
            "maxLength":64,"description":what
        })
    };
    let model = |what: &str| {
        json!({
            "type":"string","pattern":crate::features::reporting::MODEL_PATTERN,
            "maxLength":128,"description":what
        })
    };
    let id = |what: &str| json!({"type":"string","pattern":"^[0-9a-f]{32}$","maxLength":32,"description":what});
    let time = |what: &str| json!({"type":"integer","minimum":0,"maximum":REPORT_TIME_MAX,"description":what});
    vec![
        super::tool(
            "report_list",
            "List saved foreground agent runs in this project whose execution filters match a single execution.",
            &[
                ("since", time("Start at or after this Unix second.")),
                ("before", time("Start before this Unix second.")),
                ("task", id("Originating task ID.")),
                ("category", label("Work category.")),
                ("role", label("Work role.")),
                ("skill", label("Skill ID.")),
                (
                    "agent",
                    json!({"enum":crate::features::reporting::Agent::ids().collect::<Vec<_>>(),"description":"Agent kind."}),
                ),
                ("model", model("Observed model.")),
                (
                    "outcome",
                    json!({"enum":["incomplete","completed","failed","interrupted","cancelled"],"description":"Execution outcome."}),
                ),
                (
                    "coverage",
                    json!({"enum":["unknown","partial","complete"],"description":"Token coverage."}),
                ),
                ("cursor", page["cursor"].clone()),
                ("limit", page["limit"].clone()),
            ],
            &[],
        ),
        super::tool(
            "report_show",
            "Read a saved foreground run's timing, execution tree, token counters and coverage.",
            &[("id", id("Run report ID."))],
            &["id"],
        ),
    ]
}
