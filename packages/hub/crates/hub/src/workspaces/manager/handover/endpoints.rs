//! Live gateway admission keeps proving exact endpoint owners while inspectors pause.
use crate::execution::routing::gateway::worker::Upstream;
use crate::{
    execution::process::{model::Native, probes},
    workspaces::{
        engine::{Engine, lock},
        model::{Error, Registry, Result, RuntimeState},
    },
};
use std::{collections::BTreeMap, time::Instant};

fn bindings(state: &Registry) -> Result<BTreeMap<String, (Upstream, Native)>> {
    let mut bindings = BTreeMap::new();
    for run in state
        .runs
        .values()
        .filter(|run| run.state != RuntimeState::Stopped)
    {
        for (target, route) in run
            .routes
            .iter()
            .filter(|(_, route)| route.state == "published")
        {
            let service = run.services.get(route.target.as_deref().unwrap_or(target));
            // Docker owns the published host listener, outside the guard's
            // process group. Defer before installing any native checks.
            if route.compose_service.is_some()
                || service
                    .and_then(|service| service.report.as_ref())
                    .is_some_and(|report| report.compose.is_some())
                || state
                    .node_plans
                    .get(&run.id)
                    .is_some_and(|plan| plan.docker_publishes(target, route.upstream))
            {
                return Err(Error::new(
                    "handover_deferred",
                    format!(
                        "published route {} requires Docker ownership verification",
                        route.host
                    ),
                ));
            }
            let guard = service
                .and_then(|service| service.guard.clone())
                .ok_or_else(|| {
                    Error::new("handover_deferred", "published route has no verified guard")
                })?;
            bindings.insert(
                route.host.clone(),
                (Upstream::new(route.upstream, route.upstream_ipv6), guard),
            );
        }
    }
    Ok(bindings)
}

pub(super) fn protect(engine: &Engine) -> Result<()> {
    let bindings = bindings(&lock(&engine.store)?.state)?;
    engine.gateway.check_endpoints(
        bindings
            .into_iter()
            .map(|(host, (_, guard))| (host, guard))
            .collect(),
    )
}

pub(super) fn validate(engine: &Engine, deadline: Instant) -> Result<()> {
    let bindings = bindings(&lock(&engine.store)?.state)?;
    for (_, (upstream, guard)) in bindings {
        if Instant::now() >= deadline
            || !upstream.matches_proof(probes::ownership(upstream.address().port(), &guard)?)
        {
            return Err(Error::new(
                "handover_deferred",
                "gateway endpoint changed or cannot be verified within the handover budget",
            ));
        }
    }
    Ok(())
}

pub(super) fn release(engine: &Engine) -> Result<()> {
    engine.gateway.check_endpoints(BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution::process::model::Run;
    use serde_json::json;

    #[test]
    fn published_compose_routes_defer_before_building_native_listener_checks() {
        let mut state = Registry::default();
        let guard = json!({"pid":1,"birth_seconds":0,"birth_micros":0});
        let mut run: Run = serde_json::from_value(json!({
            "id":"generation","workspace_id":"workspace","operation_id":"operation","manager_id":"manager",
            "plan_path":"/unused","plan_digest":"digest","inputs_digest":"digest","environment_digest":"digest","environment_keys":[],
            "state":"running","stop_requested":false,"failure":null,"cleanup_errors":[],"storage":null,
            "services":{"stack":{"guard":guard,"phase":"running","report":{
                "generation_id":"generation","service":"stack","guard":guard,"phase":"running","application":null,
                "members":[],"exit_code":null,"signal":null,"healthy":true,"cleaned":false,"issues":[],
                "compose":{"engine":"engine","containers":{},"networks":{},"volumes":{},"healthy_services":["web"]}
            }}},
            "routes":{"stack":{"host":"stack.s0123456789ab.localhost","port":"WEB","upstream":4781,"state":"published"}}
        })).unwrap();
        let group = run.routes.remove("stack").unwrap();
        let mut native = group.clone();
        native.host = "native.s0123456789ab.localhost".into();
        let mut native_service = run.services["stack"].clone();
        native_service.report = None;
        run.services.insert("native".into(), native_service);
        let mut member = group.clone();
        member.target = Some("stack".into());
        member.compose_service = Some("web".into());
        for (name, route) in [("stack", group), ("stack-web", member)] {
            run.routes = BTreeMap::from([("native".into(), native.clone()), (name.into(), route)]);
            state.runs.insert(run.id.clone(), run.clone());
            let error = bindings(&state).unwrap_err();
            assert_eq!(error.code, "handover_deferred");
            assert!(error.message.contains("Docker"), "{error}");
            let saved = state.runs.get_mut(&run.id).unwrap();
            saved.routes.get_mut(name).unwrap().state = "pending".into();
            let checks = bindings(&state).unwrap();
            assert_eq!(checks.len(), 1);
            assert!(checks.contains_key(&native.host));
        }
    }
}
