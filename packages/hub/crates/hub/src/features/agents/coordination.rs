//! One writer for agent records and durable host effects. Host I/O never holds
//! the registry or workspace mutex, so task edits remain responsive, and agent
//! changes never raise the task revision.

use crate::features::agents;
use crate::features::agents::model::{Input, Operation, Phase, State, Status, Verification};
use crate::features::agents::protocol::{Backend, Reply, Request};
use crate::features::agents::{capabilities, operations, read, state};
#[cfg(unix)]
use crate::features::task;
use crate::features::task::model::Document;
use crate::workspaces::engine::{Engine, lock};
use crate::workspaces::model::{Origin, RuntimeState, Workspace};
use crate::workspaces::storage::Store;
use crate::workspaces::{Error, Result};
use serde_json::{Value, json};

mod reconcile;

/// Agent operations one project runs at once.
const ACTIVE: u64 = 8;

fn writable(root: &std::path::Path, workspace: &Workspace, closing: bool) -> Result<()> {
    if closing || workspace.removal.is_some() || workspace.state == RuntimeState::Preparing {
        return Err(Error::new(
            "cleanup_pending",
            "the workspace is preparing, closing or removed; its agents remain inspectable",
        ));
    }
    if closing_directly(root, &workspace.id)? {
        return Err(Error::new("cleanup_pending", "the workspace is closing"));
    }
    Ok(())
}

/// Whether a direct workspace closure is in progress.
#[cfg(unix)]
fn closing_directly(root: &std::path::Path, workspace: &str) -> Result<bool> {
    Ok(crate::workspaces::direct::closing(root, workspace)?.is_some())
}

/// Only Unix hosts run direct closures.
#[cfg(not(unix))]
#[expect(clippy::unnecessary_wraps, reason = "matches the Unix signature")]
fn closing_directly(_root: &std::path::Path, _workspace: &str) -> Result<bool> {
    Ok(false)
}

fn no_cleanup(store: &Store, workspace: &str) -> Result<()> {
    if store
        .state
        .operations
        .live()
        .any(|(_, op)| op.workspace_id == workspace && !op.phase.terminal())
    {
        return Err(Error::new(
            "cleanup_pending",
            "the workspace's registration or cleanup must settle before agent work",
        ));
    }
    Ok(())
}

/// A refusal that names the terminal command still available for this agent.
fn with_fallback(mut error: Error, command: Option<String>) -> Error {
    if let Some(command) = command {
        error
            .context
            .insert("terminal_command".into(), json!(command));
    }
    error
}

// Startup recovery has exclusive ownership of Store before Engine exposes its
// mutex to requests. Live requests use Content::publish instead.
#[cfg(unix)]
fn publish(store: &mut Store, doc: &Document, next: &Document) -> Result<()> {
    if next == doc {
        return Ok(());
    }
    let reference = task::storage::prepare(
        &store.root,
        next,
        store.state.planning.get(&doc.workspace_id),
    )?;
    store.update(|state| {
        state
            .planning
            .insert(doc.workspace_id.clone(), reference.clone());
        Ok(())
    })?;
    let _ = task::storage::reclaim(&store.root, &doc.workspace_id, &reference);
    Ok(())
}

/// Every capability a request needs, checked on the connected host before
/// anything is recorded or sent.
fn preflight(name: &str, input: &Input, caps: &agents::model::Capabilities) -> Result<()> {
    match name {
        "agent_start" => {
            capabilities::available(caps, "start")?;
            if input.prompt.is_some() {
                capabilities::available(caps, "inspect")?;
                capabilities::available(caps, "turn_start")?;
            }
            Ok(())
        }
        // Starting or reaching a turn is chosen after inspection, so a
        // message needs one of them.
        "agent_message" => capabilities::available(caps, "inspect").and_then(|()| {
            capabilities::available(caps, "turn_start")
                .or_else(|_| capabilities::available(caps, "turn_message"))
        }),
        "agent_stop" => capabilities::available(caps, "inspect")
            .and_then(|()| capabilities::available(caps, "archive")),
        _ => Err(Error::new(
            "invocation",
            format!("unknown agent tool {name}"),
        )),
    }
}

/// What a successful operation did.
fn outcome(name: &str, op: &Operation) -> &'static str {
    match (name, op.delivery.as_deref()) {
        ("agent_stop", _) => "stopped",
        (_, Some("steered")) => "steered",
        (_, Some("queued")) => "queued",
        _ => "started",
    }
}

fn terminal_stop(root: &std::path::Path, execution: &crate::execution::graph::Execution) -> Error {
    let id = &execution.id;
    let mut actions = json!({});
    agents::stop_actions(root, id, &mut actions);
    let mut error = Error::new(
        "agent_terminal_stop",
        format!(
            "This agent is a terminal execution. Call process_stop with execution {id}, or run `{}`.",
            actions["stop_command"].as_str().unwrap_or_default()
        ),
    );
    error.context.insert("execution".into(), json!(id));
    error
        .context
        .insert("workspace_id".into(), json!(execution.workspace_id));
    for name in ["stop_command", "stop_tool"] {
        error.context.insert(name.into(), actions[name].take());
    }
    error
}

impl Engine {
    pub(crate) fn agent(&self, name: &str, input: &Input) -> Result<Value> {
        self.agent_owned(name, input, &|| true)
    }

    /// Runs one agent request; `connected` reports whether its caller still
    /// waits, so a disconnect stops unsent phases.
    pub(crate) fn agent_owned(
        &self,
        name: &str,
        input: &Input,
        connected: &dyn Fn() -> bool,
    ) -> Result<Value> {
        if name == "agent_start" {
            super::shield::validate_mode(input.shield_mode.as_deref())?;
        }
        let (content, doc) = self.content_read(&input.workspace)?;
        if agents::api::read_only(name) {
            return read::inspect(&content.root, name, input);
        }
        let workspace = content.workspace;
        // The diagnostic only inspects the terminal. It stays available
        // during closure and recovery, which still block host-thread effects.
        if name == "agent_stop"
            && let Some(id) = input.id.as_deref()
            && !doc.agents.contains_key(id)
        {
            let store = lock(&self.store)?;
            if let Some(execution) = read::live_terminal(&store.state, id)
                .filter(|execution| execution.workspace_id == workspace.id)
            {
                return Err(terminal_stop(&store.root, execution));
            }
        }
        if let Some(error) = self.agent_recoveries.get(&workspace.id) {
            return Err(Error::new(
                "recovery_required",
                format!(
                    "this workspace's unfinished agent work could not be recovered when the manager started ({error}); fix or preserve its task folder, then stop the manager (hub manager stop) so the next start retries, or remove the workspace"
                ),
            ));
        }
        if let Some(operation) = operations::existing(&doc, name, input)? {
            return Ok(
                json!({"outcome":"replayed","operation":operation,"agent":doc.agents.get(&operation.agent_id)}),
            );
        }
        writable(&content.root, &workspace, content.closing)?;
        let address = lock(&self.store)?.state.address(&workspace);
        match name {
            "agent_start" => {
                self.start_agent(&content.root, &workspace, &address, &doc, input, connected)
            }
            "agent_message" => self.message_agent(&workspace, &address, &doc, input, connected),
            "agent_stop" => self.stop_agent(&workspace, &address, &doc, input, connected),
            _ => Err(Error::new(
                "invocation",
                format!("unknown agent tool {name}"),
            )),
        }
    }

    fn start_agent(
        &self,
        root: &std::path::Path,
        workspace: &Workspace,
        address: &str,
        doc: &Document,
        input: &Input,
        connected: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let kind = input
            .kind
            .as_deref()
            .ok_or_else(|| Error::new("invocation", "name the agent kind to start"))?;
        let adapter = agents::adapter(kind)?;
        capabilities::validate(input.model.as_deref(), input.prompt.as_deref())?;
        agents::prepare_publication(root, workspace, kind);
        let prompt = input.prompt.is_some();
        let fallback = |capabilities: &agents::model::Capabilities, reason: &str| {
            read::requires_terminal(
                root,
                workspace,
                address,
                input,
                &read::context(doc)?,
                capabilities,
                reason,
            )
        };
        if !read::can_start(&adapter.capabilities(true), prompt) {
            return fallback(
                &adapter.capabilities(false),
                "Hub cannot start this kind of agent itself; run the terminal command and give it the prompt.",
            );
        }
        let Some(host) = &input.host else {
            return fallback(
                &adapter.capabilities(false),
                "No running host was selected with --host; run the terminal command, or name the host.",
            );
        };
        let command = capabilities::terminal_command(
            kind,
            address,
            root,
            &workspace.checkout.path,
            None,
            None,
        )
        .ok();
        let mut backend = read::connect(kind, host).map_err(|e| with_fallback(e, command))?;
        if !read::can_start(&backend.info().capabilities, prompt) {
            return fallback(
                &backend.info().capabilities,
                "This host connection cannot start an agent; run the terminal command and give it the prompt.",
            );
        }
        self.agent_run(
            workspace,
            "agent_start",
            input,
            kind,
            &mut agents::protocol::Owned {
                backend: backend.as_mut(),
                connected,
            },
        )
    }

    fn message_agent(
        &self,
        workspace: &Workspace,
        address: &str,
        doc: &Document,
        input: &Input,
        connected: &dyn Fn() -> bool,
    ) -> Result<Value> {
        if input.prompt.is_none() {
            return Err(Error::new(
                "invocation",
                "a message needs the explicit prompt",
            ));
        }
        capabilities::validate(None, input.prompt.as_deref())?;
        let agent = operations::ready(doc, input, &workspace.checkout, None)?;
        if input
            .if_operation_sequence
            .is_some_and(|expected| expected != agent.operation_sequence)
        {
            // Admission rechecks; refusing here keeps a stale request off the host.
            return Err(operations::sequence_conflict(agent));
        }
        let root = self.content_snapshot(&workspace.id)?.root;
        let command = capabilities::terminal_command(
            &agent.kind,
            address,
            &root,
            &agent.checkout.path,
            Some(agent),
            None,
        )
        .ok();
        // Starting or reaching a turn is chosen after inspection, so a message
        // needs one of them before anything is recorded.
        let reaches = |caps: &agents::model::Capabilities| {
            capabilities::available(caps, "inspect")
                .and_then(|()| capabilities::available(caps, "turn_start"))
                .or_else(|_| capabilities::available(caps, "turn_message"))
        };
        reaches(&capabilities::capabilities(&agent.kind, true)?)
            .map_err(|e| with_fallback(e, command.clone()))?;
        let host = agent.host.as_ref().ok_or_else(|| {
            with_fallback(
                Error::new(
                    "agent_unavailable",
                    "this agent has no host connection to message",
                ),
                command.clone(),
            )
        })?;
        let mut backend =
            read::connect(&agent.kind, host).map_err(|e| with_fallback(e, command.clone()))?;
        reaches(&backend.info().capabilities).map_err(|e| with_fallback(e, command))?;
        let kind = agent.kind.clone();
        self.agent_run(
            workspace,
            "agent_message",
            input,
            &kind,
            &mut agents::protocol::Owned {
                backend: backend.as_mut(),
                connected,
            },
        )
    }

    fn stop_agent(
        &self,
        workspace: &Workspace,
        address: &str,
        doc: &Document,
        input: &Input,
        connected: &dyn Fn() -> bool,
    ) -> Result<Value> {
        let agent = state::selected(doc, input.id.as_deref())?;
        if agent.state == State::Stopped {
            return Ok(json!({"outcome":"stopped","already_stopped":true,"agent":agent}));
        }
        // Stopping first cancels unsent phases of the agent's active request;
        // a start still reserving its agent refuses with its operation.
        if agent.state == State::Active
            && let Some(op) = state::blocked(doc, &agent.id)
            && op.phase.active()
            && !op.sending
        {
            let id = op.id.clone();
            self.agent_cancel(&workspace.id, &id, None, Origin::current())?;
        }
        let (_, doc) = self.content_read(&workspace.id)?;
        let agent = state::selected(&doc, input.id.as_deref())?;
        state::idle(&doc, &agent.id)?;
        let archives = agent.state == State::Active
            && agent.host.is_some()
            && capabilities::is_available(
                &capabilities::capabilities(&agent.kind, true)?,
                "archive",
            );
        if archives {
            let mut backend = read::connect(&agent.kind, agent.host.as_deref().unwrap_or(""))?;
            if capabilities::is_available(&backend.info().capabilities, "archive") {
                let kind = agent.kind.clone();
                return self.agent_run(
                    workspace,
                    "agent_stop",
                    input,
                    &kind,
                    &mut agents::protocol::Owned {
                        backend: backend.as_mut(),
                        connected,
                    },
                );
            }
        }
        self.stop_record(workspace, address, input)
    }

    /// Marks an agent stopped without host effects; its host thread remains.
    fn stop_record(&self, workspace: &Workspace, address: &str, input: &Input) -> Result<Value> {
        let workspace_lock = self.workspace_lock(&workspace.id)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(&workspace.id)?;
        writable(&content.root, &content.workspace, content.closing)?;
        let doc = content.load()?;
        let mut next = doc.clone();
        let agent = state::selected(&doc, input.id.as_deref())?;
        state::idle(&doc, &agent.id)?;
        let record = next.agents.get_mut(&agent.id).expect("selected agent");
        if record.state != State::Stopped {
            operations::advance(record, input.if_operation_sequence)?;
            record.state = State::Stopped;
        }
        let record = record.clone();
        let cache_error = content.publish(self, &next)?;
        Ok(json!({
            "outcome": "stopped",
            "archived": false,
            "host_thread": "The host thread remains; close it in the host.",
            "agent": record,
            "terminal_command": capabilities::terminal_command(&record.kind, address, &content.root, &record.checkout.path, Some(&record), None).ok(),
            "cache_error": cache_error,
        }))
    }

    /// Fresh bounded probes precede checkout-deletion locks; missing evidence is
    /// reported in the existing explicit confirmation rather than treated live.
    /// An unreadable committed task record also reports uncertain agent usage so
    /// a damaged task never blocks workspace cleanup behind a circular refusal.
    pub(crate) fn agent_usage(&self, workspace: &Workspace) -> Result<(u64, Value)> {
        let (_, doc) = match self.content_read(&workspace.id) {
            Ok(content) => content,
            Err(error) if error.code == "corrupt_state" => {
                return self.unreadable_task_usage(&workspace.id, &error);
            }
            Err(error) => return Err(error),
        };
        let live: Vec<_> = doc
            .agents
            .values()
            .filter(|agent| agent.state != State::Stopped)
            .collect();
        if live.is_empty() {
            return Ok((doc.revision, Value::Null));
        }
        // Probe the hosts without the store, then check their bindings
        // against the registry under one short lock.
        let probed: Vec<_> = live
            .iter()
            .take(2)
            .map(|agent| (*agent, read::probe(agent)))
            .collect();
        let checked: Vec<_> = {
            let store = lock(&self.store)?;
            probed
                .into_iter()
                .map(|(agent, probe)| {
                    let checked = probe.and_then(|(mut proof, capabilities)| {
                        read::check_binding(agent, &mut proof, &store.state)?;
                        Ok((proof, capabilities))
                    });
                    (agent, checked)
                })
                .collect()
        };
        let mut observations = Vec::new();
        let mut active = Vec::new();
        for (agent, refreshed) in checked {
            match refreshed {
                Ok((proof, _)) => {
                    if proof.verification == Verification::Verified && proof.status.active() {
                        active.push(agent.id.clone());
                    }
                    observations.push(json!({"id":agent.id,"observation":proof,"uncertain":proof.verification!=Verification::Verified||proof.status==Status::Unknown}));
                }
                Err(error) => {
                    observations.push(json!({"id":agent.id,"uncertain":true,"reason":error.code}));
                }
            }
        }
        for agent in live.iter().skip(2) {
            observations
                .push(json!({"id":agent.id,"uncertain":true,"reason":"probe budget exhausted"}));
        }
        if !active.is_empty() {
            let mut error = Error::new(
                "agent_active",
                "a freshly verified agent is using this checkout; stop it before another cleanup preview",
            );
            error.context.insert("agent_ids".into(), json!(active));
            return Err(error);
        }
        Ok((
            doc.revision,
            json!({"observations":observations,"probe_limit":2,"uncertain_use_requires_explicit_confirmation":true}),
        ))
    }

    fn unreadable_task_usage(&self, workspace_id: &str, error: &Error) -> Result<(u64, Value)> {
        let revision = lock(&self.store)?
            .state
            .planning
            .get(workspace_id)
            .map_or(0, |reference| reference.revision);
        let mut observation = json!({
            "task_unreadable": true,
            "uncertain": true,
            "reason": error.code,
            "message": error.message,
        });
        if let Some(check) = error.context.get("check") {
            observation["check"] = check.clone();
        }
        if let Some(path) = error.context.get("path") {
            observation["path"] = path.clone();
        }
        Ok((
            revision,
            json!({
                "observations": [observation],
                "probe_limit": 2,
                "uncertain_use_requires_explicit_confirmation": true,
            }),
        ))
    }

    /// Applies `change` to one retained operation and publishes it without
    /// raising the task revision.
    fn agent_change(
        &self,
        workspace: &str,
        operation: &str,
        change: impl FnOnce(&mut Document) -> Result<()>,
    ) -> Result<Operation> {
        let workspace_lock = self.workspace_lock(workspace)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(workspace)?;
        let doc = content.load()?;
        let mut next = doc.clone();
        change(&mut next)?;
        let op = next
            .agent_operations
            .get(operation)
            .cloned()
            .ok_or_else(|| Error::new("operation_missing", "the operation is not retained"))?;
        #[cfg(test)]
        {
            let old = &doc.agent_operations[operation];
            let mut fault = lock(&self.crash)?;
            if old.sending
                && (old.thread_id != op.thread_id || old.turn_id != op.turn_id)
                && matches!(
                    fault.as_deref(),
                    Some("agent_receipt_error_once" | "agent_receipt_error")
                )
            {
                if fault.as_deref() == Some("agent_receipt_error_once") {
                    *fault = None;
                }
                return Err(Error::new(
                    "io_error",
                    "injected receipt publication failure",
                ));
            }
        }
        operations::retain(&mut next);
        if next != doc {
            content.publish(self, &next)?;
        }
        Ok(op)
    }

    /// `operation cancel` for an agent request.
    pub(crate) fn agent_cancel(
        &self,
        workspace: &str,
        operation: &str,
        reason: Option<&str>,
        origin: Origin,
    ) -> Result<Value> {
        let workspace_lock = self.workspace_lock(workspace)?;
        let _workspace = lock(&workspace_lock)?;
        let content = self.content_snapshot(workspace)?;
        let doc = content.load()?;
        let next = operations::cancel(&doc, operation, reason, origin)?;
        if next != doc {
            content.publish(self, &next)?;
        }
        let address = lock(&self.store)?.state.address(&content.workspace);
        let op = next
            .agent_operations
            .get(operation)
            .or_else(|| doc.agent_operations.get(operation));
        Ok(op.map_or(Value::Null, |op| {
            read::operation_view(&address, &content.workspace, &next, op, true)
        }))
    }

    /// Admits one request, runs its host effects without holding writer locks
    /// and settles its exact receipts.
    #[expect(
        clippy::too_many_lines,
        reason = "One owned request admits intent, executes bounded I/O and settles receipts in order"
    )]
    pub(crate) fn agent_run(
        &self,
        workspace: &Workspace,
        name: &str,
        input: &Input,
        kind: &str,
        backend: &mut dyn Backend,
    ) -> Result<Value> {
        preflight(name, input, &backend.info().capabilities)?;
        let admitted = {
            let workspace_lock = self.workspace_lock(&workspace.id)?;
            let _workspace = lock(&workspace_lock)?;
            let content = self.content_snapshot(&workspace.id)?;
            let workspace = &content.workspace;
            writable(&content.root, workspace, content.closing)?;
            let doc = content.load()?;
            if let Some(op) = operations::existing(&doc, name, input)? {
                return Ok(
                    json!({"outcome":"replayed","operation":op,"agent":doc.agents.get(&op.agent_id)}),
                );
            }
            // Settled history is bounded per workspace by retention, so only
            // active work has a project-wide limit.
            let active: u64 = {
                let store = lock(&self.store)?;
                no_cleanup(&store, &workspace.id)?;
                store
                    .state
                    .planning
                    .values()
                    .map(|r| r.summary["agent_pending"].as_u64().unwrap_or(0))
                    .sum()
            };
            if active >= ACTIVE {
                return Err(Error::new(
                    "agent_capacity",
                    "eight agent requests are already active in this project",
                ));
            }
            let summary = read::context(&doc)?;
            let (next, operation) = operations::admit(
                &doc,
                name,
                input,
                &workspace.checkout,
                kind,
                backend.info(),
                &self.manager_id,
                &summary,
            )?;
            content.publish(self, &next)?;
            (operation, summary, content.root)
        };
        #[cfg(unix)]
        let (mut operation, summary, trace_root) = admitted;
        #[cfg(not(unix))]
        let (mut operation, summary, _) = admitted;
        #[cfg(unix)]
        let trace = match crate::features::tracing::host_thread::Capture::begin(
            &trace_root,
            &workspace.id,
            kind,
            input.model.as_deref(),
            &operation,
        ) {
            Ok(trace) => trace,
            Err(error) => {
                eprintln!("hub: host-thread trace unavailable ({})", error.code);
                None
            }
        };
        let payload = {
            let workspace_lock = self.workspace_lock(&workspace.id)?;
            let _workspace = lock(&workspace_lock)?;
            let content = self.content_snapshot(&workspace.id)?;
            #[cfg(test)]
            content.io("outbox_write");
            agents::outbox::write(
                content.reference.as_ref().expect("admitted agent request"),
                &operation.id,
                input.prompt.as_deref(),
                &summary,
            )
        };
        let result = payload.and_then(|()| {
            self.run_effects(workspace, name, input, &mut operation, backend, summary)
        });
        let op = self
            .agent_change(&workspace.id, &operation.id, |doc| {
                let op = doc
                    .agent_operations
                    .get_mut(&operation.id)
                    .expect("admitted operation");
                let definite = result
                    .as_ref()
                    .err()
                    .is_some_and(agents::protocol::is_definite_failure);
                let uncertain_send = op.sending && result.is_err() && !definite;
                // A receipt checkpoint may have failed. Carry the exact returned
                // identities into settlement rather than discarding the reservation.
                if operation.thread_id.is_some() {
                    op.thread_id.clone_from(&operation.thread_id);
                }
                if operation.turn_id.is_some() {
                    op.turn_id.clone_from(&operation.turn_id);
                    op.delivery.clone_from(&operation.delivery);
                }
                op.sending = false;
                op.updated_at = crate::workspaces::model::now();
                match &result {
                    Ok(()) => {
                        // A cancellation request cannot undo an acknowledged host
                        // effect. Settle the known result and retain its receipts.
                        op.phase = Phase::Succeeded;
                        op.error = None;
                    }
                    Err(error) => {
                        op.phase = if uncertain_send {
                            Phase::OutcomeUnknown
                        } else if op.phase == Phase::Cancelled || error.code == "agent_cancelled" {
                            Phase::Cancelled
                        } else if definite {
                            Phase::Failed
                        } else if op.pending_effect.is_some()
                            && (op.cancellation_requested
                                || matches!(
                                    error.code.as_str(),
                                    "agent_outcome_unknown"
                                        | "agent_unavailable"
                                        | "agent_workspace"
                                        | "agent_bound"
                                ))
                        {
                            // Only an effect that was started can have an unknown outcome.
                            Phase::OutcomeUnknown
                        } else {
                            Phase::Failed
                        };
                        op.error = Some(error.code.clone());
                        if error.code == "agent_cancelled" {
                            op.cancellation_requested = true;
                        }
                    }
                }
                let agent = op.agent_id.clone();
                operations::release(doc, &agent);
                Ok(())
            })
            .map_err(|mut error| {
                error
                    .context
                    .insert("operation_id".into(), json!(operation.id));
                error.context.insert(
                    "host_receipts".into(),
                    json!({"thread_id":operation.thread_id,"turn_id":operation.turn_id,"delivery":operation.delivery}),
                );
                error
            })?;
        let (agent, command, retire_error) = {
            let workspace_lock = self.workspace_lock(&workspace.id)?;
            let _workspace = lock(&workspace_lock)?;
            let content = self.content_snapshot(&workspace.id)?;
            let doc = content.load()?;
            #[cfg(test)]
            content.io("outbox_retire");
            let agent = doc.agents.get(&op.agent_id).cloned();
            let address = lock(&self.store)?.state.address(&content.workspace);
            (
                agent.clone(),
                capabilities::terminal_command(
                    kind,
                    &address,
                    &content.root,
                    &content.workspace.checkout.path,
                    agent.as_ref(),
                    None,
                )
                .ok(),
                agents::outbox::retire(
                    content
                        .reference
                        .as_ref()
                        .expect("agent request task folder"),
                    &operation.id,
                )
                .err()
                .map(|e| e.code),
            )
        };
        #[cfg(unix)]
        if let Some(trace) = trace
            && let Err(error) = trace.finish(&op, agent.as_ref())
        {
            eprintln!("hub: host-thread trace incomplete ({})", error.code);
        }
        match result {
            Ok(()) => Ok(json!({
                "outcome": outcome(name, &op),
                "operation": op,
                "agent": agent,
                "terminal_command": command,
                "outbox_retire_error": retire_error,
            })),
            Err(cause) => {
                let code = match op.phase {
                    Phase::OutcomeUnknown => "agent_outcome_unknown",
                    Phase::Cancelled => "agent_cancelled",
                    _ => cause.code.as_str(),
                };
                let mut error = Error::new(code, cause.message.clone());
                error.context = cause.context;
                error.context.remove("host_request_outcome");
                if code != cause.code {
                    error.context.insert("cause".into(), json!(cause.code));
                }
                error.context.insert("operation_id".into(), json!(op.id));
                error.context.insert("operation".into(), json!(op));
                error.context.insert("agent".into(), json!(agent));
                Err(with_fallback(error, command))
            }
        }
    }

    fn send_effect(
        &self,
        workspace: &Workspace,
        operation: &Operation,
        effect: &str,
        backend: &mut dyn Backend,
        request: Request,
    ) -> Result<Reply> {
        self.agent_change(&workspace.id, &operation.id, |doc| {
            let op = doc
                .agent_operations
                .get_mut(&operation.id)
                .expect("admitted operation");
            if op.cancellation_requested {
                return Err(Error::new(
                    "agent_cancelled",
                    "the request was cancelled before its next send",
                ));
            }
            op.sending = true;
            op.pending_effect = Some(effect.into());
            op.phase = Phase::Connecting;
            Ok(())
        })?;
        backend.request(request)
    }

    /// Records a host effect's acknowledgement and clears its pending send.
    fn acknowledged(
        &self,
        workspace: &Workspace,
        operation: &Operation,
        phase: Phase,
        change: impl FnOnce(&mut Document),
    ) -> Result<()> {
        self.agent_change(&workspace.id, &operation.id, |doc| {
            change(doc);
            let op = doc
                .agent_operations
                .get_mut(&operation.id)
                .expect("admitted operation");
            op.sending = false;
            op.pending_effect = None;
            if !op.cancellation_requested {
                op.phase = phase;
            }
            Ok(())
        })
        .map(|_| ())
    }

    /// Sequential host effects with exact checkpoints between start,
    /// verification, the turn and archive.
    #[expect(
        clippy::too_many_lines,
        reason = "Sequential host effects keep their exact checkpoints in order"
    )]
    fn run_effects(
        &self,
        workspace: &Workspace,
        name: &str,
        input: &Input,
        operation: &mut Operation,
        backend: &mut dyn Backend,
        context: String,
    ) -> Result<()> {
        let mut thread = operation.thread_id.clone();
        if name == "agent_start" {
            let Reply::Observation(mut proof) = self.send_effect(
                workspace,
                operation,
                "start",
                backend,
                Request::Start {
                    workspace: workspace.checkout.path.clone(),
                    context,
                    model: input.model.clone(),
                },
            )?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host omitted the started thread's identity",
                ));
            };
            thread = Some(proof.thread_id.clone());
            operation.thread_id.clone_from(&thread);
            // Keep the exact receipt even when the workspace proof fails.
            self.agent_change(&workspace.id, &operation.id, |doc| {
                doc.agent_operations
                    .get_mut(&operation.id)
                    .expect("admitted")
                    .thread_id
                    .clone_from(&thread);
                Ok(())
            })?;
            state::verify(
                &mut proof,
                &workspace.checkout,
                thread.as_deref().expect("host receipt"),
            )?;
            self.acknowledged(workspace, operation, Phase::AgentReady, |doc| {
                let agent = doc
                    .agents
                    .get_mut(&operation.agent_id)
                    .expect("reserved agent");
                agent.thread_id.clone_from(&proof.thread_id);
                agent.host_id.clone_from(&proof.host_id);
                agent.session_id.clone_from(&proof.session_id);
                agent.verification = proof.verification;
                agent.state = State::Active;
                agent.updated_at = crate::workspaces::model::now();
            })?;
        }
        let thread = thread.ok_or_else(|| {
            Error::new(
                "agent_unverified",
                "the host did not provide a thread identity",
            )
        })?;
        if let Some(prompt) = &input.prompt {
            let Reply::Observation(mut proof) = backend.request(Request::Inspect {
                thread_id: thread.clone(),
            })?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host omitted the thread's metadata before the turn",
                ));
            };
            state::verify(&mut proof, &workspace.checkout, &thread)?;
            let active = proof.status.active();
            if !active && proof.status != Status::Idle {
                return Err(Error::new(
                    "agent_busy",
                    "the host's state establishes neither an idle agent nor an active turn",
                ));
            }
            capabilities::available(
                &backend.info().capabilities,
                if active { "turn_message" } else { "turn_start" },
            )?;
            if active && proof.turn_id.is_none() {
                return Err(Error::new(
                    "agent_busy",
                    "the active turn has no exact identity to reach; continue in the host's UI",
                ));
            }
            let Reply::Turn {
                thread_id,
                turn_id,
                delivery,
            } = self.send_effect(
                workspace,
                operation,
                "turn",
                backend,
                Request::Send {
                    thread_id: thread.clone(),
                    prompt: prompt.clone(),
                    model: if name == "agent_start" {
                        None
                    } else {
                        input.model.clone()
                    },
                    turn_id: if active { proof.turn_id } else { None },
                },
            )?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host omitted the turn's receipt",
                ));
            };
            if thread_id != thread {
                return Err(Error::new(
                    "agent_unavailable",
                    "the turn receipt belongs to another thread",
                ));
            }
            operation.turn_id = Some(turn_id.clone());
            operation.delivery = Some(delivery.clone());
            self.acknowledged(workspace, operation, Phase::TurnAccepted, |doc| {
                let op = doc
                    .agent_operations
                    .get_mut(&operation.id)
                    .expect("admitted");
                op.turn_id = Some(turn_id);
                op.delivery = Some(delivery);
            })?;
        }
        if name == "agent_stop" {
            let Reply::Observation(mut proof) = backend.request(Request::Inspect {
                thread_id: thread.clone(),
            })?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host omitted the thread's metadata before archive",
                ));
            };
            state::verify(&mut proof, &workspace.checkout, &thread)?;
            let affected = backend.archive_preview(&thread)?;
            if affected.as_slice() != [thread.as_str()] {
                return Err(Error::new(
                    "agent_refused",
                    "archiving affects other threads or an unknown set; archive them in the host's UI",
                ));
            }
            let Reply::Archived = self.send_effect(
                workspace,
                operation,
                "archive",
                backend,
                Request::Archive {
                    thread_id: thread.clone(),
                },
            )?
            else {
                return Err(Error::new(
                    "agent_unavailable",
                    "the host did not acknowledge the archive",
                ));
            };
            self.acknowledged(workspace, operation, Phase::AgentReady, |doc| {
                let agent = doc
                    .agents
                    .get_mut(&operation.agent_id)
                    .expect("stopped agent");
                agent.state = State::Stopped;
                agent.updated_at = crate::workspaces::model::now();
            })?;
        }
        Ok(())
    }
}

/// Settles each workspace's agent work that the previous manager left
/// unfinished. Recovery records uncertainty; it never reconnects or resends a
/// prompt.
///
/// Only workspaces whose summary retains agent operations are visited:
/// outboxes belong to a retained operation, so startup reads no task folder of
/// a workspace that never started an agent. A workspace whose recovery fails
/// keeps its state unchanged and is returned with its error, so one
/// workspace's unreadable state never stops the project from opening; the next
/// manager start retries it.
#[cfg(unix)]
pub(crate) fn recover(store: &mut Store) -> std::collections::BTreeMap<String, Error> {
    let workspaces: Vec<_> = store
        .state
        .planning
        .iter()
        .filter(|(_, r)| r.summary["agent_operations"].as_u64().unwrap_or(0) > 0)
        .filter_map(|(id, _)| store.state.workspaces.get(id).cloned())
        .collect();
    let mut failed = std::collections::BTreeMap::new();
    for workspace in workspaces {
        if let Err(error) = recover_workspace(store, &workspace) {
            failed.insert(workspace.id, error);
        }
    }
    failed
}

#[cfg(unix)]
fn recover_workspace(store: &mut Store, workspace: &Workspace) -> Result<()> {
    if let Some(reference) = store.state.planning.get(&workspace.id) {
        agents::outbox::recover(reference)?;
    }
    if store
        .state
        .planning
        .get(&workspace.id)
        .is_none_or(|r| r.summary["agent_pending"].as_u64().unwrap_or(0) == 0)
    {
        return Ok(());
    }
    let doc = task::storage::load(&store.root, &store.state, workspace)?;
    let mut next = doc.clone();
    for op in next
        .agent_operations
        .values_mut()
        .filter(|op| op.phase.active() || op.sending)
    {
        op.phase = if op.pending_effect.is_some() {
            Phase::OutcomeUnknown
        } else {
            Phase::Cancelled
        };
        op.sending = false;
        op.error = Some("owner_lost".into());
        op.updated_at = crate::workspaces::model::now();
    }
    // Reserved empty identities remain only with unknown effects.
    let agents: Vec<_> = next.agents.keys().cloned().collect();
    for agent in agents {
        operations::release(&mut next, &agent);
    }
    publish(store, &doc, &next)
}

#[cfg(test)]
#[cfg(unix)]
mod tests;
