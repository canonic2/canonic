//! Explicit ad hoc commands/PTYs borrow live execution references or run portless.

use super::{
    Arc, BTreeMap, Engine, Error, Plan, Result, RuntimeState, Value, configuration, graph, id,
    json, lock, process, storage, valid_id,
};
use crate::execution::coordination::command_recipe;
use crate::features::agents::shield;
use crate::workspaces::model::AdHoc;
use crate::workspaces::removal::retention;

/// The timeouts earlier builds recorded for a command whose caller set none:
/// 24 hours, or ten minutes through MCP. The recorded request digest covers the
/// timeout, so a caller that lost its reply and retries after an upgrade is
/// recognized only by these. Without them the retry conflicts, and repeating
/// it under a new request ID runs the command twice.
const FORMER_DEFAULT_TIMEOUTS_MS: [u64; 2] = [86_400_000, 600_000];

impl Engine {
    #[expect(
        clippy::too_many_lines,
        reason = "Ad hoc admission freezes the node, execution and operation in one ownership transaction"
    )]
    pub(crate) fn start_ad_hoc(self: &Arc<Self>, input: &AdHoc) -> Result<Value> {
        shield::refuse_launch_environment(&input.environment)?;
        let timeout_ms = command_timeout(input)?;
        let exact = crate::workspaces::model::exact_workspace_id(&input.workspace).is_some();
        let workspace = self.runtime_workspace(&input.workspace)?;
        #[cfg(test)]
        self.pause_runtime_admission()?;
        let admission = self.workspace_lock(&workspace.id)?;
        let _admission = lock(&admission)?;
        let workspace = self.runtime_workspace_by_id(&workspace.id)?;
        let digest = command_request_digest(&workspace, input, timeout_ms)?;
        self.runtime_checkout(&workspace).map_err(|error| {
            if exact {
                crate::execution::coordination::unavailable_checkout(error)
            } else {
                error
            }
        })?;
        let mut recipe = command_recipe(&workspace, input.config.as_deref())?;
        if input.compose.is_some() && recipe.sandbox.is_some() {
            return Err(Error::new(
                "compose_operation",
                "container operations cannot use a host write guard",
            ));
        }
        let mut known = vec![digest.clone()];
        if input.timeout_ms.is_none() && input.terminal.is_none() {
            for default in FORMER_DEFAULT_TIMEOUTS_MS {
                known.push(command_request_digest(&workspace, input, default)?);
            }
        }
        if let Some(retry) = self.retried_run(&input.request_id, &known)? {
            return Ok(retry);
        }
        let generation = id()?;
        let operation_id = id()?;
        let admission = graph::CommandAdmission {
            id: &input.request_id,
            operation_id: &operation_id,
            workspace: &workspace.id,
            manager: &self.manager_id,
            request_digest: &digest,
            generation: &generation,
            kind: &input.kind,
            timeout_ms,
            binding: input.execution.as_deref(),
            agent_kind: input.agent_kind.as_deref(),
        };
        let Some(mut resources) = self.command_resources(input, &workspace, &admission)? else {
            return self.execution_view(&input.request_id);
        };
        let recreates = input
            .compose
            .as_ref()
            .is_some_and(crate::execution::compose::MemberRequest::recreates);
        let docker_only;
        let input = if let Some(maintenance) = resources.maintenance.as_mut().filter(|_| recreates)
        {
            maintenance.recreation =
                Some(self.member_recreation(input, &workspace, maintenance)?);
            docker_only = super::recreate::docker_only(&mut recipe, input);
            &docker_only
        } else {
            input
        };
        if !lock(&self.execution_owners)?.contains_key(&input.request_id) {
            return Err(Error::new(
                "execution_owner_missing",
                "foreground ownership must be established before admission",
            ));
        }
        let PreparedCommand {
            plan,
            directory,
            paths,
            terminal,
            mut secret_inputs,
        } = prepare_command(
            &workspace,
            &recipe,
            input,
            &generation,
            resources,
            timeout_ms,
            &|| {
                self.stopping.load(std::sync::atomic::Ordering::SeqCst)
                    || !lock(&self.execution_owners)
                        .is_ok_and(|owners| owners.contains_key(&input.request_id))
            },
        )?;
        // A single ready shell may claim its launch with admission. The claim,
        // its commit and the launch share one succession pass, entered before
        // the store, so a handover never adopts a claimed launch that did not
        // happen; without a pass the shell waits for the ordinary scheduler.
        let fast_shell = input.kind == "shell"
            && input.execution.is_none()
            && terminal.as_ref().is_some_and(|(plan, _)| !plan.size.pipe);
        let shell_pass = if fast_shell {
            self.succession.enter()
        } else {
            None
        };
        let mut store = lock(&self.store)?;
        // An exact stop that finds no record under this same store lock can
        // verify non-admission after the batch client closes its pending socket.
        let owner_open = if exact {
            self.batch_owner_open(&input.request_id)?
        } else {
            lock(&self.execution_owners)?.contains_key(&input.request_id)
        };
        if self.stopping.load(std::sync::atomic::Ordering::SeqCst) || !owner_open {
            return Err(Error::new(
                "execution_owner_lost",
                "foreground owner disconnected or manager is draining",
            ));
        }
        let environment_digest = process::digest(&input.environment)?;
        let mut reserved = false;
        let root = store.root.clone();
        // Admission changes the committed registry in place: only the new
        // records and the ones they update are copied, compared and encoded.
        let admitted = store.update_pending(|state| {
            // Capacity can fill between the read-locked preflight and this
            // write. This is the same `capacity` call the preflight path's
            // test covers; the race isn't deterministically testable.
            state
                .executions
                .admit_command_into(&admission)
                .map_err(|error| super::conflicts::capacity(error, state, &root))?;
            super::register_node(
                state,
                super::NodeRegistration {
                    workspace: &workspace,
                    manager: &self.manager_id,
                    directory: &directory,
                    environment_digest: &environment_digest,
                    environment_keys: &input.environment.keys().cloned().collect::<Vec<_>>(),
                    inputs_digest: &digest,
                    owns_ports: false,
                },
                plan,
            )?;
            crate::workspaces::closure::caller::record_hosts(self, state, &input.request_id)?;
            let registered = state.workspaces.get_mut(&workspace.id).expect("workspace");
            registered.paths = paths;
            state.operations.insert(
                operation_id.clone(),
                super::accepted_invocation(
                    &operation_id,
                    &workspace.id,
                    &input.request_id,
                    &self.manager_id,
                ),
            );
            state.requests.extend([
                (input.request_id.clone(), operation_id.clone()),
                (operation_id.clone(), operation_id.clone()),
            ]);
            // The idle scheduler is reserved with the claim; the launch follows
            // the durable commit.
            let first = if shell_pass.is_some()
                && let Some(mut pass) = super::schedule::initial_shell(
                    state,
                    &workspace.id,
                    &input.request_id,
                    &generation,
                )?
                && self.reserve_execution_worker(&workspace.id)?
            {
                reserved = true;
                pass.apply(state);
                Some(Arc::clone(&state.node_plans[&generation]))
            } else {
                None
            };
            Ok((first, retention::retire(state, &root, &workspace.id)))
        });
        let release = |error: &Error| {
            if reserved {
                let _ = self.release_execution_worker(&workspace.id);
            }
            error.clone()
        };
        let ((first, retired), pending) = admitted.map_err(|error| release(&error))?;
        drop(store);
        // The launch, its worker and retired folders follow durable
        // admission; commits made meanwhile share its flush.
        pending.wait().map_err(|error| release(&error))?;
        secret_inputs.keep();
        retention::delete_folders(&retired);
        if let Some(first) = first {
            let launched = self.launch_nodes(vec![first]);
            self.check_initial_launch(&workspace.id, launched)?;
            drop(shell_pass);
            // The reserved scheduler continues from the launched node.
            self.spawn_execution_worker(&workspace.id);
        } else {
            drop(shell_pass);
            self.start_execution_worker(&workspace.id)?;
        }
        if let Some((terminal, token)) = terminal {
            return Ok(json!({"terminal_socket":terminal.socket,"terminal_token":token}));
        }
        self.execution_view(&input.request_id)
    }
    fn command_resources(
        &self,
        input: &AdHoc,
        workspace: &crate::workspaces::model::Workspace,
        admission: &graph::CommandAdmission<'_>,
    ) -> Result<Option<CommandResources>> {
        let store = lock(&self.store)?;
        if store
            .state
            .executions
            .executions
            .contains_key(&input.request_id)
        {
            store.state.executions.check_command(admission)?;
            drop(store);
            return Ok(None);
        }
        if store.state.request_known(&input.request_id) {
            return Err(Error::new(
                "request_conflict",
                "request ID names another operation",
            ));
        }
        if workspace.state != RuntimeState::Stopped
            || workspace.data_receipt.is_none()
            || crate::workspaces::removal::pending_cleanup(&store.state, &workspace.id, None)
        {
            return Err(Error::new(
                "workspace_unavailable",
                "finish registration or cleanup before executing commands",
            ));
        }
        let Some(services) = store
            .state
            .executions
            .check_command(admission)
            .map_err(|error| super::conflicts::capacity(error, &store.state, &store.root))?
        else {
            return Ok(None);
        };
        let mut ports = BTreeMap::new();
        for generation in &services {
            let run = &store.state.runs[generation];
            if run.manager_id != self.manager_id
                || run.stop_requested
                || !(run.state == RuntimeState::Running
                    || (input.compose.is_some()
                        && matches!(run.state, RuntimeState::Starting | RuntimeState::Degraded)))
            {
                return Err(Error::new(
                    "execution_not_ready",
                    "borrowed service is not ready under this manager",
                ));
            }
            ports.extend(run.ports.clone());
        }
        let maintenance = if let Some(compose) = &input.compose {
            let generation = services
                .iter()
                .find(|generation| {
                    store.state.executions.instances[*generation].target == compose.target
                })
                .ok_or_else(|| {
                    Error::new(
                        "compose_target",
                        "execution does not own the selected target",
                    )
                })?;
            let plan = &store.state.node_plans[generation];
            if plan
                .services
                .get(&compose.target)
                .is_none_or(|service| service.compose.is_none())
            {
                return Err(Error::new(
                    "compose_target",
                    "selected target is not Compose",
                ));
            }
            Some(crate::execution::compose::Maintenance {
                generation: generation.clone(),
                target: compose.target.clone(),
                service: compose.service.clone(),
                steps: compose
                    .steps
                    .iter()
                    .map(|step| match step {
                        crate::execution::compose::MemberStep::Exec(argv) => {
                            crate::execution::compose::MemberStep::ExecAuto(argv.clone())
                        }
                        step => step.clone(),
                    })
                    .collect(),
                recreation: None,
            })
        } else {
            None
        };
        Ok(Some(CommandResources {
            maintenance,
            root: store.root.clone(),
            root_id: store.root_id.clone(),
            borrowed: ports,
        }))
    }
}

struct CommandResources {
    maintenance: Option<crate::execution::compose::Maintenance>,
    root: std::path::PathBuf,
    root_id: String,
    borrowed: BTreeMap<String, process::model::PortLease>,
}
struct PreparedCommand {
    secret_inputs: crate::execution::secrets::Pending,
    plan: Plan,
    directory: std::path::PathBuf,
    paths: BTreeMap<String, crate::workspaces::model::Binding>,
    terminal: Option<(process::model::TerminalPlan, String)>,
}
fn prepare_command(
    workspace: &crate::workspaces::model::Workspace,
    recipe: &configuration::model::Recipe,
    input: &AdHoc,
    generation: &str,
    resources: CommandResources,
    timeout_ms: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<PreparedCommand> {
    let CommandResources {
        maintenance,
        root,
        root_id,
        borrowed,
    } = resources;
    let directory = root.join("workspaces").join(&workspace.data_id);
    if !storage::matches_identity(&directory, workspace.data_receipt.as_ref())? {
        return Err(Error::new(
            "path_replaced",
            "private workspace data was replaced",
        ));
    }
    let paths = process::plan::owned_paths(&directory)?;
    if !workspace.paths.is_empty()
        && !crate::workspaces::model::Binding::same_map(&workspace.paths, &paths)
    {
        return Err(Error::new("path_replaced", "managed paths were replaced"));
    }
    let cwd = command_folder(&workspace.checkout.path, input.cwd.as_deref())?;
    let terminal = prepare_terminal(input.terminal, &root, generation)?;
    let environment = &input.environment;
    let borrowed_plan = Plan {
        version: 2,
        root_id: root_id.clone(),
        workspace_id: workspace.id.clone(),
        generation_id: generation.to_owned(),
        checkout: workspace.checkout.clone(),
        services: BTreeMap::new(),
        secrets: None,
        ports: borrowed,
        inputs: None,
    };
    let agent_kind = input.agent_kind.as_deref();
    let mut plan = process::plan::command_plan(
        process::plan::Context {
            root_id,
            project_id: workspace.project_id.clone(),
            workspace_id: workspace.id.clone(),
            generation_id: generation.to_owned(),
            checkout: workspace.checkout.clone(),
            git_entries: crate::execution::coordination::sandbox_git_entries(
                workspace.gate_receipt.as_ref(),
                recipe.sandbox.is_some(),
            )?,
            data: directory.clone(),
        },
        recipe,
        environment,
        input.execution.as_ref().map(|_| &borrowed_plan),
        process::plan::CommandSpec {
            // Some agents (such as Codex) treat TMPDIR as a writable root and reject symlinks there.
            use_storage_temp: agent_uses_storage_temp(agent_kind),
            // Test runners and native relays start descendants in their own
            // process groups or sessions; the program's exit still ends the
            // exec. A PTY keeps its terminal job control; Compose maintenance
            // stays contained.
            follow_process_groups: maintenance.is_none()
                && input.terminal.is_none_or(|terminal| terminal.pipe),
            command: if maintenance.is_some() {
                vec!["docker".into()]
            } else {
                input.argv.clone()
            },
            cwd,
            env: BTreeMap::new(),
            inherit_env: Vec::new(),
            expand_arguments: false,
            timeout_ms,
            terminal: terminal.as_ref().map(|(plan, _)| plan.clone()),
            sandbox: recipe.sandbox.clone(),
        },
    )?;
    command_environment(&mut plan, input)?;
    review_codex_hooks(
        &mut plan,
        &root,
        input,
        environment,
        maintenance.is_some(),
        cancelled,
    )?;
    let secret_inputs = stage_shell_secrets(
        &mut plan,
        recipe,
        input,
        (
            crate::workspaces::project::root_of(&root),
            &workspace.project_id,
        ),
        maintenance.is_some(),
    )?;
    if let Some(maintenance) = maintenance {
        plan.services
            .get_mut("command")
            .expect("command")
            .maintenance = Some(maintenance);
    }

    Ok(PreparedCommand {
        secret_inputs,
        plan,
        directory,
        paths,
        terminal,
    })
}

/// Checks a caller's checkout-relative folder and names it in every refusal.
/// The plan then binds the folder's identity, which launch verifies again.
fn command_folder(checkout: &std::path::Path, cwd: Option<&str>) -> Result<String> {
    use std::path::{Component, Path};
    let Some(cwd) = cwd else {
        return Ok(".".into());
    };
    let refuse = |reason: &str| Err(Error::new("runtime_cwd", format!("cwd {cwd:?} {reason}")));
    if cwd.is_empty()
        || Path::new(cwd)
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return refuse("must be a path relative to the checkout, without ..");
    }
    match checkout.join(cwd).canonicalize() {
        Ok(folder) if !folder.starts_with(checkout) => {
            refuse("leads outside the checkout through a link")
        }
        Ok(folder) if !folder.is_dir() => refuse("is not a folder"),
        Ok(_) => Ok(cwd.to_owned()),
        Err(error) => refuse(&format!("cannot be opened in the checkout: {error}")),
    }
}

fn agent_uses_storage_temp(agent_kind: Option<&str>) -> bool {
    agent_kind
        .and_then(|kind| crate::features::agents::adapter(kind).ok())
        .is_some_and(crate::features::agents::AgentAdapter::use_storage_temp)
}

fn prepare_terminal(
    size: Option<process::model::Terminal>,
    root: &std::path::Path,
    generation: &str,
) -> Result<Option<(process::model::TerminalPlan, String)>> {
    let Some(size) = size else {
        return Ok(None);
    };
    let token = id()?;
    let plan = process::model::TerminalPlan {
        size,
        socket: super::super::driver::commands::terminal_socket(root, generation)?,
        token_digest: process::digest(&token)?,
    };
    Ok(Some((plan, token)))
}

fn review_codex_hooks(
    plan: &mut Plan,
    root: &std::path::Path,
    input: &AdHoc,
    environment: &BTreeMap<String, String>,
    maintenance: bool,
    cancelled: &dyn Fn() -> bool,
) -> Result<()> {
    if !input.codex_hook_review {
        return Ok(());
    }
    if cancelled() {
        return Err(Error::new(
            "request_cancelled",
            "terminal request was cancelled",
        ));
    }
    let supported = !maintenance && input.secret_profile.is_none();
    let Some(terminal) = input.terminal.filter(|_| supported) else {
        return Err(Error::new(
            "invocation",
            "Codex hook review requires a workspace terminal",
        ));
    };
    #[cfg(target_os = "macos")]
    {
        crate::features::agents::codex::hook_review::prepare(
            root,
            &mut plan
                .services
                .get_mut("command")
                .expect("ad hoc node")
                .command,
            environment,
            terminal.pipe,
            cancelled,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (plan, root, environment, terminal);
        Err(Error::new(
            "agent_capability",
            "Codex terminal review requires macOS",
        ))
    }
}

fn stage_shell_secrets(
    plan: &mut Plan,
    recipe: &configuration::model::Recipe,
    input: &AdHoc,
    project: crate::execution::secrets::ProjectScope<'_>,
    maintenance: bool,
) -> Result<crate::execution::secrets::Pending> {
    let mut secret_inputs = crate::execution::secrets::Pending::default();
    if let Some(profile) = &input.secret_profile {
        if input.kind != "shell" || maintenance {
            return Err(Error::new(
                "secret_profile",
                "secret profiles require a shell",
            ));
        }
        let env = recipe.secret_shells.get(profile).ok_or_else(|| {
            Error::new("secret_profile", "unknown development secret shell profile")
        })?;
        let declaration = configuration::secrets::Target {
            env: env.clone(),
            ..Default::default()
        };
        let checkout = &plan.checkout.path;
        let target = format!("shell:{profile}");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let service = &plan.services["command"];
        crate::execution::secrets::check_destinations(service, &target, &declaration)?;
        let prepared = crate::execution::secrets::Resolver::new(
            project,
            checkout,
            configuration::secrets::DEVELOPMENT,
            None,
            &recipe.secret_grants,
        )
        .resolve(
            &target,
            &declaration,
            &|| crate::execution::secrets::check_deadline(deadline),
            deadline,
        )?;
        crate::execution::secrets::check_environment_size(
            &plan.services["command"],
            &prepared.values,
        )?;
        plan.secrets = Some(secret_inputs.stage(project.0, &plan.checkout.path, prepared)?);
    }
    Ok(secret_inputs)
}

fn command_environment(plan: &mut Plan, input: &AdHoc) -> Result<()> {
    // An agent's temporary folder is gone once it ends; this one is not.
    let artifacts = input
        .agent_kind
        .is_some()
        .then(|| crate::workspaces::project::prepare_artifacts(&plan.checkout.path))
        .transpose()?;
    let environment = &mut plan
        .services
        .get_mut("command")
        .expect("ad hoc node")
        .command
        .environment;
    shield::strip_launch_environment(environment);
    environment.insert("HUB_EXECUTION_ID".into(), input.request_id.clone());
    if let Some(artifacts) = artifacts {
        environment.insert(
            "HUB_ARTIFACTS_DIR".into(),
            artifacts.to_string_lossy().into(),
        );
    }
    if environment
        .iter()
        .map(|(key, value)| key.len() + value.len() + 2)
        .sum::<usize>()
        > 128 * 1024
    {
        return Err(Error::new(
            "runtime_environment",
            "expanded environment exceeds 128 KiB",
        ));
    }
    Ok(())
}

fn command_timeout(input: &AdHoc) -> Result<u64> {
    if !valid_id(&input.request_id)
        || !matches!(input.kind.as_str(), "exec" | "shell" | "compose")
        || (input.kind == "shell" && input.terminal.is_none())
        || input.agent_kind.as_deref().is_some_and(|kind| {
            input.terminal.is_none() || input.compose.is_some() || !agent_kind_format(kind)
        })
    {
        return Err(Error::new("invocation", "invalid ad hoc execution request"));
    }
    if let Some(compose) = &input.compose {
        if input.kind != "compose" || input.execution.is_none() || input.terminal.is_some() {
            return Err(Error::new(
                "invocation",
                "container operations require a bound execution",
            ));
        }
        if input.cwd.is_some() {
            return Err(Error::new(
                "invocation",
                "cwd selects a folder in the checkout; container operations use the container's own",
            ));
        }
        compose.validate()?;
    } else if input.kind == "compose" {
        return Err(Error::new("invocation", "container operation missing"));
    }
    crate::execution::coordination::recorded_command_timeout(input.timeout_ms)
}

/// An agent kind's shape. The client resolved the kind itself; a manager from
/// another build may not know a newer kind, so it checks only the format.
fn agent_kind_format(kind: &str) -> bool {
    (1..=64).contains(&kind.len())
        && kind
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// Requests without a `cwd` keep the digest earlier releases computed.
fn command_request_digest(
    workspace: &crate::workspaces::model::Workspace,
    input: &AdHoc,
    timeout_ms: u64,
) -> Result<String> {
    let digest = base_request_digest(workspace, input, timeout_ms)?;
    match &input.cwd {
        None => Ok(digest),
        Some(cwd) => process::digest(&(digest, "cwd", cwd)),
    }
}

fn base_request_digest(
    workspace: &crate::workspaces::model::Workspace,
    input: &AdHoc,
    timeout_ms: u64,
) -> Result<String> {
    let request = (
        &workspace.id,
        &input.kind,
        &input.argv,
        timeout_ms,
        &input.execution,
        &input.environment,
        &input.terminal,
    );
    if let Some(compose) = &input.compose {
        return process::digest(&(request, compose, &input.config));
    }
    // Requests without an agent kind keep the digest earlier releases computed.
    if let Some(kind) = &input.agent_kind {
        return process::digest(&(
            request,
            &input.config,
            input.codex_hook_review,
            "agent_terminal",
            kind,
        ));
    }
    if input.codex_hook_review {
        return process::digest(&(request, &input.config, "codex_hook_review"));
    }
    if let Some(profile) = &input.secret_profile {
        return process::digest(&(request, &input.config, profile));
    }
    match &input.config {
        None => process::digest(&request),
        Some(file) => process::digest(&(request, file)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kind that fails the format refuses the whole terminal start, so every
    /// kind the client can send must fit it.
    #[test]
    fn every_agent_kind_hub_can_start_fits_the_recorded_format() {
        for kind in crate::integrations::hosts::ids() {
            assert!(agent_kind_format(kind), "{kind}");
        }
    }

    #[test]
    fn agent_kinds_need_a_plain_terminal_and_an_id_shape_not_a_known_kind() {
        let terminal = AdHoc {
            agent_kind: Some("a-kind-from-a-newer-hub".into()),
            terminal: Some(process::model::Terminal {
                rows: 24,
                cols: 80,
                pipe: false,
            }),
            ..exec()
        };
        assert!(command_timeout(&terminal).is_ok());
        for refused in [
            AdHoc {
                terminal: None,
                ..terminal.clone()
            },
            AdHoc {
                agent_kind: Some(String::new()),
                ..terminal.clone()
            },
            AdHoc {
                agent_kind: Some("Claude Code".into()),
                ..terminal.clone()
            },
            AdHoc {
                agent_kind: Some("x".repeat(65)),
                ..terminal.clone()
            },
        ] {
            assert_eq!(
                command_timeout(&refused).unwrap_err().code,
                "invocation",
                "{refused:?}"
            );
        }
    }

    #[test]
    fn recorded_commands_have_no_deadline_unless_the_caller_sets_one() {
        let timeout = |timeout_ms| {
            command_timeout(&AdHoc {
                timeout_ms,
                ..exec()
            })
        };
        assert_eq!(
            timeout(None).unwrap(),
            crate::execution::coordination::NO_DEADLINE_MS
        );
        let week = 7 * 86_400_000;
        assert_eq!(timeout(Some(week)).unwrap(), week);
        assert_eq!(timeout(Some(0)).unwrap_err().code, "command_timeout");
    }

    #[test]
    fn container_operations_refuse_a_checkout_folder() {
        let container = |cwd: Option<&str>| {
            command_timeout(&AdHoc {
                kind: "compose".into(),
                execution: Some(id().unwrap()),
                compose: Some(crate::execution::compose::MemberRequest {
                    target: "stack".into(),
                    service: Some("api".into()),
                    steps: vec![crate::execution::compose::MemberStep::Exec(vec![
                        "true".into(),
                    ])],
                }),
                cwd: cwd.map(str::to_owned),
                ..exec()
            })
        };
        container(None).unwrap();
        let error = container(Some("sub")).unwrap_err();
        assert_eq!(error.code, "invocation");
        assert!(error.message.starts_with("cwd "), "{error:?}");
    }

    #[test]
    fn an_exec_folder_stays_inside_the_checkout_and_refusals_name_it() {
        let base = tempfile::tempdir().unwrap();
        let base = base.path().canonicalize().unwrap();
        let checkout = base.join("checkout");
        std::fs::create_dir_all(checkout.join("sub/deep")).unwrap();
        std::fs::create_dir(base.join("outside")).unwrap();
        std::fs::write(checkout.join("file"), "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(base.join("outside"), checkout.join("link")).unwrap();

        assert_eq!(command_folder(&checkout, None).unwrap(), ".");
        for inside in [".", "sub", "./sub/deep"] {
            assert_eq!(command_folder(&checkout, Some(inside)).unwrap(), inside);
        }
        let absolute = checkout.join("sub").display().to_string();
        for refused in ["", "..", "sub/../..", &absolute, "missing", "file"] {
            let error = command_folder(&checkout, Some(refused)).unwrap_err();
            assert_eq!(error.code, "runtime_cwd", "{refused}");
            assert!(error.message.contains(&format!("{refused:?}")), "{error:?}");
        }
        #[cfg(unix)]
        assert_eq!(
            command_folder(&checkout, Some("link")).unwrap_err().code,
            "runtime_cwd"
        );
    }

    /// A recorded exec without a terminal or a deadline.
    fn exec() -> AdHoc {
        AdHoc {
            codex_hook_review: false,
            agent_kind: None,
            secret_profile: None,
            compose: None,
            workspace: "acme".into(),
            request_id: id().unwrap(),
            kind: "exec".into(),
            argv: vec!["true".into()],
            cwd: None,
            timeout_ms: None,
            execution: None,
            environment: BTreeMap::new(),
            terminal: None,
            config: None,
        }
    }
}
