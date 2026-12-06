//! Read-only review for host-owned process secret grants.

use super::cli::{Cli, SecretApproval};
use crate::{
    execution::secrets::approvals::Review,
    features::configuration::{self, secrets::Suggestion},
    workspaces::{Error, Result, project},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write as _, path::Path};

pub(crate) fn run(cli: &Cli, options: &SecretApproval) -> Result<Value> {
    let (location, project_id, suggestion) = selected(cli, &options.name)?;
    let review = Review::load(&location.root, &project_id, &options.name, suggestion)?;
    let mut view = review.view();
    if options.dry_run {
        return Ok(view);
    }
    let explicit_auth = options.doppler_cli.is_some() || options.keychain_entry.is_some();
    if view["approved"] == true && !explicit_auth {
        view["outcome"] = json!("already_approved");
        return Ok(view);
    }
    Err(Error::new(
        "secret_grant_host_approval",
        "saving this grant requires a trusted approval host. Use --dry-run to inspect it, or configure a host-owned grant in ~/.hub/process-secrets.yml and reference it without a project suggestion",
    ))
}

fn selected(cli: &Cli, name: &str) -> Result<(project::Location, String, Suggestion)> {
    let location = project::locate(&cli.root, cli.root_explicit)?;
    let state = crate::workspaces::storage::Store::snapshot(&location.state)?;
    let workspace_id = crate::workspaces::select_registered(&state, checkout(&location))?;
    let workspace = &state.workspaces[&workspace_id];
    let project_id = state
        .projects
        .get(&workspace.project_id)
        .filter(|project| project.source.path == location.root)
        .map(|project| project.id.clone())
        .ok_or_else(|| {
            Error::new(
                "secret_grant_project",
                "the checkout has no matching project registration",
            )
        })?;
    let config =
        configuration::load_at(checkout(&location), cli.config.as_deref(), &BTreeMap::new())
            .map_err(|error| Error::new("secret_configuration", error.to_string()))?;
    let suggestion = config
        .recipe
        .secret_grants
        .get(name)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                "secret_grant",
                "the selected checkout has no suggestion for this grant under secret_grants",
            )
        })?;
    Ok((location, project_id, suggestion))
}

fn checkout(location: &project::Location) -> &Path {
    location
        .linked_checkout
        .as_ref()
        .map_or(location.root.as_path(), |checkout| checkout.path.as_path())
}

pub(crate) fn human(data: &Value) -> String {
    let title = match data["outcome"].as_str() {
        Some("already_approved") => "Host already approved",
        _ if data["approved"] == true => "Host approval covers",
        _ => "Host approval required for",
    };
    let mut out = format!("{title} {} in {}\n", data["grant"], data["project"]);
    if data["source_changed"] == true {
        writeln!(out, "Previous provider {}", data["previous_provider"]).expect("write string");
    }
    writeln!(out, "Provider {}", data["provider"]).expect("write string");
    let added = data["added_destinations"]
        .as_array()
        .filter(|_| data["previous_provider"].is_object());
    for destination in data["destinations"].as_array().into_iter().flatten() {
        let marker = if added.is_some_and(|added| added.contains(destination)) {
            '+'
        } else {
            ' '
        };
        destination_line(&mut out, marker, destination);
    }
    for destination in data["removed_destinations"]
        .as_array()
        .into_iter()
        .flatten()
    {
        destination_line(&mut out, '-', destination);
    }
    out.trim_end().to_owned()
}

fn destination_line(out: &mut String, marker: char, destination: &Value) {
    let target = destination["target"].as_str().unwrap_or_default();
    let mut path = target.to_owned();
    if let Some(member) = destination["member"].as_str() {
        write!(path, "/{member}").expect("write string");
    }
    if let Some(file) = destination["file"].as_str() {
        write!(path, "/file/{file}").expect("write string");
    }
    writeln!(
        out,
        "  {marker} {}/{}",
        crate::escape_controls(&path),
        destination["variable"]
            .as_str()
            .map_or_else(String::new, crate::escape_controls)
    )
    .expect("write string");
}
