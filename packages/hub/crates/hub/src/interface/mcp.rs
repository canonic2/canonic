//! Hub's MCP server: one stdio connection for Hub commands and bundled guides.
//!
//! Protocol mechanics, including keeping the standard streams to the
//! protocol, come from `canonic-mcp-kit`. This module owns the catalog, the
//! mapping from tools to commands, foreground execution ownership and
//! confirmation of destructive work.

mod approvals;
pub(crate) mod apps;
pub(crate) mod catalog;
pub(super) mod commands;
mod configuration;
mod confirmation;
mod creation;
pub(crate) mod documentation;
mod envelopes;
mod executions;
mod input;
#[cfg(target_os = "macos")]
mod relay;
pub(crate) mod resources;
mod selections;
mod startup;
mod tasks;
mod tool_approvals;
mod update;
#[cfg(unix)]
pub(crate) use update::{HANDOVER_IMAGE_OUTSIDE_INSTALLATION, verify_handover_image};
pub(crate) use update::{hold_installation_image, publish_installation, worker_main};
#[cfg(test)]
mod tests;

use crate::interface::cli::Cli;
use crate::interface::mcp::commands::Arguments;
use crate::interface::mcp::confirmation::Step;
use crate::workspaces;
use canonic_mcp_kit::{
    Client, Decision, RpcError, ServerInfo, ToolApproval, ToolResult,
    schema::ArgumentError,
    stdio::{Admission, BudgetStart, Confirm, Context, Handler, Lane, Options, Outcome, Request},
    tool::{ToolCall, preview},
};
use serde_json::{Value, json};
use std::{
    io::BufReader,
    path::PathBuf,
    process::ExitCode,
    sync::Arc,
    time::{Duration, Instant},
};

const READS: usize = 0;
const CHANGES: usize = 1;
const EXECUTIONS: usize = 2;
const DRAIN: usize = 3;
/// Agent waits park for minutes, so they have their own workers.
const WAITS: usize = 4;
const RELAY: usize = 5;
/// The agent waits one connection can have at once.
const MAX_AGENT_WAITS: usize = 8;
/// Reserve room for the reply when a caller supplies a bounded control.
const WAIT_MARGIN: Duration = Duration::from_secs(10);

/// Serves `hub mcp serve`, or prints the catalog for `hub mcp serve --check`.
pub(crate) fn serve(cli: &Cli, check: bool) -> ExitCode {
    let catalog = match catalog::catalog() {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("hub: invalid MCP catalog: {error}");
            return ExitCode::FAILURE;
        }
    };
    // Protect inherited descriptors before reading startup context or dispatching commands.
    // The catalog check is a CLI response and keeps ordinary stdout.
    let protocol = if check {
        None
    } else {
        match canonic_mcp_kit::stdio::protect() {
            Ok(protocol) => Some(protocol),
            Err(error) => {
                eprintln!("hub mcp serve: cannot take over standard input and output: {error}");
                return ExitCode::FAILURE;
            }
        }
    };
    let server = (!check).then(|| Server::new(cli));
    let startup = server.as_ref().map_or("", |server| server.startup.as_str());
    let selection = crate::features::agents::ProjectSelection::of(cli);
    let mut options = match options(startup, selection) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("hub: invalid MCP skills: {error}");
            return ExitCode::FAILURE;
        }
    };
    let catalog = match tool_approvals::apply(catalog, cli) {
        Ok(catalog) => catalog,
        Err(error) => {
            eprintln!("hub mcp serve: {error}");
            return ExitCode::FAILURE;
        }
    };
    if check {
        let names: Vec<&str> = catalog
            .tools()
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        println!(
            "{}",
            json!({"ok":true,"server":{"name":"hub","version":env!("CARGO_PKG_VERSION")},"tools":names})
        );
        return ExitCode::SUCCESS;
    }
    let protocol = protocol.expect("serving protects protocol descriptors");
    let mut server = server.expect("serving created a server");
    server.reviews_off = catalog
        .tools()
        .iter()
        .filter(|tool| tool.approval == ToolApproval::Review && !catalog.asks(&tool.name))
        .map(|tool| tool.name.clone())
        .collect();
    resources::configure(server.resources.as_ref(), &mut options);
    let server = Arc::new(server);
    let runtime = match update::Runtime::start(server.clone(), &catalog, &options) {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!(
                "hub mcp serve: implementation worker unavailable; serving this executable in-process: {error}"
            );
            None
        }
    };
    if let Some(runtime) = &runtime {
        options.worker = Some(runtime.frontend.clone());
    }
    let result = canonic_mcp_kit::stdio::serve(
        server,
        Arc::new(catalog),
        BufReader::new(protocol.input),
        protocol.output,
        &options,
    );
    drop(runtime);
    // Returning drops the server and with it every owner this connection held.
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("hub mcp serve: {error}");
            ExitCode::FAILURE
        }
    }
}

/// The tools `mcp setup` offers on its permissions page, with their defaults.
pub(crate) fn setup_tools()
-> Result<Vec<crate::integrations::agent_setup::Tool>, canonic_mcp_kit::CatalogError> {
    Ok(catalog::catalog()?
        .tools()
        .iter()
        .map(|tool| {
            crate::integrations::agent_setup::Tool::new(
                &tool.name,
                &tool.description,
                catalog::approved_by_default(&tool.name),
            )
        })
        .collect())
}

pub(crate) fn options(
    startup: &str,
    selection: crate::features::agents::ProjectSelection,
) -> Result<Options, canonic_mcp_kit::SkillError> {
    let info = server_info(None, startup, selection);
    Ok(Options {
        session: canonic_mcp_kit::SessionOptions {
            modern: Some(canonic_mcp_kit::ModernOptions::new(info)),
            skills: Some(Arc::new(
                crate::integrations::agent_config::skills::bundled::catalog()?,
            )),
            tasks: Some(tasks::policy()),
            apps: Some(Arc::new(apps::catalog())),
            ..Default::default()
        },
        lanes: vec![
            Lane::new("reads", 4, 16),
            Lane::new("changes", 4, 16),
            Lane::new("executions", 4, 8),
            Lane::new("drain", 1, 4),
            Lane::new("waits", MAX_AGENT_WAITS, MAX_AGENT_WAITS),
            Lane::new("agent_relay", 4, 4),
        ],
        // Legacy agent_run relays one native question per elicitation, for as
        // many questions as the live turn asks.
        elicitation: canonic_mcp_kit::stdio::ElicitationPolicy { max_rounds: None },
        budget_start: BudgetStart::Never,
        release_key_while_waiting: true,
        ..Options::default()
    })
}

fn server_info(
    agent: Option<&str>,
    startup: &str,
    selection: crate::features::agents::ProjectSelection,
) -> ServerInfo {
    let adapter = crate::features::agents::resolve(agent.unwrap_or(""));
    ServerInfo::new("hub", env!("CARGO_PKG_VERSION"))
        .with_title("Hub")
        .with_instructions(format!(
            "{}\n{}\n{}",
            catalog::INSTRUCTIONS,
            startup,
            adapter.workspace_handoff_instructions(selection)
        ))
}

/// One connection's handler.
#[derive(Clone)]
struct Server {
    worker: Option<Arc<update::Native>>,
    installed_update: Arc<update::InstalledUpdate>,
    resources: Option<resources::Scope>,
    resource_watcher: Arc<std::sync::Mutex<Option<resources::Watcher>>>,
    agent_watcher: Arc<std::sync::Mutex<Option<resources::AgentWatcher>>>,
    tracked_agents: resources::Tracked,
    /// One bounded saved-task snapshot shared by legacy and modern discovery.
    startup: String,
    /// Whether handoff commands need `--project`.
    selection: crate::features::agents::ProjectSelection,
    /// Whether the legacy MCP client captured at `initialize` is known to lack
    /// usable native confirmation and selection forms.
    legacy_forms_unavailable: Arc<std::sync::atomic::AtomicBool>,
    approvals: Arc<approvals::Approvals>,
    /// Tools whose own review the configuration turned off: they run as
    /// reviewed without asking. A self-stop still asks.
    reviews_off: std::collections::BTreeSet<String>,
    selections: Arc<selections::Selections>,
    #[cfg(target_os = "macos")]
    relay_runs: Arc<relay::Runs>,
    /// Global options for every command: the default project.
    base: Cli,
    /// Shared with a pending self-stop confirmation, which releases owners
    /// after the user accepts.
    owners: std::sync::Arc<executions::Owners>,
    #[cfg(unix)]
    proxy_connections: Arc<crate::integrations::proxy::connections::Connections>,
    #[cfg(target_os = "macos")]
    agent_terminals: Arc<workspaces::client::agent_terminal::Sessions>,
}

impl Server {
    fn new(cli: &Cli) -> Self {
        #[cfg(target_os = "macos")]
        let agent_terminals = Arc::<workspaces::client::agent_terminal::Sessions>::default();
        #[cfg(target_os = "macos")]
        let relay_runs = Arc::<relay::Runs>::default();
        #[cfg(target_os = "macos")]
        let tracked_agents: resources::Tracked = {
            let terminals = Arc::clone(&agent_terminals);
            let runs = Arc::clone(&relay_runs);
            Arc::new(move || {
                let mut tracked = terminals.workspaces();
                tracked.extend(runs.workspaces());
                // Several agents can share a workspace.
                tracked.sort();
                tracked.dedup();
                tracked
            })
        };
        #[cfg(not(target_os = "macos"))]
        let tracked_agents: resources::Tracked = Arc::new(Vec::new);
        let (resources, startup) = match resources::Scope::discover(cli) {
            Ok((scope, summary)) => (Some(scope), startup::render(&summary)),
            Err(error) => (None, format!("No startup task ({}).", error.code)),
        };
        Self {
            worker: None,
            installed_update: Arc::default(),
            resources,
            resource_watcher: Arc::default(),
            agent_watcher: Arc::default(),
            tracked_agents,
            startup,
            selection: crate::features::agents::ProjectSelection::of(cli),
            legacy_forms_unavailable: Arc::default(),
            approvals: Arc::default(),
            reviews_off: std::collections::BTreeSet::new(),
            selections: Arc::default(),
            #[cfg(target_os = "macos")]
            relay_runs,
            base: Cli {
                json: true,
                ..cli.clone()
            },
            owners: std::sync::Arc::default(),
            #[cfg(unix)]
            proxy_connections: Arc::default(),
            #[cfg(target_os = "macos")]
            agent_terminals,
        }
    }

    /// The global options for a call, with its `project` when given.
    fn cli(&self, arguments: &Value) -> Cli {
        let mut cli = self.base.clone();
        let get = Arguments(arguments);
        if let Some(root) = get.path("project") {
            cli.root = root;
            cli.root_explicit = true;
        }
        cli.config = get.path("config");
        cli.agent_config = get.path("agent_config");
        cli
    }

    /// The project state of the call's `project`, or of the server's directory.
    fn state_root(cli: &Cli) -> Result<PathBuf, Value> {
        workspaces::state_root(cli).map_err(|error| envelopes::workspace_error(&error))
    }

    fn tool(&self, public: &ToolCall, context: &Context) -> Outcome {
        if public.name == catalog::AGENT_RUN {
            if context.check().is_err() {
                return cancelled();
            }
            #[cfg(target_os = "macos")]
            return match Self::state_root(&self.cli(&public.arguments)) {
                Ok(root) => self
                    .relay_runs
                    .call(&self.base, root, &public.arguments, context),
                Err(envelope) => Outcome::Tool(envelopes::result(envelope)),
            };
            #[cfg(not(target_os = "macos"))]
            return Outcome::Tool(envelopes::result(envelopes::failure(
                2,
                "unsupported_platform",
                "Managed agent relay runs require macOS",
            )));
        }
        let normalized = preview::source(catalog::PREVIEWS, &public.name)
            .map(|_| preview::normalize(catalog::PREVIEWS, public.clone()));
        let mut call = normalized.as_ref().unwrap_or(public);
        let original = &public.arguments;
        if let Some(protocol) = context.request_context() {
            if protocol.request_state.is_some() && context.check().is_err() {
                return cancelled();
            }
            if protocol
                .request_state
                .as_deref()
                .is_some_and(|state| state.starts_with("selection:"))
            {
                return match self.selections.retry(protocol, &public.name, original) {
                    Ok(arguments) => self.resume_selection(&call.name, &arguments, context, public),
                    Err(outcome) => *outcome,
                };
            }
            match self.approvals.retry(protocol, &public.name, original) {
                Ok(Some(approved)) => return self.resume(approved, context),
                Ok(None) => {}
                Err(error) => return Outcome::Method(Err(error)),
            }
        }
        let linked;
        if catalog::defaults_workspace(&call.name) {
            match selections::linked_workspace(&call.arguments) {
                Ok(None) => {}
                Ok(Some(workspace)) => {
                    let mut pinned = call.clone();
                    pinned.arguments["workspace"] = json!(workspace);
                    linked = pinned;
                    call = &linked;
                }
                Err(error) => {
                    return Outcome::Tool(envelopes::result(envelopes::workspace_error(&error)));
                }
            }
        }
        match selections::prepare(&self.cli(&call.arguments), &call.name, &call.arguments) {
            Err(envelope) => Outcome::Tool(envelopes::result(envelope)),
            Ok(None) => {
                let outcome = self.dispatch(&call.name, &call.arguments, context, public, false);
                if matches!(&outcome, Outcome::Tool(result) if result.structured_content.as_ref().is_some_and(|envelope| envelope["error"]["code"] == "workspace_selection"))
                {
                    match selections::workspace(
                        &self.cli(&call.arguments),
                        &call.name,
                        &call.arguments,
                    ) {
                        Ok(Some(selection)) => self.choose(&call.name, public, selection, context),
                        Ok(None) => outcome,
                        Err(envelope) => Outcome::Tool(envelopes::result(envelope)),
                    }
                } else {
                    outcome
                }
            }
            Ok(Some(selection)) => self.choose(&call.name, public, selection, context),
        }
    }

    /// Whether this call's host is known to lack usable native confirmation
    /// and selection forms despite advertising elicitation support.
    fn forms_unavailable(&self, context: &Context) -> bool {
        if let Some(protocol) = context.request_context() {
            let name = protocol
                .client_info
                .as_ref()
                .and_then(|info| info["name"].as_str());
            let version = protocol
                .client_info
                .as_ref()
                .and_then(|info| info["version"].as_str());
            return confirmation::native_forms_unavailable(name, version);
        }
        self.legacy_forms_unavailable
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    fn choose(
        &self,
        name: &str,
        public: &ToolCall,
        selection: selections::Selection,
        context: &Context,
    ) -> Outcome {
        if self.forms_unavailable(context) {
            return Outcome::Tool(envelopes::result(selection.unavailable()));
        }
        if let Some(protocol) = context.request_context() {
            if context.check().is_err() {
                return cancelled();
            }
            return self
                .selections
                .ask(protocol, &public.name, &public.arguments, selection);
        }
        let server = self.clone();
        let name = name.to_owned();
        let public = public.clone();
        Outcome::Elicit(canonic_mcp_kit::stdio::Elicit::new(
            selection.question.clone(),
            move |answer, context| match selection.answer(answer) {
                Ok(arguments) => server.resume_selection(&name, &arguments, context, &public),
                Err(envelope) => Outcome::Tool(envelopes::result(envelope)),
            },
        ))
    }

    fn resume_selection(
        &self,
        name: &str,
        arguments: &Value,
        context: &Context,
        public: &ToolCall,
    ) -> Outcome {
        if context.check().is_err() {
            return cancelled();
        }
        if let Err(envelope) =
            selections::revalidate(&self.cli(arguments), name, &public.arguments, arguments)
        {
            return Outcome::Tool(envelopes::result(envelope));
        }
        match selections::prepare(&self.cli(arguments), name, arguments) {
            Err(envelope) => Outcome::Tool(envelopes::result(envelope)),
            Ok(None) => self.dispatch(name, arguments, context, public, true),
            // Hooks that changed while the question was open are asked about again.
            Ok(Some(selection)) => self.choose(name, public, selection, context),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One dispatch preserves command ownership and confirmations"
    )]
    fn dispatch(
        &self,
        name: &str,
        arguments: &Value,
        context: &Context,
        public: &ToolCall,
        selected: bool,
    ) -> Outcome {
        let base = self.cli(arguments);
        if name == "workspace_create"
            && let Some(error) = arguments["repo_from"]
                .as_object()
                .into_iter()
                .flat_map(|map| map.keys())
                .find_map(|id| crate::checkout::gate::validate_repository_id(id).err())
        {
            let provider = Arguments(arguments).text("provider");
            let error =
                match workspaces::gate(&base.root, base.config.as_deref(), provider.as_deref()) {
                    Ok(true) => Some(error),
                    Ok(false) => None,
                    Err(error) => Some(error),
                };
            if let Some(error) = error {
                return Outcome::Tool(envelopes::result(envelopes::workspace_error(&error)));
            }
        }
        if let Some(message) = commands::conflict(name, arguments) {
            return Outcome::Tool(envelopes::result(envelopes::failure(
                envelopes::version(name),
                "invocation",
                &message,
            )));
        }
        if tasks::eligible(name) && arguments["deferred"] == true {
            let Some(protocol) = context.request_context() else {
                return Outcome::Tool(envelopes::result(envelopes::failure(
                    2,
                    "tasks_unavailable",
                    "Deferred calls require modern Tasks support; omit deferred for the ordinary call",
                )));
            };
            if let Err(error) = protocol.require_tasks() {
                return Outcome::Method(Err(error));
            }
            return Outcome::Task(tasks::create(&self.base, &base, name, arguments));
        }
        let mut envelope = match name {
            "setup" => match configuration::setup(&base, arguments, selected) {
                configuration::Step::Done(envelope) => envelope,
                configuration::Step::Ask { message, setup } => {
                    if context.request_context().is_some() {
                        return self.confirm(
                            name,
                            arguments,
                            public,
                            message,
                            approvals::Action::Setup(setup),
                            context,
                        );
                    }
                    if self.forms_unavailable(context) {
                        return Outcome::Tool(envelopes::result(
                            setup.decide(Decision::Unavailable),
                        ));
                    }
                    let Ok(question) = canonic_mcp_kit::elicitation::Request::form(
                        &message,
                        canonic_mcp_kit::elicitation::Form::new(
                            json!({"type":"object","properties":{}}),
                        )
                        .expect("empty confirmation"),
                    ) else {
                        return Outcome::Tool(envelopes::result(setup.review_too_large()));
                    };
                    return Outcome::Elicit(canonic_mcp_kit::stdio::Elicit::new(
                        question,
                        move |answer, context| {
                            let decision = match answer {
                                canonic_mcp_kit::elicitation::Answer::Response(response) => {
                                    match response.action {
                                        canonic_mcp_kit::elicitation::Action::Accept => {
                                            canonic_mcp_kit::Decision::Accepted
                                        }
                                        canonic_mcp_kit::elicitation::Action::Decline => {
                                            canonic_mcp_kit::Decision::Declined
                                        }
                                        canonic_mcp_kit::elicitation::Action::Cancel => {
                                            canonic_mcp_kit::Decision::Cancelled
                                        }
                                    }
                                }
                                _ => canonic_mcp_kit::Decision::Unavailable,
                            };
                            if context.check().is_err() {
                                return cancelled();
                            }
                            Outcome::Tool(envelopes::result(setup.decide(decision)))
                        },
                    ));
                }
            },
            "mcp_catalog_show" => configuration::catalog_show(&base, arguments),
            "mcp_catalog_probe" => match configuration::CatalogProbe::prepare(&base, arguments) {
                Ok(probe) => {
                    return self.confirm(
                        name,
                        arguments,
                        public,
                        probe.probe.message(),
                        approvals::Action::CatalogProbe(Box::new(probe)),
                        context,
                    );
                }
                Err(envelope) => envelope,
            },
            "mcp_app_create_preview" => configuration::app_preview(&base, arguments),
            "docs_list" | "docs_search" | "docs_read" => {
                if let Some(worker) = &self.worker {
                    match worker.execute(&base, name, arguments, public, context) {
                        Ok(envelope) => envelope,
                        Err(error) => return Outcome::Method(Err(error)),
                    }
                } else {
                    documentation::call(name, arguments, context)
                }
            }
            "operation_show" if arguments["wait_ms"].as_u64().is_some_and(|ms| ms > 0) => {
                match Self::state_root(&base) {
                    Ok(root) => executions::wait_for_operation(&root, arguments, context),
                    Err(envelope) => envelope,
                }
            }
            #[cfg(target_os = "macos")]
            "agent_start" | "agent_terminal_read"
                if name == "agent_terminal_read"
                    || (arguments["host"].is_null()
                        && arguments["kind"].as_str().is_some_and(|kind| {
                            crate::features::agents::capabilities::terminal_program(kind).is_some()
                        })) =>
            {
                match Self::state_root(&base) {
                    Ok(root) => self.agent_terminal(name, &root, arguments, context),
                    Err(envelope) => envelope,
                }
            }
            #[cfg(target_os = "macos")]
            "agent_message" | "agent_interrupt" | "agent_answer"
                if Self::state_root(&base).is_ok_and(|root| {
                    let field = if name == "agent_message" {
                        "agent"
                    } else {
                        "execution"
                    };
                    self.agent_terminals
                        .owns(&root, arguments[field].as_str().unwrap_or_default())
                }) =>
            {
                match Self::state_root(&base) {
                    Ok(root) => self.agent_terminal(name, &root, arguments, context),
                    Err(envelope) => envelope,
                }
            }
            "agent_wait" => match Self::state_root(&base) {
                Ok(root) => agent_wait(&root, arguments, context),
                Err(envelope) => envelope,
            },
            #[cfg(not(target_os = "macos"))]
            "agent_terminal_read" => envelopes::failure(
                2,
                "unsupported_platform",
                "live agent terminals require macOS",
            ),
            #[cfg(unix)]
            "proxy_connect" => match self.proxy_connections.connect(&base, arguments) {
                Ok(value) => {
                    if context.check().is_err() {
                        if let Some(id) = value["connection_id"].as_str() {
                            let _ = self.proxy_connections.disconnect(id);
                        }
                        envelopes::failure(
                            2,
                            "cancelled",
                            "Connector start was cancelled and its worker stopped",
                        )
                    } else {
                        envelopes::success(2, value)
                    }
                }
                Err(error) => envelopes::workspace_error(&error),
            },
            #[cfg(unix)]
            "proxy_disconnect" => {
                let ids = Arguments(arguments).items("connection_id", "connection_ids");
                if ids.len() <= 1 {
                    match self
                        .proxy_connections
                        .disconnect(ids.first().map_or("", String::as_str))
                    {
                        Ok(value) => envelopes::success(2, value),
                        Err(error) => envelopes::workspace_error(&error),
                    }
                } else if let Err(error) =
                    crate::interface::batch::validate_items(&ids, "connection_id")
                {
                    envelopes::workspace_error(&error)
                } else {
                    let outcomes = ids
                        .into_iter()
                        .map(|id| {
                            let res = self.proxy_connections.disconnect(&id);
                            crate::interface::batch::ItemOutcome::from_workspace_result(id, res)
                        })
                        .collect();
                    envelopes::success(2, crate::interface::batch::envelope(outcomes))
                }
            }
            "proxy_login" => {
                let origin = arguments["controller"]
                    .as_str()
                    .unwrap_or("https://app.canonic.sh");
                let mut command = format!(
                    "hub proxy login --controller {}",
                    crate::interface::output::shell_quote(origin)
                );
                if arguments["device"] == true {
                    command.push_str(" --device");
                }
                if let Some(ca) = arguments["controller_ca"].as_str() {
                    command.push_str(" --controller-ca ");
                    command.push_str(&crate::interface::output::shell_quote(ca));
                }
                envelopes::success(
                    2,
                    json!({ "terminal_command": command, "requires_user": true }),
                )
            }
            "process_exec" | "process_run" | "process_restart" | "process_recreate"
            | "process_pause" | "process_resume" | "process_stop" => {
                match Self::state_root(&base) {
                    Err(envelope) => envelope,
                    Ok(root) if name == "process_exec" => {
                        executions::exec(&root, arguments, context)
                    }
                    Ok(root) if name == "process_run" => executions::run(
                        &self.owners,
                        &root,
                        arguments,
                        context,
                        self.worker.as_deref().map(update::Native::manager_image),
                    ),
                    Ok(root) if name == "process_restart" => {
                        executions::restart(&root, arguments, context)
                    }
                    Ok(root) if name == "process_recreate" => {
                        executions::recreate(&root, arguments, context)
                    }
                    Ok(root) if matches!(name, "process_pause" | "process_resume") => {
                        executions::control(&root, arguments, context, name == "process_resume")
                    }
                    Ok(root) => return self.stop(base, root, arguments, public, context),
                }
            }
            _ => {
                let Some(command) = commands::command(name, arguments) else {
                    let envelope = if name == "report_list" {
                        envelopes::failure(
                            envelopes::version(name),
                            "invalid_arguments",
                            "Report timestamps and limits must be whole numbers within their documented ranges",
                        )
                    } else if matches!(name, "trace_list" | "trace_show") {
                        envelopes::failure(
                            envelopes::version(name),
                            "invalid_arguments",
                            "Invalid trace inspection arguments",
                        )
                    } else {
                        unknown(name)
                    };
                    return Outcome::Tool(envelopes::result(envelope));
                };
                let started = Instant::now();
                match confirmation::step(Cli { command, ..base }, &|cli| {
                    creation::quiet(cli, context, WAIT_MARGIN)
                }) {
                    Step::Run(cli) => {
                        if let Some(worker) = &self.worker {
                            match worker.execute(&cli, name, arguments, public, context) {
                                Ok(envelope) => envelope,
                                Err(error) => return Outcome::Method(Err(error)),
                            }
                        } else {
                            command_result(&cli, context, started)
                        }
                    }
                    Step::Done(envelope) => envelope,
                    Step::Ask { message, confirmed } => {
                        return self.confirm(
                            name,
                            arguments,
                            public,
                            message,
                            approvals::Action::Command {
                                cli: Box::new(confirmed),
                                started,
                            },
                            context,
                        );
                    }
                }
            }
        };
        // Agent resolution checks workspace membership and host-thread precedence.
        // Only the launching connection can turn its diagnostic into a stop.
        #[cfg(target_os = "macos")]
        if name == "agent_stop"
            && envelope["error"]["code"] == "agent_terminal_stop"
            && arguments["if_operation_sequence"].is_null()
            && arguments["request_id"].is_null()
            && let Some(id) = envelope["error"]["context"]["execution"].as_str()
            && let Ok(root) = Self::state_root(&self.cli(arguments))
            && self.agent_terminals.owns(&root, id)
        {
            let stop = &envelope["error"]["context"]["stop_tool"]["arguments"];
            return self.stop(self.cli(stop), root, stop, public, context);
        }
        #[cfg(target_os = "macos")]
        if name == "agent_stop"
            && envelope["data"]["batch"] == true
            && let Ok(root) = Self::state_root(&self.cli(arguments))
        {
            self.stop_owned_terminals(&root, &mut envelope["data"]);
        }
        if name == "workspace_show" && envelope["data"]["batch"] != true && context.supports_apps()
        {
            apps::augment(&self.cli(arguments), &mut envelope);
        }
        let result = if name == "process_logs" {
            envelopes::logs(envelope)
        } else {
            envelopes::result(envelope)
        };
        Outcome::Tool(result)
    }

    #[cfg(target_os = "macos")]
    fn agent_terminal(
        &self,
        name: &str,
        root: &std::path::Path,
        arguments: &Value,
        context: &Context,
    ) -> Value {
        use crate::workspaces::client::agent_terminal::{Start, record_delivery};
        let get = Arguments(arguments);
        let result = match name {
            "agent_start" => (|| {
                crate::features::agents::shield::validate_mode(arguments["shield_mode"].as_str())?;
                let workspace = workspaces::select_id(root, arguments["workspace"].as_str())?;
                let started = self.agent_terminals.start(
                    root,
                    &Start {
                        workspace,
                        kind: get.required("kind"),
                        model: get.text("model"),
                        prompt: get.text("prompt"),
                        request_id: get.text("request_id"),
                        config: None,
                        tags: crate::features::tracing::tags_from_json(arguments)?,
                        resume: get.text("resume"),
                        end_on_done: arguments["end_on_done"] == true,
                    },
                    || context.check().is_err(),
                );
                if let Some(watcher) = &*self
                    .agent_watcher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                {
                    watcher.waker().wake();
                }
                started
            })(),
            "agent_terminal_read" => {
                self.agent_terminals
                    .read(root, &get.required("execution"), arguments)
            }
            "agent_message" => {
                let execution = get.required("agent");
                let prompt = arguments["prompt"].as_str().unwrap_or_default();
                self.agent_terminals
                    .message(root, &execution, prompt)
                    .map(|data| record_delivery(root, data))
            }
            "agent_interrupt" => self
                .agent_terminals
                .interrupt(root, &get.required("execution")),
            "agent_answer" => self.agent_terminals.answer(
                root,
                &get.required("execution"),
                &get.required("question"),
                &get.required("option"),
            ),
            _ => unreachable!("only agent terminal tools reach this handler"),
        };
        match result {
            Ok(data) => envelopes::success(2, data),
            Err(error) => envelopes::workspace_error(&error),
        }
    }

    /// Stops the terminals in an `agent_stop` batch that this connection
    /// started. Any other terminal keeps its `process_stop` action.
    #[cfg(target_os = "macos")]
    fn stop_owned_terminals(&self, root: &std::path::Path, batch: &mut Value) {
        crate::interface::batch::settle_again(
            batch,
            |result| {
                result["error"]["code"] == "agent_terminal_stop"
                    && result["error"]["context"]["execution"]
                        .as_str()
                        .is_some_and(|id| self.agent_terminals.owns(root, id))
            },
            |context| {
                let stop = &context["stop_tool"]["arguments"];
                let Some(command) = commands::command("process_stop", stop) else {
                    return unknown("process_stop");
                };
                let cli = Cli {
                    command,
                    ..self.cli(stop)
                };
                executions::stop(&self.owners, root, &cli, stop)
            },
        );
    }

    /// Keep self-stop's execution-owner release on both confirmation paths.
    fn stop(
        &self,
        base: Cli,
        root: PathBuf,
        arguments: &Value,
        public: &ToolCall,
        context: &Context,
    ) -> Outcome {
        let Some(command) = commands::command("process_stop", arguments) else {
            return Outcome::Tool(envelopes::result(unknown("process_stop")));
        };
        let cli = Cli { command, ..base };
        if arguments["allow_self_stop"] != true {
            return Outcome::Tool(envelopes::result(executions::stop(
                &self.owners,
                &root,
                &cli,
                arguments,
            )));
        }
        self.confirm(
            "process_stop",
            arguments,
            public,
            confirmation::SELF_STOP.into(),
            approvals::Action::Stop {
                cli: Box::new(cli),
                root,
            },
            context,
        )
    }

    fn confirm(
        &self,
        name: &str,
        arguments: &Value,
        public: &ToolCall,
        message: String,
        mut action: approvals::Action,
        context: &Context,
    ) -> Outcome {
        let protocol = context.request_context();
        if protocol.is_some() && context.check().is_err() {
            return cancelled();
        }
        if let Some(cli) = action.cli_mut()
            && let Err(envelope) = pin_workspace(cli)
        {
            return Outcome::Tool(envelopes::result(envelope));
        }
        // A review the configuration turned off runs exactly what was
        // reviewed. Ending the agent's own session always asks.
        if self.reviews_off.contains(name)
            && arguments["allow_self_stop"] != true
            && !matches!(action, approvals::Action::Stop { .. })
        {
            return complete_confirmation(
                &self.owners,
                name,
                arguments,
                action,
                Decision::Accepted,
                context,
            );
        }
        if self.forms_unavailable(context) {
            return complete_confirmation(
                &self.owners,
                name,
                arguments,
                action,
                Decision::Unavailable,
                context,
            );
        }
        if let Some(protocol) = protocol {
            return self.approvals.ask(protocol, name, public, &message, action);
        }
        let owners = Arc::clone(&self.owners);
        let name = name.to_owned();
        let arguments = arguments.clone();
        Outcome::Confirm(Confirm::new(message, move |decision, context| {
            complete_confirmation(&owners, &name, &arguments, action, decision, context)
        }))
    }

    fn resume(&self, approved: approvals::Approved, context: &Context) -> Outcome {
        if context.check().is_err() {
            return cancelled();
        }
        complete_confirmation(
            &self.owners,
            &approved.name,
            &approved.arguments,
            approved.action.answered_at(Instant::now()),
            approved.decision,
            context,
        )
    }
}

fn complete_confirmation(
    owners: &executions::Owners,
    name: &str,
    arguments: &Value,
    action: approvals::Action,
    decision: Decision,
    context: &Context,
) -> Outcome {
    let result = match action {
        approvals::Action::Command { cli, started } if decision == Decision::Accepted => {
            command_result(&cli, context, started)
        }
        approvals::Action::Stop { cli, root } if decision == Decision::Accepted => {
            executions::stop(owners, &root, &cli, arguments)
        }
        action => action.decide(name, arguments, decision),
    };
    Outcome::Tool(envelopes::result(result))
}

/// Binds a self-stop's workspace selector to its registered ID before the user is
/// asked, so a workspace that reuses the name while the question is open is never
/// stopped or removed. Digest flows keep their own inventory validation.
fn pin_workspace(cli: &mut Cli) -> Result<(), Value> {
    if matches!(
        &cli.command,
        crate::interface::cli::Command::Process {
            command: crate::interface::cli::ProcessCommand::Stop { .. }
        } | crate::interface::cli::Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Remove { .. }
        }
    ) {
        confirmation::pin_project(cli)?;
    }
    let selector = match &cli.command {
        crate::interface::cli::Command::Process {
            command:
                crate::interface::cli::ProcessCommand::Stop {
                    workspace,
                    execution,
                    ..
                },
        } if execution.is_empty() && workspace.len() <= 1 => workspace.first().cloned(),
        crate::interface::cli::Command::Workspace {
            command:
                crate::interface::cli::WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    removal,
                    ..
                },
        } if removal.selection().is_empty() && workspace.len() + workspaces.len() <= 1 => {
            workspace.first().or_else(|| workspaces.first()).cloned()
        }
        _ => return Ok(()),
    };
    let workspace_id = workspaces::state_root(cli)
        .and_then(|root| workspaces::select_id(&root, selector.as_deref()))
        .map_err(|error| envelopes::workspace_error(&error))?;
    match &mut cli.command {
        crate::interface::cli::Command::Process {
            command: crate::interface::cli::ProcessCommand::Stop { workspace, .. },
        } => *workspace = vec![workspace_id],
        crate::interface::cli::Command::Workspace {
            command:
                crate::interface::cli::WorkspaceCommand::Remove {
                    workspace,
                    workspaces,
                    ..
                },
        } => {
            *workspace = vec![workspace_id];
            workspaces.clear();
        }
        _ => unreachable!("selected workspace command"),
    }
    Ok(())
}

impl Handler for Server {
    fn connected(&self, sender: canonic_mcp_kit::stdio::ChangeSender) {
        match resources::watch_agents(Arc::clone(&self.tracked_agents), sender.clone()) {
            Ok(watcher) => {
                #[cfg(target_os = "macos")]
                self.relay_runs.observe(watcher.waker());
                *self
                    .agent_watcher
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(watcher);
            }
            Err(error) => eprintln!("hub: agent report observer could not start: {error}"),
        }
        if let Some(scope) = &self.resources {
            match scope.watch(sender) {
                Ok(watcher) => {
                    *self
                        .resource_watcher
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(watcher);
                }
                Err(error) => {
                    eprintln!("hub: workspace resource observer could not start: {error}");
                }
            }
        }
    }
    fn disconnected(&self) {
        self.approvals.disconnect();
        self.selections.disconnect();
        #[cfg(target_os = "macos")]
        self.relay_runs.disconnect();
    }

    fn initialize(&self, client: &Client) -> Result<ServerInfo, RpcError> {
        self.legacy_forms_unavailable.store(
            confirmation::native_forms_unavailable(Some(&client.name), Some(&client.version)),
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok(server_info(
            Some(&client.name),
            &self.startup,
            self.selection,
        ))
    }

    fn admit(&self, request: &Request) -> Admission {
        if let Request::Task(task) = request {
            return Admission {
                lane: if matches!(task, canonic_mcp_kit::task::TaskRequest::Get { .. }) {
                    READS
                } else {
                    CHANGES
                },
                key: None,
                timeout: None,
            };
        }
        if matches!(request, Request::Resource(_))
            || matches!(request, Request::Method {method, ..} if method == "resources/read")
        {
            return Admission {
                lane: READS,
                key: None,
                timeout: None,
            };
        }
        let Request::Tool(call) = request else {
            return Admission::default();
        };
        admission(&call.name, &call.arguments)
    }

    fn call(&self, request: Request, context: &Context) -> Outcome {
        match request {
            #[cfg(target_os = "macos")]
            Request::Task(request) if relay::owns(&request) => Outcome::Task(
                self.relay_runs.manage(
                    &self.base,
                    &request,
                    context
                        .request_context()
                        .expect("Tasks use modern request context"),
                ),
            ),
            Request::Task(request) => Outcome::Task(tasks::manage(&self.base, &request)),
            Request::Tool(call) => match self.tool(&call, context) {
                Outcome::Tool(result) => Outcome::Tool(self.installed_update.recover(result)),
                outcome => outcome,
            },
            Request::Method { method, params } if method == "resources/read" => {
                if params["uri"] == resources::AGENTS_URI {
                    return resources::read_agents(&(self.tracked_agents)());
                }
                if let Some(scope) = &self.resources {
                    return scope.read(params["uri"].as_str().expect("validated resource URI"));
                }
                Outcome::ResourceNotFound(
                    params["uri"]
                        .as_str()
                        .expect("resource URI validated by the session")
                        .to_owned(),
                )
            }
            Request::Resource(_) | Request::Method { .. } | Request::Notification { .. } => {
                Outcome::Done
            }
            _ => Outcome::Method(Err(canonic_mcp_kit::RpcError::new(
                -32601,
                "This MCP request is not enabled for this server",
            ))),
        }
    }

    fn invalid_arguments(&self, call: &ToolCall, error: &ArgumentError) -> ToolResult {
        envelopes::result(envelopes::failure(
            envelopes::version(&call.name),
            "invalid_arguments",
            &error.message,
        ))
    }
}

/// The lane and key for one tool call.
fn admission(name: &str, arguments: &Value) -> Admission {
    let get = Arguments(arguments);
    let (lane, keyed) = match name {
        "manager_drain" => (DRAIN, false),
        "agent_wait" => (WAITS, false),
        catalog::AGENT_RUN => (RELAY, false),
        "operation_show" if get.integer("wait_ms").is_some_and(|ms| ms > 0) => (EXECUTIONS, false),
        "process_run"
        | "process_exec"
        | "process_restart"
        | "process_recreate"
        | "process_pause"
        | "process_resume"
        | "plugin_check"
        | "plugin_workflow_run"
        | "plugin_workflow_resume"
        | "plugin_workflow_reconcile" => (EXECUTIONS, false),
        // Waiting creations and removals hold a worker for minutes, so they
        // leave the other lanes free for short calls such as operation_cancel.
        // A removal inspects the checkout even with `no_wait`.
        "workspace_remove" | "workspace_remove_preview" => (EXECUTIONS, true),
        "workspace_create" | "workspace_attach" | "workspace_prepare" | "workspace_data_reset"
            if arguments["no_wait"] != true && arguments["deferred"] != true =>
        {
            (EXECUTIONS, true)
        }
        _ if catalog::read_only(name) => (READS, false),
        _ => (CHANGES, true),
    };
    Admission {
        lane,
        key: get
            .text("workspace")
            .filter(|_| keyed)
            .map(|workspace| format!("workspace:{workspace}")),
        timeout: None,
    }
}

/// MCP `agent_wait`, with the request and result of `hub agent wait`. Each
/// milestone seen while waiting is sent as `notifications/progress` when the
/// call carries a progress token. A timeout returns the current state and
/// how to continue. Cancelling the call or losing the connection ends only
/// the wait.
fn agent_wait(root: &std::path::Path, arguments: &Value, context: &Context) -> Value {
    use crate::features::agents::wait::{Mode, Request};
    let strings = |name: &str| -> Vec<String> {
        arguments[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let execution = Arguments(arguments).required("execution");
    let request = Request::new(
        Mode::Wait,
        &execution,
        &strings("states"),
        &strings("events"),
        arguments["since"].as_str(),
        arguments["timeout_ms"].as_u64(),
    );
    #[cfg(target_os = "macos")]
    let result = request.and_then(|request| {
        let mut seen = 0_u32;
        workspaces::client::agent_terminal::wait::wait(
            root,
            &request,
            |milestone| {
                seen += 1;
                let _ = context.progress(f64::from(seen), None, Some(&milestone.to_string()));
            },
            || context.check().is_err(),
        )
    });
    #[cfg(not(target_os = "macos"))]
    let result: workspaces::Result<(Value, u8)> = {
        let _ = (root, context);
        request.and_then(|_| {
            Err(workspaces::Error::new(
                "unsupported_platform",
                "live agent terminals require macOS",
            ))
        })
    };
    match result {
        Ok((mut data, _)) => {
            if data["outcome"] == "timeout" {
                // The same request, continuing after the returned cursor. An
                // owner that never answered leaves none.
                let mut again = json!({"execution": execution});
                for name in ["states", "events", "since", "timeout_ms"] {
                    if !arguments[name].is_null() {
                        again[name] = arguments[name].clone();
                    }
                }
                if data["cursor"].is_string() {
                    again["since"] = data["cursor"].clone();
                }
                data["next"] = json!({
                    "tool": "agent_wait",
                    "arguments": again,
                    "hint": "Call agent_wait again with these arguments to keep waiting, or end the turn and resume later from the cursor.",
                });
            }
            envelopes::success(2, data)
        }
        Err(error) => envelopes::workspace_error(&error),
    }
}

fn cancelled() -> Outcome {
    Outcome::Method(Err(RpcError::new(
        canonic_mcp_kit::rpc::REQUEST_CANCELLED,
        "Request cancelled",
    )))
}

fn unknown(name: &str) -> Value {
    envelopes::failure(
        envelopes::version(name),
        "invocation",
        &format!("{name} has no Hub command"),
    )
}

/// Runs `cli` for the tool call that arrived at `started`.
fn command_result(cli: &Cli, context: &Context, started: Instant) -> Value {
    #[cfg(unix)]
    if matches!(
        cli.command,
        crate::interface::cli::Command::Manager {
            command: crate::interface::cli::ManagerCommand::Drain,
        }
    ) {
        let mut phases = executions::Phases::default();
        let stopped = || context.check().is_err();
        let wait = crate::workspaces::Wait::new(context.remaining(), &stopped);
        let mut report = |value: &Value| {
            if let Some(message) = crate::interface::output::drain_progress(value) {
                phases.emit(&message, executions::report(context));
            }
        };
        let has_progress = context.progress_reporter().is_some();
        return crate::envelope_waiting(cli, &wait, has_progress.then_some(&mut report));
    }
    if let crate::interface::cli::Command::Plugin {
        command:
            command @ (crate::features::plugins::api::Command::Workflow { .. }
            | crate::features::plugins::api::Command::Check { .. }),
    } = &cli.command
    {
        return match crate::features::plugins::execute_with(cli, command, &|| {
            context.check().is_err()
        }) {
            Ok(data) => envelopes::success(2, data),
            Err(error) => envelopes::workspace_error(&error),
        };
    }
    if let Some(wait) = creation::waits(cli) {
        return creation::call(cli, context, WAIT_MARGIN, started, wait);
    }
    if creation::removes(cli) {
        return creation::quiet(cli, context, WAIT_MARGIN);
    }
    crate::envelope(cli)
}
