//! Explicit, bounded discovery against an already configured MCP server: an
//! anonymous Streamable HTTP endpoint, a workspace route, or a stdio
//! launch Hub starts as the agents would and stops after discovery.

mod stdio;

use super::{
    MAX_BYTES, MAX_PAGES, Page, Server, check_capture_size, configured_server, save_reviewed,
    select_agent, target_name, tools_from_pages,
};
use crate::integrations::{
    agent_config::{
        Error, Result,
        layout::{self, Root},
        model::{Argument, Auth, Connection, Cwd, HttpUrl},
        sources::Snapshot,
    },
    agent_setup::Scope,
    mcp_auth::http::localhost_addresses,
    workspace_mcp,
};
use crate::interface::cli::Cli;
use canonic_mcp_kit::modern;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{self, BufRead, BufReader, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use ureq::unversioned::{
    resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
    transport::{DefaultConnector, NextTimeout},
};

const TIME_LIMIT: Duration = Duration::from_secs(15);
const TOOL_CALL_LIMIT: Duration = Duration::from_secs(60);
pub(crate) const CLOSE_LIMIT: Duration = Duration::from_secs(1);

pub(crate) struct Probe {
    snapshot: Snapshot,
    server: Server,
    target: Target,
    agent: Option<String>,
}

enum Target {
    Literal(url::Url),
    Route(workspace_mcp::Binding),
    /// Started from this checkout, as its agents start it.
    Stdio(PathBuf),
}

/// What direct discovery can reach for this connection, without contacting it.
enum Kind {
    Literal(url::Url),
    Route,
    Stdio,
}

fn kind(root: &Root, server: &Server) -> Option<Kind> {
    match &server.connection {
        Connection::Stdio(_) => Some(Kind::Stdio),
        Connection::Http(http) if matches!(http.auth, Auth::None) && http.headers.is_empty() => {
            match &http.url {
                HttpUrl::Literal(endpoint) => {
                    let url = url::Url::parse(endpoint).ok()?;
                    let loopback = match url.host() {
                        Some(url::Host::Ipv4(address)) => address.is_loopback(),
                        Some(url::Host::Ipv6(address)) => address.is_loopback(),
                        _ => false,
                    };
                    ((url.scheme() == "https" || url.scheme() == "http" && loopback)
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.query().is_none()
                        && url.fragment().is_none())
                    .then_some(Kind::Literal(url))
                }
                HttpUrl::Route(route) => (root.scope == layout::Scope::Project
                    && (!route.catalog || root.source == Path::new(layout::SOURCE)))
                .then_some(Kind::Route),
            }
        }
        Connection::Http(_) => None,
    }
}

/// Whether `hub mcp catalog probe` can reach this connection directly.
pub(crate) fn probeable(root: &Root, server: &Server) -> bool {
    kind(root, server).is_some()
}

/// The command that records this server's catalog: direct discovery where
/// Hub can reach the connection, otherwise an imported capture.
pub(crate) fn recovery(root: &Root, server: &Server, agent: Option<&str>) -> String {
    use crate::interface::output::shell_quote;
    let (verb, suffix) = if probeable(root, server) {
        ("probe", "")
    } else {
        ("import", " --from FILE")
    };
    let id = shell_quote(&server.id);
    let agent = agent.map_or_else(String::new, |agent| {
        format!(" --agent {}", shell_quote(agent))
    });
    match root.scope {
        layout::Scope::Project => format!(
            "hub --project {} --agent-config {} mcp catalog {verb} {id}{agent}{suffix}",
            shell_quote(&root.path.to_string_lossy()),
            shell_quote(&root.path.join(root.config()).to_string_lossy()),
        ),
        layout::Scope::User => format!("hub mcp catalog {verb} {id} --scope user{agent}{suffix}"),
    }
}

impl Probe {
    pub(crate) fn prepare(cli: &Cli, scope: Scope, id: &str, agent: Option<&str>) -> Result<Self> {
        let (snapshot, server) = configured_server(cli, scope, id, "")?;
        let agent = select_agent(&snapshot.root, &server, agent)?;
        let target = match kind(&snapshot.root, &server) {
            Some(Kind::Literal(url)) => Target::Literal(url),
            Some(Kind::Route) => Target::Route(
                workspace_mcp::probe_binding(&snapshot.root.path).map_err(Error::Other)?,
            ),
            // Personal servers start where the agent does: in the current checkout.
            Some(Kind::Stdio) => Target::Stdio(match snapshot.root.scope {
                layout::Scope::Project => snapshot.root.path.clone(),
                layout::Scope::User => cli.root.canonicalize()?,
            }),
            None => {
                return Err(Error::CapabilityUnavailable(format!(
                    "{id}: direct discovery needs a stdio launch, an anonymous literal Streamable HTTP endpoint, or a project workspace route. HTTP probes require no custom headers. Record a complete capture with `{}`",
                    recovery(&snapshot.root, &server, agent)
                )));
            }
        };
        Ok(Self {
            snapshot,
            server,
            target,
            agent: agent.map(str::to_owned),
        })
    }

    pub(crate) fn message(&self) -> String {
        let id = &self.server.id;
        match &self.target {
            Target::Route(binding) => {
                let route = self.server.connection.route().expect("route target");
                let name = &route.route;
                let path = &route.path;
                let checkout = binding.checkout.display();
                let destination = if let Some(fallback) = binding.fallback_url(route) {
                    format!(
                        "Contact the root checkout fallback {fallback} for {id} in {checkout}? The configured workspace route is {name} at {path}."
                    )
                } else {
                    format!(
                        "Contact the current workspace route {name} at {path} for {id} in {checkout}?"
                    )
                };
                let recording = if route.catalog {
                    format!(
                        "Hub will save the complete tool definitions to {}. The shared file can be committed. Review upstream-provided descriptions and schemas before sharing it.",
                        workspace_mcp::catalog::path(id).display()
                    )
                } else {
                    format!(
                        "Hub will record the complete catalog privately in {}.",
                        self.root().path.display()
                    )
                };
                format!("{destination} {recording} This action grants no tool access.")
            }
            Target::Literal(url) => format!(
                "Contact {url} to read the MCP tool catalog for {id}? Hub will record the complete catalog privately in {}. This action grants no tool access.",
                self.root().path.display()
            ),
            Target::Stdio(directory) => format!(
                "Start {} to read the MCP tool catalog for {}? Hub runs the configured command with its configured environment, stops it after discovery and records the complete catalog privately in {}. This action grants no tool access.",
                self.launch_description(directory),
                target_name(&self.server, self.agent.as_deref()),
                self.root().path.display()
            ),
        }
    }

    /// The launch as the review shows it. Local values stay private, as in
    /// setup reviews; environment values are never shown.
    fn launch_description(&self, directory: &Path) -> String {
        use crate::interface::output::shell_quote;
        let Connection::Stdio(launch) = &self.server.connection else {
            unreachable!("stdio target");
        };
        if self.server.connection_from.is_local() {
            return format!("{}'s private local launch command", self.server.id);
        }
        let launch = launch.for_agent(self.agent.as_deref());
        let line: Vec<_> = std::iter::once(shell_quote(&launch.command))
            .chain(launch.args.iter().map(|arg| match arg {
                Argument::Literal(text) if text == "{project}" => {
                    shell_quote(&directory.display().to_string())
                }
                Argument::Literal(text) => shell_quote(text),
                Argument::Port(port) => format!("<Hub port {}>", port.from_hub_port),
            }))
            .collect();
        let folder = match &launch.cwd {
            Cwd::Project => directory.display().to_string(),
            Cwd::Relative(path) => directory.join(path).display().to_string(),
            Cwd::Absolute(path) => path.clone(),
        };
        let names: Vec<_> = launch.env.keys().map(String::as_str).collect();
        let env = if names.is_empty() {
            String::new()
        } else {
            format!(" with {}", names.join(", "))
        };
        format!("`{}` in {folder}{env}", line.join(" "))
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.snapshot.payload_bytes() * 2
            + match &self.target {
                Target::Literal(url) => url.as_str().len(),
                Target::Route(binding) => binding.retained_bytes(),
                Target::Stdio(directory) => directory.as_os_str().len(),
            }
    }

    pub(crate) fn root(&self) -> &super::Root {
        &self.snapshot.root
    }

    pub(crate) fn recovery_command(&self) -> String {
        recovery(self.root(), &self.server, self.agent.as_deref())
    }

    pub(crate) fn run_cli(self, machine: bool) -> Result<Value> {
        if machine || !io::stdin().is_terminal() || !io::stdout().is_terminal() {
            return Err(Error::ConfirmationRequired(format!(
                "Review `{}` in a terminal, or call mcp_catalog_probe in a session that supports confirmation",
                self.recovery_command()
            )));
        }
        let message = self.message();
        let context = if matches!(self.target, Target::Route(_)) || self.agent.is_some() {
            // A picker displays only three lines of context.
            writeln!(io::stdout().lock(), "{}", crate::escape_controls(&message))?;
            "Confirm catalog discovery for the destination shown above."
        } else {
            &message
        };
        let accepted = canonic_tui_kit::runtime::prompts::setup::confirm(context)
            .map_err(|error| Error::Other(error.into()))?;
        if !accepted {
            return Err(Error::Other(anyhow::Error::new(
                crate::integrations::mcp_options::Cancelled(
                    "Catalog discovery cancelled; nothing changed",
                ),
            )));
        }
        self.run()
    }

    pub(crate) fn run(self) -> Result<Value> {
        self.snapshot.revalidate()?;
        let route = self.server.connection.route();
        let (pages, discovery) = match &self.target {
            Target::Stdio(directory) => {
                let Connection::Stdio(launch) = &self.server.connection else {
                    unreachable!("stdio target");
                };
                let launch = launch.for_agent(self.agent.as_deref());
                let command =
                    workspace_mcp::stdio_command(directory, &launch).map_err(Error::Other)?;
                (stdio::collect(command)?, "stdio")
            }
            Target::Literal(url) => (Client::new(url.clone()).discover()?, "http"),
            Target::Route(binding) => {
                let endpoint = workspace_mcp::route_endpoint(binding, route.expect("route target"))
                    .map_err(Error::Other)?;
                (Client::workspace(&endpoint).discover()?, "http")
            }
        };
        // Keep the import-format byte bound, including recorded cursor fields.
        let size = serde_json::to_vec(&pages)
            .map_err(|error| Error::Other(error.into()))?
            .len();
        let tools = tools_from_pages(pages);
        let mut report = save_reviewed(
            &self.snapshot,
            &self.server,
            self.agent.as_deref(),
            || {
                check_capture_size(size)?;
                tools
            },
            route.filter(|route| route.catalog),
        )?;
        report["discovery"] = json!(discovery);
        Ok(report)
    }
}

fn initialize() -> Value {
    json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{
        "protocolVersion":canonic_mcp_kit::LATEST_PROTOCOL_VERSION,"capabilities":{},"clientInfo":{"name":"Hub catalog discovery","version":env!("CARGO_PKG_VERSION")}
    }})
}

fn tools_list(id: usize, cursor: Option<&str>) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":cursor.map_or_else(||json!({}),|cursor|json!({"cursor":cursor}))})
}

fn failed(message: &str) -> Error {
    Error::CapabilityUnavailable(format!("MCP catalog probe: {message}"))
}

pub(crate) struct Client {
    endpoint: url::Url,
    generation: Option<String>,
    dispatch_refusal: bool,
    until: Instant,
    remaining: u64,
    protocol: Option<String>,
    session: Option<String>,
}

pub(crate) enum ToolReply {
    Reply { message: Value, changed: bool },
    Expired,
    NotDispatched,
}

impl Client {
    pub(crate) fn new(endpoint: url::Url) -> Self {
        Self {
            endpoint,
            generation: None,
            dispatch_refusal: false,
            until: Instant::now() + TIME_LIMIT,
            remaining: MAX_BYTES,
            protocol: None,
            session: None,
        }
    }

    pub(crate) fn workspace(endpoint: &workspace_mcp::RouteEndpoint) -> Self {
        let mut client = Self::new(endpoint.url.clone());
        if let Some(gateway) = &endpoint.gateway {
            client.generation.clone_from(&gateway.generation);
            client.dispatch_refusal = gateway.dispatch_refusal;
        }
        client
    }

    pub(crate) fn call_tool(&mut self, mut message: Value) -> Result<ToolReply> {
        use crate::execution::routing::gateway::DISPATCH_HEADER;
        self.until = Instant::now() + TOOL_CALL_LIMIT;
        if let Some(params) = message["params"].as_object_mut() {
            params.remove("_meta");
        }
        let id = message["id"].clone();
        // The gateway strips this token before forwarding, so an upstream
        // response cannot impersonate a refusal and trigger a duplicate call.
        let dispatch = self
            .dispatch_refusal
            .then(crate::workspaces::model::id)
            .transpose()
            .map_err(|error| Error::Other(error.into()))?;
        let mut response = self.send(message, dispatch.as_deref())?;
        let status = response.status().as_u16();
        let header = |name| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
        };
        if matches!(
            (status, header("x-hub-gateway")),
            (404, Some("route_unknown")) | (503, Some("route_unavailable"))
        ) && dispatch
            .as_deref()
            .is_some_and(|token| header(DISPATCH_HEADER) == Some(token))
        {
            return Ok(ToolReply::NotDispatched);
        }
        if status == 404
            && self.session.is_some()
            && !response.headers().contains_key("x-hub-gateway")
        {
            return Ok(ToolReply::Expired);
        }
        if status != 200 {
            return Err(failed(&format!("tool endpoint returned HTTP {status}")));
        }
        let sse = media_type(&response).eq_ignore_ascii_case("text/event-stream");
        let changed = std::cell::Cell::new(false);
        let mut remaining = MAX_BYTES;
        let message = read_wire(
            response.body_mut().as_reader(),
            sse,
            &mut remaining,
            |bytes| {
                let value: Value = serde_json::from_slice(bytes)
                    .map_err(|_| failed("invalid MCP tool response"))?;
                if value["method"] == "notifications/tools/list_changed" {
                    changed.set(true);
                    return Ok(None);
                }
                if value["id"] != id {
                    return Ok(None);
                }
                if value["jsonrpc"] != "2.0"
                    || value.get("result").is_some() == value.get("error").is_some()
                {
                    return Err(failed("invalid MCP tool response"));
                }
                Ok(Some(value))
            },
        )?;
        Ok(ToolReply::Reply {
            message,
            changed: changed.get(),
        })
    }

    fn agent(&self) -> Result<ureq::Agent> {
        let remaining = self.until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(failed("deadline expired"));
        }
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(remaining))
            .max_redirects(0)
            .http_status_as_error(false)
            .proxy(None)
            .tls_config(crate::integrations::tls::ureq().build())
            .build();
        Ok(ureq::Agent::with_parts(
            config,
            DefaultConnector::default(),
            CatalogResolver,
        ))
    }

    fn send(
        &self,
        mut message: Value,
        dispatch: Option<&str>,
    ) -> Result<ureq::http::Response<ureq::Body>> {
        let agent = self.agent()?;
        let mut request = self.routed(
            agent
                .post(self.endpoint.as_str())
                .header("Accept", "application/json, text/event-stream")
                .header("Content-Type", "application/json"),
        );
        if let Some(protocol) = &self.protocol {
            request = request.header("MCP-Protocol-Version", protocol);
            if protocol == modern::PROTOCOL_VERSION {
                let method = message["method"].as_str().expect("probe method");
                request = request.header("Mcp-Method", method);
                message["params"]["_meta"] = json!({
                    (modern::VERSION_KEY): modern::PROTOCOL_VERSION,
                    (modern::CAPABILITIES_KEY): {}
                });
            }
        }
        if let Some(session) = &self.session {
            request = request.header("MCP-Session-Id", session);
        }
        if let Some(dispatch) = dispatch {
            request = request.header(
                crate::execution::routing::gateway::DISPATCH_HEADER,
                dispatch,
            );
        }
        let bytes = message.to_string();
        request
            .send(bytes.as_bytes())
            .map_err(|_| failed("transport failure or deadline expired"))
    }

    fn post(&mut self, message: &Value) -> Result<Value> {
        let response = self.send(message.clone(), None)?;
        self.reply(message, response)
    }

    fn reply(
        &mut self,
        message: &Value,
        mut response: ureq::http::Response<ureq::Body>,
    ) -> Result<Value> {
        match (message.get("id").is_none(), response.status().as_u16()) {
            (true, 202) => return Ok(Value::Null),
            (false, 200) => {}
            (_, status) => return Err(failed(&format!("endpoint returned HTTP {status}"))),
        }
        if message["method"] == "initialize" {
            self.session = response
                .headers()
                .get("MCP-Session-Id")
                .map(|header| {
                    header
                        .to_str()
                        .ok()
                        .filter(|id| {
                            !id.is_empty()
                                && id.len() <= 1024
                                && id.bytes().all(|b| b.is_ascii_graphic())
                        })
                        .map(str::to_owned)
                        .ok_or_else(|| failed("invalid session identifier"))
                })
                .transpose()?;
        }
        let content_type = media_type(&response);
        let sse = content_type.eq_ignore_ascii_case("text/event-stream");
        if !sse && !content_type.eq_ignore_ascii_case("application/json") {
            return Err(failed("expected a JSON or event-stream response"));
        }
        let reader = response.body_mut().as_reader();
        read_reply(reader, sse, &message["id"], &mut self.remaining)
    }

    /// Collect the complete catalog and close the session.
    fn discover(mut self) -> Result<Vec<Page>> {
        let result = self.collect();
        self.finish();
        result
    }

    pub(crate) fn collect(&mut self) -> Result<Vec<Page>> {
        let initialize = initialize();
        let response = self.send(initialize.clone(), None)?;
        let discovery = if matches!(response.status().as_u16(), 400 | 404 | 405 | 501) {
            // These responses can refuse the legacy lifecycle before a session
            // exists. Probe the same endpoint once with modern request metadata.
            drop(response);
            self.protocol = Some(modern::PROTOCOL_VERSION.into());
            let result =
                self.post(&json!({"jsonrpc":"2.0","id":0,"method":"server/discover","params":{}}))?;
            if !result["supportedVersions"]
                .as_array()
                .is_some_and(|versions| {
                    versions
                        .iter()
                        .any(|version| version == modern::PROTOCOL_VERSION)
                })
            {
                return Err(failed(
                    "endpoint did not advertise the modern MCP protocol version",
                ));
            }
            result
        } else {
            let result = self.reply(&initialize, response)?;
            self.protocol = Some(
                result["protocolVersion"]
                    .as_str()
                    .filter(|version| {
                        canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS.contains(version)
                    })
                    .ok_or_else(|| failed("endpoint selected an unsupported MCP protocol version"))?
                    .into(),
            );
            result
        };
        if !discovery["capabilities"]["tools"].is_object() {
            return Err(failed("endpoint did not advertise tools"));
        }
        if self.protocol.as_deref() != Some(modern::PROTOCOL_VERSION) {
            self.post(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}))?;
        }
        self.list()
    }

    pub(crate) fn refresh(&mut self) -> Result<Vec<Page>> {
        self.until = Instant::now() + TIME_LIMIT;
        self.remaining = MAX_BYTES;
        self.list()
    }

    fn list(&mut self) -> Result<Vec<Page>> {
        collect_pages(|id, cursor| self.post(&tools_list(id, cursor)))
    }

    pub(crate) fn finish(mut self) {
        self.close_until(Instant::now() + CLOSE_LIMIT);
    }

    pub(crate) fn close_until(&mut self, until: Instant) {
        self.until = until;
        let Some(session) = self.session.take() else {
            return;
        };
        if let Ok(agent) = self.agent() {
            let protocol = self
                .protocol
                .as_deref()
                .unwrap_or(canonic_mcp_kit::LATEST_PROTOCOL_VERSION);
            let _ = self
                .routed(
                    agent
                        .delete(self.endpoint.as_str())
                        .header("MCP-Session-Id", session)
                        .header("MCP-Protocol-Version", protocol),
                )
                .call();
        }
    }

    /// Add the generation fence a gateway-routed endpoint needs.
    fn routed<B>(&self, mut request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        if let Some(generation) = &self.generation {
            request = request.header(
                crate::execution::routing::gateway::GENERATION_HEADER,
                generation,
            );
        }
        request
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.close_until(Instant::now() + CLOSE_LIMIT);
    }
}

/// The response's media type without parameters, or empty when absent.
fn media_type(response: &ureq::http::Response<ureq::Body>) -> &str {
    response
        .headers()
        .get("Content-Type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or("")
        .trim()
}

#[derive(Debug)]
struct CatalogResolver;

impl Resolver for CatalogResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: NextTimeout,
    ) -> std::result::Result<ResolvedSocketAddrs, ureq::Error> {
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("https") {
                443
            } else {
                80
            });
        if let Some(addresses) = uri.host().and_then(|host| localhost_addresses(host, port)) {
            // Keep the original URI, including the host used for TLS and routing.
            let mut resolved = self.empty();
            for address in addresses {
                resolved.push(address);
            }
            Ok(resolved)
        } else {
            DefaultResolver::default().resolve(uri, config, timeout)
        }
    }
}

fn collect_pages(mut list: impl FnMut(usize, Option<&str>) -> Result<Value>) -> Result<Vec<Page>> {
    let mut pages = Vec::new();
    let mut seen = BTreeSet::new();
    let mut cursor: Option<String> = None;
    for id in 1..=MAX_PAGES {
        let mut page = list(id, cursor.as_deref())?;
        let Some(Value::Array(tools)) = page.get_mut("tools").map(Value::take) else {
            return Err(failed("missing tool list"));
        };
        let next = match page.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .filter(|cursor| {
                        !cursor.is_empty()
                            && cursor.len() <= 1024
                            && seen.insert((*cursor).to_owned())
                    })
                    .ok_or_else(|| failed("invalid or repeated tool page cursor"))?
                    .to_owned(),
            ),
        };
        pages.push(Page {
            cursor,
            next_cursor: next.clone(),
            tools,
        });
        cursor = next;
        if cursor.is_none() {
            return Ok(pages);
        }
    }
    Err(failed("tool list exceeded the page limit"))
}

fn read_reply(reader: impl Read, sse: bool, id: &Value, remaining: &mut u64) -> Result<Value> {
    read_wire(reader, sse, remaining, |bytes| response(bytes, id))
}

fn read_wire(
    reader: impl Read,
    sse: bool,
    remaining: &mut u64,
    parse: impl Fn(&[u8]) -> Result<Option<Value>>,
) -> Result<Value> {
    let mut reader = reader.take(*remaining + 1);
    let before = reader.limit();
    let result = if sse {
        read_event_values(&mut reader, &parse)
    } else {
        let mut bytes = Vec::new();
        reader
            .read_to_end(&mut bytes)
            .map_err(|_| failed("could not read the response"))?;
        parse(&bytes)?.ok_or_else(|| failed("response did not match the request"))
    };
    let consumed = before - reader.limit();
    *remaining = remaining
        .checked_sub(consumed)
        .ok_or_else(|| failed("responses exceeded the byte limit"))?;
    result
}

fn response(bytes: &[u8], id: &Value) -> Result<Option<Value>> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| failed("invalid MCP response"))?;
    result_for(&value, id)
}

/// The result of the reply to `id`, `None` for another message, or the
/// refusal that ends discovery.
fn result_for(value: &Value, id: &Value) -> Result<Option<Value>> {
    if value["method"] == "notifications/tools/list_changed" {
        return Err(failed("tool list changed during discovery"));
    }
    if &value["id"] != id {
        return Ok(None);
    }
    if value["jsonrpc"] != "2.0" || !value["result"].is_object() || value.get("error").is_some() {
        return Err(failed("endpoint refused the MCP discovery request"));
    }
    Ok(Some(value["result"].clone()))
}

fn read_event_values(
    reader: impl Read,
    parse: &impl Fn(&[u8]) -> Result<Option<Value>>,
) -> Result<Value> {
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    let mut data = Vec::new();
    loop {
        line.clear();
        if reader
            .read_until(b'\n', &mut line)
            .map_err(|_| failed("could not read the event stream"))?
            == 0
        {
            return Err(failed("event stream ended before the response"));
        }
        let line = line.strip_suffix(b"\n").unwrap_or(&line);
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            if !data.is_empty()
                && let Some(value) = parse(&data)?
            {
                return Ok(value);
            }
            data.clear();
        } else if let Some(part) = line.strip_prefix(b"data:") {
            data.extend_from_slice(part.strip_prefix(b" ").unwrap_or(part));
            data.push(b'\n');
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_resolver_keeps_https_localhost_on_loopback() {
        let config = ureq::config::Config::default();
        let timeout = NextTimeout {
            after: ureq::unversioned::transport::time::Duration::Exact(TIME_LIMIT),
            reason: ureq::Timeout::Resolve,
            per_read: None,
            per_write: None,
        };
        for (endpoint, port) in [
            ("https://localhost/mcp", 443),
            ("https://catalog.localhost:8443/mcp", 8443),
        ] {
            let addresses = CatalogResolver
                .resolve(&endpoint.parse().unwrap(), &config, timeout)
                .unwrap();
            assert_eq!(
                &*addresses,
                &[
                    std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port)),
                    std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
                ]
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn personal_stdio_catalog_is_recorded_when_invoked_outside_a_project() {
        use crate::integrations::agent_config::{discovery, resolve};
        use std::fs;

        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path().canonicalize().unwrap();
        let home = directory.join("personal");
        let invocation = directory.join("invocation");
        fs::create_dir_all(home.join(".hub/mcp")).unwrap();
        fs::create_dir(&invocation).unwrap();
        fs::write(home.join(".hub/config.yml"), "schema_version: 1\n").unwrap();
        fs::write(
            home.join(".hub/mcp/acme.yml"),
            "schema_version: 1\nconnection: {transport: stdio, command: /bin/sh, args: [server.sh, '{project}']}\n",
        )
        .unwrap();
        fs::write(
            invocation.join("server.sh"),
            r#"[ "$(pwd -P)" = "$1" ] || exit 7
read line
printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}'
read line
read line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}'
read line
"#,
        )
        .unwrap();
        let root = discovery::user_root_at(home.clone()).unwrap();
        let mut selected = resolve::resolve(Snapshot::capture(&root).unwrap()).unwrap();
        let probe = Probe {
            snapshot: selected.snapshot,
            server: selected.servers.remove("acme").unwrap(),
            target: Target::Stdio(invocation),
            agent: None,
        };
        assert_eq!(
            probe.recovery_command(),
            "hub mcp catalog probe acme --scope user"
        );
        let report = probe.run().unwrap();
        assert_eq!(report["scope"], "user");
        assert_eq!(report["discovery"], "stdio");
        assert_eq!(report["catalog_recorded"], true);
        assert!(home.join(super::super::path(&root, "acme")).is_file());
    }

    #[test]
    fn http_discovery_reads_catalog_from_mcp_kit_modern_driver() {
        use canonic_mcp_kit::{
            Catalog, ModernOptions, ServerInfo, Tool,
            http::{self, HttpOptions, Shutdown},
            stdio::{self, Context, Handler, Outcome, Request},
        };
        use std::{net::TcpListener, sync::Arc};

        struct CatalogOnly;
        impl Handler for CatalogOnly {
            fn initialize(
                &self,
                _: &canonic_mcp_kit::Client,
            ) -> std::result::Result<ServerInfo, canonic_mcp_kit::RpcError> {
                panic!("modern discovery must not initialize a session");
            }

            fn call(&self, _: Request, _: &Context) -> Outcome {
                panic!("discovery must not call a tool");
            }
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let endpoint =
            url::Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
        let mut options = stdio::Options::default();
        options.session.modern = Some(ModernOptions::new(ServerInfo::new("acme", "1")));
        let catalog = Catalog::new(vec![Tool::new(
            "inspect",
            "Read an example",
            json!({"type":"object"}),
        )])
        .unwrap();
        let shutdown = Shutdown::new();
        std::thread::scope(|scope| {
            let serving = scope.spawn(|| {
                http::serve(
                    Arc::new(CatalogOnly),
                    Arc::new(catalog),
                    listener,
                    &HttpOptions::default(),
                    &options,
                    &shutdown,
                )
            });
            let mut client = Client::new(endpoint);
            let pages = client.collect();
            client.finish();
            shutdown.shutdown();
            serving.join().unwrap().unwrap();
            let pages = pages.unwrap();
            assert_eq!(pages.len(), 1);
            assert_eq!(pages[0].tools[0]["name"], "inspect");
        });
    }

    #[test]
    fn http_session_negotiates_paginates_and_closes() {
        use std::{io::Write, net::TcpListener, thread};

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint =
            url::Url::parse(&format!("http://{}/mcp", listener.local_addr().unwrap())).unwrap();
        let fixture = thread::spawn(move || {
            let version = canonic_mcp_kit::LATEST_PROTOCOL_VERSION;
            let deadline = Instant::now() + TIME_LIMIT;
            for phase in 0..5 {
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => {
                            panic!("Catalog fixture did not receive phase {phase}: {error}")
                        }
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                let mut session = false;
                let mut protocol = false;
                loop {
                    let mut line = String::new();
                    assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                    if line == "\r\n" {
                        break;
                    }
                    let (name, value) = line.trim_end().split_once(':').unwrap();
                    match name.to_ascii_lowercase().as_str() {
                        "content-length" => length = value.trim().parse().unwrap(),
                        "mcp-session-id" => session = value.trim() == "fixture-session",
                        "mcp-protocol-version" => protocol = value.trim() == version,
                        _ => {}
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).unwrap();
                let body: Value = if bytes.is_empty() {
                    Value::Null
                } else {
                    serde_json::from_slice(&bytes).unwrap()
                };
                if phase != 0 {
                    assert!(session && protocol);
                }
                let (status, content_type, headers, payload) = match phase {
                    0 => {
                        assert_eq!(body["method"], "initialize");
                        ("200 OK", "application/json", "MCP-Session-Id: fixture-session\r\n", json!({"jsonrpc":"2.0","id":0,"result":{"protocolVersion":version,"capabilities":{"tools":{}}}}).to_string())
                    }
                    1 => {
                        assert_eq!(body["method"], "notifications/initialized");
                        ("202 Accepted", "application/json", "", String::new())
                    }
                    2 | 3 => {
                        assert_eq!(body["method"], "tools/list");
                        let name = if phase == 2 { "first" } else { "second" };
                        let mut page =
                            json!({"tools":[{"name":name,"inputSchema":{"type":"object"}}]});
                        if phase == 2 {
                            page["nextCursor"] = json!("more");
                        } else {
                            assert_eq!(body["params"]["cursor"], "more");
                        }
                        let response = json!({"jsonrpc":"2.0","id":phase - 1,"result":page});
                        (
                            "200 OK",
                            "text/event-stream",
                            "",
                            format!("data: {response}\n\n"),
                        )
                    }
                    _ => {
                        assert!(request.starts_with("DELETE /mcp "), "{request}");
                        ("204 No Content", "application/json", "", String::new())
                    }
                };
                write!(socket, "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{payload}", payload.len()).unwrap();
            }
        });
        let mut client = Client::new(endpoint);
        let pages = client.collect().unwrap();
        client.finish();
        fixture.join().unwrap();
        assert_eq!(pages.len(), 2);
        assert_eq!(pages[1].tools[0]["name"], "second");
    }

    #[test]
    fn discovery_follows_each_cursor_and_refuses_repeated_or_unfinished_sequences() {
        let pages = collect_pages(|id, cursor| match (id, cursor) {
            (1, None) => Ok(json!({"tools":[{"name":"first"}],"nextCursor":"more"})),
            (2, Some("more")) => Ok(json!({"tools":[{"name":"second"}],"nextCursor":null})),
            _ => panic!("unexpected request"),
        })
        .unwrap();
        assert_eq!(pages[1].cursor.as_deref(), Some("more"));
        let looped = collect_pages(|_, _| Ok(json!({"tools":[],"nextCursor":"same"}))).unwrap_err();
        assert!(looped.to_string().contains("repeated"));
        let too_many =
            collect_pages(|id, _| Ok(json!({"tools":[],"nextCursor":id.to_string()}))).unwrap_err();
        assert!(too_many.to_string().contains("page limit"));
    }

    #[test]
    fn discovery_reads_bounded_json_and_event_stream_replies() {
        let mut budget = 4096;
        let id = json!(1);
        let json = br#"{"jsonrpc":"2.0","id":1,"result":{"tools":[]}}"#;
        assert_eq!(
            read_reply(&json[..], false, &id, &mut budget).unwrap()["tools"],
            json!([])
        );
        assert_eq!(budget, 4096 - json.len() as u64);
        let events = b": comment\r\ndata: {\"jsonrpc\":\"2.0\",\r\ndata: \"id\":1,\"result\":{\"tools\":[]}}\r\n\r\n";
        assert_eq!(
            read_reply(&events[..], true, &id, &mut budget).unwrap()["tools"],
            json!([])
        );
        assert!(read_reply(&json[..], false, &id, &mut 8).is_err());
        let changed =
            b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n";
        assert!(
            read_reply(&changed[..], true, &id, &mut budget)
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
    }
}
