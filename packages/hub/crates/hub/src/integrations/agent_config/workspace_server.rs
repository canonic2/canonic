//! Reviewed authoring and publication of a workspace MCP server.

use super::{
    Error, Result,
    catalog::{Client, tools_from_pages},
    commands, layout, model, publication, sources, yaml,
};
use crate::{
    integrations::{agent_setup::Scope, mcp_options::Cancelled, mcp_project, workspace_mcp},
    interface::cli::{Cli, SetupArgs, WorkspaceMcpAdd},
};
use serde_json::json;

pub(crate) fn add(cli: &Cli, args: &WorkspaceMcpAdd) -> Result<serde_json::Value> {
    if !args.yes && !commands::interactive(cli.json) {
        return Err(Error::ConfirmationRequired(
            "Run `hub mcp add` in a terminal to review publication, or repeat it with --yes for an unattended add that grants no new permissions".into(),
        ));
    }
    let root = commands::root_for(cli, Scope::Project)?;
    if root.source != std::path::Path::new(layout::SOURCE) || !layout::valid_id(&args.server) {
        return Err(Error::InvalidSelection(
            "Use a lowercase MCP server ID in a project configured under .hub".into(),
        ));
    }
    let definition = root.definition(layout::Layer::Shared, &args.server);
    let name = definition.to_string_lossy();
    let route = model::RouteReference {
        owner: model::RouteOwner::Hub,
        route: args.route.clone(),
        path: args.path.clone(),
        fallback_url: None,
        catalog: true,
        start: if args.start_on_call {
            model::RouteStart::OnCall
        } else {
            model::RouteStart::Explicit
        },
    };
    route.validate(&name)?;
    let existing = sources::read(&root.path, &definition)?;
    check_definition(existing.as_ref(), &route, &name)?;
    if args.yes && args.start_on_call && existing.is_none() {
        return Err(Error::ConfirmationRequired(
            "Future workspace startup needs review. Run `hub mcp add` in a terminal without --yes."
                .into(),
        ));
    }
    let snapshot = workspace_mcp::catalog::Snapshot::read(&root.path, &args.server, &route).ok();
    let saved_sources = existing.is_none() || snapshot.is_none();
    if saved_sources {
        let captured = snapshot
            .is_none()
            .then(|| capture_catalog(&root, &route, args, cli.json))
            .transpose()?;
        let destinations = [
            root.path.join(&definition),
            root.path.join(workspace_mcp::catalog::path(&args.server)),
        ];
        let environment = publication::Environment::native()?;
        let _locks = publication::lock(
            &root,
            destinations.iter().map(std::path::PathBuf::as_path),
            &environment,
            false,
        )?;
        publication::unresolved(&root)?;
        if sources::read(&root.path, &definition)? != existing {
            return Err(Error::Stale(format!(
                "{name} changed during catalog capture"
            )));
        }
        if let Some(snapshot) = captured {
            snapshot.save(&root.path).map_err(Error::Other)?;
        }
        if existing.is_none() {
            let yaml = serde_saphyr::to_string(&json!({
                "schema_version":1,"connection":{"transport":"http","url":route}
            }))
            .map_err(|error| Error::Other(error.into()))?;
            mcp_project::publish_bounded(
                &root.path,
                &definition,
                yaml.as_bytes(),
                false,
                yaml::MAX_FILE as u64,
            )
            .map_err(Error::Other)?;
            let written = sources::read(&root.path, &definition)?;
            check_definition(written.as_ref(), &route, &name)?;
        }
    }
    let mut result = commands::setup(
        cli,
        &SetupArgs {
            agents: args.agents.clone(),
            servers: vec![args.server.clone()],
            yes: args.yes,
            ..SetupArgs::default()
        },
    )
    .map_err(|error| {
        if saved_sources && matches!(&error, Error::Other(inner) if inner.is::<Cancelled>()) {
            Error::Other(
                Cancelled("Publication cancelled. The shared definition and catalog are saved.")
                    .into(),
            )
        } else {
            error
        }
    })?;
    result["workspace_mcp"] = json!({"server":args.server,"definition":definition,"catalog":workspace_mcp::catalog::path(&args.server)});
    Ok(result)
}

fn capture_catalog(
    root: &layout::Root,
    route: &model::RouteReference,
    args: &WorkspaceMcpAdd,
    json_output: bool,
) -> Result<workspace_mcp::catalog::Snapshot> {
    let endpoint = workspace_mcp::capture_endpoint(&root.path, route, args.start, |target| {
        if !args.yes {
            commands::confirm(
                &format!("Start the target to capture {}?", args.server),
                &json!({"root":root.path,"changes":[format!(
                    "Hub may start {} and its dependencies in {} for discovery.",
                    target.name, target.address
                )]}),
                json_output,
            )?;
        }
        Ok(())
    })
    .map_err(Error::Other)?;
    let mut client = Client::workspace(&endpoint);
    let pages = client.collect();
    client.finish();
    let tools = tools_from_pages(pages?)?;
    Ok(workspace_mcp::catalog::Snapshot::from_tools(
        &args.server,
        route,
        tools,
    ))
}

fn check_definition(
    source: Option<&sources::Source>,
    route: &model::RouteReference,
    name: &str,
) -> Result<()> {
    if let Some(source) = source {
        let definition = model::server_source(&source.bytes, name, model::Origin::Shared)?;
        if definition.enabled == Some(false) || definition.connection.route() != Some(route) {
            return Err(Error::OwnershipConflict(format!(
                "{name} already defines a different server. Select a new ID or edit the existing definition."
            )));
        }
    }
    Ok(())
}
