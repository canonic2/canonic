//! Surface the current workspace's saved task without starting runtime resources.

use serde_json::{Value, json};

// Discovery is repeated by hosts in tool context. Never include notes,
// transcripts or a partial goal as a substitute for current task context.
const MAX_SNAPSHOT_BYTES: usize = 512;

pub(super) fn render(snapshot: &Value) -> String {
    let mut text = snapshot.to_string();
    if text.len() > MAX_SNAPSHOT_BYTES {
        text = json!({
            "workspace_id":snapshot["workspace_id"],
            "revision":snapshot["revision"],
            "omissions":["goal available through task_show"]
        })
        .to_string();
    }
    format!("Saved at startup; task_show returns current task context.\n{text}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn near_limit_task_fits_mcp_instructions_for_every_agent() {
        let goal = "x".repeat(MAX_SNAPSHOT_BYTES - 256);
        let text = render(&json!({
            "workspace_id":"a".repeat(32),"revision":1,"goal":goal
        }));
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
    fn oversized_task_keeps_identity_and_explicit_read_route() {
        let text = render(&json!({
            "workspace_id":"a".repeat(32),"revision":3,
            "goal":"é".repeat(MAX_SNAPSHOT_BYTES)
        }));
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
