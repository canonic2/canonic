//! Compact terminal presentation; machine-readable task data stays structured.

use serde_json::Value;

#[expect(
    clippy::format_push_string,
    reason = "Bounded terminal fragments are appended explicitly before one terminal-control sanitization pass"
)]
#[expect(
    clippy::too_many_lines,
    reason = "Pages, project-wide steps and task results share one sanitized terminal rendering"
)]
pub(crate) fn render(data: &Value) -> String {
    if let Some(path) = data["output"].as_str() {
        return format!(
            "Exported revision {} to {} ({} bytes)",
            data["revision"], path, data["bytes"]
        );
    }
    let mut out = String::new();
    if let Some(objects) = data["objects"].as_array() {
        if objects.iter().all(Value::is_string) {
            out = objects.iter().filter_map(Value::as_str).collect();
        } else {
            for object in objects {
                record(&mut out, object);
            }
        }
    } else if let Some(items) = data["steps"]
        .as_array()
        .filter(|_| data["project_id"].is_string())
    {
        for item in items {
            out.push_str(&format!(
                "\n{} (revision {})",
                text(&item["address"]),
                item["revision"]
            ));
            record(&mut out, &item["step"]);
        }
    } else {
        if data["changed"].is_boolean() {
            out.push_str(&format!(
                "{} the task of workspace {} (revision {})\n",
                if data["preview"] == true {
                    "Preview for"
                } else if data["changed"] == true {
                    "Updated"
                } else {
                    "Unchanged"
                },
                text(&data["workspace_id"]),
                data["revision"]
            ));
        } else {
            out.push_str(&format!(
                "Task of workspace {} (revision {})\n",
                text(&data["workspace_id"]),
                data["revision"]
            ));
        }
        if let Some(goal) = data["goal"].as_str() {
            out.push_str(&format!("\nGoal: {goal}\n"));
        }
        if let Some(description) = data["description"].as_str().filter(|s| !s.is_empty()) {
            out.push_str(&format!("\n{description}\n"));
        }
        let summary = data.get("summary").unwrap_or(data);
        if summary["total"].is_u64() {
            out.push_str(&format!(
                "\nWork: {} / {} steps done · {} pending checks · {} notes\n",
                summary["done"], summary["total"], summary["pending_checks"], summary["notes"]
            ));
        }
        if let (Some(state), Some(observation)) = (
            data["runtime_state"].as_str(),
            data["runtime_observation"].as_str(),
        ) {
            out.push_str(&format!("Runtime: {state} ({observation})\n"));
        }
        let next = data.get("next").unwrap_or(data);
        let reports = &data["reports"];
        if let Some(items) = reports["items"].as_array() {
            if let Some(total) = reports["total"].as_u64() {
                out.push_str(&format!("Reports: {total}\n"));
            } else {
                out.push_str("Latest reports:\n");
            }
            for report in items {
                out.push_str(&format!(
                    "  {} ({})\n",
                    text(&report["id"]),
                    text(&report["outcome"])
                ));
            }
            if let Some(unavailable) = reports["unavailable_total"]
                .as_u64()
                .filter(|total| *total > 0)
            {
                out.push_str(&format!("Unreadable reports in this scan: {unavailable}\n"));
            }
        } else if reports["status"] == "unavailable" {
            out.push_str(&format!(
                "Reports unavailable ({})\n",
                text(&reports["code"])
            ));
        }
        for group in ["steps", "parent_steps", "obstructed"] {
            for object in next[group].as_array().into_iter().flatten() {
                record(&mut out, object);
            }
        }
        for check in data["pending_checks"].as_array().into_iter().flatten() {
            record(&mut out, check);
        }
        for binding in data["workflow_bindings"].as_array().into_iter().flatten() {
            record(&mut out, binding);
        }
        if let Some(notes) = data["notes"].as_array().filter(|notes| !notes.is_empty()) {
            out.push_str("\nLatest notes:\n");
            for note in notes {
                out.push_str(&format!(
                    "- {}  {}\n",
                    text(&note["text"]),
                    text(&note["id"])
                ));
            }
        }
        for id in data["added_ids"].as_array().into_iter().flatten() {
            out.push_str(&format!("Added: {}\n", text(id)));
        }
        if let Some(summary) = data.get("preview_summary") {
            out.push_str(&format!(
                "{} added, {} changed, {} removed · {} proposed changes\n",
                summary["added"], summary["changed"], summary["removed"], summary["proposed"]
            ));
            if let Some(item) = data.get("item") {
                out.push_str(&serde_json::to_string_pretty(item).unwrap_or_default());
            } else {
                out.push_str("Use --inspect change:INDEX (zero-based) or --inspect record:ID.\n");
                for field in ["changed_ids", "removed_ids"] {
                    let ids = data[field]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>();
                    if !ids.is_empty() {
                        out.push_str(&format!(
                            "{}: {}\n",
                            if field == "changed_ids" {
                                "Changed"
                            } else {
                                "Removed"
                            },
                            ids.join(", ")
                        ));
                    }
                }
            }
        }
    }
    out.chars()
        .flat_map(|c| {
            if c.is_control() && !matches!(c, '\n' | '\t') {
                c.escape_default().collect::<Vec<_>>()
            } else {
                vec![c]
            }
        })
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[expect(
    clippy::format_push_string,
    reason = "One bounded record is rendered as short explicit terminal fragments"
)]
fn record(out: &mut String, value: &Value) {
    if value["plugin"].is_string() {
        out.push_str(&format!(
            "\nExternal workflow: {} · {}/{} (binding {})\n",
            text(&value["plugin"]),
            text(&value["root"]),
            text(&value["work"]),
            text(&value["id"])
        ));
        return;
    }
    let description = ["title", "text", "reason", "result"]
        .iter()
        .find_map(|field| value[*field].as_str())
        .unwrap_or("");
    let state = value["status"]
        .as_str()
        .or_else(|| value["state"].as_str())
        .unwrap_or("");
    out.push_str(&format!(
        "\n- [{state}] {description}  {}\n",
        text(&value["id"])
    ));
    if let Some(description) = value["description"].as_str().filter(|s| !s.is_empty()) {
        out.push_str(&format!("  {description}\n"));
    }
    for evidence in value["evidence"].as_array().into_iter().flatten() {
        out.push_str(&format!("  Evidence: {}\n", text(&evidence["summary"])));
    }
    if let Some(causes) = value["readiness"]["causes"]
        .as_array()
        .or_else(|| value["causes"].as_array())
    {
        for cause in causes {
            out.push_str(&format!("  waits for: {}\n", text(&cause["id"])));
        }
    }
}
fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

#[cfg(test)]
mod tests {
    #[test]
    fn task_summary_renders_runtime_state_and_source() {
        for (state, source) in [("running", "live"), ("stopped", "saved")] {
            let text = super::render(&serde_json::json!({
                "workspace_id":"fixture","revision":1,
                "runtime_state":state,"runtime_observation":source
            }));
            assert!(
                text.lines()
                    .any(|line| line == format!("Runtime: {state} ({source})")),
                "{text}"
            );
        }
    }
}
