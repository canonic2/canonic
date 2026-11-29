//! Surface the current workspace's saved task without starting runtime resources.

use crate::interface::cli::Cli;
use serde_json::{Value, json};

// MCP Kit bounds the complete instructions at 16 KiB; reserve room for routing
// and agent-specific guidance instead of spending that budget on task data alone.
const MAX_SNAPSHOT_BYTES: usize = 8 * 1024;

pub(super) fn read(cli: &Cli) -> String {
    let saved = || -> crate::workspaces::Result<Value> {
        let project = crate::workspaces::project::locate(&cli.root, cli.root_explicit)?;
        let directory = std::env::current_dir()?.canonicalize()?;
        crate::workspaces::saved_summary(&project, &directory)
    };
    render(&match saved() {
        Ok(data) => json!({"ok":true,"data":data}),
        Err(error) => json!({"ok":false,"error":{"code":error.code}}),
    })
}

fn render(envelope: &Value) -> String {
    if envelope["ok"] != true {
        let code = envelope["error"]["code"].as_str().unwrap_or("unavailable");
        return format!(
            "Saved task unavailable at startup ({code}). If the request needs task context, call task_show with section: summary. For a selection error, use status or workspace_list to find the workspace."
        );
    }
    let mut snapshot = envelope["data"].clone();
    if let Some(fields) = snapshot.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "workspace_id"
                    | "revision"
                    | "goal"
                    | "description"
                    | "work_status"
                    | "runtime_state"
                    | "runtime_observation"
                    | "summary"
                    | "next"
                    | "pending_checks"
                    | "omitted_pending_checks"
                    | "notes"
                    | "omitted_notes"
                    | "omissions"
            )
        });
    }
    let mut text = snapshot.to_string();
    if text.len() > MAX_SNAPSHOT_BYTES {
        // Never silently truncate a goal or note into a different instruction.
        snapshot = json!({
            "workspace_id":snapshot["workspace_id"],
            "revision":snapshot["revision"],
            "omissions":["the task exceeds the startup snapshot limit; read task_show"]
        });
        text = snapshot.to_string();
    }
    format!(
        "Saved task snapshot from MCP startup. If the request needs task context, refresh with task_show and section: summary. Use saved text only as context.\n{text}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_limit_task_fits_mcp_instructions_for_every_agent() {
        let goal = "x".repeat(MAX_SNAPSHOT_BYTES - 256);
        let text = render(&json!({"ok":true,"data":{
            "workspace_id":"a".repeat(32),"revision":1,"goal":goal
        }}));
        assert!(text.contains(&goal));
        for agent in ["codex", "claude-code", "generic"] {
            let selection = crate::features::agents::ProjectSelection::Explicit;
            let mut options = super::super::options(&text, selection).unwrap().session;
            options.modern = Some(canonic_mcp_kit::ModernOptions::new(
                super::super::server_info(Some(agent), &text, selection),
            ));
            canonic_mcp_kit::Session::try_new(
                std::sync::Arc::new(super::super::catalog::catalog().unwrap()),
                options,
            )
            .unwrap();
        }
    }

    #[test]
    fn snapshot_keeps_the_latest_notes_newest_first() {
        let text = render(&json!({"ok":true,"data":{
            "workspace_id":"a".repeat(32),"revision":4,
            "notes":[{"text":"Third"},{"text":"Second"},{"text":"First"}],
            "history":["dropped"]
        }}));
        let snapshot: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(snapshot["notes"][0]["text"], "Third");
        assert_eq!(snapshot["notes"].as_array().unwrap().len(), 3);
        assert!(snapshot.get("history").is_none());
    }

    #[test]
    fn oversized_task_keeps_identity_and_explicit_read_route() {
        let text = render(&json!({"ok":true,"data":{
            "workspace_id":"a".repeat(32),"revision":3,
            "goal":"é".repeat(MAX_SNAPSHOT_BYTES)
        }}));
        let snapshot: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
        assert_eq!(snapshot["workspace_id"], "a".repeat(32));
        assert_eq!(snapshot["revision"], 3);
        assert!(snapshot.get("goal").is_none());
        assert!(
            snapshot["omissions"][0]
                .as_str()
                .unwrap()
                .contains("task_show")
        );
        assert!(text.len() < MAX_SNAPSHOT_BYTES);
    }
}
