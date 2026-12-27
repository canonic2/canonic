//! Docker object inspection and deletion authorized by exact generation receipts.

use super::{Command, Error, Object, Plan, Result, Value};
#[cfg(unix)]
use super::{EngineCheck, GENERATION, OWNER, PROJECT_LABEL, Receipt};
use std::borrow::Cow;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};

/// Longest single Docker call while observing a running group.
const OBSERVATION_CALL: Duration = Duration::from_secs(10);
/// One cleanup pass shares this deadline. An engine stopping and removing a
/// large group answers slowly, so a short per-call limit would report a busy
/// engine as unavailable while its removals still complete.
#[cfg(unix)]
const CLEANUP_BUDGET: Duration = Duration::from_mins(3);
/// Longest single Docker call within a cleanup pass.
#[cfg(unix)]
const CLEANUP_CALL: Duration = Duration::from_mins(1);
/// Docker's stop grace period for a container that does not set its own.
#[cfg(unix)]
const DEFAULT_GRACE: Duration = Duration::from_secs(10);
/// Longest stop grace period Hub waits out in one attempt. Docker keeps stopping
/// a container after its client leaves, so a later attempt settles a longer or
/// unlimited one.
#[cfg(unix)]
const MAX_GRACE: Duration = Duration::from_mins(10);

/// How long Docker calls may take: an optional shared deadline and a limit per call.
#[derive(Clone, Copy)]
pub(super) struct Budget<'a> {
    deadline: Option<Instant>,
    call: Duration,
    cancelled: &'a dyn Fn() -> bool,
    #[cfg(unix)]
    check: EngineCheck,
}

#[cfg(unix)]
impl<'a> Budget<'a> {
    fn startup(cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            cancelled,
            check: EngineCheck::Startup,
            ..Self::OBSERVATION
        }
    }

    pub(super) fn planning(deadline: Instant, cancelled: &'a dyn Fn() -> bool) -> Self {
        Self {
            deadline: Some(deadline),
            cancelled,
            ..Self::OBSERVATION
        }
    }
}

impl Budget<'_> {
    const OBSERVATION: Self = Self {
        deadline: None,
        call: OBSERVATION_CALL,
        cancelled: &|| false,
        #[cfg(unix)]
        check: EngineCheck::Other,
    };

    #[cfg(unix)]
    fn until(deadline: Instant) -> Self {
        Self::planning(deadline, &|| false)
    }

    #[cfg(unix)]
    fn cleanup() -> Self {
        Self {
            deadline: Some(Instant::now() + CLEANUP_BUDGET),
            call: CLEANUP_CALL,
            ..Self::OBSERVATION
        }
    }

    fn remaining(self) -> Result<Duration> {
        let timeout = self.deadline.map_or(self.call, |at| {
            at.saturating_duration_since(Instant::now()).min(self.call)
        });
        if timeout.is_zero() {
            return Err(Error::new(
                "compose_timeout",
                "Docker call deadline exceeded",
            ));
        }
        Ok(timeout)
    }

    #[cfg(unix)]
    fn verify_engine(self, plan: &Plan, command: &Command) -> Result<()> {
        let mut timeout = self.remaining()?;
        if self.check == EngineCheck::Startup {
            timeout = timeout.min(OBSERVATION_CALL);
        }
        plan.verify_engine(command, timeout, &self.cancelled, self.check)
    }
}

#[cfg(unix)]
fn inventory_until(
    plan: &Plan,
    command: &Command,
    kind: &str,
    budget: Budget<'_>,
) -> Result<Vec<Value>> {
    let filter = format!("label={PROJECT_LABEL}={}", plan.project);
    let args = if kind == "container" {
        vec![
            kind,
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{json .}}",
        ]
    } else if kind == "network" {
        vec![
            kind,
            "ls",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{json .}}",
        ]
    } else {
        vec![kind, "ls", "--filter", &filter, "--format", "{{json .}}"]
    };
    let bytes = super::process::run(
        command,
        &plan.endpoint,
        &args,
        budget.remaining()?,
        &budget.cancelled,
    )?;
    let rows = rows(&bytes)?;
    if rows.len() > 256 {
        return Err(Error::new(
            "compose_capacity",
            "Compose inventory exceeds 256 resources per kind",
        ));
    }
    let ids = rows
        .iter()
        .map(|row| {
            row[if kind == "volume" { "Name" } else { "ID" }]
                .as_str()
                .ok_or_else(|| Error::new("compose_output", "resource ID missing"))
        })
        .collect::<Result<Vec<_>>>()?;
    let mut values = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(INSPECT_BATCH) {
        values.extend(inspect_batch(
            plan,
            command,
            kind,
            chunk,
            budget.remaining()?,
            &budget.cancelled,
        )?);
    }
    Ok(values)
}

/// Objects per `docker <kind> inspect` call. One call covers an ordinary group's
/// whole kind; the 256-resource inventory cap needs at most four, which keeps a
/// single call's output well inside the 4 MiB stream bound.
#[cfg(unix)]
pub(super) const INSPECT_BATCH: usize = 64;

/// Inspects several listed objects of one kind in one Docker call and returns
/// them in listing order. Docker fails the whole call when any requested object
/// has disappeared since the listing, exactly as a per-object inspection did;
/// a response that omits, duplicates or substitutes an object is invalid output.
fn inspect_batch(
    plan: &Plan,
    command: &Command,
    kind: &str,
    ids: &[&str],
    timeout: std::time::Duration,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut args = vec![kind, "inspect"];
    args.extend_from_slice(ids);
    let Value::Array(values) = plan.json_cancellable(command, &args, timeout, cancelled)? else {
        return Err(Error::new(
            "compose_output",
            "resource inspection is not a list",
        ));
    };
    let identity = if kind == "volume" { "Name" } else { "Id" };
    let mut found = BTreeMap::new();
    for value in values {
        let id = value[identity]
            .as_str()
            .ok_or_else(|| Error::new("compose_output", "resource identity missing"))?
            .to_owned();
        if found.insert(id, value).is_some() {
            return Err(Error::new(
                "compose_output",
                "resource inspection repeats an object",
            ));
        }
    }
    let ordered = ids
        .iter()
        .map(|id| {
            found
                .remove(*id)
                .ok_or_else(|| Error::new("compose_output", "resource inspection is empty"))
        })
        .collect::<Result<Vec<_>>>()?;
    if !found.is_empty() {
        return Err(Error::new(
            "compose_output",
            "resource inspection returned an unlisted object",
        ));
    }
    Ok(ordered)
}

fn object(value: &Value, kind: &str) -> Result<Object> {
    let labels = if kind == "container" {
        &value["Config"]["Labels"]
    } else {
        &value["Labels"]
    };
    Ok(Object {
        id: value[if kind == "volume" { "Name" } else { "Id" }]
            .as_str()
            .ok_or_else(|| Error::new("compose_output", "resource identity missing"))?
            .into(),
        name: value["Name"]
            .as_str()
            .ok_or_else(|| Error::new("compose_output", "resource name missing"))?
            .trim_start_matches('/')
            .into(),
        created: value[if kind == "volume" {
            "CreatedAt"
        } else {
            "Created"
        }]
        .as_str()
        .ok_or_else(|| Error::new("compose_output", "resource creation identity missing"))?
        .into(),
        volume_driver: value["Driver"]
            .as_str()
            .filter(|driver| kind == "volume" && *driver != "local")
            .map(str::to_owned),
        labels: serde_json::from_value::<BTreeMap<String, String>>(labels.clone())
            .map_err(|_| Error::new("compose_output", "resource labels missing"))?
            .into_iter()
            .filter(|(key, _)| {
                key.starts_with("io.canonic.hub.") || key.starts_with("com.docker.compose.")
            })
            .collect(),
    })
}

#[cfg(unix)]
fn owned(plan: &Plan, object: &Object, persistent: bool) -> Result<()> {
    if object.labels.get(OWNER) != Some(&plan.owner)
        || object.labels.get(PROJECT_LABEL) != Some(&plan.project)
        || (!persistent && object.labels.get(GENERATION) != Some(&plan.generation))
    {
        return Err(Error::new(
            "compose_foreign_resource",
            "Compose project contains foreign or stale resources",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn inspect(plan: &Plan, command: &Command) -> Result<(Receipt, bool)> {
    inspect_inner(plan, command, Budget::OBSERVATION, Inspection::Readiness)
}

/// A ready group's steady observation, whose engine check reports only an
/// unanswered `docker info` as `compose_engine_unavailable`.
#[cfg(unix)]
pub(super) fn monitor(plan: &Plan, command: &Command) -> Result<(Receipt, bool)> {
    let budget = Budget {
        check: EngineCheck::Monitoring,
        ..Budget::OBSERVATION
    };
    inspect_inner(plan, command, budget, Inspection::Readiness)
}

#[cfg(unix)]
pub(super) fn inspect_startup(
    plan: &Plan,
    command: &Command,
    cancelled: &dyn Fn() -> bool,
    engine_verified: impl FnOnce() -> Result<()>,
) -> Result<(Receipt, bool)> {
    let budget = Budget::startup(cancelled);
    budget.verify_engine(plan, command)?;
    engine_verified()?;
    inspect_objects(plan, command, budget, Inspection::Readiness)
}

#[cfg(unix)]
pub(super) fn inspect_until(
    plan: &Plan,
    command: &Command,
    deadline: Instant,
) -> Result<(Receipt, bool)> {
    inspect_inner(
        plan,
        command,
        Budget::until(deadline),
        Inspection::Readiness,
    )
}

/// The group's exact objects and states, without checking container settings.
#[cfg(unix)]
pub(super) fn inventory(plan: &Plan, command: &Command, deadline: Instant) -> Result<Receipt> {
    inspect_inner(
        plan,
        command,
        Budget::until(deadline),
        Inspection::Ownership,
    )
    .map(|(receipt, _)| receipt)
}

/// The group's container for `service`, whatever its settings are.
#[cfg(unix)]
pub(super) fn member(
    plan: &Plan,
    command: &Command,
    service: &str,
    deadline: Instant,
) -> Result<Option<Object>> {
    let budget = Budget::until(deadline);
    budget.verify_engine(plan, command)?;
    for value in inventory_until(plan, command, "container", budget)? {
        let object = object(&value, "container")?;
        owned(plan, &object, false)?;
        if object
            .labels
            .get("com.docker.compose.service")
            .is_some_and(|name| name == service)
        {
            return Ok(Some(object));
        }
    }
    Ok(None)
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum Inspection {
    Readiness,
    Ownership,
}

#[cfg(unix)]
fn inspect_inner(
    plan: &Plan,
    command: &Command,
    budget: Budget<'_>,
    inspection: Inspection,
) -> Result<(Receipt, bool)> {
    budget.verify_engine(plan, command)?;
    inspect_objects(plan, command, budget, inspection)
}

#[expect(
    clippy::too_many_lines,
    reason = "One inventory verifies containers, network membership and volumes against the same readiness receipt"
)]
#[cfg(unix)]
fn inspect_objects(
    plan: &Plan,
    command: &Command,
    budget: Budget<'_>,
    inspection: Inspection,
) -> Result<(Receipt, bool)> {
    let mut receipt = Receipt {
        engine: plan.engine.clone(),
        ..Receipt::default()
    };
    let mut containers = BTreeSet::new();
    let mut unconfirmed = BTreeSet::new();
    let mut healthy_containers = BTreeSet::new();
    let mut published = BTreeSet::new();
    let completed = super::resolve::completed_services(&plan.model);
    for value in inventory_until(plan, command, "container", budget)? {
        let object = object(&value, "container")?;
        owned(plan, &object, false)?;
        let service = object
            .labels
            .get("com.docker.compose.service")
            .ok_or_else(|| {
                Error::new(
                    "compose_foreign_resource",
                    "container service label missing",
                )
            })?;
        let spec = &plan.model["services"][service];
        let scale = super::resolve::replica_count(spec).unwrap_or(1);
        let prefix = format!("{}-{service}-", plan.project);
        let number = object
            .name
            .strip_prefix(&prefix)
            .and_then(|number| number.parse::<u16>().ok())
            .filter(|number| {
                (1..=scale).contains(number) && object.name == format!("{prefix}{number}")
            });
        let Some(number) =
            number.filter(|_| !spec.is_null() && containers.insert(object.name.clone()))
        else {
            return Err(Error::new(
                "compose_foreign_resource",
                "unexpected Compose service or replica",
            ));
        };
        if plan.replacing.contains(service) {
            unconfirmed.insert(object.id);
            continue;
        }
        let label = replica_status(service, scale, number);
        if matches!(inspection, Inspection::Readiness) {
            verify_shared_memory(&label, &spec["shm_size"], &value)?;
            verify_hardening(&label, spec, &value["HostConfig"])?;
            verify_hostname(&label, &spec["hostname"], &value["Config"]["Hostname"])?;
            super::tmpfs::verify(&label, spec, &value)?;
        }
        if let Some(reason) = pending(
            &value,
            completed.contains(service),
            plan.require_health || plan.selected_health.contains(service),
        ) {
            receipt.pending.insert(label.clone(), reason);
        }
        if value["State"]["Running"] == true
            && value["State"]["Paused"] != true
            && value["State"]["Health"]["Status"] == "healthy"
        {
            healthy_containers.insert(label.clone());
        }
        for port in verify_ports(&label, &spec["ports"], &value)? {
            if !published.insert(port) {
                return Err(Error::new(
                    "compose_port_mismatch",
                    format!(
                        "Compose member {label} expected publications {}. Observed host port {port} also claimed by another container",
                        spec["ports"]
                    ),
                ));
            }
        }
        receipt
            .statuses
            .insert(label, container_status(&object, &value));
        verify_networks(plan, service, &value)?;
        receipt.containers.insert(object.id.clone(), object);
    }
    for (service, spec) in plan.model["services"].as_object().into_iter().flatten() {
        let scale = super::resolve::replica_count(spec).unwrap_or(1);
        let mut healthy = true;
        for number in 1..=scale {
            let label = replica_status(service, scale, number);
            healthy &= healthy_containers.contains(&label);
            if !receipt.statuses.contains_key(&label) {
                let reason = if plan.replacing.contains(service) {
                    "container not recreated"
                } else {
                    "container missing"
                };
                receipt.pending.insert(label, reason.into());
            }
        }
        if healthy {
            receipt.healthy_services.insert(service.clone());
        }
    }
    for value in inventory_until(plan, command, "network", budget)? {
        let object = object(&value, "network")?;
        owned(plan, &object, false)?;
        verify_network_effects(plan, &object, &value)?;
        if value["Containers"].as_object().is_some_and(|m| {
            m.keys()
                .any(|id| !receipt.containers.contains_key(id) && !unconfirmed.contains(id))
        }) {
            return Err(Error::new(
                "compose_foreign_membership",
                "network contains an unowned container",
            ));
        }
        receipt.networks.insert(object.id.clone(), object);
    }
    let volume_names = resource_names(&plan.model["volumes"]);
    for value in inventory_until(plan, command, "volume", budget)? {
        let object = object(&value, "volume")?;
        owned(plan, &object, true)?;
        if !volume_matches(plan, &object, &value) {
            return Err(Error::new(
                "compose_foreign_resource",
                "unexpected volume effects",
            ));
        }
        receipt.volumes.insert(object.id.clone(), object);
    }
    let healthy = receipt.pending.is_empty()
        && volume_names
            .iter()
            .all(|name| receipt.volumes.values().any(|v| &v.name == name));
    Ok((receipt, healthy))
}

#[cfg(unix)]
fn verify_shared_memory(member: &str, size: &Value, container: &Value) -> Result<()> {
    let Some(expected) = super::resolve::resolved_bytes(size).filter(|bytes| *bytes > 0) else {
        return Ok(());
    };
    let host = &container["HostConfig"];
    let observed = host["ShmSize"].as_i64();
    let detail = if observed != Some(expected) {
        let observed =
            observed.map_or_else(|| "missing or invalid".into(), |bytes| bytes.to_string());
        format!("Docker HostConfig.ShmSize is {observed}.")
    } else if !matches!(host["IpcMode"].as_str(), Some("private" | "shareable" | "")) {
        "Docker did not report a container-owned IPC namespace.".into()
    } else if super::resolve::mounts_cover_shared_memory(&container["Mounts"], "Destination")
        || host["Tmpfs"].as_object().is_some_and(|mounts| {
            mounts
                .keys()
                .any(|path| super::resolve::covers_shared_memory(path))
        })
    {
        "A configured mount covers /dev/shm.".into()
    } else {
        return Ok(());
    };
    Err(Error::new(
        "compose_shm_mismatch",
        format!("Compose member {member} expected {expected} bytes for /dev/shm. {detail}"),
    ))
}

#[cfg(unix)]
fn verify_hardening(member: &str, spec: &Value, host: &Value) -> Result<()> {
    use super::resolve::{capabilities, no_new_privileges};

    let mismatch = |detail| {
        Error::new(
            "compose_hardening_mismatch",
            format!("Compose member {member}: {detail}"),
        )
    };
    if spec["read_only"] == true && host["ReadonlyRootfs"] != true {
        return Err(mismatch(
            "Docker did not confirm a read-only root filesystem (read_only)",
        ));
    }
    if let Some(expected) = capabilities(&spec["cap_drop"]).filter(|names| !names.is_empty())
        && (capabilities(&host["CapDrop"]).as_ref() != Some(&expected)
            || capabilities(&host["CapAdd"]) != capabilities(&spec["cap_add"])
            || host["Privileged"] != false)
    {
        return Err(mismatch(
            "Docker did not confirm cap_drop with the planned capabilities and privileged mode disabled",
        ));
    }
    // Docker can supply unrelated defaults. The last no-new-privileges entry wins.
    if spec["security_opt"]
        .as_array()
        .is_some_and(|options| !options.is_empty())
        && host["SecurityOpt"]
            .as_array()
            .and_then(|options| options.iter().rev().find_map(no_new_privileges))
            != Some(true)
    {
        return Err(mismatch(
            "Docker did not confirm no-new-privileges in SecurityOpt",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_hostname(member: &str, expected: &Value, observed: &Value) -> Result<()> {
    if expected.is_null() || expected == observed {
        return Ok(());
    }
    Err(Error::new(
        "compose_hostname_mismatch",
        format!("Compose member {member} expected hostname {expected}. Docker reports {observed}."),
    ))
}

#[cfg(unix)]
pub(super) fn replica_status(service: &str, count: u16, number: u16) -> String {
    if count == 1 {
        service.to_owned()
    } else {
        format!("{service}/{number}")
    }
}

#[cfg(unix)]
fn container_status(object: &Object, value: &Value) -> super::ContainerStatus {
    let state = &value["State"];
    super::ContainerStatus {
        id: object.id.clone(),
        state: state["Status"].as_str().unwrap_or("unknown").into(),
        paused: state["Paused"] == true,
        health: state["Health"]["Status"].as_str().map(str::to_owned),
        restart_count: value["RestartCount"].as_u64().unwrap_or(0),
        started_at: state["StartedAt"].as_str().map(str::to_owned),
        finished_at: state["FinishedAt"].as_str().map(str::to_owned),
    }
}

#[cfg(unix)]
fn pending(value: &Value, completed: bool, require_health: bool) -> Option<String> {
    let state = &value["State"];
    if state["Paused"] == true {
        return Some("paused".into());
    }
    if completed {
        if state["Status"] == "exited" && state["ExitCode"] == 0 {
            return None;
        }
        return Some(format!("one-shot job: {}", state_summary(state)));
    }
    if state["Running"] != true {
        return Some(format!("container not running: {}", state_summary(state)));
    }
    (require_health && state["Health"]["Status"] != "healthy").then(|| {
        format!(
            "health={}",
            state["Health"]["Status"].as_str().unwrap_or("none")
        )
    })
}

#[cfg(unix)]
pub(super) fn state_summary(state: &Value) -> String {
    format!(
        "state={}, exit_code={}, health={}",
        state["Status"].as_str().unwrap_or("none"),
        state["ExitCode"]
            .as_i64()
            .map_or_else(|| "none".into(), |code| code.to_string()),
        state["Health"]["Status"].as_str().unwrap_or("none")
    )
}

/// Rechecks exact identities before reading private application output.
#[cfg(unix)]
pub(super) fn diagnostic_containers(
    plan: &Plan,
    command: &Command,
    saved: &[&Object],
    timeout: std::time::Duration,
) -> Result<Vec<Value>> {
    let ids: Vec<_> = saved.iter().map(|object| object.id.as_str()).collect();
    let actual = inspect_batch(plan, command, "container", &ids, timeout, &|| false)?;
    for (saved, actual) in saved.iter().zip(&actual) {
        if object(actual, "container")? != **saved {
            return Err(Error::new(
                "compose_receipt_mismatch",
                "container changed before log capture",
            ));
        }
        owned(plan, saved, false)?;
    }
    Ok(actual
        .into_iter()
        .map(|value| value["State"].clone())
        .collect())
}

#[cfg(unix)]
fn verify_network_effects(plan: &Plan, object: &Object, value: &Value) -> Result<()> {
    if !resource_names(&plan.model["networks"]).contains(&object.name)
        || value["Driver"] != "bridge"
        || value["Options"].as_object().is_some_and(|m| {
            m.iter().any(|(key, value)| {
                !matches!(
                    (key.as_str(), value.as_str()),
                    ("com.docker.network.enable_ipv4", Some("true"))
                        | ("com.docker.network.enable_ipv6", Some("false"))
                )
            })
        })
    {
        return Err(Error::new(
            "compose_foreign_resource",
            format!(
                "unexpected network effects (name={}, driver={}, option keys={:?})",
                object.name,
                value["Driver"].as_str().unwrap_or("missing"),
                value["Options"]
                    .as_object()
                    .map(|m| m.keys().collect::<Vec<_>>())
            ),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn verify_networks(plan: &Plan, service: &str, value: &Value) -> Result<()> {
    let spec = &plan.model["services"][service];
    let host = spec["network_mode"] == "host";
    let mut expected: BTreeSet<_> = spec["networks"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .filter_map(|name| plan.model["networks"][name]["name"].as_str())
        .collect();
    if host {
        expected.insert("host");
    }
    let actual: BTreeSet<_> = value["NetworkSettings"]["Networks"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys().map(String::as_str))
        .collect();
    if value["State"]["Running"] == true
        && (actual != expected || host != (value["HostConfig"]["NetworkMode"] == "host"))
    {
        return Err(Error::new(
            "compose_foreign_membership",
            "container network membership differs from its frozen model",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn publication_range(text: &str) -> Option<std::ops::RangeInclusive<u16>> {
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    let first = first.parse::<u16>().ok()?;
    let last = last.parse::<u16>().ok()?;
    (first != 0 && last >= first && last - first < 16).then_some(first..=last)
}

#[cfg(unix)]
struct Publication<'a> {
    range: std::ops::RangeInclusive<u16>,
    bind: &'a str,
    matched: bool,
}

#[cfg(unix)]
fn verify_ports(member: &str, expected: &Value, container: &Value) -> Result<BTreeSet<u16>> {
    let paused = container["State"]["Paused"] == true;
    let active = &container["NetworkSettings"]["Ports"];
    let host_config = &container["HostConfig"];
    // Docker can omit active bindings while paused. Configured publications
    // verify ownership in that case, while route checks still use active ports.
    let configured = paused
        && (active.is_null()
            || active.as_object().is_some_and(|ports| {
                ports.values().all(|bindings| {
                    bindings.is_null() || bindings.as_array().is_some_and(Vec::is_empty)
                })
            }));
    let (field, observed) = if configured {
        ("HostConfig.PortBindings", &host_config["PortBindings"])
    } else {
        ("NetworkSettings.Ports", active)
    };
    let publish_all = configured && host_config["PublishAllPorts"] == true;
    let mismatch = || {
        let extra = if publish_all {
            " with HostConfig.PublishAllPorts enabled"
        } else {
            ""
        };
        Error::new(
            "compose_port_mismatch",
            format!(
                "Compose member {member} expected publications {expected}. Observed {field} {observed}{extra}"
            ),
        )
    };
    if publish_all || (!observed.is_null() && !observed.is_object()) {
        return Err(mismatch());
    }
    let mut wanted = BTreeMap::<_, Vec<Publication<'_>>>::new();
    for port in expected.as_array().into_iter().flatten() {
        let range = port["published"]
            .as_str()
            .and_then(publication_range)
            .ok_or_else(mismatch)?;
        let bind = port["host_ip"].as_str().unwrap_or("127.0.0.1");
        let publications = wanted.entry(format!("{}/tcp", port["target"])).or_default();
        if publications
            .iter()
            .any(|other| range.start() <= other.range.end() && other.range.start() <= range.end())
        {
            return Err(mismatch());
        }
        publications.push(Publication {
            range,
            bind,
            matched: false,
        });
    }
    let mut ports = BTreeSet::new();
    for (target, bindings) in observed.as_object().into_iter().flatten() {
        if !bindings.is_null() && !bindings.is_array() {
            return Err(mismatch());
        }
        for binding in bindings.as_array().into_iter().flatten() {
            let text = binding["HostPort"].as_str().ok_or_else(mismatch)?;
            let claimed = if configured {
                publication_range(text)
            } else {
                text.parse::<u16>().ok().map(|port| port..=port)
            }
            .ok_or_else(mismatch)?;
            let publication = wanted
                .get_mut(target)
                .and_then(|publications| {
                    publications.iter_mut().find(|publication| {
                        if configured {
                            publication.range == claimed
                        } else {
                            publication.range.contains(claimed.start())
                        }
                    })
                })
                .ok_or_else(mismatch)?;
            if !configured && publication.bind == "0.0.0.0" && binding["HostIp"] == "::" {
                // Docker may publish an IPv6 companion to the planned IPv4 bind.
                // It cannot satisfy the IPv4 publication on its own.
                continue;
            }
            if binding["HostIp"] != publication.bind || publication.matched {
                return Err(mismatch());
            }
            publication.matched = true;
            // A configured range does not identify the port Docker allocated
            // to this replica. Active bindings check those claims on resume.
            if claimed.start() == claimed.end() && !ports.insert(*claimed.start()) {
                return Err(mismatch());
            }
        }
    }
    let unmatched = wanted
        .values()
        .flatten()
        .any(|publication| !publication.matched);
    if unmatched && (paused || container["State"]["Running"] == true) {
        return Err(mismatch());
    }
    Ok(ports)
}

#[cfg(unix)]
fn resource_names(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter(|resource| resource["external"] != true)
        .filter_map(|v| v["name"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(unix)]
pub(super) fn preflight(
    plan: &Plan,
    command: &Command,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    let budget = Budget::startup(cancelled);
    budget.verify_engine(plan, command)?;
    // A copied project keeps its root ID and so its Compose names. Its
    // services cannot start while another copy's run; say where they run.
    let elsewhere = inventory_until(plan, command, "container", budget)?
        .iter()
        .find_map(|container| {
            container["Config"]["Labels"]["com.docker.compose.project.working_dir"]
                .as_str()
                .filter(|directory| std::path::Path::new(directory) != plan.directory)
                .map(str::to_owned)
        });
    if let Some(directory) = elsewhere {
        let mut error = Error::new(
            "compose_in_use_elsewhere",
            format!(
                "another copy of this project runs these Compose services from {directory}; stop them there first, since copies of a project share its Compose project and volume names"
            ),
        );
        error
            .context
            .insert("directory".into(), serde_json::json!(directory));
        return Err(error);
    }
    let (actual, _) = inspect_inner(plan, command, budget, Inspection::Ownership)?;
    if !actual.containers.is_empty() || !actual.networks.is_empty() {
        return Err(Error::new(
            "compose_occupied",
            "Compose project already has ephemeral resources; recover them first",
        ));
    }
    for name in resource_names(&plan.model["networks"]) {
        if named_exists(plan, command, "network", &name, budget)? {
            return Err(Error::new(
                "compose_occupied",
                "planned network name is already occupied",
            ));
        }
    }
    check_external_networks(plan, command, budget)?;
    check_volumes(
        plan,
        command,
        Budget {
            cancelled,
            check: EngineCheck::Startup,
            ..Budget::cleanup()
        },
    )
}

#[cfg(unix)]
fn check_external_networks(plan: &Plan, command: &Command, budget: Budget<'_>) -> Result<()> {
    for (_, resource) in external_resources(&plan.model["networks"]) {
        let name = resource["name"]
            .as_str()
            .expect("validated external network");
        if !named_exists(plan, command, "network", name, budget)? {
            return Err(Error::new(
                "compose_external_missing",
                format!("External network {name} is missing from the selected Docker engine"),
            ));
        }
    }
    Ok(())
}

/// Requires the networks and volumes of a live group. Compose would create a missing
/// one again, so a member would lose its data or its neighbors.
#[cfg(unix)]
pub(super) fn check_live_resources(
    plan: &Plan,
    command: &Command,
    receipt: &Receipt,
    live: &Receipt,
    deadline: Instant,
) -> Result<()> {
    for name in resource_names(&plan.model["networks"]) {
        if !live.networks.values().any(|network| network.name == name) {
            return Err(Error::new(
                "compose_network_missing",
                format!(
                    "Network {name} of this group is missing. Stop its execution and start the target again."
                ),
            ));
        }
    }
    let budget = Budget::until(deadline);
    check_external_networks(plan, command, budget)?;
    // The group's own volumes must match the receipts it has for them by now.
    let mut plan = plan.clone();
    plan.volumes.clone_from(&receipt.volumes);
    check_volumes(&plan, command, budget)
}

fn named_exists(
    plan: &Plan,
    command: &Command,
    kind: &str,
    name: &str,
    budget: Budget<'_>,
) -> Result<bool> {
    let filter = format!("name={name}");
    let bytes = super::process::run(
        command,
        &plan.endpoint,
        &[kind, "ls", "--filter", &filter, "--format", "{{json .}}"],
        budget.remaining()?,
        &budget.cancelled,
    )?;
    // Docker's name filter matches substrings.
    Ok(rows(&bytes)?.iter().any(|row| row["Name"] == name))
}

#[cfg(unix)]
fn external_resources(value: &Value) -> impl Iterator<Item = (&String, &Value)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, resource)| resource["external"] == true)
}

/// Inspect only volume state. A running generation may still serve during this check.
#[cfg(unix)]
pub(super) fn volume_assessment(
    plan: &Plan,
    command: &Command,
    budget: Budget<'_>,
) -> Result<Vec<Value>> {
    budget.verify_engine(plan, command)?;
    let mut live = BTreeMap::new();
    for value in inventory_until(plan, command, "volume", budget)? {
        let volume = object(&value, "volume")?;
        let owned = owned(plan, &volume, true).is_ok() && volume_matches(plan, &volume, &value);
        live.insert(volume.name.clone(), (volume, owned));
    }
    let planned: BTreeMap<_, _> = plan.model["volumes"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, resource)| resource["external"] != true)
        .filter_map(|(logical, config)| Some((config["name"].as_str()?, logical.as_str())))
        .collect();
    let names: BTreeSet<_> = planned
        .keys()
        .copied()
        .chain(plan.volumes.keys().map(String::as_str))
        .chain(live.keys().map(String::as_str))
        .collect();
    let mut assessment = Vec::new();
    for name in names {
        let logical_name = planned.get(name).copied();
        let required = logical_name.is_some();
        let retained = plan.volumes.get(name);
        let present = live.get(name);
        let observed = match (present, retained) {
            (Some((actual, true)), Some(expected)) if actual == expected => "matches_receipt",
            (Some((_, true)), Some(_)) => "replaced",
            (Some(_), _) => "foreign",
            (None, _)
                if (required || retained.is_some())
                    && named_exists(plan, command, "volume", name, budget)? =>
            {
                "foreign"
            }
            (None, _) => "absent",
        };
        let logical = logical_name.or_else(|| {
            retained
                .or_else(|| present.map(|(object, _)| object))?
                .labels
                .get("com.docker.compose.volume")
                .map(String::as_str)
        });
        let classification = match (required, retained.is_some()) {
            (true, true) => "reused",
            (true, false) => "new",
            (false, true) => "retired",
            (false, false) => "unexpected",
        };
        let blocker = match observed {
            "absent" => required && retained.is_some(),
            "matches_receipt" => false,
            _ => true,
        };
        assessment.push(serde_json::json!({"logical_name":logical,"docker_name":name,"required":required,
            "classification":classification,"expected":if retained.is_some() {"retained_receipt"} else {"absent"},
            "observed":observed,"blocker":blocker}));
    }
    for (logical, resource) in external_resources(&plan.model["volumes"]) {
        let name = resource["name"]
            .as_str()
            .expect("validated external volume");
        let present = named_exists(plan, command, "volume", name, budget)?;
        assessment.push(serde_json::json!({
            "logical_name":logical,"docker_name":name,"required":true,
            "classification":"shared","expected":"present",
            "observed":if present {"present"} else {"absent"},"blocker":!present
        }));
    }
    Ok(assessment)
}

#[cfg(unix)]
pub(super) fn check_volumes(plan: &Plan, command: &Command, budget: Budget<'_>) -> Result<()> {
    let assessment = volume_assessment(plan, command, budget)?;
    require_volumes(assessment.iter())
}

#[cfg(unix)]
pub(super) fn require_volumes<'a>(assessment: impl Iterator<Item = &'a Value>) -> Result<()> {
    let blockers = assessment
        .filter(|row| row["blocker"] == true)
        .collect::<Vec<_>>();
    if blockers.is_empty() {
        return Ok(());
    }
    let details = blockers
        .iter()
        .take(8)
        .map(|row| {
            format!(
                "{} [{}] ({}, expected {}, observed {})",
                row["logical_name"].as_str().unwrap_or("unknown volume"),
                row["docker_name"].as_str().unwrap_or("unknown"),
                if row["required"] == true {
                    "required"
                } else {
                    "unused"
                },
                row["expected"].as_str().unwrap_or("unknown"),
                row["observed"].as_str().unwrap_or("unknown")
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut error = Error::new(
        "compose_volume_changed",
        format!("Compose volume ownership check failed. {details}"),
    );
    error
        .context
        .insert("volumes".into(), serde_json::json!(blockers));
    Err(error)
}

#[cfg(unix)]
fn volume_matches(plan: &Plan, object: &Object, value: &Value) -> bool {
    let config = plan.model["volumes"]
        .as_object()
        .into_iter()
        .flat_map(|volumes| volumes.values())
        .find(|config| config["external"] != true && config["name"] == object.name);
    let expected = match config {
        Some(config) => config["driver"].as_str().unwrap_or("local"),
        None if plan.volumes.get(&object.id) == Some(object) => {
            object.volume_driver.as_deref().unwrap_or("local")
        }
        None => return false,
    };
    volume_has_driver(value, expected)
}

fn volume_has_driver(value: &Value, driver: &str) -> bool {
    value["Driver"] == driver
        && (value["Options"].is_null()
            || value["Options"]
                .as_object()
                .is_some_and(serde_json::Map::is_empty))
}

#[cfg(unix)]
pub(super) fn consistent(saved: &Receipt, live: &Receipt) -> Result<()> {
    if saved.engine != live.engine
        || (saved.sealed
            && (!live
                .containers
                .keys()
                .all(|id| saved.containers.contains_key(id))
                || !live
                    .networks
                    .keys()
                    .all(|id| saved.networks.contains_key(id))
                || !live.volumes.keys().all(|id| saved.volumes.contains_key(id))))
        || !subset(&saved.containers, &live.containers)
        || !subset(&saved.networks, &live.networks)
        || !subset(&saved.volumes, &live.volumes)
        || saved.containers.values().any(|old| {
            live.containers
                .values()
                .any(|new| old.name == new.name && old.id != new.id)
        })
        || saved.networks.values().any(|old| {
            live.networks
                .values()
                .any(|new| old.name == new.name && old.id != new.id)
        })
    {
        return Err(Error::new(
            "compose_receipt_mismatch",
            "Docker object identity differs from its receipt",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn covers(plan: &Plan, receipt: &Receipt) -> bool {
    let containers: BTreeSet<_> = receipt
        .containers
        .values()
        .map(|object| object.name.as_str())
        .collect();
    plan.model["services"].as_object().is_some_and(|services| {
        !services.is_empty()
            && services.iter().all(|(name, spec)| {
                (1..=super::resolve::replica_count(spec).unwrap_or(1)).all(|number| {
                    containers.contains(format!("{}-{name}-{number}", plan.project).as_str())
                })
            })
    }) && resource_names(&plan.model["networks"])
        .iter()
        .all(|name| receipt.networks.values().any(|object| &object.name == name))
        && resource_names(&plan.model["volumes"])
            .iter()
            .all(|name| receipt.volumes.values().any(|object| &object.name == name))
}

#[cfg(unix)]
fn subset(saved: &BTreeMap<String, Object>, live: &BTreeMap<String, Object>) -> bool {
    saved
        .iter()
        .all(|(id, object)| live.get(id).is_none_or(|value| value == object))
}

#[cfg(test)]
#[cfg(unix)]
mod tests;

#[cfg(unix)]
pub(super) fn cleanup(
    plan: &Plan,
    command: &Command,
    saved: &mut Receipt,
    journal: &impl Fn(&Receipt) -> Result<()>,
    settle: bool,
) -> Result<()> {
    // The pass verifies the engine once, here. Each removal then matches the
    // exact receipted identity (ID, creation time, owner and generation
    // labels), which another daemon at the same endpoint cannot present.
    let mut budget = Budget::cleanup();
    // A mismatched shared-memory size blocks readiness but does not change
    // which exact owned objects this pass can remove.
    let (live, _) = inspect_inner(plan, command, budget, Inspection::Ownership)?;
    consistent(saved, &live)?;
    // The journaled plan + generation labels reconcile the effect-before-receipt window.
    // Once an object has a receipt, a changed creation identity always refuses.
    saved.containers.extend(live.containers.clone());
    saved.networks.extend(live.networks.clone());
    saved.volumes.extend(live.volumes.clone());
    saved.creation_settled |= covers(plan, saved);
    saved.sealed |= saved.creation_settled;
    journal(saved)?;
    let mut errors = Vec::new();
    for object in live.containers.values() {
        if let Err(error) = remove_container(plan, command, object, &mut budget) {
            errors.push(error);
        }
    }
    for object in live.networks.values() {
        if let Err(error) = remove_network(plan, command, object, budget) {
            errors.push(error);
        }
    }
    if !errors.is_empty() {
        return Err(Error::new(
            "compose_cleanup",
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; "),
        ));
    }
    if !saved.creation_settled && settle {
        // Explicit settlement: after the tool is gone and every labeled object
        // was removed, a fresh inventory must show no remaining creation.
        let (after, _) = inspect_inner(plan, command, budget, Inspection::Ownership)?;
        consistent(saved, &after)?;
        if after.containers.is_empty() && after.networks.is_empty() {
            saved.creation_settled = true;
            saved.sealed = true;
            journal(saved)?;
            return Ok(());
        }
    }
    if !saved.creation_settled {
        return Err(Error::new(
            "compose_creation_unknown",
            "partial creation was not acknowledged and not every planned object has a receipt; ownership is retained until reconciliation settles the creation",
        ));
    }
    Ok(())
}

pub(super) fn observe_volume(
    plan: &Plan,
    command: &Command,
    checkout: &Path,
    volume: &Object,
) -> Result<bool> {
    let command = recovery_command(plan, command, checkout)?;
    observe_named_volume(plan, &command, volume)
}

/// Refresh the process pin for this verified operation. Historical plan bytes stay immutable.
pub(super) fn recovery_command<'a>(
    plan: &Plan,
    command: &'a Command,
    checkout: &Path,
) -> Result<Cow<'a, Command>> {
    use crate::execution::process::plan as process_plan;
    // Workspace removal deletes the checkout, the recorded working directory,
    // before the volumes. Docker cannot start in a missing directory, and the
    // object commands recovery runs never read it, so they run from `/`.
    let command = if command.cwd.path.is_dir() {
        Cow::Borrowed(command)
    } else {
        Cow::Owned(Command {
            cwd: crate::workspaces::storage::binding(Path::new("/"))?,
            ..command.clone()
        })
    };
    let recorded_path = process_plan::executable_receipt(&command.executable.path);
    if recorded_path
        .as_ref()
        .is_ok_and(|executable| executable == &command.executable)
    {
        return Ok(command);
    }
    let executable = if command.program.as_deref() == Some("docker") {
        process_plan::command(
            &["docker".into()],
            &command.cwd,
            &command.environment,
            &|arg| Ok(arg.to_owned()),
        )?
        .executable
    } else {
        recorded_path?
    };
    if executable.path.starts_with(checkout) {
        return Err(Error::new(
            "compose_executable_changed",
            "Docker executable changed inside the checkout. Review the installed Docker CLI.",
        ));
    }
    let command = Command {
        executable,
        ..command.into_owned()
    };
    if super::engine::endpoint(&command, &plan.context, &|| false)? != plan.endpoint {
        return Err(Error::new(
            "compose_engine_changed",
            "Docker context now selects a different endpoint. Restore the recorded context before retrying.",
        ));
    }
    Ok(Cow::Owned(command))
}

fn observe_named_volume(plan: &Plan, command: &Command, volume: &Object) -> Result<bool> {
    plan.engine(command)?;
    if !named_exists(plan, command, "volume", &volume.name, Budget::OBSERVATION)? {
        return Ok(false);
    }
    let actual = inspect_batch(
        plan,
        command,
        "volume",
        &[&volume.name],
        Budget::OBSERVATION.remaining()?,
        &|| false,
    )?;
    if !volume_has_driver(
        &actual[0],
        volume.volume_driver.as_deref().unwrap_or("local"),
    ) || object(&actual[0], "volume")? != *volume
    {
        return Err(Error::new(
            "compose_volume_changed",
            "the named volume differs from its retained receipt",
        ));
    }
    let filter = format!("volume={}", volume.name);
    let users = rows(&super::process::run(
        command,
        &plan.endpoint,
        &[
            "container",
            "ls",
            "--all",
            "--no-trunc",
            "--filter",
            &filter,
            "--format",
            "{{json .}}",
        ],
        std::time::Duration::from_secs(10),
        &|| false,
    )?)?;
    if !users.is_empty() {
        return Err(Error::new(
            "compose_volume_in_use",
            "a container still uses the retained volume",
        ));
    }
    Ok(true)
}

pub(super) fn remove_volume(
    plan: &Plan,
    command: &Command,
    checkout: &Path,
    volume: &Object,
) -> Result<bool> {
    let command = recovery_command(plan, command, checkout)?;
    if !observe_named_volume(plan, &command, volume)? {
        return Ok(false);
    }
    super::process::run(
        &command,
        &plan.endpoint,
        &["volume", "rm", &volume.name],
        std::time::Duration::from_secs(10),
        &|| false,
    )?;
    if observe_named_volume(plan, &command, volume)? {
        return Err(Error::new(
            "compose_cleanup",
            "the named volume remains after removal",
        ));
    }
    Ok(true)
}

fn rows(bytes: &[u8]) -> Result<Vec<Value>> {
    std::str::from_utf8(bytes)
        .map_err(|_| Error::new("compose_output", "Docker inventory is not UTF-8"))?
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .map_err(|_| Error::new("compose_output", "invalid Docker inventory"))
        })
        .collect()
}

/// The stop grace period Docker applies to an inspected container, at most
/// [`MAX_GRACE`]. A negative `StopTimeout` means no limit.
#[cfg(unix)]
fn stop_grace(container: &Value) -> Duration {
    container["Config"]["StopTimeout"]
        .as_i64()
        .map_or(DEFAULT_GRACE, |seconds| {
            u64::try_from(seconds).map_or(MAX_GRACE, Duration::from_secs)
        })
        .min(MAX_GRACE)
}

/// The stop grace period of one exact owned container.
#[cfg(unix)]
pub(super) fn container_grace(plan: &Plan, command: &Command, object: &Object) -> Result<Duration> {
    let actual = inspect_batch(
        plan,
        command,
        "container",
        &[&object.id],
        OBSERVATION_CALL,
        &|| false,
    )?;
    Ok(stop_grace(&actual[0]))
}

/// Stops and removes one receipted container within the cleanup pass's
/// `budget`; [`cleanup`] verified the engine before the pass. The container's
/// own stop grace period extends the pass, so waiting for an application to
/// shut down takes nothing from the engine's time.
#[cfg(unix)]
fn remove_container(
    plan: &Plan,
    command: &Command,
    object: &Object,
    budget: &mut Budget<'_>,
) -> Result<()> {
    let actual = plan.json_with_timeout(
        command,
        &["container", "inspect", &object.id],
        budget.remaining()?,
    )?;
    if self::object(&actual[0], "container")? != *object {
        return Err(Error::new(
            "compose_receipt_mismatch",
            "container changed before cleanup",
        ));
    }
    if actual[0]["State"]["Paused"] == true {
        super::process::run(
            command,
            &plan.endpoint,
            &["container", "unpause", &object.id],
            budget.remaining()?,
            &|| false,
        )?;
    }
    let grace = stop_grace(&actual[0]);
    let stop = budget.remaining()? + grace;
    budget.deadline = budget.deadline.map(|at| at + grace);
    super::process::run(
        command,
        &plan.endpoint,
        &["container", "stop", &object.id],
        stop,
        &|| false,
    )?;
    super::process::run(
        command,
        &plan.endpoint,
        &["container", "rm", &object.id],
        budget.remaining()?,
        &|| false,
    )?;
    Ok(())
}

/// Stops and removes one exact member container by `deadline`, extended by the
/// container's own stop grace period. The caller verified the engine.
#[cfg(unix)]
pub(super) fn remove_member(
    plan: &Plan,
    command: &Command,
    object: &Object,
    deadline: Instant,
) -> Result<()> {
    let mut budget = Budget {
        call: CLEANUP_CALL,
        ..Budget::until(deadline)
    };
    remove_container(plan, command, object, &mut budget)
}

/// Removes one receipted network within the cleanup pass's `budget`.
#[cfg(unix)]
fn remove_network(
    plan: &Plan,
    command: &Command,
    object: &Object,
    budget: Budget<'_>,
) -> Result<()> {
    let actual = plan.json_with_timeout(
        command,
        &["network", "inspect", &object.id],
        budget.remaining()?,
    )?;
    if self::object(&actual[0], "network")? != *object
        || actual[0]["Containers"]
            .as_object()
            .is_some_and(|m| !m.is_empty())
    {
        return Err(Error::new(
            "compose_foreign_membership",
            "network identity or membership changed before cleanup",
        ));
    }
    super::process::run(
        command,
        &plan.endpoint,
        &["network", "rm", &object.id],
        budget.remaining()?,
        &|| false,
    )?;
    Ok(())
}
