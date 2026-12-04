//! Stream inspection and call admission for reviewed managed MCP routes.

use super::{Request, invalid, lock, respond, respond_text};
use crate::integrations::agent_config::{
    catalog::{MAX_BYTES, MAX_PAGES, MAX_TOOLS},
    managed_catalog::{Grant, Route},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    net::TcpStream,
    ops::ControlFlow,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

const MAX_PENDING: usize = 128;
const MAX_PER_ROUTE: usize = 32;
const CURSOR_LIMIT: usize = 1024;
const RETENTION: Duration = Duration::from_mins(2);
type CursorKey = (PathBuf, String, String);

#[derive(Deserialize)]
struct Envelope {
    method: Option<String>,
    #[serde(default)]
    id: Value,
    params: Option<Params>,
}

#[derive(Deserialize)]
struct Params {
    name: Option<String>,
    cursor: Option<String>,
}

#[derive(Default)]
pub(super) struct State(Mutex<Tracking>);

#[derive(Default)]
struct Tracking {
    routes: BTreeMap<PathBuf, RouteActivity>,
    pending: BTreeMap<CursorKey, Listing>,
    resumable: BTreeMap<CursorKey, (Instant, ListRequest)>,
}

#[derive(Default)]
struct RouteActivity {
    exchanges: usize,
    failure: Option<PendingRevocation>,
}

struct PendingRevocation {
    route: Route,
    server: String,
    retry_at: Instant,
}

impl RouteActivity {
    fn retry(&mut self) {
        if let Some(failure) = &mut self.failure
            && failure.retry_at <= Instant::now()
        {
            if failure.route.revoke(&failure.server).is_ok() {
                self.failure = None;
            } else {
                failure.retry_at = Instant::now() + Duration::from_secs(1);
            }
        }
    }
}

impl Tracking {
    fn reserve(&mut self, marker: &Path) -> bool {
        if !self.routes.contains_key(marker) && self.routes.len() >= MAX_PENDING {
            let retired = self
                .routes
                .iter_mut()
                .find(|(_, activity)| {
                    activity.exchanges == 0
                        && activity
                            .failure
                            .as_ref()
                            .is_some_and(|failure| failure.retry_at <= Instant::now())
                })
                .and_then(|(key, activity)| {
                    activity.retry();
                    activity.failure.is_none().then(|| key.clone())
                });
            if let Some(key) = retired {
                self.routes.remove(&key);
            } else {
                return false;
            }
        }
        self.routes.entry(marker.to_owned()).or_default().exchanges += 1;
        true
    }
}

struct Listing {
    since: Instant,
    names: BTreeSet<String>,
    cursors: BTreeSet<String>,
    first_seen: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct ListRequest {
    id: Value,
    cursor: Option<String>,
    session: String,
}

pub(super) struct Exchange<'a> {
    state: &'a State,
    route: Route,
    marker: PathBuf,
    server: String,
    grant: Grant,
    list: Option<ListRequest>,
    resuming: bool,
}

pub(super) type Admission<'a> = ControlFlow<(), Option<Exchange<'a>>>;

impl State {
    pub(super) fn admit(
        &self,
        route: Option<Route>,
        request: &Request,
        out: &mut TcpStream,
    ) -> io::Result<Admission<'_>> {
        let Some(route) = route else {
            return Ok(ControlFlow::Continue(None));
        };
        let Ok((server, grant)) = route.accepted(&request.target) else {
            respond_text(
                out,
                503,
                &format!(
                    "Managed MCP configuration changed. Run `hub setup{}` and reconnect this server in your agent.",
                    route.scope_flag()
                ),
            )?;
            return Ok(ControlFlow::Break(()));
        };
        if !grant.guarded() {
            return Ok(ControlFlow::Continue(None));
        }
        let session = request.header("mcp-session-id").unwrap_or_default();
        let marker = route.marker_location();
        let resume = (request.method == "GET")
            .then(|| request.header("last-event-id"))
            .flatten();
        let mut list = resume
            .filter(|id| cursor_ok(id) && session.len() <= CURSOR_LIMIT)
            .and_then(|id| {
                let mut tracking = lock(&self.0);
                tracking
                    .resumable
                    .retain(|_, (at, _)| at.elapsed() < RETENTION);
                tracking
                    .resumable
                    .get(&(marker.clone(), session.into(), id.into()))
                    .map(|(_, list)| list.clone())
            });
        if request.method == "POST" {
            let Ok(message) = serde_json::from_slice::<Envelope>(&request.body) else {
                respond_text(out, 400, "Managed MCP expects a single JSON-RPC message")?;
                return Ok(ControlFlow::Break(()));
            };
            match message.method.as_deref() {
                Some("tools/call") => {
                    let Some(name) = message
                        .params
                        .as_ref()
                        .and_then(|params| params.name.as_deref())
                    else {
                        respond_text(out, 400, "Managed MCP tools/call requires a tool name")?;
                        return Ok(ControlFlow::Break(()));
                    };
                    if grant.covers(name) && self.revoked(&route, &marker) {
                        let reply = json!({"jsonrpc":"2.0", "id":message.id, "error":{
                            "code":-32000, "message":format!("Managed MCP approvals for {server} are paused. {}", route.recovery(&server)),
                            "data":{"code":"catalog_review_required"}
                        }});
                        respond(
                            out,
                            200,
                            &[("Content-Type", "application/json")],
                            reply.to_string().as_bytes(),
                        )?;
                        return Ok(ControlFlow::Break(()));
                    }
                }
                Some("tools/list") if !message.id.is_null() => {
                    list = Some(ListRequest {
                        id: message.id,
                        cursor: message.params.and_then(|params| params.cursor),
                        session: session.to_owned(),
                    });
                }
                _ => {}
            }
        }
        if !lock(&self.0).reserve(&marker) {
            respond_text(out, 503, CAPACITY_MESSAGE)?;
            return Ok(ControlFlow::Break(()));
        }
        Ok(ControlFlow::Continue(Some(Exchange {
            state: self,
            route,
            marker,
            server,
            grant,
            list,
            resuming: resume.is_some(),
        })))
    }

    fn revoked(&self, route: &Route, marker: &Path) -> bool {
        let mut tracking = lock(&self.0);
        if let Some(activity) = tracking.routes.get_mut(marker) {
            activity.retry();
            if activity.failure.is_some() {
                return true;
            }
            if activity.exchanges == 0 {
                tracking.routes.remove(marker);
            }
        }
        route.revoked().unwrap_or(true)
    }
}

impl Drop for Exchange<'_> {
    fn drop(&mut self) {
        let mut tracking = lock(&self.state.0);
        let activity = tracking
            .routes
            .get_mut(&self.marker)
            .expect("reserved route");
        activity.exchanges -= 1;
        if activity.exchanges == 0 && activity.failure.is_none() {
            tracking.routes.remove(&self.marker);
        }
    }
}

pub(super) const CAPACITY_MESSAGE: &str =
    "Managed MCP catalog tracking is temporarily busy. Retry the request or reconnect this server.";

fn check_capacity<T>(entries: &BTreeMap<CursorKey, T>, marker: &Path) -> io::Result<()> {
    let route_entries = entries
        .keys()
        .filter(|(route, _, _)| route == marker)
        .count();
    if entries.len() >= MAX_PENDING || route_entries >= MAX_PER_ROUTE {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, CAPACITY_MESSAGE));
    }
    Ok(())
}

impl Exchange<'_> {
    pub(super) fn inspecting_json(&self) -> bool {
        self.list.is_some()
    }

    pub(super) fn uninspectable(&self) -> io::Result<()> {
        self.revoke(&mut lock(&self.state.0))
    }

    fn revoke(&self, tracking: &mut Tracking) -> io::Result<()> {
        let activity = tracking
            .routes
            .get_mut(&self.marker)
            .expect("reserved route");
        match self.route.revoke(&self.server) {
            Ok(()) => {
                activity.failure = None;
                Ok(())
            }
            Err(error) => {
                activity.failure = Some(PendingRevocation {
                    route: self.route.clone(),
                    server: self.server.clone(),
                    retry_at: Instant::now() + Duration::from_secs(1),
                });
                Err(io::Error::other(error))
            }
        }
    }

    fn remember_event(&self, event_id: &str) -> io::Result<()> {
        let Some(list) = &self.list else {
            return Ok(());
        };
        if !cursor_ok(event_id) || list.session.len() > CURSOR_LIMIT {
            return Ok(());
        }
        if !matches!(&list.id, Value::Number(_))
            && list.id.as_str().is_none_or(|id| id.len() > CURSOR_LIMIT)
        {
            return self.uninspectable();
        }
        if list
            .cursor
            .as_deref()
            .is_some_and(|cursor| !cursor_ok(cursor))
        {
            return self.uninspectable();
        }
        let mut tracking = lock(&self.state.0);
        tracking
            .resumable
            .retain(|_, (at, _)| at.elapsed() < RETENTION);
        let key = (
            self.marker.clone(),
            list.session.clone(),
            event_id.to_owned(),
        );
        if let Some((at, previous)) = tracking.resumable.get_mut(&key) {
            if previous != list {
                return self.revoke(&mut tracking);
            }
            *at = Instant::now();
        } else {
            check_capacity(&tracking.resumable, &self.marker)?;
            tracking
                .resumable
                .insert(key, (Instant::now(), list.clone()));
        }
        Ok(())
    }

    pub(super) fn observe(&self, bytes: &[u8]) -> io::Result<()> {
        let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
            return self.uninspectable();
        };
        if message["method"] == "notifications/tools/list_changed" {
            return self.uninspectable();
        }
        if let Some(list) = &self.list
            && message.get("id") == Some(&list.id)
            && message["result"].is_object()
        {
            let mut tracking = lock(&self.state.0);
            if !self.observe_page(&mut tracking, list, &message["result"])? {
                self.revoke(&mut tracking)?;
            }
        } else if self.resuming && message["result"].get("tools").is_some() {
            // Continuity can be lost across expiration, saturation or a listener
            // restart. A catalog reply without its request cannot prove approval.
            self.uninspectable()?;
        }
        Ok(())
    }

    fn observe_page(
        &self,
        tracking: &mut Tracking,
        list: &ListRequest,
        page: &Value,
    ) -> io::Result<bool> {
        let Some(tools) = page["tools"].as_array() else {
            return Ok(false);
        };
        let next = match page.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(cursor)) if cursor_ok(cursor) => Some(cursor.clone()),
            Some(_) => return Ok(false),
        };
        if list.session.len() > CURSOR_LIMIT
            || list
                .cursor
                .as_deref()
                .is_some_and(|cursor| !cursor_ok(cursor))
        {
            return Ok(false);
        }
        tracking
            .pending
            .retain(|_, scan| scan.since.elapsed() < RETENTION);
        let key = |cursor| (self.marker.clone(), list.session.clone(), cursor);
        let mut scan = list
            .cursor
            .as_ref()
            .and_then(|cursor| tracking.pending.remove(&key(cursor.clone())))
            .unwrap_or_else(|| Listing {
                since: Instant::now(),
                names: BTreeSet::new(),
                cursors: list.cursor.iter().cloned().collect(),
                first_seen: list.cursor.is_none(),
            });
        if scan.names.len() + tools.len() > MAX_TOOLS
            || !tools.iter().all(|tool| {
                self.grant
                    .observe_tool(tool)
                    .is_some_and(|name| scan.names.insert(name))
            })
        {
            return Ok(false);
        }
        if let Some(next) = next {
            if scan.cursors.len() + 1 >= MAX_PAGES || !scan.cursors.insert(next.clone()) {
                return Ok(false);
            }
            let key = key(next);
            if let Some(pending) = tracking.pending.get(&key) {
                return Ok(pending.names == scan.names && pending.cursors == scan.cursors);
            }
            check_capacity(&tracking.pending, &self.marker)?;
            tracking.pending.insert(key, scan);
            return Ok(true);
        }
        Ok(!scan.first_seen
            || self
                .grant
                .approved
                .keys()
                .all(|name| scan.names.contains(name)))
    }
}

fn cursor_ok(cursor: &str) -> bool {
    !cursor.is_empty() && cursor.len() <= CURSOR_LIMIT
}

/// SSE may split any line or UTF-8 sequence across transport chunks.
/// Observe each dispatched event before its terminating bytes reach the agent.
#[derive(Default)]
pub(super) struct Events {
    line: Vec<u8>,
    data: Vec<u8>,
    event_id: Option<String>,
    after_cr: bool,
    first_line: bool,
}

impl Events {
    pub(super) fn observe(&mut self, bytes: &[u8], exchange: &Exchange<'_>) -> io::Result<()> {
        for &byte in bytes {
            let after_cr = std::mem::replace(&mut self.after_cr, byte == b'\r');
            if byte == b'\n' && after_cr {
                continue;
            }
            if matches!(byte, b'\r' | b'\n') {
                let line = if self.first_line {
                    self.line.as_slice()
                } else {
                    self.line
                        .strip_prefix(b"\xef\xbb\xbf")
                        .unwrap_or(&self.line)
                };
                self.first_line = true;
                if line.is_empty() {
                    if !self.data.is_empty() && !self.data.iter().all(u8::is_ascii_whitespace) {
                        exchange.observe(&self.data)?;
                    }
                    if let Some(id) = self.event_id.take() {
                        exchange.remember_event(&id)?;
                    }
                    self.data.clear();
                } else if let Some(id) = line.strip_prefix(b"id:") {
                    let id = id.strip_prefix(b" ").unwrap_or(id);
                    if !id.contains(&0) {
                        self.event_id = std::str::from_utf8(id)
                            .ok()
                            .filter(|id| cursor_ok(id))
                            .map(str::to_owned);
                    }
                } else if line == b"id" {
                    self.event_id = None;
                } else if line == b"data" || line.starts_with(b"data:") {
                    let data = line.get(5..).unwrap_or_default();
                    self.data
                        .extend_from_slice(data.strip_prefix(b" ").unwrap_or(data));
                    self.data.push(b'\n');
                }
                self.line.clear();
            } else {
                self.line.push(byte);
            }
            if (self.line.len() + self.data.len()) as u64 > MAX_BYTES {
                exchange.uninspectable()?;
                return Err(invalid("Managed MCP event exceeds the catalog size limit"));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::agent_config::layout::{Root, Scope};

    fn exchange<'a>(state: &'a State, root: &Root, entry: &str) -> Exchange<'a> {
        let grant = Grant {
            generation: "00000000-0000-4000-8000-000000000000".into(),
            approved: [("previously_approved".into(), "fingerprint".into())].into(),
            default_allow: false,
            exceptions: BTreeSet::new(),
        };
        let route = Route::new(root, entry, &grant);
        let marker = route.marker_location();
        assert!(lock(&state.0).reserve(&marker));
        Exchange {
            state,
            route,
            marker,
            server: "acme".into(),
            grant,
            list: None,
            resuming: false,
        }
    }

    fn start(exchange: &Exchange<'_>, session: usize) -> io::Result<bool> {
        lock_page(
            exchange,
            session,
            None,
            &json!({"tools":[],"nextCursor":"next"}),
        )
    }

    fn lock_page(
        exchange: &Exchange<'_>,
        session: usize,
        cursor: Option<&str>,
        page: &Value,
    ) -> io::Result<bool> {
        let list = ListRequest {
            id: json!(1),
            session: session.to_string(),
            cursor: cursor.map(str::to_owned),
        };
        exchange.observe_page(&mut lock(&exchange.state.0), &list, page)
    }

    #[test]
    fn catalog_listing_capacity_is_transient_and_keeps_tracked_removal_checks() {
        let state = State::default();
        let temp = assert_fs::TempDir::new().unwrap();
        let root = Root::new(temp.path().canonicalize().unwrap(), Scope::Project);
        let routes: Vec<_> = (0..=MAX_PENDING / MAX_PER_ROUTE)
            .map(|index| exchange(&state, &root, &index.to_string()))
            .collect();
        for route in &routes[..routes.len() - 1] {
            for index in 0..MAX_PER_ROUTE {
                assert!(start(route, index).unwrap());
            }
        }
        let newcomer = routes.last().unwrap();
        assert_eq!(
            start(newcomer, 0).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!state.revoked(&newcomer.route, &newcomer.marker));
        // A listing admitted before capacity filled still checks for an approved tool missing from its final page.
        assert!(!lock_page(&routes[0], 0, Some("next"), &json!({"tools":[]})).unwrap());
        assert!(start(newcomer, 0).unwrap());
    }

    #[test]
    fn catalog_listing_limit_is_per_route_and_failed_marker_writes_are_retried() {
        let state = State::default();
        let temp = assert_fs::TempDir::new().unwrap();
        let root = Root::new(temp.path().canonicalize().unwrap(), Scope::Project);
        let first = exchange(&state, &root, "first");
        let other = exchange(&state, &root, "other");
        for index in 0..MAX_PER_ROUTE {
            assert!(start(&first, index).unwrap());
        }
        assert_eq!(
            start(&first, MAX_PER_ROUTE).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(start(&other, 0).unwrap());

        std::fs::create_dir_all(&first.marker).unwrap();
        assert!(first.uninspectable().is_err());
        assert!(state.revoked(&first.route, &first.marker));
        assert!(!state.revoked(&other.route, &other.marker));
        std::fs::remove_dir(&first.marker).unwrap();
        lock(&state.0)
            .routes
            .get_mut(&first.marker)
            .unwrap()
            .failure
            .as_mut()
            .unwrap()
            .retry_at = Instant::now();
        assert!(state.revoked(&first.route, &first.marker));
        assert!(first.route.revoked().unwrap());
        assert!(lock(&state.0).routes[&first.marker].failure.is_none());
    }
}
