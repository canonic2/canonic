//! Tool-only MCP sessions for workspace routes with a shared catalog.

use super::{After, Passthrough, Request, lock, respond, respond_text};
use crate::integrations::{
    agent_config::{
        catalog::{CLOSE_LIMIT, Client, Page, ToolReply, tools_from_pages},
        layout::{Root, Scope},
        managed_catalog,
        model::RouteStart,
        publication::state,
    },
    workspace_mcp::{self, Binding, RouteEndpoint, Target, catalog::Address},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Write as _},
    net::TcpStream,
    path::PathBuf,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Sessions kept at once. A session has no idle expiry: it ends on `DELETE`,
/// or when a new session needs its slot and it is the least recently used one
/// with no request or event stream in flight.
const SESSION_LIMIT: usize = 128;
const ROUTE_POLL: Duration = Duration::from_secs(2);
const CATALOG_POLL: Duration = Duration::from_secs(30);
type Tools = BTreeMap<String, Value>;
type Start = Arc<OnceLock<Result<Option<String>, String>>>;
type Starts = BTreeMap<(PathBuf, String), Start>;

#[derive(Default)]
pub(super) struct State {
    sessions: Mutex<HashMap<String, (Instant, Arc<Session>)>>,
    starting: Mutex<Starts>,
}

struct Session {
    binding: Binding,
    address: Address,
    request_path: String,
    managed: Option<managed_catalog::Route>,
    saved: Arc<Tools>,
    exposure: Option<Vec<String>>,
    advertised: Mutex<Arc<Tools>>,
    upstream: Mutex<Option<Upstream>>,
    poll: Mutex<Poll>,
    revision: AtomicU64,
    closed: AtomicBool,
}

struct Upstream {
    endpoint: RouteEndpoint,
    client: Client,
    tools: Arc<Tools>,
    checked: Instant,
}

struct Poll {
    next: Instant,
    interval: Duration,
}

impl Poll {
    fn new(now: Instant) -> Self {
        Self {
            next: now,
            interval: ROUTE_POLL,
        }
    }

    fn complete(&mut self, now: Instant, changed: bool) {
        self.next = now + if changed { ROUTE_POLL } else { self.interval };
        self.interval = if changed {
            ROUTE_POLL * 2
        } else {
            (self.interval * 2).min(CATALOG_POLL)
        };
    }
}

impl Passthrough {
    pub(super) fn workspace_catalog(
        &self,
        request: &Request,
        out: &mut TcpStream,
        binding: Binding,
        encoded: &str,
        managed: Option<managed_catalog::Route>,
    ) -> io::Result<After> {
        let Ok(address) = workspace_mcp::unpack::<Address>(encoded) else {
            return text(out, 400, "Invalid Hub workspace catalog address");
        };
        if managed.is_none() && address.approval.is_none() {
            if let Err(error) = binding.verify() {
                return text(out, 403, &crate::escape_controls(&error.to_string()));
            }
            if let Some(after) = Self::check_legacy_retirement(
                out,
                &managed_catalog::LegacyAddress::workspace(&address.route)
                    .retired(&binding.checkout),
            )? {
                return Ok(after);
            }
        }
        let message = if request.method == "POST" {
            let Ok(message) = serde_json::from_slice::<Value>(&request.body) else {
                return rpc_error(out, &Value::Null, -32700, "Invalid JSON-RPC message");
            };
            if message["jsonrpc"] != "2.0" || !message["method"].is_string() {
                return rpc_error(
                    out,
                    &Value::Null,
                    -32600,
                    "Expected a single MCP request or notification",
                );
            }
            message
        } else {
            Value::Null
        };
        if message["method"] == "initialize" {
            if !valid_id(&message["id"]) || request.header("mcp-session-id").is_some() {
                return rpc_error(
                    out,
                    &message["id"],
                    -32600,
                    "Invalid MCP initialize request",
                );
            }
            return self.workspace_catalog.initialize(
                out,
                binding,
                address,
                &request.target,
                managed,
                &message,
            );
        }
        let Some(id) = request.header("mcp-session-id") else {
            return text(
                out,
                400,
                "An MCP session ID is required. Initialize the workspace server first.",
            );
        };
        let Some(session) = self
            .workspace_catalog
            .session(id, &binding, &request.target)
        else {
            return text(
                out,
                404,
                "Workspace MCP session is unavailable. Initialize again.",
            );
        };
        if let Err(error) = binding.verify() {
            return text(out, 403, &crate::escape_controls(&error.to_string()));
        }
        match request.method.as_str() {
            "POST" => self.workspace_catalog.post(out, &session, &message),
            "GET" => self.workspace_events(out, &session),
            "DELETE" => self.workspace_catalog.delete(out, id, &session),
            _ => text(out, 405, "Workspace MCP accepts POST, GET and DELETE"),
        }
    }

    fn workspace_events(&self, out: &mut TcpStream, session: &Session) -> io::Result<After> {
        out.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n: connected\n\n")?;
        out.flush()?;
        let mut seen = 0;
        while !self.stopping.load(Ordering::Acquire) && !session.closed.load(Ordering::Acquire) {
            session.poll();
            let revision = session.revision.load(Ordering::Acquire);
            if revision == seen {
                out.write_all(b": keep-alive\n\n")?;
            } else {
                out.write_all(b"data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/tools/list_changed\"}\n\n")?;
                seen = revision;
            }
            out.flush()?;
            thread::sleep(ROUTE_POLL);
        }
        Ok(After::Close)
    }
}

impl State {
    fn initialize(
        &self,
        out: &mut TcpStream,
        binding: Binding,
        address: Address,
        request_path: &str,
        managed: Option<managed_catalog::Route>,
        message: &Value,
    ) -> io::Result<After> {
        let prepared = address
            .load(&binding)
            .and_then(|(saved, exposure, project)| {
                let managed = if let Some(approval) = &address.approval {
                    Some(find_receipt(
                        &binding,
                        &project,
                        &address.server,
                        request_path,
                        |root, entry, receipt| {
                            let grant = receipt.managed_grant.as_ref()?;
                            (grant.generation == approval.generation
                                && crate::interface::hash::digest(entry.as_bytes()) == approval.entry)
                                .then(|| managed_catalog::Route::new(root, entry, grant))
                        },
                    )?.ok_or_else(|| anyhow::anyhow!(
                        "Managed MCP route generation is no longer current. Reload the workspace MCP entry after `hub setup`."
                    ))?)
                } else {
                    managed
                };
                if let Some(route) = &managed {
                    route.accepted(request_path)?;
                }
                Ok((saved, exposure, managed))
            });
        let (saved, exposure, managed) = match prepared {
            Ok(loaded) => loaded,
            Err(error) => {
                return rpc_error(
                    out,
                    &message["id"],
                    -32000,
                    &crate::escape_controls(&error.to_string()),
                );
            }
        };
        let protocol = message["params"]["protocolVersion"]
            .as_str()
            .filter(|version| canonic_mcp_kit::SUPPORTED_PROTOCOL_VERSIONS.contains(version))
            .unwrap_or(canonic_mcp_kit::LATEST_PROTOCOL_VERSION);
        let id =
            crate::integrations::mcp_config::bridge::new_project_id().map_err(io::Error::other)?;
        let advertised = Arc::new(saved.tools);
        let session = Session {
            binding,
            address,
            request_path: request_path.into(),
            managed,
            saved: Arc::clone(&advertised),
            exposure,
            advertised: Mutex::new(advertised),
            upstream: Mutex::new(None),
            poll: Mutex::new(Poll::new(Instant::now())),
            revision: AtomicU64::new(0),
            closed: AtomicBool::new(false),
        };
        let admitted = admit(
            &mut lock(&self.sessions),
            id.clone(),
            Arc::new(session),
            SESSION_LIMIT,
        );
        let Ok(evicted) = admitted else {
            return text(
                out,
                503,
                "Every workspace MCP session has a request in flight. Retry when one finishes.",
            );
        };
        if let Some(session) = evicted {
            let until = Instant::now() + CLOSE_LIMIT;
            session.closed.store(true, Ordering::Release);
            if let Some(active) = lock(&session.upstream).as_mut() {
                active.client.close_until(until);
            }
        }
        let reply = json!({"jsonrpc":"2.0","id":message["id"],"result":{
            "protocolVersion":protocol,"capabilities":{"tools":{"listChanged":true}},
            "serverInfo":{"name": "Hub workspace MCP", "version":env!("CARGO_PKG_VERSION")}
        }});
        respond(
            out,
            200,
            &[
                ("Content-Type", "application/json"),
                ("Mcp-Session-Id", &id),
            ],
            reply.to_string().as_bytes(),
        )?;
        Ok(After::KeepAlive)
    }

    fn session(&self, id: &str, binding: &Binding, request_path: &str) -> Option<Arc<Session>> {
        let mut sessions = lock(&self.sessions);
        let (used, session) = sessions.get_mut(id)?;
        if &session.binding != binding || session.request_path != request_path {
            return None;
        }
        *used = Instant::now();
        Some(Arc::clone(session))
    }

    fn delete(&self, out: &mut TcpStream, id: &str, session: &Session) -> io::Result<After> {
        session.closed.store(true, Ordering::Release);
        lock(&self.sessions).remove(id);
        if let Ok(mut slot) = session.upstream.try_lock()
            && let Some(upstream) = slot.take()
        {
            upstream.client.finish();
        }
        respond(out, 200, &[], b"")?;
        Ok(After::KeepAlive)
    }

    fn post(&self, out: &mut TcpStream, session: &Session, message: &Value) -> io::Result<After> {
        if message.get("id").is_none() {
            respond(out, 202, &[], b"")?;
            return Ok(After::KeepAlive);
        }
        let id = &message["id"];
        if !valid_id(id) {
            return rpc_error(out, &Value::Null, -32600, "Invalid MCP request ID");
        }
        let result = match message["method"].as_str() {
            Some("ping") => json!({}),
            Some("tools/list") if message["params"].get("cursor").is_none() => {
                let tools = Arc::clone(&lock(&session.advertised));
                let visible: Vec<_> = tools
                    .iter()
                    .filter(|(name, _)| session.exposes(name))
                    .map(|(_, tool)| tool)
                    .collect();
                json!({"tools":visible})
            }
            Some("tools/list") => {
                return rpc_error(
                    out,
                    id,
                    -32602,
                    "Workspace MCP list has no continuation cursor",
                );
            }
            Some("tools/call") => {
                let Some(name) = message["params"]["name"].as_str() else {
                    return rpc_error(out, id, -32602, "Expected a tool name");
                };
                if message["params"]
                    .get("arguments")
                    .is_some_and(|arguments| !arguments.is_object())
                {
                    return rpc_error(out, id, -32602, "Tool arguments must be an object");
                }
                if !session.exposes(name) || !lock(&session.advertised).contains_key(name) {
                    return rpc_error(
                        out,
                        id,
                        -32602,
                        "Tool is unavailable in this workspace MCP catalog",
                    );
                }
                return match self.call(session, name, message) {
                    Ok(reply) => rpc(out, &reply),
                    Err(error) => rpc(
                        out,
                        &json!({"jsonrpc":"2.0","id":id,"result":{
                            "isError":true,"content":[{"type":"text","text":crate::escape_controls(&error.to_string())}]
                        }}),
                    ),
                };
            }
            _ => return rpc_error(out, id, -32601, "Workspace MCP relay exposes tools"),
        };
        rpc(out, &json!({"jsonrpc":"2.0","id":id,"result":result}))
    }

    fn call(&self, session: &Session, name: &str, message: &Value) -> anyhow::Result<Value> {
        let guarded = session.admit(name)?;
        let mut endpoint =
            match workspace_mcp::route_endpoint(&session.binding, &session.address.route) {
                Ok(endpoint) => endpoint,
                Err(error) if error.is::<workspace_mcp::RouteNotReady>() => {
                    let target = Target::resolve(&session.binding, &session.address.route)?;
                    if session.address.route.start != RouteStart::OnCall {
                        anyhow::bail!("{}", target.recovery());
                    }
                    self.start(session, &target)?
                }
                Err(error) => return Err(error),
            };
        let mut upstream = lock(&session.upstream);
        for attempt in 0..2 {
            session.connect_at(&mut upstream, endpoint, guarded)?;
            session.admit(name)?;
            let active = upstream.as_mut().expect("connected upstream");
            if active.tools.get(name) != session.saved.get(name) {
                anyhow::bail!(
                    "Workspace MCP tool {name} changed. Run `hub mcp catalog probe {}` and review setup before calling it.",
                    session.address.server
                );
            }
            match active.client.call_tool(message.clone()) {
                Ok(ToolReply::Reply { message, changed }) => {
                    if changed {
                        *upstream = None;
                        let _ = session.connect(&mut upstream);
                    }
                    return Ok(message);
                }
                Ok(reply @ (ToolReply::Expired | ToolReply::NotDispatched)) => {
                    *upstream = None;
                    if attempt == 1 {
                        match reply {
                            ToolReply::NotDispatched => anyhow::bail!(
                                "Workspace MCP call was not sent because its route changed. Wait for the target to be ready and retry."
                            ),
                            _ => break,
                        }
                    }
                    endpoint =
                        workspace_mcp::route_endpoint(&session.binding, &session.address.route)?;
                }
                Err(error) => {
                    *upstream = None;
                    anyhow::bail!(
                        "Workspace MCP call outcome is unknown. Verify the target state before retrying. {error}"
                    );
                }
            }
        }
        anyhow::bail!(
            "Workspace MCP server did not retain the upstream session. Retry when it is ready."
        )
    }

    fn start(&self, session: &Session, target: &Target) -> anyhow::Result<RouteEndpoint> {
        anyhow::ensure!(
            session.address.startup.as_deref() == Some(&target.startup),
            "The workspace startup configuration changed. Review `hub setup --server {}` for on-demand startup, or start the target explicitly. {}",
            session.address.server,
            target.recovery()
        );
        anyhow::ensure!(
            find_receipt(
                &session.binding,
                &target.project,
                &session.address.server,
                &session.request_path,
                |_, _, _| Some(()),
            )?
            .is_some(),
            "On-demand startup needs reviewed publication in Hub. {}",
            target.recovery()
        );
        let key = (session.binding.checkout.clone(), target.name.clone());
        let start = {
            let mut starts = lock(&self.starting);
            anyhow::ensure!(
                starts.len() < SESSION_LIMIT || starts.contains_key(&key),
                "Workspace MCP startup capacity reached. Inspect running Hub operations."
            );
            Arc::clone(starts.entry(key.clone()).or_default())
        };
        let operation = start.get_or_init(|| {
            match workspace_mcp::route_endpoint(&session.binding, &session.address.route) {
                Ok(_) => Ok(None),
                Err(error) if error.is::<workspace_mcp::RouteNotReady>() => {
                    target.start().map(Some).map_err(|error| error.to_string())
                }
                Err(error) => Err(error.to_string()),
            }
        });
        let (result, settled) = match operation {
            Ok(Some(id)) => {
                let result =
                    target.wait_for_route(&session.binding, &session.address.route, id, || {
                        session.closed.load(Ordering::Acquire)
                    });
                let settled = result.is_ok()
                    || target
                        .phase(id)
                        .is_ok_and(crate::workspaces::model::Phase::terminal);
                (result, settled)
            }
            Ok(None) => (
                workspace_mcp::route_endpoint(&session.binding, &session.address.route),
                true,
            ),
            Err(error) => (Err(anyhow::anyhow!("{error}")), true),
        };
        if settled {
            let mut starts = lock(&self.starting);
            if starts
                .get(&key)
                .is_some_and(|active| Arc::ptr_eq(active, &start))
            {
                starts.remove(&key);
            }
        }
        result
    }
}

fn find_receipt<T>(
    binding: &Binding,
    project: &std::path::Path,
    server: &str,
    path: &str,
    select: impl Fn(&Root, &str, &state::Receipt) -> Option<T>,
) -> anyhow::Result<Option<T>> {
    let roots = std::iter::once(binding.checkout.as_path())
        .chain((binding.checkout != project).then_some(project));
    for path_root in roots {
        let root = Root::new(path_root.into(), Scope::Project);
        let (_, receipts) = state::receipts(&root)?;
        if let Some(selected) = receipts
            .entries
            .iter()
            .filter(|(_, receipt)| {
                receipt.server == server && managed_catalog::accepts_target(&receipt.value, path)
            })
            .find_map(|(entry, receipt)| select(&root, entry, receipt))
        {
            return Ok(Some(selected));
        }
    }
    Ok(None)
}

impl Session {
    fn poll(&self) {
        let Ok(mut poll) = self.poll.try_lock() else {
            return;
        };
        if Instant::now() < poll.next {
            return;
        }
        let Ok(mut upstream) = self.upstream.try_lock() else {
            return;
        };
        let previous = upstream.as_ref().map(|active| active.endpoint.clone());
        let revision = self.revision.load(Ordering::Relaxed);
        let _ = self.connect(&mut upstream);
        let changed = previous.as_ref() != upstream.as_ref().map(|active| &active.endpoint)
            || revision != self.revision.load(Ordering::Relaxed);
        poll.complete(Instant::now(), changed);
    }

    fn exposes(&self, name: &str) -> bool {
        self.exposure
            .as_ref()
            .is_none_or(|names| names.iter().any(|tool| tool == name))
    }

    fn connect(&self, upstream: &mut Option<Upstream>) -> anyhow::Result<()> {
        let endpoint = match workspace_mcp::route_endpoint(&self.binding, &self.address.route) {
            Ok(endpoint) => endpoint,
            Err(error) => {
                *upstream = None;
                return Err(error);
            }
        };
        self.connect_at(upstream, endpoint, false)
    }

    fn connect_at(
        &self,
        upstream: &mut Option<Upstream>,
        endpoint: RouteEndpoint,
        verify: bool,
    ) -> anyhow::Result<()> {
        if let Some(active) = upstream
            .as_mut()
            .filter(|active| active.endpoint == endpoint)
        {
            if !verify && active.checked.elapsed() < CATALOG_POLL {
                return Ok(());
            }
            if let Ok(pages) = active.client.refresh() {
                active.tools = self.observe(pages)?;
                active.checked = Instant::now();
                return Ok(());
            }
        }
        *upstream = None;
        let mut client = Client::workspace(&endpoint);
        let tools = self.observe(client.collect()?)?;
        *upstream = Some(Upstream {
            endpoint,
            client,
            tools,
            checked: Instant::now(),
        });
        Ok(())
    }

    fn observe(&self, pages: Vec<Page>) -> anyhow::Result<Arc<Tools>> {
        let tools = Arc::new(tools_from_pages(pages)?);
        if let Some(route) = &self.managed {
            let (server, grant) = route.accepted(&self.request_path)?;
            if grant.guarded()
                && (tools
                    .values()
                    .any(|tool| grant.observe_tool(tool).is_none())
                    || grant.approved.keys().any(|name| !tools.contains_key(name)))
            {
                route.revoke(&server)?;
            }
        }
        let mut advertised = lock(&self.advertised);
        if *advertised != tools {
            *advertised = Arc::clone(&tools);
            self.revision.fetch_add(1, Ordering::Release);
        }
        Ok(tools)
    }

    fn admit(&self, name: &str) -> anyhow::Result<bool> {
        anyhow::ensure!(
            !self.closed.load(Ordering::Acquire),
            "Workspace MCP session is closed"
        );
        if let Some(route) = &self.managed {
            let (server, grant) = route.accepted(&self.request_path)?;
            anyhow::ensure!(
                !grant.covers(name) || !route.revoked()?,
                "Managed MCP approvals for {server} are paused. Run `hub mcp catalog probe {server}`, review `hub setup --server {server}`, then reload the server in your agent."
            );
            return Ok(grant.guarded());
        }
        Ok(false)
    }
}

/// Insert `session` under `id` with `limit` slots. A full table evicts its
/// least recently used session that no request holds, and returns it to be
/// closed; when every session is in use, `session` is refused with `Err`.
fn admit<T>(
    sessions: &mut HashMap<String, (Instant, Arc<T>)>,
    id: String,
    session: Arc<T>,
    limit: usize,
) -> Result<Option<Arc<T>>, ()> {
    let mut evicted = None;
    if sessions.len() >= limit {
        let idle = sessions
            .iter()
            .filter(|(_, (_, session))| Arc::strong_count(session) == 1)
            .min_by_key(|(_, (used, _))| *used)
            .map(|(id, _)| id.clone())
            .ok_or(())?;
        evicted = sessions.remove(&idle).map(|(_, session)| session);
    }
    sessions.insert(id, (Instant::now(), session));
    Ok(evicted)
}

fn valid_id(value: &Value) -> bool {
    value.is_string() || value.is_i64() || value.is_u64()
}

fn rpc(out: &mut TcpStream, value: &Value) -> io::Result<After> {
    respond(
        out,
        200,
        &[("Content-Type", "application/json")],
        value.to_string().as_bytes(),
    )?;
    Ok(After::KeepAlive)
}

fn rpc_error(out: &mut TcpStream, id: &Value, code: i32, message: &str) -> io::Result<After> {
    rpc(
        out,
        &json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}),
    )
}

fn text(out: &mut TcpStream, status: u16, message: &str) -> io::Result<After> {
    respond_text(out, status, message)?;
    Ok(After::KeepAlive)
}

#[cfg(test)]
#[test]
fn idle_workspace_stream_checks_back_off_and_reset_on_change() {
    let start = Instant::now();
    let mut poll = Poll::new(start);
    let mut requests = Vec::new();
    for seconds in (0..=122).step_by(2) {
        let now = start + Duration::from_secs(seconds);
        if now >= poll.next {
            requests.push(seconds);
            poll.complete(now, seconds == 120);
        }
    }
    assert_eq!(requests, [0, 2, 6, 14, 30, 60, 90, 120, 122]);
}

#[cfg(test)]
#[test]
fn a_full_session_table_evicts_the_least_recently_used_idle_session() {
    let start = Instant::now();
    let mut sessions = HashMap::new();
    // Sessions never expire with age: one unused for a year stays until needed.
    sessions.insert("old".to_owned(), (start, Arc::new("old")));
    let busy = Arc::new("busy");
    sessions.insert("busy".to_owned(), (start, Arc::clone(&busy)));
    sessions.insert(
        "recent".to_owned(),
        (start + Duration::from_secs(1), Arc::new("recent")),
    );
    let evicted = admit(&mut sessions, "new".into(), Arc::new("new"), 3).unwrap();
    assert_eq!(evicted.as_deref(), Some(&"old"));
    assert!(sessions.contains_key("busy") && sessions.contains_key("new"));

    // A session with a request or event stream in flight is never evicted.
    let held = Arc::clone(&sessions["recent"].1);
    let fresh = Arc::clone(&sessions["new"].1);
    assert!(admit(&mut sessions, "refused".into(), Arc::new("refused"), 3).is_err());
    assert_eq!(sessions.len(), 3);
    assert!(!sessions.contains_key("refused"));
    drop((held, fresh, busy));
}
