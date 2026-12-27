//! Resolved Compose plans, engine-bound resource receipts and exact scoped cleanup.

#[cfg(unix)]
mod check;
#[cfg(unix)]
mod diagnostics;
#[cfg(unix)]
mod direct_exec;
mod engine;
#[cfg(unix)]
mod inputs;
mod inspection;
pub(crate) mod listeners;
#[cfg(unix)]
mod literals;
mod maintenance;
#[cfg(unix)]
mod members;
mod process;
#[cfg(unix)]
pub(crate) use check::check_configuration;
#[cfg(unix)]
mod provision;
mod recreate;
#[cfg(unix)]
mod resolve;
mod resources;
#[cfg(test)]
#[cfg(unix)]
mod tests;
#[cfg(unix)]
pub(super) mod tmpfs;

use super::process::model::Command;
#[cfg(unix)]
use super::process::model::Report;
#[cfg(unix)]
use crate::workspaces::model::Binding;
use crate::workspaces::{
    model::{Error, Result},
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
#[cfg(unix)]
use std::collections::BTreeSet;
#[cfg(unix)]
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc::Receiver,
};
#[cfg(unix)]
use std::time::Instant;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) use crate::execution::compose::engine::probe;
#[cfg(unix)]
pub(crate) use crate::execution::compose::inputs::Pending as PendingInputs;
#[cfg(unix)]
pub(crate) use crate::execution::compose::resolve::freeze;
#[cfg(unix)]
use crate::execution::compose::resolve::resolve;
pub(crate) use inspection::{Query, Selection, select as select_target};
pub(crate) use maintenance::{
    DIRECT_EXEC_FALLBACK, Maintenance, Request as MemberRequest, Step as MemberStep,
};
#[cfg(unix)]
pub(crate) use maintenance::{recover_maintenance, run_maintenance};
#[cfg(unix)]
pub(crate) use members::Members;
#[cfg(unix)]
pub(crate) use recreate::Recreation;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Source {
    service: crate::features::configuration::model::Service,
    files: Vec<String>,
    cache: crate::workspaces::model::Binding,
    group: String,
    /// Commands that complete before the group starts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Input {
    path: PathBuf,
    device: u64,
    inode: u64,
}

/// A bind source that was missing when Hub planned the group. One of the
/// `commands` that complete before the group starts may still create it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
struct DeferredBind {
    path: PathBuf,
    root: PathBuf,
    commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) adaptations: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    member_health: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snapshots: Option<crate::workspaces::model::Binding>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    snapshot_digests: BTreeMap<String, String>,
    pub(crate) engine: String,
    #[serde(default = "default_require_health")]
    require_health: bool,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    selected_health: std::collections::BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    startup_timeout_ms: Option<u64>,
    endpoint: String,
    context: String,
    directory: PathBuf,
    project: String,
    owner: String,
    generation: String,
    model: Value,
    inputs: Vec<Input>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    deferred: std::collections::BTreeSet<DeferredBind>,
    pub(crate) volumes: BTreeMap<String, Object>,
    /// Members whose replacement container Hub hasn't confirmed. Readiness treats
    /// them as absent. Set from the group's member record, never saved.
    #[serde(skip)]
    replacing: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub(crate) struct Object {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) created: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) volume_driver: Option<String>,
    pub(crate) labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    /// Safe container observations from the last engine inventory.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) statuses: BTreeMap<String, ContainerStatus>,
    /// Enabled container health checks passing in the last verified observation.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub(crate) healthy_services: std::collections::BTreeSet<String>,
    /// Current safe readiness reasons, keyed by Compose service name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) pending: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) creation_settled: bool,
    #[serde(default)]
    pub(crate) sealed: bool,
    pub(crate) engine: String,
    pub(crate) containers: BTreeMap<String, Object>,
    pub(crate) networks: BTreeMap<String, Object>,
    pub(crate) volumes: BTreeMap<String, Object>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContainerStatus {
    pub(crate) id: String,
    pub(crate) state: String,
    pub(crate) paused: bool,
    pub(crate) health: Option<String>,
    pub(crate) restart_count: u64,
    pub(crate) started_at: Option<String>,
    pub(crate) finished_at: Option<String>,
}

impl Receipt {
    pub(crate) fn paused(&self) -> bool {
        self.statuses.values().any(|status| status.paused)
    }
}

impl ContainerStatus {
    pub(crate) fn view(&self) -> Value {
        let mut view = serde_json::json!(self);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok();
        view["uptime_seconds"] = serde_json::json!(now.and_then(|now| {
            matches!(self.state.as_str(), "running" | "paused" | "restarting")
                .then_some(self.started_at.as_deref())
                .flatten()
                .and_then(inspection::utc_time)
                .and_then(|start| now.checked_sub(start))
                .map(|d| d.as_secs())
        }));
        view
    }
}

/// A retained named volume that a data reset deleted (or verified absent) on its engine.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Released {
    pub(crate) engine: String,
    pub(crate) object: Object,
}

/// Exact volume receipts that still authorize cleanup, keyed by target and engine.
pub(crate) fn unreleased_volumes<'a>(
    run: &'a super::process::model::Run,
    released: &'a [Released],
) -> impl Iterator<Item = (&'a str, &'a str, &'a Object)> {
    run.services.iter().flat_map(move |(target, observation)| {
        observation
            .report
            .as_ref()
            .and_then(|report| report.compose.as_ref())
            .into_iter()
            .flat_map(move |receipt| {
                receipt.volumes.values().filter_map(move |volume| {
                    (!released
                        .iter()
                        .any(|entry| entry.engine == receipt.engine && &entry.object == volume))
                    .then_some((target.as_str(), receipt.engine.as_str(), volume))
                })
            })
    })
}

#[cfg(unix)]
const OWNER: &str = "io.canonic.hub.owner";
#[cfg(unix)]
const GENERATION: &str = "io.canonic.hub.generation";
#[cfg(unix)]
const PROJECT_LABEL: &str = "com.docker.compose.project";

fn default_require_health() -> bool {
    true
}

/// Who verifies the recorded engine with `docker info`, which decides its retry
/// and how a failure is reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineCheck {
    /// Guard startup through the first healthy observation: one retry.
    Startup,
    /// A ready group's steady observation: only an unanswered probe is
    /// `compose_engine_unavailable`.
    Monitoring,
    /// Cleanup, diagnostics, maintenance and every other single check.
    Other,
}

impl Plan {
    /// `docker compose` arguments that select this group and its saved model.
    #[cfg(unix)]
    fn compose_args<'a>(&'a self, model: &'a Path) -> Result<Vec<&'a str>> {
        let utf8 = |path: &'a Path, message| {
            path.to_str()
                .ok_or_else(|| Error::new("compose_path", message))
        };
        Ok(vec![
            "compose",
            "--project-name",
            &self.project,
            "--project-directory",
            utf8(&self.directory, "project path must be UTF-8")?,
            "--env-file",
            "/dev/null",
            "-f",
            utf8(model, "plan path must be UTF-8")?,
        ])
    }

    #[cfg(unix)]
    pub(crate) fn check_managed_file(&self, member: &str, path: &str) -> Result<()> {
        super::secrets::check_compose_file(&self.model, member, path)
    }
    #[cfg(unix)]
    pub(crate) fn member_has_env(&self, member: &str, key: &str) -> Option<bool> {
        let service = self.model["services"].get(member)?;
        Some(service["environment"].get(key).is_some())
    }

    #[cfg(unix)]
    pub(crate) fn fingerprint(&self, value: &mut Value) {
        if let Some(binding) = &self.snapshots {
            value
                .as_object_mut()
                .expect("plan object")
                .remove("snapshots");
            value["inputs"]
                .as_array_mut()
                .expect("input array")
                .retain(|input| {
                    !input["path"]
                        .as_str()
                        .is_some_and(|path| Path::new(path).starts_with(&binding.path))
                });
            for kind in ["secrets", "configs"] {
                for resource in value["model"][kind]
                    .as_object_mut()
                    .into_iter()
                    .flatten()
                    .map(|(_, resource)| resource)
                {
                    if let Some(file) = resource["file"].as_str() {
                        let path = PathBuf::from(file.replace("$$", "$"));
                        if let Ok(relative) = path.strip_prefix(&binding.path) {
                            resource["file"] =
                                serde_json::json!(format!("<snapshot>/{}", relative.display()));
                        }
                    }
                }
            }
        }
    }
    fn engine(&self, command: &Command) -> Result<()> {
        self.engine_with_timeout(command, Duration::from_secs(10))
    }

    fn engine_with_timeout(&self, command: &Command, timeout: Duration) -> Result<()> {
        self.verify_engine(command, timeout, &|| false, EngineCheck::Other)
    }

    fn verify_engine(
        &self,
        command: &Command,
        timeout: Duration,
        cancelled: &impl Fn() -> bool,
        check: EngineCheck,
    ) -> Result<()> {
        let startup = check == EngineCheck::Startup;
        if self.source.is_some() || self.engine.is_empty() || !self.endpoint.starts_with("unix:///")
        {
            return Err(Error::new(
                "compose_plan",
                "resolved engine authority is missing; default-context fallback is forbidden",
            ));
        }
        let probe = || {
            self.json_cancellable(
                command,
                &["info", "--format", "{{json .}}"],
                timeout,
                cancelled,
            )
        };
        let unavailable = |error: Error| {
            let unanswered = matches!(error.code.as_str(), "compose_timeout" | "compose_failed");
            // Steady monitoring tolerates `compose_engine_unavailable` for a
            // while, so it reports only an engine that did not answer under that
            // code. A local refusal, such as a replaced Docker executable or
            // invalid output, keeps its own code and still ends the group at once.
            if (startup && error.code == "compose_cancelled")
                || (check == EngineCheck::Monitoring && !unanswered)
            {
                error
            } else {
                Error::new(
                    "compose_engine_unavailable",
                    format!("`docker info` could not verify the recorded engine ({error})"),
                )
            }
        };
        let info = probe().or_else(|first| {
            if !startup || !matches!(first.code.as_str(), "compose_timeout" | "compose_failed") {                return Err(unavailable(first));
            }
            pause(POLL_FAST, cancelled);
            probe().map_err(|retry| {
                if retry.code == "compose_cancelled" {
                    retry
                } else {
                    Error::new(
                        "compose_engine_unavailable",
                        format!("`docker info` could not verify the recorded engine after two attempts (first: {first}; retry: {retry})"),
                    )
                }
            })
        })?;
        if info["ID"].as_str() != Some(&self.engine) {
            return Err(Error::new(
                "compose_engine_changed",
                "`docker info` did not return the recorded engine ID",
            ));
        }
        Ok(())
    }

    #[cfg(unix)]
    fn json(&self, command: &Command, args: &[&str]) -> Result<Value> {
        self.json_with_timeout(command, args, Duration::from_secs(10))
    }

    #[cfg(unix)]
    fn json_with_timeout(
        &self,
        command: &Command,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Value> {
        self.json_cancellable(command, args, timeout, &|| false)
    }

    fn json_cancellable(
        &self,
        command: &Command,
        args: &[&str],
        timeout: Duration,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Value> {
        serde_json::from_slice(&process::run(
            command,
            &self.endpoint,
            args,
            timeout,
            cancelled,
        )?)
        .map_err(|_| Error::new("compose_output", "Docker returned invalid JSON"))
    }

    /// Whether an input is Hub's own copy of a file resource.
    #[cfg(unix)]
    fn copied(&self, input: &Input) -> bool {
        self.snapshots
            .as_ref()
            .is_some_and(|copies| input.path.starts_with(&copies.path))
    }

    #[cfg(unix)]
    fn verify_inputs(&self) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        for input in &self.inputs {
            let metadata = std::fs::symlink_metadata(&input.path)?;
            if metadata.file_type().is_symlink()
                || metadata.dev() != input.device
                || metadata.ino() != input.inode
            {
                return Err(Error::new(
                    "compose_input_changed",
                    format!(
                        "Compose input {} was replaced before startup. Run the target again. If a command it depends on prepares this path, have it update the contents and keep the file or folder itself.",
                        input.path.display()
                    ),
                ));
            }
        }
        Ok(())
    }

    /// Checks the inputs once the group's dependencies have settled, including
    /// the bind sources planning left for their commands to create.
    #[cfg(unix)]
    fn verify_startup_inputs(&self) -> Result<()> {
        self.verify_inputs()?;
        for bind in &self.deferred {
            resolve::input(&bind.path, &bind.root).map_err(|mut error| {
                if error.code == "compose_input_missing" {
                    error.message = format!(
                        "bind source {} is missing although these commands completed: {}. Create it in one of them, or prepare it before running the Compose target.",
                        bind.path.display(),
                        bind.commands.join(", ")
                    );
                }
                error
            })?;
        }
        Ok(())
    }

    /// Records the commands that complete before this group starts.
    #[cfg(unix)]
    pub(crate) fn set_preceding_commands<'a>(&mut self, commands: impl Iterator<Item = &'a str>) {
        if let Some(source) = &mut self.source {
            source.commands = commands.map(str::to_owned).collect();
        }
    }
}

/// No launch or Docker effect remains when this is called for unstarted nodes.
#[cfg(unix)]
pub(crate) fn cleanup_inputs(plan: &super::process::model::Plan, project: &Path) -> Result<()> {
    if let Some(secrets) = &plan.secrets {
        secrets.cleanup(project)?;
    }
    for service in plan.services.values() {
        if let Some(plan) = &service.compose {
            inputs::cleanup(plan)?;
        }
    }
    Ok(())
}

/// The Unix guard's Compose lifecycle.
#[cfg(unix)]
#[expect(
    clippy::too_many_lines,
    reason = "One guard orders image provisioning, effect reconciliation, health and manager-loss cleanup"
)]
pub(crate) fn run(
    service: &super::process::model::Service,
    secrets: Option<(&super::secrets::Snapshot, &Path, &Binding)>,
    directory: &Path,
    report: &mut Report,
    receiver: &Receiver<String>,
    signals: &AtomicBool,
    controller: Option<&mut crate::execution::process::controller::server::Server>,
) -> Result<()> {
    let plan = service.compose.as_ref().expect("Compose guard plan");
    let command = &service.command;
    let stop_requested = std::cell::Cell::new(false);
    let controller = std::cell::RefCell::new(controller);
    // The guard serves its controller here as a native guard does, so a
    // manager handover can transfer the group: once a successor is fenced
    // in or has adopted it, the predecessor's pipe closing is not a stop.
    let stopped = || {
        let mut controller = controller.borrow_mut();
        let pipe_stop = receiver.try_iter().any(|s| s == "STOP");
        let controller_stop = controller
            .as_mut()
            .is_some_and(|c| c.poll(stop_requested.get()));
        let legacy = controller.as_ref().is_none_or(|c| c.legacy());
        if signals.load(Ordering::SeqCst) || (pipe_stop && legacy) || controller_stop {
            stop_requested.set(true);
        }
        stop_requested.get()
    };
    let save = |report: &Report| {
        verify_directory(directory)?;
        storage::atomic(&directory.join("report.json"), &storage::encode(report)?)
    };
    report.phase = "provisioning".into();
    save(report)?;
    if stopped() {
        inputs::cleanup(plan)?;
        if let Some((snapshot, project, _)) = secrets {
            snapshot.cleanup(project)?;
        }
        report.cleaned = true;
        report.phase = "cleaned".into();
        save(report)?;
        return Ok(());
    }
    // Refuse existing membership before granting Compose any effects. A refusal
    // at this checkpoint has no owned Docker creation to recover.
    if let Err(error) = serving(&stopped, |cancelled| {
        plan.verify_startup_inputs()
            .and_then(|()| resources::preflight(plan, command, cancelled))
    }) {
        inputs::cleanup(plan)?;
        if let Some((snapshot, project, _)) = secrets {
            snapshot.cleanup(project)?;
        }
        if error.code == "compose_cancelled" {
            report.phase = "cleaned".into();
        } else {
            record_issue(report, "startup", error);
            report.phase = "failed".into();
        }
        report.cleaned = true;
        save(report)?;
        return Ok(());
    }
    let path = directory.join("compose.json");
    storage::atomic(
        &path,
        &serde_json::to_vec(&plan.model)
            .map_err(|_| Error::new("compose_plan", "cannot encode resolved model"))?,
    )?;
    Members::create(directory)?;
    report.compose = Some(Receipt {
        creation_settled: true,
        sealed: true,
        engine: plan.engine.clone(),
        volumes: plan.volumes.clone(),
        ..Receipt::default()
    });
    report.phase = "provisioning".into();
    save(report)?;
    let prepared = provision::images(plan, command, &path, directory, &stopped);
    let mut invoked = false;
    let up = prepared.and_then(|()| {
        if stopped() {
            return Err(Error::new(
                "compose_cancelled",
                "Compose creation cancelled before up",
            ));
        }
        let secret_model = secrets
            .map(|(snapshot, project, checkout)| {
                snapshot.compose_startup(project, checkout, &plan.model)
            })
            .transpose()?;
        let mut args = plan.compose_args(secret_model.as_deref().unwrap_or(&path))?;
        args.extend([
            "up",
            "--detach",
            "--no-recreate",
            "--no-build",
            "--pull",
            "never",
        ]);
        let intent = report.compose.as_mut().expect("creation intent");
        intent.creation_settled = false;
        intent.sealed = false;
        save(report)?;
        invoked = true;
        let timeout = plan
            .startup_timeout_ms
            .map_or(process::NO_DEADLINE, Duration::from_millis);
        if secret_model.is_some() {
            process::run(command, &plan.endpoint, &args, timeout, &stopped).map_err(|error| {
                if error.code == "compose_failed" {
                    error
                } else {
                    Error::new(&error.code, "Compose startup with managed inputs failed")
                }
            })
        } else {
            process::logged(command, &plan.endpoint, &args, timeout, &stopped, directory)
        }
    });
    let creation_settled = up.is_ok() || !invoked;
    let up = up.and(secrets.map_or(Ok(()), |(snapshot, project, _)| snapshot.consume(project)));
    if let Err(error) = up {
        if secrets.is_some() {
            // The engine output can quote the private startup model. Retain
            // only Hub's classification in the guard's process log.
            storage::atomic(
                &directory.join("stderr.log"),
                format!(
                    "Compose startup with managed inputs failed ({})\n",
                    error.code
                )
                .as_bytes(),
            )?;
        }
        record_issue(report, "startup", error);
    }
    // Reconcile even after a stop or an ambiguous response from up.
    match serving(&stopped, |_| {
        resources::inspect_startup(plan, command, &|| false, || Ok(()))
    }) {
        Ok((mut receipt, _)) => {
            receipt.creation_settled = creation_settled || resources::covers(plan, &receipt);
            receipt.sealed = receipt.creation_settled;
            receipt.volumes.extend(plan.volumes.clone());
            report.compose = Some(receipt);
        }
        Err(error) => {
            // A successful up already settled creation. Cleanup can inventory
            // and seal the exact membership once the recorded engine responds.
            report
                .compose
                .as_mut()
                .expect("creation intent")
                .creation_settled = creation_settled;
            record_issue(report, "startup", error);
        }
    }
    report.phase = "running".into();
    save(report)?;
    let mut stopping = !report.issues.is_empty();
    let mut interval = POLL_FAST;
    let mut startup = true;
    // Start of the current run of transient engine failures.
    let mut engine_lost = None;
    loop {
        stopping |= stopped();
        if stopping {
            report.phase = "stopping".into();
            save(report)?;
            // Maintenance borrows this group's resources. Publish stopping first
            // so its guard cancels, then wait for verified remote completion.
            let _maintenance = reserve_for_cleanup(directory, report)?;
            if let Err(error) = diagnostics::capture(plan, command, report, directory) {
                report.issues.push(format!("Compose diagnostics: {error}"));
            }
            let mut receipt = report.compose.clone().expect("creation intent");
            let outcome = resources::cleanup(
                plan,
                command,
                &mut receipt,
                &|receipt| {
                    let mut intent = report.clone();
                    intent.compose = Some(receipt.clone());
                    save(&intent)
                },
                false,
            )
            .and_then(|()| inputs::cleanup(plan))
            .and_then(|()| {
                secrets.map_or(Ok(()), |(snapshot, project, _)| snapshot.cleanup(project))
            });
            report.compose = Some(receipt);
            match outcome {
                Ok(()) => {
                    report.cleaned = true;
                    report.phase = "cleaned".into();
                }
                Err(error) => {
                    report.issues.push(error.to_string());
                    report.phase = "recovery_required".into();
                }
            }
            report.members = super::process::native::group(report.guard.pid)?
                .into_iter()
                .filter(|m| m.pid != report.guard.pid)
                .collect();
            if !report.members.is_empty() {
                report.cleaned = false;
                report.phase = "recovery_required".into();
                report.issues.push("compose_tool_cleanup_unverified".into());
            }
            save(report)?;
            return Ok(());
        }
        // Consume an observation request before reading Docker, so a request
        // written after this point always gets an observation of its own.
        match std::fs::remove_file(directory.join(OBSERVE_REQUEST)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                return Err(error.into());
            }
            _ => {}
        }
        if startup {
            report.phase = STARTUP_ENGINE_PROBE_PHASE.into();
            save(report)?;
        }
        let changed = match serving(&stopped, |cancelled| {
            observe(plan, directory, cancelled, |current| {
                if startup {
                    resources::inspect_startup(current, command, cancelled, || {
                        report.phase = "running".into();
                        save(report)
                    })
                } else {
                    resources::monitor(current, command)
                }
            })
        }) {
            Ok((members, mut receipt, healthy)) => {
                let previous = report.compose.as_mut().expect("creation receipt");
                members.admit(previous);
                retain(&mut receipt, previous)?;
                receipt.sealed |= receipt.creation_settled;
                let changed = receipt != *previous || report.healthy != Some(healthy);
                report.compose = Some(receipt);
                report.healthy = Some(healthy);
                startup &= !healthy;
                engine_lost = None;
                changed
            }
            Err(error) if error.code == "compose_cancelled" && stopped() => {
                stopping = true;
                false
            }
            Err(error) => {
                let (phase, issue) = if startup {
                    ("startup", Some(error))
                } else {
                    (
                        "monitoring",
                        monitoring_issue(error, &mut engine_lost, Instant::now()),
                    )
                };
                // Member routes publish on the receipt's `healthy_services`, so
                // an unverified observation must not keep the last verified set:
                // a stale set would keep routing to members Hub cannot check.
                // The next successful observation rebuilds it.
                let receipt = report.compose.as_mut().expect("creation receipt");
                let changed = report.healthy != Some(false) || !receipt.healthy_services.is_empty();
                receipt.healthy_services.clear();
                report.healthy = Some(false);
                if let Some(error) = issue {
                    report.phase = "running".into();
                    record_issue(report, phase, error);
                    stopping = true;
                }
                changed || stopping
            }
        };
        if changed {
            save(report)?;
        }
        // A lost engine is re-probed with the same backoff as a ready group.
        interval = next_poll(
            interval,
            report.healthy == Some(true)
                || engine_lost.is_some()
                || report.compose.as_ref().is_some_and(Receipt::paused),
            changed,
        );
        pause(interval, &|| {
            stopped() || directory.join(OBSERVE_REQUEST).exists()
        });
    }
}

/// How long a failed observation is repeated while a member lacks its replacement.
/// One observation takes several Docker calls, so a container removed or created
/// between them fails it, on a busy machine more than once in a row.
#[cfg(unix)]
const RECREATION_OVERLAP: Duration = Duration::from_secs(30);

/// Observes the group with its members' current settings. An observation made while
/// a member was being recreated mixes two states, so it is discarded and repeated.
#[cfg(unix)]
fn observe(
    plan: &Plan,
    directory: &Path,
    cancelled: &dyn Fn() -> bool,
    mut inspect: impl FnMut(&Plan) -> Result<(Receipt, bool)>,
) -> Result<(Members, Receipt, bool)> {
    let started = Instant::now();
    loop {
        let members = Members::load(directory)?;
        let observed = inspect(&members.apply(plan));
        if Members::load(directory)? != members {
            continue;
        }
        if observed.is_err()
            && members.recreating()
            && !cancelled()
            && started.elapsed() < RECREATION_OVERLAP
        {
            pause(POLL_FAST, &cancelled);
            continue;
        }
        return observed.map(|(receipt, healthy)| (members, receipt, healthy));
    }
}

/// Longest continuous run of transient Docker engine failures that steady
/// monitoring tolerates, measured from the first failed observation. Docker
/// Desktop can stall `docker info` past its ten-second call deadline for a few
/// observations; a minute keeps a ready group through such stalls while an
/// engine that stays unreachable still ends the group with scoped cleanup.
#[cfg(unix)]
const ENGINE_LOSS_TOLERANCE: Duration = Duration::from_mins(1);

/// Returns the terminal issue, or records the start of a tolerated engine loss.
#[cfg(unix)]
fn monitoring_issue(error: Error, lost: &mut Option<Instant>, now: Instant) -> Option<Error> {
    if !matches!(
        error.code.as_str(),
        "compose_timeout" | "compose_engine_unavailable"
    ) {
        return Some(error);
    }

    let elapsed = now.duration_since(*lost.get_or_insert(now));
    if elapsed < ENGINE_LOSS_TOLERANCE {
        return None;
    }
    Some(Error::new(
        &error.code,
        format!(
            "{} (Docker engine unavailable for {} s)",
            error.message,
            elapsed.as_secs()
        ),
    ))
}

#[cfg(unix)]
fn record_issue(report: &mut Report, phase: &str, error: Error) {
    let detail = format!("{}: Compose {phase}: {}", error.code, error.message);
    report.issues.extend([error.code, detail]);
}

/// The guard publishes this phase for startup `docker info`, including its retry.
#[cfg(unix)]
pub(super) const STARTUP_ENGINE_PROBE_PHASE: &str = "checking_docker_engine";

#[cfg(unix)]
pub(crate) fn guard_running(report: &Report) -> bool {
    matches!(
        report.phase.as_str(),
        "running" | STARTUP_ENGINE_PROBE_PHASE
    )
}

/// A file in the group directory that wakes its monitor for an immediate Docker
/// observation. Container operations write it after changing a member and wait
/// for the saved receipt, so their results never show the state from before.
#[cfg(unix)]
pub(super) const OBSERVE_REQUEST: &str = "observe-request";

/// Docker observation interval while a group starts, and after any change.
const POLL_FAST: Duration = Duration::from_millis(500);
/// Longest interval between Docker observations of a ready, unchanged group.
/// Five seconds keeps exit and health changes visible within a few status
/// refreshes, below Docker's own 30-second default health-check interval,
/// while an idle group costs a tenth of the fast observation rate.
#[cfg(unix)]
const POLL_IDLE: Duration = Duration::from_secs(5);

/// The next Docker observation interval: fast until the group is healthy and
/// again whenever an observation changed; doubling up to [`POLL_IDLE`] while a
/// healthy group stays unchanged.
#[cfg(unix)]
fn next_poll(current: Duration, ready: bool, changed: bool) -> Duration {
    if !ready || changed {
        POLL_FAST
    } else {
        current.saturating_mul(2).min(POLL_IDLE)
    }
}

/// How often a waiting guard checks for a stop request and serves its
/// controller, whose handover exchanges wait at most a few seconds.
const CONTROL_POLL: Duration = Duration::from_millis(100);

/// Runs one blocking Docker call on a scoped thread while `stopped` keeps
/// serving the controller every [`CONTROL_POLL`]. Docker calls can take up to
/// ten seconds; controller exchanges allow three, so a slow observation would
/// otherwise fail a handover and leave a fenced guard to clean up its group.
/// The worker can check cancellation while the guard polls its controller.
#[cfg(unix)]
fn serving<T: Send>(
    stopped: &impl Fn() -> bool,
    work: impl FnOnce(&dyn Fn() -> bool) -> T + Send,
) -> T {
    let (sender, receiver) = std::sync::mpsc::channel();
    let cancelled = AtomicBool::new(stopped());
    let cancellation = &cancelled;
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            let _ = sender.send(work(&|| cancellation.load(Ordering::Relaxed)));
        });
        loop {
            match receiver.recv_timeout(CONTROL_POLL) {
                Ok(value) => return value,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    cancelled.store(stopped(), Ordering::Relaxed);
                }
                // The sender is dropped without a value only when `work` panicked.
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => match worker.join() {
                    Err(panic) => std::panic::resume_unwind(panic),
                    Ok(()) => unreachable!("worker sends before returning"),
                },
            }
        }
    })
}

/// Waits `interval` without spawning, checking for a stop request and
/// serving the controller every [`CONTROL_POLL`], so a backed-off group still
/// begins cleanup promptly and answers handover requests.
fn pause(interval: Duration, stopped: &impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + interval;
    loop {
        let now = std::time::Instant::now();
        if now >= deadline || stopped() {
            return;
        }
        std::thread::sleep((deadline - now).min(CONTROL_POLL));
    }
}

#[cfg(unix)]
fn retain(current: &mut Receipt, previous: &Receipt) -> Result<()> {
    resources::consistent(previous, current)?;
    for (live, saved) in [
        (&mut current.containers, &previous.containers),
        (&mut current.networks, &previous.networks),
        (&mut current.volumes, &previous.volumes),
    ] {
        for (id, object) in saved {
            if !live.contains_key(id) {
                live.insert(id.clone(), object.clone());
            }
        }
    }
    current.sealed |= previous.sealed;
    current.creation_settled |= previous.creation_settled;
    Ok(())
}

/// Merges the manager's saved receipts into the report in the group's `directory`.
/// Either can predate a member's recreation, so both follow it first. Cleanup can also
/// have taken in a replacement that recreation never confirmed.
#[cfg(unix)]
pub(crate) fn retain_report(
    current: &mut Report,
    previous: Option<&Report>,
    directory: &Path,
) -> Result<()> {
    if let Some(previous) = previous.and_then(|r| r.compose.as_ref()) {
        let members = Members::load(directory)?;
        let mut previous = previous.clone();
        members.admit_for_cleanup(&mut previous);
        let current = current.compose.get_or_insert_with(|| Receipt {
            engine: previous.engine.clone(),
            ..Receipt::default()
        });
        members.admit(current);
        retain(current, &previous)?;
    }
    Ok(())
}

/// Waits for the group's member operations to settle and points the report's receipt
/// at its current containers. Cleanup holds the returned lock until it finishes.
#[cfg(unix)]
fn reserve_for_cleanup(directory: &Path, report: &mut Report) -> Result<std::fs::File> {
    let lock = maintenance::lock_group(directory, &|| false)?;
    maintenance::pending(directory)?;
    if let Some(receipt) = &mut report.compose {
        Members::load(directory)?.admit_for_cleanup(receipt);
    }
    Ok(lock)
}

/// Removes a generation's exact Compose objects after manager or guard loss.
/// `settle` is the explicit resolution of `compose_creation_unknown`: once every
/// labeled object is removed and a fresh inventory is empty, creation is settled.
#[cfg(unix)]
pub(crate) fn recover(
    plan: &Plan,
    command: &Command,
    checkout: &Path,
    report: &mut Report,
    directory: &Path,
    settle: bool,
) -> Result<()> {
    let _maintenance = reserve_for_cleanup(directory, report)?;
    let command = resources::recovery_command(plan, command, checkout)?;
    if report
        .compose
        .as_ref()
        .is_some_and(|receipt| !receipt.containers.is_empty())
        && let Err(error) = diagnostics::capture(plan, &command, report, directory)
    {
        report.issues.push(format!("Compose diagnostics: {error}"));
    }
    let mut receipt = report.compose.clone().unwrap_or_else(|| Receipt {
        engine: plan.engine.clone(),
        ..Receipt::default()
    });
    let unsettled = !receipt.creation_settled;
    resources::cleanup(
        plan,
        &command,
        &mut receipt,
        &|receipt| {
            verify_directory(directory)?;
            let mut intent = report.clone();
            intent.compose = Some(receipt.clone());
            storage::atomic(&directory.join("report.json"), &storage::encode(&intent)?)
        },
        settle,
    )?;
    if settle && unsettled {
        report.issues.push("compose_creation_settled".into());
    }
    inputs::cleanup(plan)?;
    report.compose = Some(receipt);
    report.cleaned = true;
    report.phase = "stopped".into();
    Ok(())
}

fn verify_directory(directory: &Path) -> Result<()> {
    let parent = directory
        .parent()
        .ok_or_else(|| Error::new("compose_storage", "service parent missing"))?;
    let receipt = super::process::plan::verify_storage(&parent.join("plan.json"))?;
    if !receipt
        .services
        .values()
        .any(|binding| binding.path == directory)
    {
        return Err(Error::new(
            "compose_storage",
            "service directory lacks a generation receipt",
        ));
    }
    Ok(())
}

/// Observes one retained named volume on its recorded engine: `true` when the
/// exact object is present and unused, `false` after a verified absence.
pub(crate) fn observe_volume(
    plan: &Plan,
    command: &Command,
    checkout: &Path,
    volume: &Object,
) -> Result<bool> {
    resources::observe_volume(plan, command, checkout, volume)
}

/// Deletes one exact retained named volume and verifies its absence;
/// `false` when it was already verifiably absent.
pub(crate) fn remove_volume(
    plan: &Plan,
    command: &Command,
    checkout: &Path,
    volume: &Object,
) -> Result<bool> {
    resources::remove_volume(plan, command, checkout, volume)
}

/// The engine identity recorded in a resolved plan.
pub(crate) fn engine(plan: &Plan) -> &str {
    &plan.engine
}

#[cfg(unix)]
pub(crate) fn retain_volumes<'a>(
    plan: &mut super::process::model::Plan,
    runs: impl Iterator<Item = &'a super::process::model::Run>,
    released: &[Released],
) -> Result<()> {
    let mut previous_names = BTreeSet::new();
    for run in runs.filter(|r| r.workspace_id == plan.workspace_id) {
        for (name, engine, volume) in unreleased_volumes(run, released) {
            let Some(compose) = plan.services.get_mut(name).and_then(|s| s.compose.as_mut()) else {
                continue;
            };
            if engine != compose.engine {
                return Err(Error::new(
                    "compose_engine_changed",
                    "retained workspace volumes belong to another Docker engine",
                ));
            }
            if volume
                .labels
                .get(PROJECT_LABEL)
                .is_some_and(|project| project != &compose.project)
            {
                previous_names.insert(volume.name.as_str());
            } else if compose
                .volumes
                .insert(volume.id.clone(), volume.clone())
                .is_some_and(|old| &old != volume)
            {
                return Err(Error::new(
                    "compose_volume_changed",
                    "retained volume identities disagree",
                ));
            }
        }
    }
    if previous_names.is_empty() {
        return Ok(());
    }
    let names: Vec<_> = previous_names.into_iter().collect();
    let mut error = Error::new(
        "compose_project_changed",
        format!(
            "Changing compose.project_prefix would leave retained Docker volumes behind: {}. Restore the previous prefix to use them, or stop the workspace and review hub workspace data-reset before changing the prefix.",
            names.join(", ")
        ),
    );
    error
        .context
        .insert("volume_names".into(), serde_json::json!(names));
    Err(error)
}

/// Compares a live generation by the volumes and bind sources it was admitted
/// with. Volumes it created since then, and bind sources its dependency
/// commands created, are results of that launch, not changed inputs.
#[cfg(unix)]
pub(crate) fn keep_admitted_results(
    plan: &mut super::process::model::Plan,
    admitted: &super::process::model::Plan,
) {
    for (name, service) in &mut plan.services {
        if let Some(compose) = service.compose.as_mut()
            && let Some(saved) = admitted.services.get(name).and_then(|s| s.compose.as_ref())
        {
            compose.volumes.clone_from(&saved.volumes);
            for bind in &saved.deferred {
                let pinned = compose.inputs.len();
                compose.inputs.retain(|input| input.path != bind.path);
                if compose.inputs.len() < pinned {
                    compose.deferred.insert(bind.clone());
                }
            }
        }
    }
}

#[cfg(unix)]
pub(crate) fn check_planned_volumes(
    plan: &super::process::model::Plan,
    deadline: std::time::Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<()> {
    for (target, service) in &plan.services {
        if let Some(compose) = &service.compose {
            resources::check_volumes(
                compose,
                &service.command,
                resources::Budget::planning(deadline, cancelled),
            )
            .map_err(|mut error| {
                error
                    .context
                    .insert("target".into(), serde_json::json!(target));
                error
            })?;
        }
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn planned_volume_inventory(
    plan: &super::process::model::Plan,
    deadline: std::time::Instant,
    cancelled: &impl Fn() -> bool,
) -> Result<Vec<Value>> {
    plan.services
        .iter()
        .filter_map(|(target, service)| {
            let compose = service.compose.as_ref()?;
            Some(
                resources::volume_assessment(
                    compose,
                    &service.command,
                    resources::Budget::planning(deadline, cancelled),
                )
                .map(|volumes| serde_json::json!({"target":target,"volumes":volumes})),
            )
        })
        .collect()
}

#[cfg(unix)]
pub(crate) fn same_replacement_engine(current: &Plan, incoming: &Plan) -> Result<()> {
    if current.engine != incoming.engine || current.endpoint != incoming.endpoint {
        return Err(Error::new(
            "compose_engine_changed",
            "The incoming model selects a different Docker endpoint or daemon. Review the engine change before stopping the running stack.",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn require_replacement(assessment: &Value) -> Result<()> {
    resources::require_volumes(
        assessment["groups"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|group| group["volumes"].as_array().into_iter().flatten()),
    )?;
    if assessment["ok"] != true {
        return Err(Error::new(
            "compose_replacement_unavailable",
            "The incoming Compose assessment did not establish that it is safe to stop.",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(crate) fn resolve_generation(
    plan: &mut super::process::model::Plan,
    cancelled: &impl Fn() -> bool,
    show_private: bool,
    mut allocate: impl FnMut(
        &BTreeMap<String, crate::features::configuration::model::Port>,
    ) -> Result<BTreeMap<String, super::process::model::PortLease>>,
) -> Result<bool> {
    let mut changed = false;
    for service in plan.services.values_mut() {
        if let Some(listener) = &mut service.docker_listener {
            changed |= listener.resolve(cancelled)?;
        }
    }
    let names: Vec<_> = plan
        .services
        .iter()
        .filter(|(_, service)| {
            service
                .compose
                .as_ref()
                .is_some_and(|compose| compose.source.is_some())
        })
        .map(|(name, _)| name.clone())
        .collect();
    for name in names {
        let service = plan.services.get_mut(&name).expect("planned service");
        if let Some(compose) = &mut service.compose
            && compose.source.is_some()
        {
            if cancelled() {
                return Err(Error::new(
                    "runtime_cancelled",
                    "generation cancelled during Compose preparation",
                ));
            }
            resolve(
                compose,
                &service.command,
                &mut plan.ports,
                cancelled,
                &mut allocate,
                if show_private {
                    resolve::Diagnostics::PrivateRun
                } else {
                    resolve::Diagnostics::Run
                },
            )
            .map_err(|mut error| {
                error
                    .context
                    .insert("target".into(), serde_json::json!(name));
                error
            })?;
            service.ports = plan.ports.keys().cloned().collect();
            changed = true;
            if storage::encode(plan)?.len() > crate::workspaces::model::MAX_STATE {
                return Err(Error::new(
                    "runtime_plan",
                    "resolved private plan exceeds 64 MiB",
                ));
            }
        }
    }
    if cancelled() {
        return Err(Error::new(
            "runtime_cancelled",
            "generation cancelled before launch",
        ));
    }
    Ok(changed)
}
