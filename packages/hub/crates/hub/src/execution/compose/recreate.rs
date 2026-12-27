//! Replaces one member's container with its current configuration while the rest of
//! its group keeps running.
//!
//! The manager compares the current configuration with the group's and freezes the
//! result as a [`Recreation`]. The operation's guard then checks everything it can
//! before it stops the old container, and settles any interruption from a fresh Docker
//! inventory.

use super::{DeferredBind, Input};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;

#[cfg(unix)]
use super::{
    Error, Members, Object, Plan, Receipt, Result,
    maintenance::{
        Group, Maintenance, backoff, blocker, interrupted, pause, recovery, retire_local,
        save_output, submit,
    },
    process, provision, resources, same_replacement_engine, storage,
};
#[cfg(unix)]
use crate::execution::process::{digest, model::Service};
#[cfg(unix)]
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, Instant},
};

/// One member's settings from the current configuration, ready to apply.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recreation {
    spec: Value,
    inputs: Vec<Input>,
    deferred: BTreeSet<DeferredBind>,
    /// Setting names this recreation changes.
    changed: BTreeSet<String>,
    /// Other configuration changes, which it leaves unapplied.
    pub(crate) waiting: BTreeSet<String>,
    /// Identifies the whole configuration, once nothing else waits.
    pub(crate) applied: Option<String>,
    /// Identifies the group's member record that all of this was compared with.
    compared_with: String,
}

/// Settings that involve other members or resources, so one member can't change them.
#[cfg(unix)]
const GROUP_SETTINGS: [&str; 9] = [
    "configs",
    "depends_on",
    "deploy",
    "network_mode",
    "networks",
    "ports",
    "scale",
    "secrets",
    "volumes",
];

#[cfg(unix)]
pub(super) const OPERATION: &str = "recreate-operation.json";

/// Written before the first Docker effect. Kept until a fresh inventory shows what
/// happened to the member's container.
#[cfg(unix)]
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Intent {
    /// The group's member record before this recreation.
    previous: Members,
    /// The old container is gone, and Docker may have received the new one.
    creating: bool,
}

/// What an inventory shows after a recreation.
#[cfg(unix)]
enum Settled {
    /// The old container is still there, with its old settings.
    Kept,
    Created(Object),
    /// The old container is gone, without a replacement Hub can verify.
    Missing(Error),
}

#[cfg(unix)]
impl Recreation {
    /// Compares a member in the running group with the current configuration.
    /// Refuses changes that need the whole group.
    pub(crate) fn between(
        current: &Service,
        incoming: &Service,
        service: &str,
        directory: &Path,
    ) -> Result<Self> {
        let members = Members::find(directory)?.ok_or_else(|| {
            Error::new(
                "compose_recreate_unsupported",
                "An earlier Hub started this group and can't follow a recreated member. Stop its execution and start the target again.",
            )
        })?;
        let (Some(running), Some(next)) = (&current.compose, &incoming.compose) else {
            return Err(Error::new(
                "compose_target",
                "the current configuration no longer runs this target with Compose",
            ));
        };
        same_replacement_engine(running, next)?;
        let running = Side {
            plan: &members.apply(running),
            environment: &current.command.environment,
        };
        let next = Side {
            plan: next,
            environment: &incoming.command.environment,
        };
        let model = &running.plan.model;
        if model["services"].get(service).is_none()
            || super::resolve::completed_services(model).contains(service)
        {
            return Err(Error::new(
                "compose_service",
                "select a long-running member of this Compose target",
            ));
        }
        let spec = next.plan.model["services"].get(service).ok_or_else(|| {
            Error::new(
                "compose_service",
                format!("The current configuration no longer runs {service}. Replace the group to remove it."),
            )
        })?;
        if super::resolve::replica_count(spec) != Some(1) {
            return Err(Error::new(
                "compose_service",
                format!("{service} runs several replicas. Replace the group to change them."),
            ));
        }
        let changed = running.changes(&next, service);
        let blocked: Vec<_> = changed
            .iter()
            .filter(|field| {
                let setting = field.split('/').next().unwrap_or_default();
                GROUP_SETTINGS.contains(&setting)
            })
            .map(String::as_str)
            .collect();
        if !blocked.is_empty() {
            let mut error = Error::new(
                "compose_recreate_scope",
                format!(
                    "Recreating {service} can't apply changes to {}. They need the whole group: stop its execution and start the target again.",
                    blocked.join(", ")
                ),
            );
            error
                .context
                .insert("changed".into(), serde_json::json!(blocked));
            return Err(error);
        }
        let others: BTreeSet<_> = [&running, &next]
            .into_iter()
            .filter_map(|side| side.plan.model["services"].as_object())
            .flat_map(|services| services.keys())
            .filter(|name| *name != service)
            .collect();
        let waiting = others
            .into_iter()
            .filter(|name| {
                !running.changes(&next, name).is_empty()
                    || remounts(
                        &running.plan.model["services"][name.as_str()],
                        members.inputs(running.plan, name),
                        &next.plan.inputs,
                    )
            })
            .map(|name| format!("services/{name}"))
            .collect();
        Ok(Self {
            spec: spec.clone(),
            // The planner removes its copies of file resources, and the recreated
            // member uses the group's own.
            inputs: next
                .plan
                .inputs
                .iter()
                .filter(|input| !next.plan.copied(input))
                .cloned()
                .collect(),
            deferred: next.plan.deferred.clone(),
            changed,
            waiting,
            applied: None,
            compared_with: digest(&members)?,
        })
    }

    /// The running group with `service` as this recreation leaves it.
    fn plan(&self, group: &Plan, service: &str) -> Plan {
        let mut plan = group.clone();
        plan.model["services"][service] = self.spec.clone();
        plan.inputs.retain(|input| group.copied(input));
        plan.inputs.extend(self.inputs.iter().cloned());
        plan.deferred.clone_from(&self.deferred);
        plan.replacing.remove(service);
        plan
    }

    /// Names what changed and what still waits, without any values.
    fn summary(&self, service: &str) -> String {
        let names = |names: &BTreeSet<String>| {
            names
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let settings = if self.changed.is_empty() {
            "unchanged settings".into()
        } else {
            format!("new settings: {}", names(&self.changed))
        };
        let waiting = if self.waiting.is_empty() {
            String::new()
        } else {
            format!(
                "Hub: Other configuration changes are not applied: {}.\n",
                names(&self.waiting)
            )
        };
        format!("Hub: Recreated {service} with {settings}.\n{waiting}")
    }
}

/// One configuration of a group, with the environment its Compose commands get.
#[cfg(unix)]
struct Side<'a> {
    plan: &'a Plan,
    environment: &'a BTreeMap<String, String>,
}

#[cfg(unix)]
impl Side<'_> {
    /// Names the settings and resources of `service` that differ in `other`.
    fn changes(&self, other: &Self, service: &str) -> BTreeSet<String> {
        let (before, after) = (
            &self.plan.model["services"][service],
            &other.plan.model["services"][service],
        );
        let mut changed: BTreeSet<_> = [before, after]
            .into_iter()
            .filter_map(Value::as_object)
            .flat_map(|settings| settings.keys())
            .filter(|key| before.get(key) != after.get(key))
            .cloned()
            .collect();
        for (kind, name) in resources_of(before).chain(resources_of(after)) {
            if self.resource(kind, name) != other.resource(kind, name) {
                changed.insert(format!("{kind}/{name}"));
            }
        }
        changed
    }

    /// A resource definition, with its content in place of where Hub reads it.
    fn resource(&self, kind: &str, name: &str) -> Value {
        let mut value = self.plan.model[kind][name].clone();
        if let Some(digest) = value["file"]
            .as_str()
            .and_then(|file| Path::new(file).file_name()?.to_str())
            .and_then(|copy| self.plan.snapshot_digests.get(copy))
        {
            value["file"] = serde_json::json!(digest);
        }
        if let Some(variable) = value["environment"].as_str() {
            value["environment"] = serde_json::json!(self.environment.get(variable));
        }
        value
    }
}

/// Whether a folder or file a member mounts was replaced on disk. Its container
/// keeps the old one until it is recreated.
#[cfg(unix)]
fn remounts(spec: &Value, before: &[Input], after: &[Input]) -> bool {
    let find = |inputs: &[Input], source: &str| {
        inputs
            .iter()
            .find(|input| input.path == Path::new(source))
            .cloned()
    };
    spec["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["type"] == "bind")
        .filter_map(|mount| mount["source"].as_str())
        .filter_map(|source| find(before, source).zip(find(after, source)))
        .any(|(before, after)| before != after)
}

/// The networks, volumes, secrets and configs a member uses.
#[cfg(unix)]
fn resources_of(spec: &Value) -> impl Iterator<Item = (&'static str, &str)> {
    let networks = spec["networks"]
        .as_object()
        .into_iter()
        .flat_map(|networks| networks.keys())
        .map(|name| ("networks", name.as_str()));
    let volumes = spec["volumes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|mount| mount["type"] == "volume")
        .filter_map(|mount| Some(("volumes", mount["source"].as_str()?)));
    let files = ["secrets", "configs"].into_iter().flat_map(move |kind| {
        spec[kind]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(move |reference| {
                let name = reference
                    .as_str()
                    .or_else(|| reference["source"].as_str())?;
                Some((kind, name))
            })
    });
    networks.chain(volumes).chain(files)
}

/// Recreates the operation's member and returns the new container's `StartedAt`.
#[cfg(unix)]
pub(super) fn recreate(
    group: &Group,
    operation: &Maintenance,
    directory: &Path,
    wait_ready: bool,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    let (service, change) = settings(operation)?;
    let mut members = Members::load(&group.directory)?;
    if digest(&members)? != change.compared_with {
        return Err(Error::new(
            "compose_recreate_stale",
            "Another recreation changed this group after this one was planned. Recreate the member again.",
        ));
    }
    let target = change.plan(&group.plan, service);
    preflight(group, &target, service, deadline)?;
    let model = provision::member(
        &target,
        &group.command,
        service,
        wait_ready,
        directory,
        cancelled,
    )?;
    // Preparing the image can take a while, so look again before changing anything.
    let current = preflight(group, &target, service, deadline)?;
    interrupted(deadline, cancelled, "member recreation")?;

    let mut intent = Intent {
        previous: members.clone(),
        creating: false,
    };
    let path = directory.join(OPERATION);
    storage::atomic(&path, &storage::encode(&intent)?)?;
    storage::atomic(&blocker(group, directory), b"member recreation pending")?;
    let replaced = owned(&group.receipt, service)
        .into_iter()
        .chain(current.as_ref())
        .cloned();
    members.begin(
        service,
        &change.spec,
        &change.inputs,
        replaced,
        change.applied.as_deref(),
    );
    members.save(&group.directory)?;

    let effect = (|| {
        if let Some(container) = &current {
            resources::remove_member(&target, &group.command, container, deadline)?;
        }
        interrupted(deadline, cancelled, "member recreation")?;
        intent.creating = true;
        storage::atomic(&path, &storage::encode(&intent)?)?;
        let mut args = target.compose_args(&model)?;
        args.extend([
            "up",
            "--detach",
            "--no-deps",
            "--no-recreate",
            "--no-build",
            "--pull",
            "never",
            service,
        ]);
        let timeout = deadline.saturating_duration_since(Instant::now());
        submit(group, directory, &args, timeout, cancelled)
    })();
    let failure = effect.err();
    // Compose reported its own failure, so nothing is still being created.
    let late = match &failure {
        Some(error) if error.code == "compose_failed" => Duration::ZERO,
        _ => LATE_CREATION,
    };
    let settled = match settle(group, service, &target, directory, late) {
        Ok(settled) => settled,
        // Recovery settles the record later. The first failure is the cause.
        Err(unsettled) => return Err(failure.unwrap_or(unsettled)),
    };
    let container = created(settled, failure, service)?;
    save_output(directory, "stderr", change.summary(service).as_bytes())?;
    await_ready(group, service, &container, wait_ready, deadline, cancelled).inspect_err(|_| {
        // The failure itself matters more than a log that can't be read.
        let _ = process::capture_logs(
            &group.command,
            &group.plan.endpoint,
            &container.id,
            Duration::from_secs(10),
            directory,
            &format!("container {}", container.name),
        );
    })
}

/// Reads the inventory after an interrupted recreation and settles its record.
#[cfg(unix)]
pub(super) fn recover(group: &Group, operation: &Maintenance, directory: &Path) -> Result<()> {
    let path = directory.join(OPERATION);
    if !path.exists() {
        return Ok(());
    }
    // The blocker is saved before the group's first change and removed once that is
    // settled. Without it, a later recreation can own the member record by now.
    if !blocker(group, directory).exists() {
        return retire_local(group, directory, &path);
    }
    let (service, change) = settings(operation)?;
    let target = change.plan(&group.plan, service);
    settle(group, service, &target, directory, LATE_CREATION).map(|_| ())
}

#[cfg(unix)]
fn settings(operation: &Maintenance) -> Result<(&str, &Recreation)> {
    operation
        .service
        .as_deref()
        .zip(operation.recreation.as_ref())
        .ok_or_else(|| {
            Error::new(
                "compose_operation",
                "recreation needs a member and its settings",
            )
        })
}

/// The new container, or why there is none and what the recreation left in place.
#[cfg(unix)]
fn created(settled: Settled, failure: Option<Error>, service: &str) -> Result<Object> {
    let (mut error, state) = match (settled, failure) {
        (Settled::Created(container), None) => return Ok(container),
        (Settled::Created(_), Some(error)) => (
            error,
            format!(
                "The new container of {service} exists but may not have started. Correct the cause and recreate it again."
            ),
        ),
        (Settled::Kept, failure) => (
            failure.unwrap_or_else(|| {
                Error::new("compose_recreate", "Docker didn't replace the container")
            }),
            format!(
                "The old container of {service} is still in place and may be stopped. Correct the cause and recreate it again."
            ),
        ),
        (Settled::Missing(error), failure) => (
            failure.unwrap_or(error),
            format!(
                "The old container of {service} is gone and Hub has no verified replacement. The other members keep running. Correct the cause and recreate {service} again."
            ),
        ),
    };
    error.message = format!("{}. {state}", error.message.trim_end_matches('.'));
    Err(error)
}

/// The member's containers in a receipt.
#[cfg(unix)]
fn owned<'a>(receipt: &'a Receipt, service: &str) -> Vec<&'a Object> {
    receipt
        .containers
        .values()
        .filter(|container| {
            container
                .labels
                .get("com.docker.compose.service")
                .is_some_and(|name| name == service)
        })
        .collect()
}

/// Checks the group and the member's dependencies without changing either, and
/// returns the member's current container.
#[cfg(unix)]
fn preflight(
    group: &Group,
    target: &Plan,
    service: &str,
    deadline: Instant,
) -> Result<Option<Object>> {
    let live = resources::inventory(&group.plan, &group.command, deadline)?;
    let current = if group.plan.replacing.contains(service) {
        // An earlier recreation left a container it couldn't confirm. The inventory
        // leaves it out, and it only has to be removed.
        resources::member(&group.plan, &group.command, service, deadline)?
    } else if owned(&group.receipt, service).is_empty() {
        // The group is still creating its containers.
        return Err(Error::new(
            "compose_container_missing",
            format!("Hub has no container receipt for {service} yet"),
        ));
    } else {
        owned(&live, service).first().copied().cloned()
    };
    resources::consistent(&group.receipt, &live)?;
    resources::check_live_resources(target, &group.command, &group.receipt, &live, deadline)?;
    dependencies(target, service, &live)?;
    Ok(current)
}

/// Requires the member's dependencies in the state its `depends_on` names. Hub never
/// starts them here, so a one-shot job can't run twice.
#[cfg(unix)]
fn dependencies(plan: &Plan, service: &str, live: &Receipt) -> Result<()> {
    let completed = super::resolve::completed_services(&plan.model);
    let mut unmet = Vec::new();
    for (name, dependency) in plan.model["services"][service]["depends_on"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, dependency)| dependency["required"] != false)
    {
        let (ready, problem) = if dependency["condition"] == "service_healthy" {
            (live.healthy_services.contains(name), "is not healthy")
        } else if completed.contains(name) {
            // Replicas have one entry each, named `service/number`.
            let waiting = live
                .pending
                .keys()
                .any(|key| key.split('/').next() == Some(name.as_str()));
            (!waiting, "has not completed")
        } else {
            let replicas =
                super::resolve::replica_count(&plan.model["services"][name]).unwrap_or(1);
            let running = (1..=replicas).all(|number| {
                live.statuses
                    .get(&resources::replica_status(name, replicas, number))
                    .is_some_and(|status| status.state == "running")
            });
            (running, "is not running")
        };
        if !ready {
            unmet.push(format!("{name} {problem}"));
        }
    }
    if unmet.is_empty() {
        return Ok(());
    }
    Err(Error::new(
        "compose_dependency",
        format!(
            "{service} was not changed because a dependency isn't ready: {}. Recreating a member doesn't start its dependencies.",
            unmet.join(", ")
        ),
    ))
}

/// How long an interrupted creation may take to appear in Docker's inventory.
#[cfg(unix)]
const LATE_CREATION: Duration = Duration::from_secs(8);

/// Records what a fresh inventory shows, then releases the group. A container being
/// created gets `late` to appear. An error means Docker couldn't be observed, and the
/// group stays reserved for recovery.
#[cfg(unix)]
fn settle(
    group: &Group,
    service: &str,
    target: &Plan,
    directory: &Path,
    late: Duration,
) -> Result<Settled> {
    let path = directory.join(OPERATION);
    let intent: Intent = storage::decode(&storage::read(&path)?)?;
    let mut members = Members::load(&group.directory)?;
    let latest = Instant::now() + late;
    let found = loop {
        let found = resources::member(target, &group.command, service, recovery())?;
        if found.is_some() || !intent.creating || Instant::now() >= latest {
            break found;
        }
        std::thread::sleep(Duration::from_millis(250));
    };
    let settled = match found {
        // Nothing was created yet, so this is the old container even when the
        // interruption came before the member record was saved.
        Some(container) if !intent.creating || members.retired(service, &container) => {
            intent.previous.save(&group.directory)?;
            Settled::Kept
        }
        Some(container) => match resources::inspect_until(target, &group.command, recovery()) {
            Ok((live, _)) if live.containers.get(&container.id) == Some(&container) => {
                members.confirm(service, &container);
                members.save(&group.directory)?;
                Settled::Created(container)
            }
            Ok(_) => Settled::Missing(absent(service)),
            Err(error)
                if matches!(
                    error.code.as_str(),
                    "compose_timeout"
                        | "compose_failed"
                        | "compose_engine_unavailable"
                        | "compose_output"
                ) =>
            {
                return Err(error);
            }
            Err(error) => Settled::Missing(error),
        },
        None => Settled::Missing(absent(service)),
    };
    retire_local(group, directory, &path)?;
    Ok(settled)
}

#[cfg(unix)]
fn absent(service: &str) -> Error {
    Error::new(
        "compose_container_missing",
        format!("Docker has no container for {service}"),
    )
}

/// Waits until the new container runs, and with `wait` until it is healthy. A
/// container that exits or turns unhealthy ends the wait at once.
#[cfg(unix)]
fn await_ready(
    group: &Group,
    service: &str,
    container: &Object,
    wait: bool,
    deadline: Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<String> {
    let mut interval = Duration::ZERO;
    let mut last = None;
    loop {
        interrupted(deadline, cancelled, "member readiness")?;
        let state = group.state(container, deadline)?;
        let running = state["Running"] == true;
        let health = state["Health"]["Status"].as_str();
        if running
            && (!wait || health == Some("healthy"))
            && let Some(started) = state["StartedAt"].as_str()
        {
            return Ok(started.to_owned());
        }
        let failed = if !running && state["Restarting"] != true {
            Some(("compose_member_exited", "stopped"))
        } else if wait && health == Some("unhealthy") {
            Some(("compose_member_unhealthy", "is unhealthy"))
        } else {
            None
        };
        if let Some((code, detail)) = failed {
            return Err(Error::new(
                code,
                format!(
                    "The new container of {service} {detail} ({}). Its recent output is in this operation's logs. Correct the cause and recreate {service} again.",
                    resources::state_summary(&state)
                ),
            ));
        }
        let observed = (state["Status"].clone(), state["Health"]["Status"].clone());
        interval = backoff(interval, last.as_ref() != Some(&observed));
        last = Some(observed);
        pause(interval, deadline, cancelled);
    }
}
