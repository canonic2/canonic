//! Private evidence from a complete MCP tools/list exchange. Import records
//! what a server advertised at discovery time. Setup never contacts it.

mod probe;
pub(crate) use probe::{CLOSE_LIMIT, Client, Probe, ToolReply, probeable, recovery};

use super::{
    Error, Result, layout::Root, model::Connection, resolve, resolve::Server, sources::Snapshot,
};
use crate::{
    integrations::{agent_setup::Scope, mcp_project},
    interface::{cli::Cli, hash::digest},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

pub(crate) const MAX_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const MAX_TOOLS: usize = 2048;
pub(crate) const MAX_PAGES: usize = 64;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Page {
    /// The request cursor, omitted on the first request.
    cursor: Option<String>,
    tools: Vec<Value>,
    #[serde(rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    version: u32,
    connection: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    capture: Option<String>,
    tools: BTreeMap<String, String>,
}

pub(crate) fn fingerprint(mut tool: Value) -> Option<(String, String)> {
    let name = tool_name(&tool)?.to_owned();
    tool.sort_all_objects();
    Some((name, tool_hash(&tool)))
}

pub(crate) fn tool_name(tool: &Value) -> Option<&str> {
    tool["name"]
        .as_str()
        .filter(|name| super::model::valid_tool(name) && tool["inputSchema"].is_object())
}

/// The evidence hash of a tool whose object keys have been sorted.
fn tool_hash(tool: &Value) -> String {
    digest(tool.to_string().as_bytes())
}

fn read_tools(bytes: &[u8]) -> Result<BTreeMap<String, Value>> {
    check_capture_size(bytes.len())?;
    let pages = serde_json::from_slice(bytes).map_err(|_| {
        Error::invalid(
            "tool catalog",
            "pages",
            "expected a JSON array of tools/list pages",
        )
    })?;
    tools_from_pages(pages)
}

fn check_capture_size(size: usize) -> Result<()> {
    if size as u64 > MAX_BYTES {
        return Err(Error::invalid(
            "tool catalog",
            "",
            "catalog input exceeds 4 MiB",
        ));
    }
    Ok(())
}

pub(crate) fn tools_from_pages(pages: Vec<Page>) -> Result<BTreeMap<String, Value>> {
    let invalid = |message| Error::invalid("tool catalog", "pages", message);
    if pages.is_empty() || pages.len() > MAX_PAGES {
        return Err(invalid("expected between 1 and 64 pages"));
    }
    let mut tools = BTreeMap::new();
    let mut previous = None;
    let mut cursors = BTreeSet::new();
    let last = pages.len() - 1;
    for (index, page) in pages.into_iter().enumerate() {
        if page.cursor != previous
            || (index == last) != page.next_cursor.is_none()
            || page.next_cursor.as_ref().is_some_and(|cursor| {
                cursor.is_empty() || cursor.len() > 1024 || !cursors.insert(cursor.clone())
            })
        {
            return Err(invalid("the cursor chain is incomplete or repeated"));
        }
        previous = page.next_cursor;
        if tools.len() + page.tools.len() > MAX_TOOLS {
            return Err(invalid("the tool count exceeds 2048"));
        }
        for mut tool in page.tools {
            let name = tool_name(&tool)
                .map(str::to_owned)
                .ok_or_else(|| invalid("a tool has an invalid protocol name or input schema"))?;
            tool.sort_all_objects();
            if tools.insert(name, tool).is_some() {
                return Err(invalid("a protocol tool name appears more than once"));
            }
        }
    }
    Ok(tools)
}

impl Catalog {
    pub(super) fn decisions(
        &self,
        root: &Root,
        server: &Server,
        agent: Option<&str>,
    ) -> Result<BTreeMap<String, String>> {
        let target = target_name(server, agent);
        if self.connection != connection(root, server, agent) {
            return Err(Error::Stale(format!(
                "{target}: the connection changed after catalog discovery. Capture it again with `{}`",
                recovery(root, server, agent)
            )));
        }
        let exact = server.permissions.tools.keys()
            .chain(server.exposure.value.tools.iter().flatten())
            .map(|name| self.tools.get(name).map(|hash| (name.clone(), hash.clone())).ok_or_else(|| {
                Error::CapabilityUnavailable(format!("{target}: tool {name} is absent from the recorded catalog; update the permission or refresh the catalog"))
            })).collect::<Result<BTreeMap<_, _>>>()?;
        if server.permissions.default.value == super::model::DefaultDecision::Allow {
            Ok(self.tools.clone())
        } else {
            Ok(exact)
        }
    }
}

fn connection(root: &Root, server: &Server, agent: Option<&str>) -> String {
    let value = if let (Some(agent), Connection::Stdio(launch)) = (agent, &server.connection) {
        let launch = Connection::Stdio(launch.for_agent(Some(agent)).into_owned());
        json!({"server":server.id, "scope":root.scope, "agent":agent, "connection":launch.to_value()})
    } else {
        json!({"server":server.id, "scope":root.scope, "connection":server.connection.to_value()})
    };
    digest(value.to_string().as_bytes())
}

pub(super) fn uses_agent(server: &Server) -> bool {
    matches!(&server.connection, Connection::Stdio(launch) if launch.uses_agent())
}

pub(super) type Key<'a> = (&'a str, Option<&'a str>);

pub(super) fn key<'a>(server: &'a Server, host: &'a str) -> Key<'a> {
    (&server.id, uses_agent(server).then_some(host))
}

pub(super) fn target_name(server: &Server, agent: Option<&str>) -> String {
    agent.map_or_else(
        || server.id.clone(),
        |agent| format!("{} on {agent}", server.id),
    )
}

fn targets_agent(server: &Server, agent: &str) -> bool {
    server
        .agents
        .requested
        .value
        .as_ref()
        .is_none_or(|targets| targets.iter().any(|target| target == agent))
}

fn select_agent<'a>(
    root: &Root,
    server: &Server,
    agent: Option<&'a str>,
) -> Result<Option<&'a str>> {
    match (uses_agent(server), agent) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(Error::InvalidSelection(format!(
            "{}: use --agent (MCP: agent) only for stdio launches that pass `{{agent}}`",
            server.id
        ))),
        (true, None) => Err(Error::InvalidSelection(format!(
            "{}: this stdio launch passes `{{agent}}`. Specify --agent <name> (MCP: agent).",
            server.id
        ))),
        (true, Some(agent)) => {
            super::commands::known_agent(root, agent)?;
            if !targets_agent(server, agent) {
                return Err(Error::InvalidSelection(format!(
                    "{}: {agent} is outside this server's configured agent targets",
                    server.id
                )));
            }
            Ok(Some(agent))
        }
    }
}

/// Only the canonical Hub launch can use the inventory built into this binary.
pub(super) fn standard_hub(root: &Root, server: &Server) -> bool {
    use super::{
        layout::Scope,
        model::{Argument, Connection, Cwd},
    };
    let Connection::Stdio(launch) = &server.connection else {
        return false;
    };
    server.id == "hub"
        && launch.cwd == Cwd::Project
        && launch.env.is_empty()
        && launch.inherit_env
        && matches!(launch.args.as_slice(), [Argument::Literal(mcp), Argument::Literal(serve)] if mcp == "mcp" && serve == "serve")
        && match root.scope {
            Scope::Project => launch.command == "hub",
            Scope::User => {
                std::env::current_exe().is_ok_and(|exe| exe == Path::new(&launch.command))
            }
        }
}

pub(super) fn bundled(root: &Root, server: &Server) -> Result<Option<Catalog>> {
    if !standard_hub(root, server) {
        return Ok(None);
    }
    let catalog =
        crate::interface::mcp::catalog::catalog().map_err(|error| Error::Other(error.into()))?;
    let tools = catalog
        .tools()
        .iter()
        .map(|tool| {
            let mut value =
                serde_json::to_value(tool).map_err(|error| Error::Other(error.into()))?;
            value.sort_all_objects();
            Ok((tool.name.clone(), tool_hash(&value)))
        })
        .collect::<Result<_>>()?;
    Ok(Some(Catalog {
        version: 1,
        connection: connection(root, server, None),
        capture: None,
        tools,
    }))
}

fn folder(root: &Root) -> PathBuf {
    root.state().join("tool-catalogs")
}

pub(super) fn path(root: &Root, id: &str) -> PathBuf {
    folder(root).join(format!("{id}.json"))
}

pub(super) fn path_for(root: &Root, id: &str, agent: Option<&str>) -> PathBuf {
    // Server IDs cannot contain dots, so scoped names cannot collide with
    // another server's shared catalog. Agent IDs come from the host catalog.
    agent.map_or_else(
        || path(root, id),
        |agent| folder(root).join(format!("{id}.{agent}.json")),
    )
}

/// Copies the project's recorded evidence into a checkout Hub just created, so
/// it derives the tool reviews the project approved. Publication into the
/// checkout still requires every derived review to equal the project's
/// receipts. Returns the copied paths.
///
/// Only servers the checkout resolves are read, by ID, so retired evidence in
/// the project never crowds out a current server. Only evidence recorded for
/// the checkout's own connection is copied: a branch that changed a server's
/// connection under the same ID needs its own catalog review, which a copied
/// stale record would turn into a publication failure. Evidence the checkout
/// already has is kept. Evidence that cannot be read, decoded or written
/// safely is skipped, so creation still succeeds and setup reports the
/// review the checkout needs, as it would without evidence.
pub(super) fn seed(project: &Root, destination: &Root) -> Vec<PathBuf> {
    let Ok(effective) =
        Snapshot::capture(destination).and_then(|snapshot| resolve::resolve(snapshot.with_hub()))
    else {
        return Vec::new();
    };
    effective
        .servers
        .iter()
        .flat_map(|(id, server)| {
            let agents = if uses_agent(server) {
                crate::integrations::hosts::SURFACES
                    .iter()
                    .filter(|host| targets_agent(server, host.id))
                    .map(|host| Some(host.id))
                    .collect()
            } else {
                vec![None]
            };
            agents.into_iter().filter_map(move |agent| {
                let relative = path_for(project, id, agent);
                let bytes = read(project, &relative).ok().flatten()?;
                if decode(&bytes).ok()?.connection != connection(destination, server, agent) {
                    return None;
                }
                let target = mcp_project::checked(&destination.path, &relative).ok()?;
                if target.symlink_metadata().is_ok() {
                    return None;
                }
                super::publication::state::prepare(destination).ok()?;
                mcp_project::publish_bounded(
                    &destination.path,
                    &relative,
                    &bytes,
                    false,
                    MAX_BYTES,
                )
                .ok()?;
                Some(relative)
            })
        })
        .collect()
}

pub(super) fn decode(bytes: &[u8]) -> Result<Catalog> {
    let catalog: Catalog = serde_json::from_slice(bytes).map_err(|_| {
        Error::invalid(
            "tool catalog",
            "",
            "the private catalog is unreadable; import it again",
        )
    })?;
    if catalog.version != 1 || catalog.tools.len() > MAX_TOOLS {
        return Err(Error::invalid(
            "tool catalog",
            "",
            "unsupported private catalog version or size",
        ));
    }
    Ok(catalog)
}

pub(super) fn read(root: &Root, path: &std::path::Path) -> Result<Option<Vec<u8>>> {
    mcp_project::read_bounded(&root.path, path, MAX_BYTES).map_err(Error::Other)
}

fn configured_server(
    cli: &Cli,
    scope: Scope,
    id: &str,
    missing_context: &str,
) -> Result<(Snapshot, Server)> {
    let root = super::commands::root_for(cli, scope)?;
    let mut effective = resolve::resolve(Snapshot::capture(&root)?.with_hub())?;
    let server = effective.servers.remove(id).ok_or_else(|| {
        Error::InvalidSelection(format!("No MCP server named {id}{missing_context}"))
    })?;
    Ok((effective.snapshot, server))
}

/// Inspect names from the current evidence without contacting the server.
pub(crate) fn inspect(
    cli: &Cli,
    scope: Scope,
    id: &str,
    agent: Option<&str>,
    cursor: Option<&str>,
    limit: Option<u64>,
) -> Result<Value> {
    use canonic_mcp_kit::page::{Limits, Position, Scope, digest};
    let page_error =
        |error: canonic_mcp_kit::page::Error| Error::InvalidSelection(error.to_string());
    let limit = Limits::STANDARD.limit(limit).map_err(page_error)?.get();
    let (snapshot, server) = configured_server(cli, scope, id, "")?;
    let root = snapshot.root;
    let agent = select_agent(&root, &server, agent)?;
    let captured = read(&root, &path_for(&root, id, agent))?;
    let (catalog, evidence) = if let Some(catalog) = bundled(&root, &server)? {
        (Some(catalog), "bundled")
    } else if let Some(bytes) = &captured {
        let catalog = decode(bytes)?;
        if catalog.connection == connection(&root, &server, agent) {
            (Some(catalog), "recorded")
        } else {
            (None, "stale")
        }
    } else {
        (None, "missing")
    };
    let mut report = json!({"server":id,"scope":root.scope,"evidence":evidence,"tools":null,"items":[],"next_cursor":null});
    if let Some(agent) = &agent {
        report["agent"] = json!(agent);
    }
    let Some(catalog) = catalog else {
        if cursor.is_some() {
            return Err(page_error(canonic_mcp_kit::page::Error::InvalidCursor));
        }
        return Ok(report);
    };
    let key = if let Some(agent) = agent {
        json!([root.path, root.source, root.scope, id, agent])
    } else {
        json!([root.path, root.source, root.scope, id])
    };
    let manifest = serde_json::to_vec(&catalog).map_err(|error| Error::Other(error.into()))?;
    let scope = Scope::offset(
        "mcp_catalog_show",
        digest(key.to_string().as_bytes()),
        digest(&manifest),
    );
    let count = u64::try_from(catalog.tools.len()).expect("bounded tool count");
    let offset = if let Some(cursor) = cursor {
        match scope.decode(cursor).map_err(page_error)? {
            Position::Offset(offset) if offset < count => offset,
            _ => return Err(page_error(canonic_mcp_kit::page::Error::InvalidCursor)),
        }
    } else {
        0
    };
    let items: Vec<_> = catalog
        .tools
        .keys()
        .skip(usize::try_from(offset).expect("bounded offset"))
        .take(usize::try_from(limit).expect("bounded limit"))
        .collect();
    let next = offset + u64::try_from(items.len()).expect("bounded tool count");
    report["tools"] = json!(count);
    report["items"] = json!(items);
    if next < count {
        report["next_cursor"] = json!(scope.encode(&Position::Offset(next)).map_err(page_error)?);
    }
    Ok(report)
}

/// Capture operator-supplied results from an already authorized discovery.
/// This changes evidence only. Subsequent publication requires its own review.
#[cfg(test)]
pub(crate) fn save(root: &Root, server: &Server, bytes: &[u8]) -> Result<Value> {
    save_tools(root, server, None, &read_tools(bytes)?)
}

fn save_tools(
    root: &Root,
    server: &Server,
    agent: Option<&str>,
    tools: &BTreeMap<String, Value>,
) -> Result<Value> {
    let catalog = Catalog {
        version: 1,
        connection: connection(root, server, agent),
        capture: Some(crate::integrations::mcp_config::bridge::new_project_id()?),
        tools: tools
            .iter()
            .map(|(name, tool)| (name.clone(), tool_hash(tool)))
            .collect(),
    };
    let payload = serde_json::to_vec(&catalog).map_err(|error| Error::Other(error.into()))?;
    super::publication::state::prepare(root)?;
    mcp_project::publish_bounded(
        &root.path,
        &path_for(root, &server.id, agent),
        &payload,
        true,
        MAX_BYTES,
    )
    .map_err(Error::Other)?;
    let mut report = json!({"server":server.id, "scope":root.scope, "tools":catalog.tools.len(), "catalog_recorded":true});
    if let Some(agent) = agent {
        report["agent"] = json!(agent);
    }
    Ok(report)
}

pub(crate) fn record(
    cli: &Cli,
    scope: Scope,
    id: &str,
    agent: Option<&str>,
    from: &Path,
) -> Result<Value> {
    use crate::integrations::agent_setup::storage;

    let (snapshot, server) = configured_server(cli, scope, id, " in this Hub configuration")?;
    let agent = select_agent(&snapshot.root, &server, agent)?;
    let from = std::path::absolute(from)?;
    // Resolve OS aliases such as macOS /var for the containing directory.
    // Agent Kit still refuses a symlink at the selected file itself.
    let (Some(directory), Some(name)) = (from.parent(), from.file_name()) else {
        return Err(Error::InvalidSelection(
            "Select a regular catalog file".into(),
        ));
    };
    let from = directory.canonicalize()?.join(name);
    let bytes = storage::read_file(&from)
        .map_err(|error| Error::Other(error.into()))?
        .map(|(bytes, _)| bytes)
        .ok_or_else(|| {
            Error::InvalidSelection("The selected catalog file does not exist".into())
        })?;
    save_reviewed(&snapshot, &server, agent, || read_tools(&bytes), None)
}

pub(crate) fn human(data: &Value) -> String {
    use std::fmt::Write as _;
    let server = data["server"].as_str().unwrap_or_default();
    let scope = data["scope"].as_str().unwrap_or_default();
    let summary = if let Some(count) = data["tools"].as_u64() {
        let tools = if count == 1 { "tool" } else { "tools" };
        let prefix = if data["catalog_recorded"] == true {
            "Recorded "
        } else {
            ""
        };
        format!("{prefix}{count} {tools}")
    } else {
        match data["evidence"].as_str() {
            Some("stale") => "Catalog needs to be refreshed".into(),
            _ => "No catalog recorded".into(),
        }
    };
    let agent = data["agent"]
        .as_str()
        .map_or_else(String::new, |agent| format!(" · {agent}"));
    let mut output = format!("MCP catalog · {server}{agent} · {scope} scope\n{summary}");
    for name in data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        let _ = write!(output, "\n  {name}");
    }
    output
}

fn save_reviewed(
    snapshot: &Snapshot,
    server: &Server,
    agent: Option<&str>,
    tools: impl FnOnce() -> Result<BTreeMap<String, Value>>,
    shared: Option<&super::model::RouteReference>,
) -> Result<Value> {
    let root = &snapshot.root;
    let destination = root.path.join(path_for(root, &server.id, agent));
    let shared_path = shared.map(|_| {
        root.path
            .join(crate::integrations::workspace_mcp::catalog::path(
                &server.id,
            ))
    });
    let environment = super::publication::Environment::native()?;
    let _locks = super::publication::lock(
        root,
        std::iter::once(destination.as_path()).chain(shared_path.as_deref()),
        &environment,
        false,
    )?;
    super::publication::unresolved(root)?;
    snapshot.revalidate()?;
    let tools = tools()?;
    let mut report = save_tools(root, server, agent, &tools)?;
    if let Some(route) = shared {
        let snapshot = crate::integrations::workspace_mcp::catalog::Snapshot::from_tools(
            &server.id, route, tools,
        );
        report["shared_catalog"] = json!(snapshot.save(&root.path)?);
    }
    Ok(report)
}
