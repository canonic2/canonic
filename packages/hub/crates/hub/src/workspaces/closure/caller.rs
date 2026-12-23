//! Caller observations and stop-impact decisions, independent of cwd-based selection.

use crate::execution::process::model::Native;
use crate::execution::process::native;
use crate::workspaces::model::{Error, Registry, Result};
use crate::workspaces::storage::Store;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{os::unix::net::UnixStream, path::Path};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hints {
    workspace: Option<String>,
    execution: Option<String>,
}

impl Hints {
    pub(crate) fn inherited() -> Self {
        let hint = |name| std::env::var(name).ok().and_then(|value| bounded(&value));
        Self::from_environment(
            hint("HUB_WORKSPACE_ID"),
            hint("HUB_EXECUTION_ID"),
            hint("HUB_COMMAND_ID").is_some(),
        )
    }

    /// The execution this process's environment names, unverified.
    #[cfg(target_os = "macos")]
    pub(crate) fn execution(&self) -> Option<&str> {
        self.execution.as_deref()
    }

    /// A direct exec or shell names its command but no execution. No stop can
    /// end it, so its workspace is not a hosting hint; recorded commands always
    /// carry their execution ID.
    fn from_environment(
        workspace: Option<String>,
        execution: Option<String>,
        command: bool,
    ) -> Self {
        let direct = execution.is_none() && command;
        Self {
            workspace: workspace.filter(|_| !direct),
            execution,
        }
    }
}

/// Every process `run` records for its services.
pub(crate) fn recorded_processes(
    run: &crate::execution::process::model::Run,
) -> impl Iterator<Item = &Native> {
    run.services.values().flat_map(|service| {
        service
            .guard
            .iter()
            .chain(service.report.iter().flat_map(|report| {
                std::iter::once(&report.guard)
                    .chain(&report.application)
                    .chain(&report.members)
            }))
    })
}

/// The first of `run`'s recorded processes found in `lineage`.
fn hosting_process<'a>(
    run: &'a crate::execution::process::model::Run,
    lineage: &[Native],
) -> Option<&'a Native> {
    recorded_processes(run).find(|process| lineage.contains(process))
}

/// The manager bounds hints in bytes, so cut there at a character boundary.
/// An empty value is no hint.
fn bounded(value: &str) -> Option<String> {
    let mut value = crate::workspaces::model::one_line(value, HINT_BYTES);
    let mut end = value.len().min(HINT_BYTES);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value.truncate(end);
    let value = value.trim_end();
    (!value.is_empty()).then(|| value.to_owned())
}

const HINT_BYTES: usize = 128;

/// A separate negotiated envelope leaves frozen control-v1 requests unchanged.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Request {
    pub(crate) caller_version: u32,
    pub(crate) hints: Hints,
    pub(crate) allow_self_stop: bool,
    pub(crate) action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Action {
    Close {
        workspace: String,
        delete_checkout: bool,
        #[serde(default)]
        discard_changes: bool,
        /// The removal's resource selection; absent, the close deletes at most the checkout.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<crate::workspaces::model::CleanupSelection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_stops: Option<Vec<String>>,
        confirm: Option<String>,
        request_id: String,
    },
    Workspace {
        workspace: String,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reviewed_stops: Option<Vec<String>>,
    },
    Execution {
        request: crate::workspaces::manager::control::Request,
    },
    /// The caller's context, observed by the manager for the connecting
    /// process. The client reports its own current directory.
    Context {
        cwd: Option<std::path::PathBuf>,
        cwd_error: Option<String>,
    },
}

/// Only the transport supplies the peer's native identity; hints never supply it.
pub(crate) struct Caller {
    process: Option<Native>,
    hints: Hints,
    pub(crate) allow_self_stop: bool,
}

impl Caller {
    #[cfg(target_os = "macos")]
    pub(crate) fn trace_process(&self) -> Option<&Native> {
        self.process.as_ref()
    }
    /// This process, as a command that runs without a manager observes itself.
    pub(crate) fn current() -> Self {
        Self {
            process: native::identity(std::process::id()).ok().flatten(),
            hints: Hints::default(),
            allow_self_stop: false,
        }
    }

    /// The live executions of `workspace` verified to host this caller.
    pub(crate) fn workspace_hosts(&self, state: &Registry, workspace: &str) -> Vec<String> {
        let mut executions = Vec::new();
        for host in self.observe(state).hosting {
            if host["workspace_id"] == workspace
                && let Some(id) = host["execution_id"].as_str()
                && !executions.iter().any(|known| known == id)
            {
                executions.push(id.to_owned());
            }
        }
        executions
    }

    pub(crate) fn hosts(&self, state: &Registry) -> Vec<crate::workspaces::model::ExecutionHost> {
        self.observe(state)
            .hosting
            .iter()
            .filter_map(|host| {
                Some(crate::workspaces::model::ExecutionHost {
                    execution_id: host["execution_id"].as_str()?.into(),
                    generation_id: host["generation_id"].as_str()?.into(),
                })
            })
            .collect()
    }

    /// Only direct native ancestry can identify the relay that made a call.
    /// Shared or ambiguous ownership supplies no reporting parent.
    #[cfg(target_os = "macos")]
    pub(crate) fn foreground_relay(&self, state: &Registry) -> Result<Option<String>> {
        let Some(id) = self.direct_agent(state) else {
            return Ok(None);
        };
        let execution = &state
            .executions
            .executions
            .get(&id)
            .expect("verified execution");
        let Some(run) = execution
            .roots
            .get("command")
            .and_then(|node| state.runs.get(node))
        else {
            return Ok(None);
        };
        let plan = crate::execution::process::plan::load(&run.plan_path, &run.plan_digest)?;
        Ok(plan
            .services
            .get("command")
            .and_then(|service| service.terminal.as_ref())
            .is_some_and(|terminal| terminal.size.pipe)
            .then_some(id))
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn direct_agent(&self, state: &Registry) -> Option<String> {
        let (hosting, _) = self.observe_direct(state);
        let mut direct = hosting
            .iter()
            .filter_map(|host| host["execution_id"].as_str());
        let id = direct.next()?;
        if direct.any(|other| other != id) {
            return None;
        }
        state
            .executions
            .executions
            .get(id)
            .filter(|execution| execution.agent_kind.is_some())
            .map(|_| id.to_owned())
    }

    /// [`Self::direct_agent`] with the recorded process of that execution
    /// found in this caller's ancestry, which ties later calls from the same
    /// process tree to it without reading the registry again.
    #[cfg(target_os = "macos")]
    pub(crate) fn direct_agent_anchor(&self, state: &Registry) -> Option<(String, Native)> {
        let id = self.direct_agent(state)?;
        let lineage = native::ancestry(self.process.as_ref()?).processes;
        let anchor = state
            .executions
            .executions
            .get(&id)?
            .nodes
            .iter()
            .filter_map(|node| state.runs.get(node))
            .find_map(|run| hosting_process(run, &lineage))?
            .clone();
        Some((id, anchor))
    }

    /// Whether `process`, under its recorded birth, is an ancestor of this caller.
    #[cfg(target_os = "macos")]
    pub(crate) fn descends_from(&self, process: &Native) -> bool {
        self.process
            .as_ref()
            .is_some_and(|own| native::ancestry(own).processes.contains(process))
    }

    pub(crate) fn peer(stream: &UnixStream, hints: Hints, allow_self_stop: bool) -> Result<Self> {
        Ok(Self {
            process: peer_process(stream)?,
            hints,
            allow_self_stop,
        })
    }

    /// Verifies the caller against an incarnation observed at admission.
    pub(crate) fn matches_process(&self, process: Option<&Native>) -> bool {
        process.is_some_and(|process| self.process.as_ref() == Some(process))
    }

    fn observe_direct(&self, state: &Registry) -> (Vec<Value>, Option<Error>) {
        // A walk stopped by an unreadable ancestor above Hub's processes, such
        // as a Terminal session's root-owned login, still verifies the caller's
        // nearer ancestors; ownership matches only processes it verified.
        let ancestry = self.process.as_ref().map_or_else(
            || native::Ancestry {
                processes: Vec::new(),
                stopped: Some(Error::new(
                    "process_identity",
                    "native caller identity is unavailable",
                )),
            },
            native::ancestry,
        );
        let lineage = &ancestry.processes;
        let mut hosting = Vec::new();
        for (_, execution) in state
            .executions
            .executions
            .live()
            .filter(|(_, e)| !e.phase.terminal())
        {
            let contained = execution.nodes.iter().filter(|node| {
                state
                    .runs
                    .get(*node)
                    .is_some_and(|run| hosting_process(run, lineage).is_some())
            });
            for node in contained {
                hosting.push(json!({"workspace_id":execution.workspace_id,"execution_id":execution.id,"generation_id":node}));
            }
        }
        (hosting, ancestry.stopped)
    }

    fn observe(&self, state: &Registry) -> Observation {
        let (mut hosting, stopped) = self.observe_direct(state);
        // A nested execution is launched by the manager, not by its caller.
        // Its foreground owner's verified hosting chain preserves that boundary.
        for index in 0..hosting.len() {
            if let Some(parents) = hosting[index]["execution_id"]
                .as_str()
                .and_then(|id| state.execution_hosts.get(id))
            {
                for parent in parents {
                    if let Some(execution) = state.executions.executions.get(&parent.execution_id)
                        && !execution.phase.terminal()
                        && !hosting.iter().any(|h| {
                            h["execution_id"] == parent.execution_id
                                && h["generation_id"] == parent.generation_id
                        })
                    {
                        hosting.push(json!({"workspace_id":execution.workspace_id,"execution_id":parent.execution_id,"generation_id":parent.generation_id}));
                    }
                }
            }
        }
        let reason = match stopped {
            _ if !hosting.is_empty() => {
                "native ancestry matches recorded execution ownership".into()
            }
            Some(error) => error.message,
            None => "no recorded execution matches native caller ancestry".into(),
        };
        Observation { hosting, reason }
    }

    /// Called under the registry lock immediately before stop intent publication.
    pub(crate) fn check(
        &self,
        state: &Registry,
        selected: &[String],
        profile: &Path,
    ) -> Result<()> {
        if self.allow_self_stop {
            return Ok(());
        }
        self.check_observed(state, selected, profile, &self.observe(state))
    }

    /// Pure impact decision: shared nodes survive references outside this stop.
    fn check_observed(
        &self,
        state: &Registry,
        selected: &[String],
        profile: &Path,
        observed: &Observation,
    ) -> Result<()> {
        if self.allow_self_stop {
            return Ok(());
        }
        let hosting: Vec<_> = observed
            .hosting
            .iter()
            .filter(|host| {
                host["execution_id"]
                    .as_str()
                    .is_some_and(|id| selected.iter().any(|s| s == id))
                    && host["generation_id"].as_str().is_none_or(|node| {
                        !state
                            .executions
                            .executions
                            .find(crate::workspaces::model::Tag::Target, node)
                            .any(|(_, e)| !e.phase.terminal() && !selected.contains(&e.id))
                    })
            })
            .collect();
        let hinted = observed.hosting.is_empty()
            && selected
                .iter()
                .filter_map(|id| state.executions.executions.get(id))
                .filter(|execution| !execution.phase.terminal())
                .any(|e| {
                    self.hints.execution.as_ref().map_or_else(
                        || self.hints.workspace.as_ref() == Some(&e.workspace_id),
                        |id| id == &e.id,
                    )
                });
        if hosting.is_empty() && !hinted {
            return Ok(());
        }
        let code = if hosting.is_empty() {
            "caller_context_unverified"
        } else {
            "self_stop"
        };
        let affected = hosting
            .iter()
            .take(8)
            .map(|host| {
                format!(
                    "workspace {} execution {}",
                    host["workspace_id"].as_str().unwrap_or("unknown"),
                    host["execution_id"].as_str().unwrap_or("unknown")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        let detail = if hosting.is_empty() {
            "cannot verify a matching caller hosting hint".to_owned()
        } else {
            format!("stop would terminate this session: {affected}")
        };
        let mut error = Error::new(
            code,
            format!(
                "{detail}; project {}; prepare the destination and present its handoff first; use --allow-self-stop only to deliberately end this session",
                crate::workspaces::project::root_of(profile).display()
            ),
        );
        error.context.insert(
            "project".into(),
            json!(crate::workspaces::project::root_of(profile)),
        );
        error.context.insert("hosting".into(), json!(hosting));
        error.context.insert("hints".into(), json!(self.hints));
        error
            .context
            .insert("reason".into(), json!(observed.reason));
        Err(error)
    }
}

struct Observation {
    hosting: Vec<Value>,
    reason: String,
}

#[cfg_attr(
    not(target_os = "macos"),
    expect(
        clippy::unnecessary_wraps,
        reason = "macOS resolves the socket peer's native process"
    )
)]
pub(crate) fn peer_process(stream: &UnixStream) -> Result<Option<Native>> {
    #[cfg(target_os = "macos")]
    {
        use nix::sys::socket::{getsockopt, sockopt::LocalPeerPid};
        let pid = getsockopt(stream, LocalPeerPid)
            .map_err(|_| Error::new("peer_identity", "caller PID is unavailable"))?;
        native::identity(
            u32::try_from(pid).map_err(|_| Error::new("peer_identity", "invalid caller PID"))?,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = stream;
        Ok(None)
    }
}

/// Freeze the verified foreground owner's containment before any child launches.
pub(crate) fn record_hosts(
    engine: &crate::workspaces::engine::Engine,
    state: &mut Registry,
    execution: &str,
) -> Result<()> {
    let owners = crate::workspaces::engine::lock(&engine.execution_owners)?;
    let Some(owner) = owners.get(execution) else {
        return Ok(());
    };
    let caller = Caller::peer(&owner.stream, Hints::default(), false)?;
    let hosts: std::collections::BTreeSet<_> = caller.hosts(state).into_iter().collect();
    if hosts.len() > 128 {
        return Err(Error::new(
            "process_capacity",
            "caller containment exceeds 128 executions",
        ));
    }
    if !hosts.is_empty() {
        state
            .execution_hosts
            .insert(execution.into(), hosts.into_iter().collect());
    }
    Ok(())
}

/// Context for this process, without starting a manager or initializing a
/// profile. A running manager answers from the state it holds; otherwise the
/// committed state is read here.
pub(crate) fn context(root: &Path) -> Result<Value> {
    context_reading(root).map(|reading| reading.context)
}

/// A context observation and what it learned on the way.
pub(crate) struct Reading {
    pub(crate) context: Value,
    /// The committed state read when no manager answered, so callers that
    /// need more of it read it once.
    pub(crate) state: Option<Registry>,
    /// `running` when a manager answered or refused only for draining,
    /// capacity, shutdown or protocol, otherwise `absent`.
    pub(crate) manager: &'static str,
}

/// [`context`], keeping the state it read and the manager's reachability.
pub(crate) fn context_reading(root: &Path) -> Result<Reading> {
    let cwd = std::env::current_dir().and_then(|path| path.canonicalize());
    let cwd_error = cwd.as_ref().err().map(ToString::to_string);
    let cwd = cwd.ok();
    let local = || Caller {
        process: native::identity(std::process::id()).ok().flatten(),
        hints: Hints::inherited(),
        allow_self_stop: false,
    };
    if !root.join("format.json").exists() {
        let state = Registry::default();
        let context = view(root, &state, &local(), cwd.as_deref(), cwd_error.as_deref());
        return Ok(Reading {
            context,
            state: Some(state),
            manager: "absent",
        });
    }
    let mut manager = "absent";
    if crate::workspaces::project::endpoints(root)?
        .join("manager.sock")
        .exists()
    {
        match crate::workspaces::manager::transport::caller_request(
            root,
            Request {
                caller_version: 2,
                hints: Hints::inherited(),
                allow_self_stop: false,
                action: Action::Context {
                    cwd: cwd.clone(),
                    cwd_error: cwd_error.clone(),
                },
            },
        ) {
            Ok(mut observed) => {
                // The project is named as this command selected it.
                observed["project"] = json!(crate::workspaces::project::root_of(root));
                return Ok(Reading {
                    context: observed,
                    state: None,
                    manager: "running",
                });
            }
            // No manager answered, or it was draining or full; committed
            // state gives the same report.
            Err(error) if manager_unanswered(&error.code) => {
                if error.code != "manager_unavailable" {
                    manager = "running";
                }
            }
            Err(error) => return Err(error),
        }
    }
    let state = Store::snapshot(root)?;
    let context = view(root, &state, &local(), cwd.as_deref(), cwd_error.as_deref());
    Ok(Reading {
        context,
        state: Some(state),
        manager,
    })
}

/// A drain stops every execution the manager owns, so it refuses from inside
/// one: the command would end its own session. Run it from outside Hub.
pub(crate) fn refuse_hosted_drain(root: &Path) -> Result<()> {
    let observed = context(root)?;
    let hosting = observed["hosting"].as_array().map_or(0, Vec::len);
    if hosting > 0 {
        let mut error = Error::new(
            "self_stop",
            "hub manager drain would stop the execution hosting this command; no drain was sent. Run it from a terminal outside Hub",
        );
        error
            .context
            .insert("hosting".into(), observed["hosting"].clone());
        return Err(error);
    }
    Ok(())
}

/// Refusals that mean the manager could not answer at all, as opposed to a
/// refused request or a broken reply, which still surface.
fn manager_unanswered(code: &str) -> bool {
    matches!(
        code,
        "manager_unavailable"
            | "manager_draining"
            | "manager_capacity"
            | "manager_stopping"
            | "manager_outdated"
    )
}

/// The context report for `caller` in `state`, with the caller's directory.
fn view(
    root: &Path,
    state: &Registry,
    caller: &Caller,
    cwd: Option<&Path>,
    cwd_error: Option<&str>,
) -> Value {
    let observed = caller.observe(state);
    let depth = state
        .workspaces
        .values()
        .filter(|t| {
            t.removal.is_none()
                && cwd
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&t.checkout.path))
        })
        .map(|t| t.checkout.path.components().count())
        .max();
    let directory_workspaces: Vec<_> = state
        .workspaces
        .values()
        .filter(|t| {
            t.removal.is_none()
                && cwd
                    .as_ref()
                    .is_some_and(|path| path.starts_with(&t.checkout.path))
                && Some(t.checkout.path.components().count()) == depth
        })
        .map(|t| json!({"workspace_id":t.id,"address":state.address(t),"checkout":t.checkout.path}))
        .collect();
    let evidence = if !observed.hosting.is_empty() {
        "verified"
    } else if caller.hints.workspace.is_some() || caller.hints.execution.is_some() {
        "hinted"
    } else {
        "unknown"
    };
    json!({"project":crate::workspaces::project::root_of(root),"cwd":cwd,"cwd_error":cwd_error,"directory_workspaces":directory_workspaces,
    "hosting":observed.hosting,"evidence":evidence,"reason":observed.reason,"hints":caller.hints,
    "subject":"this_process"})
}

/// The verified caller for a request carrying `hints` on `stream`.
pub(crate) fn verified(stream: &UnixStream, hints: Hints, allow_self_stop: bool) -> Result<Caller> {
    if [&hints.workspace, &hints.execution]
        .into_iter()
        .flatten()
        .any(|hint| hint.len() > HINT_BYTES || hint.chars().any(char::is_control))
    {
        return Err(Error::new(
            "caller_frame",
            "caller hints must be bounded single-line identities",
        ));
    }
    Caller::peer(stream, hints, allow_self_stop)
}

/// Serves a caller-context request on the ordinary endpoint. Exact execution
/// stops use the reserved control endpoint instead, so a workspace-wide stop
/// waiting on workspace admission never occupies the only control worker.
pub(crate) fn handle(
    engine: &std::sync::Arc<crate::workspaces::engine::Engine>,
    stream: &UnixStream,
    request: Request,
) -> Result<Value> {
    if request.caller_version != 2 {
        return Err(Error::new(
            "caller_version",
            "unsupported caller-context version",
        ));
    }
    let caller = verified(stream, request.hints, request.allow_self_stop)?;
    match request.action {
        Action::Close {
            workspace,
            delete_checkout,
            discard_changes,
            selection,
            reviewed_stops,
            confirm,
            request_id,
        } => engine.close_workspace(
            &workspace,
            super::Removal {
                reviewed_stops,
                delete_checkout,
                discard_changes,
                selection,
            },
            confirm.as_deref(),
            &request_id,
            &caller,
        ),
        Action::Workspace {
            workspace,
            request_id,
            reviewed_stops,
        } => engine.stop_workspace_executions_guarded(
            &workspace,
            &request_id,
            Some(&caller),
            reviewed_stops.as_deref(),
        ),
        Action::Execution { .. } => Err(Error::new(
            "caller_frame",
            "execution stops use the manager's control endpoint",
        )),
        Action::Context { cwd, cwd_error } => {
            if cwd.as_ref().is_some_and(|path| !path.is_absolute()) {
                return Err(Error::new(
                    "caller_frame",
                    "the caller's directory must be absolute",
                ));
            }
            let cwd_error = cwd_error.map(|error| crate::workspaces::model::one_line(&error, 1024));
            let store = crate::workspaces::engine::lock(&engine.store)?;
            let root = store.root.clone();
            let mut context = view(
                &root,
                &store.state,
                &caller,
                cwd.as_deref(),
                cwd_error.as_deref(),
            );
            // `hub status` reports the selected workspace from this same state,
            // so the client replays nothing; its task is read after the lock.
            let selected =
                crate::workspaces::inspection::status::selected(&root, &store.state, &context);
            drop(store);
            context["workspace"] = selected.map_or(Value::Null, |selected| selected.finish(&root));
            Ok(context)
        }
    }
}

pub(crate) fn acknowledged(state: &Registry, request: &str, caller: Option<&Caller>) -> Result<()> {
    if state.stop_acknowledgements.contains(request) != caller.is_some_and(|c| c.allow_self_stop) {
        return Err(Error::new(
            "request_conflict",
            "stop retry changed its self-stop acknowledgement",
        ));
    }
    Ok(())
}

pub(crate) fn record_ack(state: &mut Registry, request: &str, caller: Option<&Caller>) {
    if caller.is_some_and(|c| c.allow_self_stop) {
        state.stop_acknowledgements.insert(request.into());
    }
}

/// Send to the running manager, which checks the caller; never fall back to
/// an unguarded stop.
pub(crate) fn stop(root: &Path, action: Action, allow_self_stop: bool) -> Result<Value> {
    match crate::workspaces::client::controls::status(root) {
        // With the manager gone, settle its recorded work in-process.
        Err(error) if error.code == "manager_unavailable" && root.join("format.json").exists() => {
            let action = match action {
                Action::Workspace {
                    workspace,
                    request_id,
                    reviewed_stops,
                } if reviewed_stops.is_none() => crate::workspaces::model::Action::StopWorkspace {
                    workspace,
                    request_id,
                },
                Action::Workspace { .. } => {
                    return Err(Error::new(
                        "inventory_changed",
                        "the manager stopped after the removal review; request a fresh review",
                    ));
                }
                Action::Execution { request } => match request.action {
                    crate::workspaces::manager::control::Action::StopExecution {
                        execution,
                        ..
                    } => return stop_execution_in_process(root, execution),
                    _ => {
                        return Err(Error::new(
                            "caller_frame",
                            "caller extension requires an execution stop",
                        ));
                    }
                },
                Action::Close { .. } | Action::Context { .. } => {
                    return Err(Error::new("caller_frame", "context is not a stop"));
                }
            };
            return crate::workspaces::request(root, action, true);
        }
        status => {
            status?;
        }
    }
    crate::workspaces::manager::transport::caller_request(
        root,
        Request {
            caller_version: 2,
            hints: Hints::inherited(),
            allow_self_stop,
            action,
        },
    )
}

pub(crate) fn stop_execution_in_process(root: &Path, execution: String) -> Result<Value> {
    crate::workspaces::request(
        root,
        crate::workspaces::model::Action::StopExecution {
            execution,
            reason: None,
        },
        true,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> Registry {
        let mut state = Registry::default();
        let execution =
            serde_json::from_value(json!({"id":"execution", "operation_id":"operation",
            "workspace_id":"workspace", "manager_id":"manager", "request_digest":"digest", "detached":false,
            "phase":"running", "roots":{}, "nodes":[], "service_references":[],
            "references_released":false, "reason":null, "failure":null}))
            .unwrap();
        state
            .executions
            .executions
            .insert("execution".into(), execution);
        state
    }

    #[test]
    fn inherited_hints_fit_the_manager_byte_bound_and_empty_values_are_absent() {
        let long = bounded(&"é".repeat(100)).unwrap();
        assert!(long.len() <= HINT_BYTES && long.chars().all(|c| c == 'é'));
        assert_eq!(
            bounded(&format!("{}é", "a".repeat(127))).unwrap().len(),
            127
        );
        assert_eq!(bounded("a\tb\n").as_deref(), Some("a b"));
        assert_eq!(bounded(""), None);
        assert_eq!(bounded(" \n"), None);
    }

    #[test]
    fn direct_commands_give_no_workspace_hint_while_services_and_recorded_commands_do() {
        let some = |value: &str| Some(value.to_owned());
        let direct = Hints::from_environment(some("workspace"), None, true);
        assert_eq!((direct.workspace, direct.execution), (None, None));
        let recorded = Hints::from_environment(some("workspace"), some("execution"), true);
        assert_eq!(
            (recorded.workspace, recorded.execution),
            (some("workspace"), some("execution"))
        );
        let service = Hints::from_environment(some("workspace"), None, false);
        assert_eq!(service.workspace, some("workspace"));
    }

    #[test]
    fn caller_hints_never_verify_ownership_and_external_stop_is_preserved() {
        let state = state();
        let mut caller = Caller {
            process: None,
            hints: Hints::default(),
            allow_self_stop: false,
        };
        let selected = ["execution".into()];
        caller
            .check(&state, &selected, Path::new("/acme/profile"))
            .unwrap();
        caller.hints.execution = Some("execution".into());
        assert_eq!(
            caller
                .check(&state, &selected, Path::new("/acme/profile"))
                .unwrap_err()
                .code,
            "caller_context_unverified"
        );
        assert_eq!(caller.observe(&state).hosting, Vec::<Value>::new());
        caller.allow_self_stop = true;
        caller
            .check(&state, &selected, Path::new("/acme/profile"))
            .unwrap();
    }

    #[test]
    fn caller_stop_acknowledgement_is_part_of_retry_identity() {
        let mut state = state();
        let caller = Caller {
            process: None,
            hints: Hints::default(),
            allow_self_stop: true,
        };
        record_ack(&mut state, "request", Some(&caller));
        acknowledged(&state, "request", Some(&caller)).unwrap();
        assert_eq!(
            acknowledged(&state, "request", None).unwrap_err().code,
            "request_conflict"
        );
        assert_eq!(
            acknowledged(&state, "other", Some(&caller))
                .unwrap_err()
                .code,
            "request_conflict"
        );
    }

    #[test]
    fn caller_in_a_shared_service_survives_one_owner_but_requires_ack_for_the_last() {
        let mut state = state();
        let execution = state.executions.executions.get_mut("execution").unwrap();
        execution.service_references.insert("shared-node".into());
        let mut neighbor = execution.clone();
        neighbor.id = "neighbor".into();
        state
            .executions
            .executions
            .insert(neighbor.id.clone(), neighbor);
        let observed = Observation {
            hosting: vec![
                json!({"workspace_id":"workspace","execution_id":"execution","generation_id":"shared-node"}),
                json!({"workspace_id":"workspace","execution_id":"neighbor","generation_id":"shared-node"}),
            ],
            reason: "verified fixture".into(),
        };
        let caller = Caller {
            process: None,
            hints: Hints::default(),
            allow_self_stop: false,
        };
        caller
            .check_observed(
                &state,
                &["execution".into()],
                Path::new("/acme/profile"),
                &observed,
            )
            .unwrap();
        assert_eq!(
            caller
                .check_observed(
                    &state,
                    &["execution".into(), "neighbor".into()],
                    Path::new("/acme/profile"),
                    &observed
                )
                .unwrap_err()
                .code,
            "self_stop"
        );
    }
}
