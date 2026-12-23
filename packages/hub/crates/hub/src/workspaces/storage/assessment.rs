//! Read-only findings about project state and recorded folders. Folders are
//! named by path: a missing one is reported with its location relative to the
//! project and the way to fix it. Nothing here searches, guesses or rebinds.

use super::{Error, Format, Path, Result, Store, VERSION, format_at};
use serde_json::{Value, json};

/// Findings for one workspace's recorded folders.
pub(crate) fn workspace(
    root: &Path,
    workspace: &crate::workspaces::model::Workspace,
    arguments: Option<&crate::workspaces::model::Attach>,
) -> Vec<Value> {
    let canonical = root.canonicalize().unwrap_or_else(|_| root.to_owned());
    let root = canonical.as_path();
    let project = crate::workspaces::project::root_of(root);
    let mut entries = vec![(workspace.checkout.path.clone(), "checkout")];
    if workspace.data_receipt.is_some() {
        entries.push((root.join("workspaces").join(&workspace.data_id), "data"));
    }
    for binding in workspace.paths.values() {
        entries.push((binding.path.clone(), "path"));
    }
    let mut findings = Vec::new();
    for (path, field) in entries {
        let missing = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => continue,
            Ok(_) => false,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        };
        if missing
            && field == "checkout"
            && workspace
                .removal
                .as_ref()
                .is_some_and(|removal| removal.checkout == "deleted")
        {
            continue;
        }
        let relative = super::portable(project, &path);
        let quoted = crate::interface::output::shell_quote(&workspace.id);
        let managed = arguments.is_some_and(|arguments| {
            arguments.git.is_some()
                || arguments
                    .gate
                    .as_ref()
                    .is_some_and(|intent| intent.parent.is_some())
        });
        let next_actions = match (missing, field) {
            (true, "checkout") => json!([
                {"action":"move_back","path":relative,
                 "message": if managed {
                     "Move the checkout back to this location (a relative path starts at the project), or move the project so the checkout is there again."
                 } else {
                     "Move the checkout back to this location (a relative path starts at the project), move the project so the checkout is there again, or attach it from its new path under this workspace's name."
                 }},
                {"command":crate::workspaces::project::command(root, &format!("workspace remove -w {quoted}")),
                 "tool":"workspace_remove","arguments":{"workspace":workspace.id},
                 "confirmation_required":true,
                 "prerequisites": if managed {
                     "Inspect and confirm the removal, which deletes the missing checkout's stale registration, merged branches and data; absence alone does not prove deletion completed."
                 } else {
                     "Project state writes must be verified and the removal rules must pass. The attached folder is never deleted; Hub's data for it is, after confirmation."
                 }}
            ]),
            _ => json!([
                {"action":"restore_directory","path":relative,
                 "message":"Restore a directory at this location (a relative path starts at the project); Hub does not search for it elsewhere."}
            ]),
        };
        findings.push(json!({
            "code": if missing { "path_missing" } else { "path_not_directory" },
            "scope":"workspace","workspace_id":workspace.id,"project_id":workspace.project_id,
            "field":field,"path":path,"relative_path":relative,
            "assessment": if missing { "missing" } else { "unavailable" },
            "message": format!("{field} not found at {}", relative.display()),
            "blocked_actions":["selected_resource_effects"],"next_actions":next_actions}));
    }
    findings
}

/// Project-level findings: earlier-format state that the next write converts.
pub(crate) fn diagnostics(root: &Path) -> Result<Vec<Value>> {
    let findings = format_findings(root)?;
    if root.exists() {
        Store::snapshot(root)?;
    }
    Ok(findings)
}

fn format_findings(root: &Path) -> Result<Vec<Value>> {
    if !root.exists() {
        return Ok(Vec::new());
    }
    super::private_directory(root)?;
    // State no manager has initialized has no format to convert.
    if !root.join("format.json").try_exists()? {
        return Ok(Vec::new());
    }
    Ok(pending(root, &format_at(root)?).into_iter().collect())
}

fn pending(root: &Path, format: &Format) -> Option<Value> {
    (format.version != VERSION).then(|| {
        json!({"code":"state_migration_pending","scope":"project","root_id":format.root_id,
            "path":root,"assessment":"unverified","blocked_actions":[],
            "next_actions":[{"command":crate::workspaces::project::command(root, "manager start"),
                "description":"Start the project manager to convert saved metadata. Recipe services are started only by an explicit run."}],
            "message":"The next ordinary Hub write automatically converts this project state while preserving saved work."})
    })
}

/// Adds the format finding after a command has obtained its result.
pub(crate) fn decorate(root: &Path, value: &mut Value) -> Result<()> {
    let mut findings = format_findings(root)?;
    if let Some(existing) = value["diagnostics"].as_array() {
        findings.extend(existing.iter().cloned());
    }
    if !findings.is_empty() && value.is_object() {
        value["diagnostics"] = json!(findings);
    }
    Ok(())
}

/// Planning bodies the current record set keeps for `workspace`.
pub(crate) fn pinned_bodies(
    root: &Path,
    workspace: &str,
) -> Result<std::collections::BTreeSet<String>> {
    let format = format_at(root)?;
    let Some(id) = format.repair_id else {
        return Ok(std::collections::BTreeSet::new());
    };
    let pins: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        super::decode(&super::read(&super::state_path(
            root,
            &format!("state-sets/{id}/content-pins.json"),
        )?)?)?;
    Ok(pins.get(workspace).cloned().unwrap_or_default())
}

/// A private receipt file inside project state.
pub(crate) fn receipt<T: serde::de::DeserializeOwned>(root: &Path, path: &Path) -> Result<T> {
    if !path.starts_with(root) {
        return Err(Error::new(
            "path_identity",
            "receipt is outside project state",
        ));
    }
    super::decode(&super::read(path)?)
}
