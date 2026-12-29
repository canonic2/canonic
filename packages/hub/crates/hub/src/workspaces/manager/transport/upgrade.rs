//! Manager readiness and release selection, independent of ordinary admission.
use super::{
    Action, Code, Control, Duration, Error, IO_TIMEOUT, Identity, Instant, Path, Reply, Result,
    Root, RuntimeError, VERSION, Value, built_in_request, client, exchange_error, hand_over,
    identity_mismatch, json, mutation, newer_manager, options, product_reply, state_requirement,
    storage,
};
use crate::workspaces::ManagerImage;
use crate::workspaces::manager::handover::{
    Selection,
    succession::{CAPABILITY, UPGRADE_CAPABILITY},
};
use crate::workspaces::manager::newer_build;
use crate::workspaces::model::STATE_VERSION;
use canonic_supervisor_kit::protocol::IdentityObservation;
use std::fmt::Write as _;

/// Both 35-second phases and a final readiness allowance. This budget is never
/// renewed when another client wins an attempt or the incarnation changes.
const WAIT: Duration = Duration::from_secs(75);
/// Compatible work has already been admitted. Bound the optional control
/// exchange independently of manager readiness and handover preparation.
const OFFER: Duration = Duration::from_millis(150);

fn deadline() -> Instant {
    Instant::now() + WAIT
}

/// One request's selection budget. Waiting for another owner to release the
/// project's state, or for a manager to start, has its own bound and does not
/// spend it.
pub(super) struct Budget(std::cell::Cell<Instant>);

impl Budget {
    pub(super) fn new() -> Self {
        Self::until(deadline())
    }

    pub(super) fn until(deadline: Instant) -> Self {
        Self(std::cell::Cell::new(deadline))
    }

    pub(super) fn deadline(&self) -> Instant {
        self.0.get()
    }

    /// Gives back time spent waiting for the project's state.
    pub(super) fn exclude(&self, waited: Duration) {
        self.0.set(self.0.get() + waited);
    }
}

pub(super) fn eligible(action: &Action, launch: bool) -> bool {
    // These requests can settle the work that is holding the old format open.
    // Let the serving manager handle them even when adoption must defer.
    launch
        && !matches!(
            action,
            Action::StopExecution { .. } | Action::StopWorkspace { .. } | Action::GatewayDisable
        )
        && (mutation(action)
            || matches!(
                action,
                Action::TargetInputs { .. } | Action::CommandInputs { .. }
            ))
}

#[derive(Clone, Copy)]
pub(super) enum SelectionMode<'a> {
    Compatible,
    /// The serving manager would carry out this request differently.
    Required,
    ProcessRun(Option<ManagerImage<'a>>),
    BatchExec,
}

impl<'a> SelectionMode<'a> {
    pub(super) fn for_action(action: &Action, image: Option<ManagerImage<'a>>) -> Self {
        match action {
            Action::TargetInputs { .. } | Action::RunTargets { .. } => Self::ProcessRun(image),
            _ if action.selects_exact_workspace() => Self::BatchExec,
            _ => Self::Compatible,
        }
    }

    pub(super) fn before_execution(self) -> bool {
        !matches!(self, Self::Compatible)
    }

    pub(super) fn pinned_image(self) -> Option<ManagerImage<'a>> {
        match self {
            Self::Compatible | Self::Required => crate::mcp_manager_image(),
            // The worker image owns run admission even when the frontend
            // retains the foreground owner channel.
            Self::ProcessRun(image) => image,
            Self::BatchExec => None,
        }
    }

    fn build(self) -> &'a str {
        self.pinned_image()
            .map_or(env!("CARGO_PKG_VERSION"), |(build, _)| build)
    }
}

fn capable(manager: &Identity) -> bool {
    manager.capabilities.iter().any(|c| c == UPGRADE_CAPABILITY)
        && manager.capabilities.iter().any(|c| c == CAPABILITY)
}

fn candidate(build: &str, admission: SelectionMode<'_>) -> Result<std::path::PathBuf> {
    let image = match admission.pinned_image() {
        Some((version, path)) if version == build => path.to_path_buf(),
        _ => std::env::current_exe()?,
    };
    image
        .canonicalize()
        .map_err(|cause| Error::io("locate the Hub executable", &image, &cause))
}

fn preparation(
    manager: &Identity,
    required: &str,
    build: &str,
    request_id: &str,
    candidate: &Path,
    source: u32,
) -> Control {
    let selection = Selection {
        build: build.into(),
        protocol: VERSION,
        state: source,
    };
    Control {
        control_version: 1,
        request_id: request_id.into(),
        requires: vec![
            required.into(),
            CAPABILITY.into(),
            UPGRADE_CAPABILITY.into(),
        ],
        manager_id: Some(manager.manager_id.clone()),
        action: "handover_prepare".into(),
        arguments: json!({"version":1,"candidate":candidate,"selection":selection}),
    }
}

/// Offer replacement only after the observed manager has accepted compatible
/// work. The predecessor owns preparation after the bounded control exchange.
pub(super) fn offer(runtime: &Root, manager: Option<&Identity>, reply: &Reply, required: &str) {
    let Some(manager) = manager else { return };
    let admission = SelectionMode::Compatible;
    let build = admission.build();
    if reply.code.is_some()
        || manager.manager_id != reply.manager_id
        || manager.protocol != VERSION
        || !newer_build(build, &manager.build)
        || !manager.capabilities.iter().any(|c| c == required)
    {
        return;
    }
    let request = if capable(manager) {
        let (Ok(request_id), Ok(candidate)) =
            (crate::workspaces::model::id(), candidate(build, admission))
        else {
            return;
        };
        preparation(
            manager,
            required,
            build,
            &request_id,
            &candidate,
            STATE_VERSION,
        )
    } else {
        let Ok(mut request) = built_in_request("retire_if_older", Some(&reply.manager_id)) else {
            return;
        };
        request.requires.push(required.into());
        request.arguments = json!({"version":build});
        request
    };
    let mut bounds = options(OFFER);
    bounds.readiness = OFFER;
    let _ = client::control(runtime, &request, &bounds);
}

fn active(progress: &Value) -> bool {
    progress["phase"]
        .as_str()
        .is_some_and(|phase| !matches!(phase, "active" | "deferred" | "failed"))
}

#[derive(Default)]
struct Activation {
    stamp: Option<storage::Stamp>,
    record: Option<crate::workspaces::manager::handover::Record>,
}
impl Activation {
    fn observe(
        &mut self,
        root: &Path,
        read: impl FnOnce() -> Result<Option<crate::workspaces::manager::handover::Record>>,
    ) -> Option<&crate::workspaces::manager::handover::Record> {
        let stamp = storage::stamp(root);
        if stamp.is_none() || stamp != self.stamp {
            if let Ok(record) = read() {
                self.record = record;
                self.stamp = stamp;
            } else {
                self.stamp = None;
                return None;
            }
        }
        self.record.as_ref()
    }
    fn pending(&mut self, root: &Path, runtime: &Root) -> bool {
        self.observe(root, || {
            storage::Store::snapshot(root).map(|state| state.handover)
        })
        .is_some_and(|record| {
            (record.pending() || runtime.leased().unwrap_or(false))
                && crate::execution::process::native::running(&record.process).unwrap_or(false)
        })
    }
}

fn failure(code: &str, message: &str, progress: Value) -> Error {
    let mut error = Error::new(code, message);
    error.context.insert("request_sent".into(), json!(false));
    error.context.insert("handover".into(), progress);
    error
}

fn transient(error: &Error) -> bool {
    matches!(
        error.code.as_str(),
        "manager_draining"
            | "manager_unavailable"
            | "manager_capacity"
            | "manager_timeout"
            | "io_error"
            | "stale_manager"
    )
}

fn query(runtime: &Root, action: &str, deadline: Instant, manager: Option<&str>) -> Result<Value> {
    let _traced = crate::interface::trace::span(match action {
        "identity" => "manager.identity",
        _ => "manager.handover_status",
    });
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(failure(
            "handover_timeout",
            "manager handover wait expired; inspect manager status before retrying",
            Value::Null,
        ));
    }
    let reply = client::control(
        runtime,
        &built_in_request(action, manager)?,
        &options(remaining.min(IO_TIMEOUT)),
    )
    .map_err(|error| {
        let mut error = exchange_error(&error);
        error.context.insert("request_sent".into(), json!(false));
        error
    })?;
    if manager.is_some_and(|manager| reply.manager_id != manager) {
        return Err(failure(
            "stale_manager",
            "manager changed during handover inspection",
            Value::Null,
        ));
    }
    product_reply(reply)
}

/// What an older manager reports about moving its work to this build.
pub(super) enum Transfer {
    /// It cannot negotiate a handover at all.
    Unsupported,
    /// It can, and has recorded no deferred attempt.
    Untried,
    /// Its last attempt deferred for this reason.
    Deferred(String),
}

fn deferral_message(status: &Value) -> Option<&str> {
    let error = &status["error"];
    error["candidate"]["error"]["message"]
        .as_str()
        .or_else(|| error["message"].as_str())
}

pub(super) fn transfer(runtime: &Root, older: &Identity) -> Transfer {
    if !capable(older) {
        return Transfer::Unsupported;
    }
    query(
        runtime,
        "handover_status",
        Instant::now() + IO_TIMEOUT,
        Some(&older.manager_id),
    )
    .ok()
    .filter(|status| status["phase"] == "deferred")
    .and_then(|status| deferral_message(&status).map(str::to_owned))
    .map_or(Transfer::Untried, Transfer::Deferred)
}

pub(super) fn ensure(
    root: &Path,
    runtime: &Root,
    deadline: Instant,
    admission: SelectionMode<'_>,
) -> Result<Option<Identity>> {
    select(root, runtime, deadline, admission, None)
}

pub(super) fn select(
    root: &Path,
    runtime: &Root,
    deadline: Instant,
    admission: SelectionMode<'_>,
    observed: Option<IdentityObservation>,
) -> Result<Option<Identity>> {
    ensure_build(
        root,
        runtime,
        admission.build(),
        deadline,
        admission,
        observed,
    )
    .map_err(|mut error| {
        // The installation authority is the manager's receipt. Retained
        // managers report this refusal by message in the handover record.
        if matches!(admission, SelectionMode::ProcessRun(Some(_)))
            && error.code == "handover_deferred"
            && error.message == crate::interface::mcp::HANDOVER_IMAGE_OUTSIDE_INSTALLATION
        {
            error.message = "The current Hub installation receipt selects a different image from the active MCP worker. Reconnect the Hub MCP session, then retry process_run.".into();
            error.context.insert("recovery_action".into(), json!("reconnect_mcp"));
        }
        error
    })
}

enum Attempt {
    Idle,
    Observing,
    Following(String),
}

impl Attempt {
    fn observe(&mut self) {
        if matches!(self, Self::Idle) {
            *self = Self::Observing;
        }
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "One ordered selection loop retains the same attempt and deadline across incarnation changes"
)]
fn ensure_build(
    root: &Path,
    runtime: &Root,
    build: &str,
    deadline: Instant,
    admission: SelectionMode<'_>,
    mut observed: Option<IdentityObservation>,
) -> Result<Option<Identity>> {
    // Only the writer's replay can decide who may open absent state. A caller
    // that already observed a transfer can keep following its durable attempt.
    if observed.is_none() && !runtime.socket(true).exists() {
        return Ok(None);
    }
    let before_run = admission.before_execution();
    let mut activation = Activation::default();
    let mut attempt = Attempt::Idle;
    let mut inputs = None;
    let mut last = Value::Null;
    let mut capacity_wait = Duration::from_millis(20);
    loop {
        if Instant::now() >= deadline {
            return Err(failure(
                "handover_timeout",
                "manager handover did not become ready within its budget; inspect manager status before retrying",
                last,
            ));
        }
        let reply: Result<IdentityObservation> = observed.take().map_or_else(
            || {
                let value = query(runtime, "identity", deadline, None)?;
                Ok(serde_json::from_value(value)?)
            },
            Ok,
        );
        let observed = match reply {
            Ok(observed) => observed,
            Err(_) if !matches!(attempt, Attempt::Idle) => {
                if !runtime.leased().unwrap_or(true) && !activation.pending(root, runtime) {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            // A full control lane says nothing about the ordinary lane or the
            // manager's release; retry within the selection budget.
            Err(error) if error.code == "manager_capacity" => {
                std::thread::sleep(capacity_wait);
                capacity_wait = (capacity_wait * 2).min(Duration::from_millis(500));
                continue;
            }
            // An identity control is refused during drain only after the
            // manager has settled its work. Readiness can then find or start
            // a successor. An identity that reports an active drain below
            // keeps its distinct refusal.
            Err(error)
                if matches!(
                    error.code.as_str(),
                    "manager_unavailable" | "manager_draining"
                ) =>
            {
                return Ok(None);
            }
            Err(error) if before_run && error.code == "stale_manager" => {
                attempt.observe();
                continue;
            }
            Err(mut error) if transient(&error) => {
                if !before_run {
                    return Ok(None);
                }
                error.context.insert("request_sent".into(), json!(false));
                let advice = match admission {
                    SelectionMode::BatchExec => {
                        "No batch command request was sent for this workspace."
                    }
                    SelectionMode::Compatible | SelectionMode::Required => {
                        "No request was sent. Retry it."
                    }
                    SelectionMode::ProcessRun(_) => {
                        "No process run request was sent. Retry the same run."
                    }
                };
                error.message = format!("{}. {advice}", error.message);
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let manager = observed.identity;
        if manager.protocol > VERSION {
            return Err(newer_manager(&manager));
        }
        if matches!(&attempt, Attempt::Following(id) if id != &manager.manager_id) {
            attempt = Attempt::Idle;
        }
        let waiting = !matches!(attempt, Attempt::Idle);
        let capable = capable(&manager);
        let protocol_changed = manager.protocol != VERSION;
        let upgrade = ((protocol_changed || capable || before_run)
            && newer_build(build, &manager.build))
        .then(|| storage::handover_source(root))
        .filter(|source| {
            protocol_changed
                || before_run
                || source
                    .as_ref()
                    .is_ok_and(|&version| version != STATE_VERSION)
        });
        // Older servers omit the hint. Keep the separate status query with
        // those builds and whenever a selection or attempt needs details.
        if capable
            && (waiting || upgrade.is_some() || observed.details["handover_unsettled"] != false)
        {
            last = match query(
                runtime,
                "handover_status",
                deadline,
                Some(&manager.manager_id),
            ) {
                Ok(status) => status,
                Err(error) if transient(&error) => {
                    attempt.observe();
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                Err(error) => return Err(error),
            };
            if last["phase"] == "failed" && last["current"] != false {
                return Err(failure(
                    "handover_failed",
                    "manager handover needs reconciliation; inspect manager status",
                    last,
                ));
            }
            if active(&last) {
                attempt = Attempt::Following(manager.manager_id);
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if waiting && last["phase"] == "deferred" && upgrade.is_some() {
                let message = deferral_message(&last)
                    .unwrap_or("manager handover deferred; inspect manager status")
                    .to_owned();
                return Err(failure("handover_deferred", &message, last));
            }
        }
        if observed.lifecycle.as_deref() == Some("draining") {
            return Err(failure(
                "manager_draining",
                "the manager is intentionally draining; inspect manager status before retrying",
                last,
            ));
        }
        if observed.lifecycle.as_deref() == Some("exiting") {
            return Ok(None);
        }
        let Some(source) = upgrade else {
            return Ok(Some(manager));
        };
        let required = state_requirement(root)?;
        if (capable || !protocol_changed) && !manager.capabilities.contains(&required) {
            // The state capability may rotate after the bound status reply but
            // before this file read. A different live incarnation is a fresh
            // observation; an unchanged one still refuses foreign state.
            match query(runtime, "identity", deadline, None) {
                Ok(current) if current["manager_id"] != manager.manager_id => {}
                Err(error) if transient(&error) => {}
                Err(error) => return Err(error),
                _ => return Err(identity_mismatch()),
            }
            attempt.observe();
            continue;
        }
        if !capable {
            // Without live transfer, retire only an empty predecessor. A busy manager
            // without export/selection support must finish naturally or be drained
            // explicitly; an upgrade never grants permission to stop its work.
            hand_over(root, runtime, &manager)?;
            return Ok(None);
        }
        if matches!(attempt, Attempt::Following(_)) {
            // A lost preparation acknowledgement is observed, never assigned a
            // new request ID or mistaken for authorization to send user work.
            std::thread::sleep(Duration::from_millis(50));
            continue;
        }
        let (request_id, candidate) = if let Some(inputs) = &inputs {
            inputs
        } else {
            inputs.insert((
                crate::workspaces::model::id()?,
                candidate(build, admission)?,
            ))
        };
        let prepare = preparation(&manager, &required, build, request_id, candidate, source?);
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .min(IO_TIMEOUT);
        let response = client::control(runtime, &prepare, &options(remaining));
        match response {
            Ok(reply) if reply.code == Some(Code::Product) => {
                let error = product_reply(reply).err().ok_or_else(|| {
                    Error::new("manager_protocol", "product refusal has no error")
                })?;
                let observed = match query(
                    runtime,
                    "handover_status",
                    deadline,
                    Some(&manager.manager_id),
                ) {
                    Ok(status) => status,
                    Err(error) if transient(&error) => {
                        attempt = Attempt::Following(manager.manager_id);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if !active(&observed) {
                    return Err(failure("handover_deferred", &error.message, observed));
                }
            }
            Ok(reply) => {
                let progress = product_reply(reply)?;
                let terminal = match progress["phase"].as_str() {
                    Some("deferred") => Some("handover_deferred"),
                    Some("failed") => Some("handover_failed"),
                    Some("active") => Some("handover_changed"),
                    _ => None,
                };
                if let Some(code) = terminal {
                    let message = deferral_message(&progress)
                        .unwrap_or("retained handover outcome is terminal; inspect manager status before retrying")
                        .to_owned();
                    return Err(failure(code, &message, progress));
                }
            }
            Err(
                RuntimeError::OutcomeUnknown(_)
                | RuntimeError::Draining
                | RuntimeError::Starting
                | RuntimeError::Absent,
            ) => {}
            Err(error) => {
                return Err(failure(
                    "handover_deferred",
                    &exchange_error(&error).message,
                    last,
                ));
            }
        }
        attempt = Attempt::Following(manager.manager_id);
    }
}

/// An uncertain user mutation is never replayed. Look up the request in the
/// control ledger or committed state before offering an operation reference.
pub(super) fn reconcile(root: &Path, mut error: Error, request: &str) -> Error {
    error.context.insert("request_id".into(), json!(request));
    error.context.insert("replayed".into(), json!(false));
    let observed = super::control(
        root,
        &super::super::control::Action::Operation {
            operation: request.into(),
        },
        None,
    )
    .or_else(|_| {
        crate::workspaces::inspection::inspect(
            root,
            &Action::Operation {
                operation: request.into(),
            },
        )
    });
    if let Ok(observed) = observed {
        if let Some(operation) = observed["operation"]["id"]
            .as_str()
            .or_else(|| observed["operation_id"].as_str())
        {
            let command =
                crate::workspaces::project::command(root, &format!("operation show {operation}"));
            write!(
                error.message,
                ". Request {request} was recorded. Inspect `{command}` for its outcome."
            )
            .expect("writing to a string");
            error
                .context
                .insert("operation_id".into(), json!(operation));
        }
        error.context.insert("admission".into(), json!("admitted"));
        error.context.insert("observed_outcome".into(), observed);
        error
            .context
            .insert("reconciliation".into(), json!("observed"));
    } else {
        write!(error.message, ". Request {request} may have been admitted. Its outcome could not be verified. Check current state before retrying, and reuse the same request ID and arguments where supported.")
            .expect("writing to a string");
        error.context.insert("admission".into(), json!("unknown"));
        error
            .context
            .insert("reconciliation".into(), json!("unavailable"));
    }
    error
}

/// Reconciles an uncertain task mutation against committed task retries.
/// When the mutation already committed with a matching digest, returns its
/// saved outcome; otherwise preserves the error with `request_id` so retrying
/// with that ID retrieves the saved result without duplicating the write.
pub(super) fn reconcile_task(
    root: &Path,
    input: &crate::features::task::model::Input,
    mut error: Error,
    request: &str,
) -> Result<Value> {
    error.context.insert("request_id".into(), json!(request));
    error.context.insert("replayed".into(), json!(false));
    let saved = (|| -> Result<Option<Value>> {
        let state = storage::Store::snapshot(root)?;
        let workspace = crate::features::task::storage::selected(&state, &input.workspace)?;
        let doc = crate::features::task::storage::load(root, &state, workspace)?;
        let expected = crate::features::task::request_digest(&doc.workspace_id, input)?;
        Ok(doc
            .retries
            .iter()
            .find(|retry| retry.request_id == request && retry.digest == expected)
            .map(|retry| retry.outcome.clone()))
    })();
    if let Ok(Some(outcome)) = saved {
        return Ok(outcome);
    }
    write!(
        error.message,
        ". Request {request} may have been saved. Retry the same call with request_id {request} to retrieve the saved result without duplicating the change, or inspect with task show."
    )
    .expect("writing to a string");
    error.context.insert("admission".into(), json!("unknown"));
    error
        .context
        .insert("reconciliation".into(), json!("unavailable"));
    Err(error)
}

#[cfg(test)]
mod tests;
