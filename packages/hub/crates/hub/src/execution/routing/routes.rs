//! Gateway enablement, URL discovery and generation-bound route synchronization.

use super::gateway::worker::Upstream;
#[cfg(unix)]
use crate::execution::compose;
use crate::execution::coordination::select_workspace;
#[cfg(unix)]
use crate::execution::process::model::Plan;
use crate::execution::process::model::{Route, Run};
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::model::{Error, Registry, Result, RuntimeState, Workspace};
use serde_json::{Value, json};
use std::{net::SocketAddr, path::Path};

/// Ports tried from the default when a project's first gateway picks one.
const GATEWAY_CANDIDATES: u16 = 32;

impl Engine {
    pub(crate) fn urls_page(
        &self,
        selector: &str,
        page: &crate::features::pagination::Arguments,
    ) -> Result<Value> {
        let value = self.urls(selector)?;
        let scope = crate::features::pagination::scope("process_url", &value["workspace_id"])?;
        let start = crate::features::pagination::start(&scope, page)?;
        let ports: std::collections::BTreeMap<_, _> = value["ports"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, endpoint)| (format!("p:{name}"), ("port", name, endpoint)))
            .collect();
        let routes: std::collections::BTreeMap<_, _> = value["routes"]
            .as_object()
            .into_iter()
            .flatten()
            .map(|(name, route)| (format!("r:{name}"), ("route", name, route)))
            .collect();
        let rows = ports
            .into_iter()
            .chain(routes)
            .filter(|(key, _)| {
                start
                    .as_ref()
                    .is_none_or(|start| key.as_bytes() > start.as_slice())
            })
            .map(|(key, value)| (key.into_bytes(), value));
        let mut result = crate::features::pagination::collect(
            &scope,
            page,
            rows,
            |(kind, name, value)| {
                Ok(if kind == "port" {
                    json!({"kind":kind,"name":name,"endpoint":value})
                } else {
                    json!({"kind":kind,"name":name,"route":value})
                })
            },
            "workspace_show",
        )?;
        for field in ["workspace_id", "address", "state", "gateway"] {
            result[field] = value[field].clone();
        }
        Ok(result)
    }

    /// Binds the listener before persisting it; a refusal changes no settings.
    /// Listens on `port`, or without one on the project's saved port, else the
    /// first free port from the default upward, and saves it for the project.
    /// Another project's gateway holds its port by listening on it.
    pub(crate) fn enable_gateway(&self, port: Option<u16>) -> Result<Value> {
        let saved = lock(&self.store)?.state.gateway_port;
        let port = match port.or(saved) {
            Some(0) => return Err(Error::new("gateway_port", "select a port from 1 to 65535")),
            Some(port) => {
                self.gateway.listen(port)?;
                port
            }
            None => self.listen_on_free_port()?,
        };
        let mut store = lock(&self.store)?;
        if store.state.gateway_port != Some(port) {
            store.update(|state| {
                state.gateway_port = Some(port);
                Ok(())
            })?;
        }
        drop(store);
        self.gateway.status(Some(port))
    }

    fn listen_on_free_port(&self) -> Result<u16> {
        let first = crate::execution::routing::gateway::DEFAULT_PORT;
        let mut last = None;
        for port in first..first.saturating_add(GATEWAY_CANDIDATES) {
            match self.gateway.listen(port) {
                Ok(()) => return Ok(port),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or_else(|| {
            Error::new(
                "gateway_port",
                "no free gateway port; select one with --port",
            )
        }))
    }

    /// Reports direct endpoints for the current generation and live gateway URLs.
    pub(crate) fn urls(&self, selector: &str) -> Result<Value> {
        let version = self.version();
        let workspace = select_workspace(&version.state, selector)?;
        Ok(self.workspace_endpoint_view(&version.state, &workspace))
    }

    /// Select the registration and its endpoints from one manager read. An
    /// ID supplied by a linked checkout must never be interpreted as a name.
    pub(crate) fn workspace_urls(&self, id: Option<&str>, checkout: &Path) -> Result<Value> {
        let version = self.version();
        let state = &version.state;
        let root_workspace;
        let id = if let Some(id) = id {
            id
        } else {
            root_workspace = crate::workspaces::select_registered(state, checkout)?;
            &root_workspace
        };
        let workspace = state
            .workspaces
            .get(id)
            .filter(|workspace| workspace.removal.is_none() && workspace.checkout.path == checkout)
            .ok_or_else(|| {
                Error::new(
                    "workspace_selection",
                    "Workspace checkout no longer matches its registration",
                )
            })?;
        Ok(self.workspace_endpoint_view(state, workspace))
    }

    // The committed registry version stays readable while gateway I/O waits.
    fn workspace_endpoint_view(&self, state: &Registry, workspace: &Workspace) -> Value {
        let runs: Vec<_> = state
            .runs
            .live()
            .map(|(_, run)| run)
            .filter(|run| {
                run.workspace_id == workspace.id
                    && (workspace.runtime_id.as_ref() == Some(&run.id)
                        || state.executions.instances.contains_key(&run.id))
            })
            .collect();
        let gateway = self.gateway.listening_port();
        #[cfg(unix)]
        let (generation_fence, dispatch_refusal) = if gateway.is_some() {
            self.gateway.routing_capabilities()
        } else {
            (false, false)
        };
        #[cfg(not(unix))]
        let (generation_fence, dispatch_refusal) = (gateway.is_some(), gateway.is_some());
        let address = state.address(workspace);
        let active = |run: &&Run| {
            run.manager_id == self.manager_id
                && !run.stop_requested
                && matches!(
                    run.state,
                    RuntimeState::Starting | RuntimeState::Running | RuntimeState::Degraded
                )
        };
        let mut routes = serde_json::Map::new();
        let mut direct = serde_json::Map::new();
        for run in runs.iter().copied().filter(active) {
            let dependencies_healthy = state.executions.service_dependencies_ready(&run.id);
            for (name, lease) in &run.ports {
                if dependencies_healthy
                    && let Some(address) = run
                        .endpoints
                        .get(name)
                        .and_then(|status| super::ports::verified_loopback(status))
                {
                    direct.insert(
                        name.clone(),
                        json!(SocketAddr::new(address, lease.port).to_string()),
                    );
                }
            }
            for (service, route) in &run.routes {
                let endpoint = run.endpoints.get(&route.port).map(String::as_str);
                let upstream = Upstream::new(route.upstream, route.upstream_ipv6);
                let delegated = state
                    .node_plans
                    .get(&run.id)
                    .is_some_and(|plan| plan.docker_publishes(service, route.upstream));
                let direct_ready = dependencies_healthy
                    && route.state == "published"
                    && route_endpoint(route, endpoint, delegated) == Some(route.upstream_ipv6);
                let live = direct_ready && self.gateway.live(&route.host, &run.id);
                let state = if route.state == "published" && !live {
                    "suspended"
                } else {
                    &route.state
                };
                routes.insert(
                    service.clone(),
                    json!({
                        "host": route.host,
                        "generation_id": run.id,
                        "generation_fence": generation_fence,
                        "dispatch_refusal": dispatch_refusal,
                        "state": state,
                        "direct_url": direct_ready.then(|| format!("http://{}/", upstream.address())),
                        "gateway_url": gateway.filter(|_| live).map(|port| format!("http://{}:{port}/", route.host)),
                    }),
                );
            }
        }
        json!({
            "workspace_id": workspace.id,
            "address": address,
            "generation_id": (runs.len() == 1).then(|| runs[0].id.clone()),
            "generations": runs.iter().map(|run| &run.id).collect::<Vec<_>>(),
            "state": if runs.iter().any(|run| run.state == RuntimeState::RecoveryRequired) { "recovery_required" } else if runs.iter().any(|run| run.state == RuntimeState::Degraded) { "degraded" } else if runs.iter().any(|run| run.manager_id != self.manager_id || run.state == RuntimeState::Stopping) { "stopping" } else if runs.iter().any(|run| run.state == RuntimeState::Starting) { "starting" } else if runs.is_empty() { "stopped" } else { "running" },
            "gateway": gateway.map(|port| format!("127.0.0.1:{port}")),
            "ports": direct,
            "routes": routes,
        })
    }

    /// Registers a new generation's routes as known but unavailable.
    #[cfg(unix)]
    pub(crate) fn reserve_routes(&self, run: &Run) {
        for route in run.routes.values() {
            if let Err(error) = self
                .gateway
                .reserve(&route.host, &run.workspace_id, &run.id)
            {
                eprintln!("hub manager: route {}: {error}", route.host);
            }
        }
    }

    /// Publishes only ready services with verified endpoints, and suspends the rest.
    #[cfg(unix)]
    pub(crate) fn sync_routes(&self, plan: &Plan, run: &mut Run, stopping: bool) {
        if stopping || run.state == RuntimeState::Stopping {
            self.withdraw_routes(run);
            return;
        }
        let dependencies_healthy = lock(&self.store)
            .is_ok_and(|store| store.state.executions.service_dependencies_ready(&run.id));
        for (service, route) in &mut run.routes {
            // Publication needs a verified endpoint. Native routes can keep a
            // published endpoint through a missed sample while the guard watches
            // for application exit. Delegated routes need Docker evidence.
            let endpoint = run.endpoints.get(&route.port).map(String::as_str);
            let service_ready =
                if let (Some(target), Some(member)) = (&route.target, &route.compose_service) {
                    run.services
                        .get(target)
                        .is_some_and(|observation| member_ready(observation, member))
                } else {
                    healthy(plan, &run.services, service)
                };
            let delegated = plan.docker_publishes(service, route.upstream);
            let address = route_endpoint(route, endpoint, delegated).filter(|_| {
                dependencies_healthy
                    && service_ready
                    && plan.ports[&route.port].port == route.upstream
            });
            let result = if let Some(ipv6) = address
                && (route.state != "published" || route.upstream_ipv6 != ipv6)
            {
                self.gateway
                    .publish(
                        &route.host,
                        &run.workspace_id,
                        &run.id,
                        Upstream::new(route.upstream, ipv6),
                    )
                    .map(|()| {
                        route.upstream_ipv6 = ipv6;
                        "published"
                    })
            } else if address.is_none() && route.state == "published" {
                self.gateway
                    .suspend(&route.host, &run.id)
                    .map(|()| "suspended")
            } else {
                continue;
            };
            match result {
                Ok(state) => route.state = state.into(),
                Err(error) => {
                    route.state = "suspended".into();
                    if run.failure.is_none() {
                        run.failure = Some(if error.code == "gateway_upgrade_required" {
                            format!("{service}: {error}")
                        } else {
                            format!("{service}: {}", error.code)
                        });
                    }
                }
            }
        }
    }
}

fn route_endpoint(route: &Route, endpoint: Option<&str>, delegated: bool) -> Option<bool> {
    match endpoint? {
        "verified_ipv6" => Some(true),
        "verified" => Some(false),
        "verified_wildcard_ipv6" if delegated => Some(true),
        "verified_wildcard" if delegated => Some(false),
        "unobserved" if !delegated && route.state == "published" => Some(route.upstream_ipv6),
        _ => None,
    }
}

#[cfg(unix)]
fn member_ready(observation: &crate::execution::process::model::Observation, member: &str) -> bool {
    observation.report.as_ref().is_some_and(|report| {
        compose::guard_running(report)
            && report.issues.is_empty()
            && report
                .compose
                .as_ref()
                .is_some_and(|receipt| receipt.healthy_services.contains(member))
    })
}

/// A route stays published only while its service and whole dependency closure are healthy.
#[cfg(unix)]
fn healthy(
    plan: &Plan,
    services: &std::collections::BTreeMap<String, crate::execution::process::model::Observation>,
    service: &str,
) -> bool {
    let mut pending = vec![(service, true)];
    let mut seen = std::collections::BTreeSet::new();
    while let Some((name, long_running)) = pending.pop() {
        let phase = services.get(name).map_or("", |s| s.phase.as_str());
        let ok = if long_running {
            matches!(phase, "ready" | "running")
        } else {
            phase == "completed"
        };
        if !ok {
            return false;
        }
        if seen.insert(name) {
            for (dependency, condition) in &plan.services[name].dependencies {
                pending.push((
                    dependency,
                    *condition == crate::features::configuration::model::Condition::Ready,
                ));
            }
        }
    }
    true
}

#[cfg(unix)]
impl Engine {
    /// Withdraws an exact generation's routes before its leases can be released.
    pub(crate) fn withdraw_routes(&self, run: &mut Run) {
        if let Err(error) = self.gateway.withdraw(&run.id) {
            run.cleanup_errors.push(error.code);
            return;
        }
        for route in run.routes.values_mut() {
            route.state = "withdrawn".into();
        }
    }
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;

    #[test]
    fn direct_endpoints_use_verified_address_families() {
        for (status, expected) in [
            ("verified", Some("127.0.0.1:4820")),
            ("verified_ipv6", Some("[::1]:4820")),
            ("verified_wildcard", Some("127.0.0.1:4820")),
            ("verified_wildcard_ipv6", Some("[::1]:4820")),
            ("unverified", None),
        ] {
            let endpoint = super::super::ports::verified_loopback(status)
                .map(|address| SocketAddr::new(address, 4820).to_string());
            assert_eq!(endpoint.as_deref(), expected, "{status}");
        }
    }

    #[test]
    fn gateway_route_proof_requires_docker_for_wildcard_bindings() {
        let route = Route {
            target: None,
            compose_service: None,
            host: "api.localhost".into(),
            port: "API_PORT".into(),
            upstream: 4820,
            upstream_ipv6: true,
            state: "published".into(),
        };
        for (status, native, docker) in [
            ("verified", Some(false), Some(false)),
            ("verified_ipv6", Some(true), Some(true)),
            ("verified_wildcard", None, Some(false)),
            ("verified_wildcard_ipv6", None, Some(true)),
            ("unobserved", Some(true), None),
            ("unverified", None, None),
        ] {
            assert_eq!(
                route_endpoint(&route, Some(status), false),
                native,
                "{status}"
            );
            assert_eq!(
                route_endpoint(&route, Some(status), true),
                docker,
                "{status}"
            );
        }
    }

    #[test]
    fn compose_member_routes_use_their_own_health_even_when_the_group_is_unhealthy() {
        let mut observation: crate::execution::process::model::Observation = serde_json::from_value(json!({
            "phase":"unhealthy","guard":null,"report":{
                "generation_id":"generation","service":"stack","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},"phase":"running","application":null,"members":[],"exit_code":null,"signal":null,"healthy":false,"cleaned":false,"issues":[],
                "compose":{"engine":"engine","containers":{},"networks":{},"volumes":{},"healthy_services":["frontend"],"pending":{"api":"health=starting"}}
            }
        })).unwrap();
        assert!(member_ready(&observation, "frontend"));
        assert!(!member_ready(&observation, "api"));
        observation.report.as_mut().unwrap().phase = compose::STARTUP_ENGINE_PROBE_PHASE.into();
        assert!(member_ready(&observation, "frontend"));
        assert!(!member_ready(&observation, "api"));
        observation.report.as_mut().unwrap().phase = "stopping".into();
        assert!(!member_ready(&observation, "frontend"));
    }
}
