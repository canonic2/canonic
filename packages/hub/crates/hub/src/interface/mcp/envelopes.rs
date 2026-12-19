//! Hub's versioned JSON envelopes as MCP tool results.

use canonic_mcp_kit::{Content, ToolResult};
use serde_json::{Value, json};
use std::fmt::Write;

/// MCP command tools use the runtime's version 2 envelope.
pub(super) fn version(_tool: &str) -> u8 {
    2
}

pub(super) fn success(version: u8, data: Value) -> Value {
    let mut envelope = json!({"version": version, "ok": true});
    envelope["data"] = data;
    envelope
}

/// An error carries its code and context in the runtime result shape.
pub(super) fn failure(version: u8, code: &str, message: &str) -> Value {
    json!({"version": version, "ok": false,
            "error": {"code": code, "context": {"code": code, "message": message}}})
}

/// A runtime workspace error in the CLI's version 2 shape.
pub(super) fn workspace_error(error: &crate::workspaces::Error) -> Value {
    json!({"version": 2, "ok": false, "error": {"code": error.code, "context": error}})
}

/// The tool result for an envelope: structured, and failed when `ok` is not true.
pub(super) fn result(envelope: Value) -> ToolResult {
    let failed = envelope["ok"] != true;
    let data = &envelope["data"];
    let summary = setup_summary(data)
        .or_else(|| cleanup_summary(data))
        .or_else(|| crate::checkout::preparation::view::summary(data))
        .or_else(|| data.get("preview_summary").map(|_| {
            let summary = &data["preview_summary"];
            format!("Task preview: {} added, {} changed, {} removed. Use inspect to read a specific change or prior record.", summary["added"], summary["changed"], summary["removed"])
        }))
        .or_else(|| {
            (data["provider"] == "slack" && data["next"]["action"] == "terminal_review")
                .then(|| crate::integrations::app_creation::preview_text(data))
        });
    let mut result = ToolResult::structured(envelope, failed);
    if let Some(summary) = summary {
        result.content.insert(0, Content::text(summary));
    }
    result
}

fn setup_summary(data: &Value) -> Option<String> {
    if data.get("changes").is_some() && data.get("agents").is_some() {
        return Some(crate::integrations::agent_config::summary::human(data));
    }
    if data["setup_scope"] != "agent_configuration" {
        return None;
    }
    let mut summary = if data["changed"] == false {
        "Hub agent configuration is unchanged.".to_owned()
    } else if data["setup_action"] == "remove" && data["applied"] == true {
        "Hub's owned agent configuration entries removed.".to_owned()
    } else if data["setup_action"] == "remove" {
        "Hub agent configuration removal preview; nothing was removed.".to_owned()
    } else if data["applied"] == true {
        "Hub agent configuration published.".to_owned()
    } else {
        "Hub agent configuration preview; nothing was published.".to_owned()
    };
    if data["setup_action"] != "remove" {
        match data["project_configuration"]["state"].as_str() {
            Some("missing") => summary.push_str(" Project setup is incomplete: init accepts project_configuration.next.arguments; workspace_list lists registered workspaces and workspace_attach registers this directory."),
            Some("unavailable") => {
                summary.push_str(" Project configuration is unavailable.");
                if let Some(message) = data["project_configuration"]["message"].as_str() {
                    summary.push(' ');
                    summary.push_str(message);
                }
            }
            _ => {}
        }
    }
    if data["applied"] == true && data["changed"] != false {
        summary.push_str(
            " Changed entries take effect when affected agents reload their configuration.",
        );
    }
    summary.push_str(" Publication does not verify live connections or Shield enforcement.");
    Some(summary)
}

/// Make text output visible in clients while retaining binary-safe pages and cursors.
pub(super) fn logs(mut envelope: Value) -> ToolResult {
    const PREVIEW_BYTES: usize = 4096;
    let Some(bytes) = envelope["data"]["bytes"]
        .as_str()
        .and_then(|bytes| crate::workspaces::base64::decode(bytes).ok())
    else {
        return result(envelope);
    };
    let text = String::from_utf8_lossy(&bytes);
    let start = text.ceil_char_boundary(text.len().saturating_sub(PREVIEW_BYTES));
    let mut preview = String::new();
    if start > 0 {
        preview
            .push_str("[Earlier lines omitted from preview. The result contains the full page.]\n");
    }
    for ch in text[start..].chars() {
        if ch.is_control() && !matches!(ch, '\n' | '\t' | '\r') {
            preview.extend(ch.escape_default());
        } else {
            preview.push(ch);
        }
    }
    envelope["data"]["text"] = Value::String(text.into_owned());
    let mut result = result(envelope);
    if !preview.is_empty() {
        result.content.insert(0, Content::text(preview));
    }
    result
}

#[cfg(test)]
#[test]
fn logs_include_the_complete_text_page_and_preserve_byte_continuation() {
    let mut bytes = "é".repeat(2050).into_bytes();
    bytes.extend_from_slice(b"\xFF\x1b[31mready\r\n");
    let raw = crate::workspaces::base64::encode(&bytes);
    let response = logs(success(
        2,
        json!({"bytes":raw,"next_cursor":"abc","running":true}),
    ));
    let data = &response.structured_content.unwrap()["data"];
    assert_eq!(data["text"], String::from_utf8_lossy(&bytes).as_ref());
    assert_eq!(data["bytes"], raw);
    assert_eq!(data["next_cursor"], "abc");
    assert_eq!(data["running"], true);
    let content = serde_json::to_value(&response.content[0]).unwrap();
    let preview = content["text"].as_str().unwrap();
    assert!(preview.starts_with("[Earlier lines omitted"));
    assert!(preview.ends_with("�\\u{1b}[31mready\r\n"));
    let response = logs(failure(2, "log_missing", "Log unavailable."));
    assert!(response.is_error);
    assert!(response.structured_content.unwrap().get("data").is_none());
}

/// Lead with the operation being inspected, rather than its old creation attempt.
fn cleanup_summary(data: &Value) -> Option<String> {
    let workspace = &data["workspace"];
    let identity = workspace["address"]
        .as_str()
        .or_else(|| workspace["id"].as_str())?;
    if data["advisory"] == true && data["removal"]["ok"].is_boolean() {
        let state = if data["removal"]["ok"] == true {
            "available"
        } else {
            "blocked"
        };
        let mut summary = format!("Workspace {identity} removal assessment: {state}.");
        if let Some(message) = data["removal"]["error"]["message"].as_str() {
            summary.push(' ');
            summary.push_str(message);
        }
        if let Some(retained) = data["removal"]["plan"]["retained"].as_array() {
            let retained: Vec<_> = retained.iter().filter_map(Value::as_str).collect();
            if !retained.is_empty() {
                let _ = write!(summary, " Keeps {}.", retained.join(", "));
            }
        }
        return Some(summary);
    }
    let cleanup = data["operation"]
        .get("cleanup")
        .filter(|value| value.is_object())?;
    let phase = if data["operation"]["detail"] == "cleanup_partial" {
        "partially completed"
    } else {
        data["operation"]["phase"].as_str()?
    };
    let kind = if cleanup["kind"] == "reset" {
        "data reset"
    } else {
        "removal"
    };
    let mut summary = format!("Workspace {identity} {kind}: {phase}.");
    if let Some(message) = data["operation"]["message"].as_str() {
        summary.push(' ');
        summary.push_str(message);
    }
    for (resource, outcome) in cleanup["results"].as_object().into_iter().flatten().take(8) {
        if let Some(failure) = outcome["failed"]
            .as_array()
            .and_then(|failures| failures.first())
            .and_then(Value::as_str)
        {
            let _ = write!(summary, " {resource} retained: {failure}.");
        } else if let Some(reason) = outcome["kept"].as_str() {
            let _ = write!(summary, " {resource} kept: {reason}.");
        }
    }
    if let Some(removal) = workspace.get("removal").filter(|value| value.is_object()) {
        summary.push_str(" Registration removed; checkout ");
        summary.push_str(removal["checkout"].as_str().unwrap_or("unverified"));
        summary.push('.');
    }
    Some(summary)
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    #[test]
    fn setup_summary_keeps_preview_publication_and_project_readiness_separate() {
        for applied in [false, true] {
            let envelope = success(
                2,
                json!({"setup_scope":"agent_configuration","applied":applied,"changed":true,
                "project_configuration":{"state":"missing"}}),
            );
            let result = result(envelope);
            let content = serde_json::to_value(&result.content[0]).unwrap();
            let text = content["text"].as_str().unwrap();
            assert!(
                text.starts_with(if applied {
                    "Hub agent configuration published."
                } else {
                    "Hub agent configuration preview; nothing was published."
                }),
                "{text}"
            );
            assert!(
                text.contains("Project setup is incomplete: init accepts"),
                "{text}"
            );
            assert!(
                text.contains("does not verify live connections or Shield enforcement"),
                "{text}"
            );
            assert!(!result.is_error);
            assert_eq!(
                text.contains("Changed entries take effect"),
                applied,
                "{text}"
            );
        }
        assert!(setup_summary(&json!({"applied":true})).is_none());
        let removed = setup_summary(
            &json!({"setup_scope":"agent_configuration","setup_action":"remove","applied":true,
            "project_configuration":{"state":"missing"}}),
        )
        .unwrap();
        assert!(removed.starts_with("Hub's owned agent configuration entries removed."));
        assert!(!removed.contains("call init"));
    }

    #[test]
    fn unchanged_setup_and_removal_do_not_claim_publication_or_request_reload() {
        for remove in [false, true] {
            for applied in [false, true] {
                let summary = setup_summary(&json!({
                    "setup_scope":"agent_configuration", "changed":false,
                    "setup_action":if remove { "remove" } else { "publish" },
                    "applied":applied,
                }))
                .unwrap();
                assert!(summary.starts_with("Hub agent configuration is unchanged."));
                assert!(
                    !summary.contains("Changed entries take effect"),
                    "{summary}"
                );
            }
        }
    }
}
