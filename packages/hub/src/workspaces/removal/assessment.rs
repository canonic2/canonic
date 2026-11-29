//! Advisory `workspace remove --dry-run` inspection composed from existing read and preview paths.

use crate::interface::cli::Cli;
use crate::workspaces::{Action, Result, model, recovery, request};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;

/// Plans are observations only. The removal must build and confirm a
/// fresh inventory; completion/PR state is never inferred from a clean checkout.
pub(crate) fn inspect(cli: &Cli, root: &Path, selector: &str) -> Result<Value> {
    #[cfg(unix)]
    let offline = !crate::workspaces::manager_available(root);
    #[cfg(not(unix))]
    let offline = true;
    let frozen = offline
        .then(|| crate::workspaces::engine::Engine::inspection(root).map(Arc::new))
        .transpose()?;
    let observe = |action| {
        if let Some(engine) = &frozen {
            let store = crate::workspaces::engine::lock(&engine.store)?;
            crate::workspaces::inspection::inspect_state(root, &store.state, &action)
        } else {
            request(root, action, false)
        }
    };
    let workspace = observe(Action::Status {
        workspace: selector.into(),
    })?;
    let id = workspace["id"]
        .as_str()
        .ok_or_else(|| super::Error::new("protocol_frame", "workspace identity missing"))?;
    let pending = observe(Action::Recovery)?;
    let preview = |selection| -> Result<Value> {
        let action = Action::Cleanup {
            workspace: id.into(),
            selection,
            confirm: None,
            request_id: model::id()?,
        };
        if let Some(engine) = &frozen {
            engine.dispatch(action)
        } else {
            request(root, action, false)
        }
    };
    // The removal `workspace remove` makes without options, so `--confirm`
    // with this plan's digest confirms exactly this inventory.
    let planned = preview(crate::interface::cli::RemovalOptions::default().selection());
    let independent_data = if planned.is_err() {
        Some(outcome(preview(model::CleanupSelection {
            data: true,
            ..Default::default()
        })))
    } else {
        None
    };
    let checkout = workspace["checkout"]["path"]
        .as_str()
        .or_else(|| workspace["checkout"].as_str())
        .map_or_else(|| cli.root.clone(), Into::into);
    let repositories = if workspace["provider"] == "git" {
        match crate::checkout::git::repository_view(&checkout) {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(error) => json!({"ok":false,"error":error}),
        }
    } else if workspace["provider"] == "gate" {
        match crate::checkout::gate::status(&checkout) {
            Ok(data) => json!({"ok":true,"data":data}),
            Err(error) => json!({"ok":false,"error":error}),
        }
    } else {
        json!({"available":false,"reason":"Workspace uses an attached directory"})
    };
    Ok(
        json!({"workspace":workspace,"unsettled":recovery::plan(&pending, Some(id)),
        "removal":outcome(planned),"independent_data":independent_data,"repositories":repositories,
        "advisory":true,"completion":"unknown",
        "next_action":"For a workspace the user selected for removal, resolve any reported blockers and use workspace_remove for exact review and confirmation. When deciding which workspaces to remove, verify task completion and integration into the intended target first."}),
    )
}

fn outcome(result: Result<Value>) -> Value {
    match result {
        Ok(plan) => json!({"ok":true,"plan":plan}),
        Err(error) => json!({"ok":false,"error":error}),
    }
}

/// A preview and a completed coordinator must not share a completion label.
pub(crate) fn outcomes(result: &mut Value, data_selected: bool) {
    if result["confirmation_required"] == true {
        result["outcomes"] = json!({"phase":"preview","changes_applied":false});
        return;
    }
    let complete =
        result["operation"]["phase"] == "succeeded" && result["operation"]["detail"].is_null();
    result["outcomes"] = json!({
        "registration":if result["workspace"]["removal"].is_object() { "closed" } else { "unverified" },
        "checkout":if result["workspace"]["removal"]["checkout"] == "deleted" { "deleted" } else { "retained_or_unverified" },
        "data":if data_selected && complete { "cleared" } else { "retained_or_unverified" },
        "history":if result["forgotten"]["forgotten"] == true { "forgotten" } else { "retained" },
        "resource_results":result["operation"]["cleanup"]["results"],
        "history_error":result["forget_error"],
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previews_partial_cleanup_and_forgotten_history_have_distinct_outcomes() {
        let mut preview = json!({"confirmation_required":true});
        outcomes(&mut preview, true);
        assert_eq!(
            preview["outcomes"],
            json!({"phase":"preview","changes_applied":false})
        );
        let mut partial = json!({"operation":{"phase":"succeeded","detail":"cleanup_partial"},
            "workspace":{"removal":{"checkout":"deleted"}}});
        outcomes(&mut partial, true);
        assert_eq!(partial["outcomes"]["checkout"], "deleted");
        assert_eq!(partial["outcomes"]["data"], "retained_or_unverified");
        assert_eq!(partial["outcomes"]["history"], "retained");
        partial["operation"]["detail"] = Value::Null;
        partial["forgotten"] = json!({"forgotten":true});
        outcomes(&mut partial, true);
        assert_eq!(partial["outcomes"]["data"], "cleared");
        assert_eq!(partial["outcomes"]["history"], "forgotten");
    }
}
