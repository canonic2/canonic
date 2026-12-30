//! Maps a validated tool call to the CLI command it stands for.
//!
//! The input schemas have already checked types and required fields, so
//! absent optional fields take the CLI's defaults here.

use crate::interface::cli::{
    Command, ConfigCommand, GatewayCommand, ManagerCommand, OperationCommand, ProcessCommand,
};
use serde_json::Value;
use std::path::PathBuf;

/// Keep integer seconds exactly representable in JSON clients using binary64.
pub(super) const REPORT_TIME_MAX: u64 = (1 << 53) - 1;

fn initial(value: &Value) -> crate::features::task::initial::Initial {
    crate::features::task::initial::Initial {
        goal: value["goal"].as_str().map(str::to_owned),
        description: value["description"].as_str().map(str::to_owned),
        priority: value["priority"].as_str().map(str::to_owned),
        labels: Arguments(value).strings("labels"),
        checks: Arguments(value).strings("checks"),
        ..crate::features::task::initial::Initial::default()
    }
}

/// The CLI command for `name`, or `None` for tools served without one
/// (`docs_*`, `process_run`, `process_exec` and `process_logs` for an operation).
pub(super) fn command(name: &str, arguments: &Value) -> Option<Command> {
    if let Some(command) = crate::integrations::proxy::tool(name, arguments) {
        return Some(Command::Proxy { command });
    }
    if let Some(source) = canonic_mcp_kit::tool::preview::source(super::catalog::PREVIEWS, name) {
        let mut arguments = arguments.clone();
        arguments["dry_run"] = serde_json::json!(true);
        return command(source, &arguments);
    }
    if let Some(command) = crate::features::plugins::api::tool(name, arguments) {
        return Some(command);
    }
    if let Some(command) = crate::features::agents::api::tool(name, arguments) {
        return Some(command);
    }
    if let Some(command) = crate::features::task::api::tool(name, arguments) {
        return Some(command);
    }
    if let Some(command) = crate::features::lint::api::tool(name, arguments) {
        return Some(command);
    }
    if let Some(command) = report(name, arguments) {
        return Some(Command::Report { command });
    }
    if let Some(command) = trace(name, arguments) {
        return Some(Command::Trace { command });
    }
    let get = Arguments(arguments);
    if let Some(command) = process(name, &get) {
        return Some(Command::Process { command });
    }
    workspaces(name, &get).or_else(|| project(name, &get))
}

fn trace(name: &str, arguments: &Value) -> Option<crate::features::tracing::Command> {
    use crate::features::tracing::{Command, Filters};
    let page = crate::features::pagination::Arguments::from_json(arguments);
    match name {
        "trace_list" => Some(Command::List {
            filters: Box::new(serde_json::from_value::<Filters>(arguments.clone()).ok()?),
            page,
            all_projects: false,
        }),
        "trace_show" => Some(Command::Show {
            id: Arguments(arguments).required("id"),
            span: arguments["span"] == true,
            page,
            all_projects: false,
        }),
        _ => None,
    }
}

fn report(name: &str, arguments: &Value) -> Option<crate::features::reporting::Command> {
    use crate::features::reporting::{BenchmarkArgs, Command, CompareArgs, SummaryArgs};
    if !name.starts_with("report_") {
        return None;
    }
    if name == "report_show" {
        return Some(Command::Show {
            ids: Arguments(arguments).items("id", "ids"),
        });
    }
    let page_max = if name == "report_list" {
        canonic_mcp_kit::page::Limits::STANDARD.max
    } else {
        16
    };
    let mut arguments = arguments.clone();
    for (field, maximum) in [
        ("since", REPORT_TIME_MAX),
        ("before", REPORT_TIME_MAX),
        ("baseline_since", REPORT_TIME_MAX),
        ("baseline_before", REPORT_TIME_MAX),
        ("candidate_since", REPORT_TIME_MAX),
        ("candidate_before", REPORT_TIME_MAX),
        ("top", 16),
        ("limit", page_max),
    ] {
        if let Some(value) = arguments.get_mut(field) {
            // JSON Schema accepts mathematical integers like 1.0.
            let integer = value
                .as_u64()
                .or_else(|| value.as_f64()?.to_string().parse().ok())
                .filter(|integer| *integer <= maximum)?;
            *value = Value::from(integer);
        }
    }
    Some(match name {
        "report_list" => Command::List {
            filters: serde_json::from_value(arguments.clone()).ok()?,
            page: crate::features::pagination::Arguments::from_json(&arguments),
        },
        "report_summary" => Command::Summary(SummaryArgs::from_json(&arguments)?),
        "report_compare" => Command::Compare(CompareArgs::from_json(&arguments)?),
        "report_benchmark" => Command::Benchmark(BenchmarkArgs::from_json(&arguments)?),
        _ => return None,
    })
}

/// The `process` tools that map to one CLI command.
fn process(name: &str, get: &Arguments<'_>) -> Option<ProcessCommand> {
    Some(match name {
        "process_stop" => ProcessCommand::Stop {
            workspace: get.items("workspace", "workspaces"),
            execution: get.items("execution", "executions"),
            request_id: get.text("request_id"),
            allow_self_stop: get.flag("allow_self_stop"),
            check_replacement: get.flag("check_replacement"),
        },
        "process_forget" => ProcessCommand::Forget {
            execution: get.required("execution"),
            confirm: None,
        },
        "process_logs" => ProcessCommand::Logs {
            execution: get.text("execution"),
            target: get.text("target"),
            since: get.text("since"),
            tail: get.integer("tail"),
            cursor: get.text("cursor"),
            limit: get.integer("limit"),
            workspace: get.text("workspace"),
            service: get.text("service"),
            operation: get.text("operation"),
            follow: false,
            stream: get.text("stream").unwrap_or_else(|| "stdout".into()),
        },
        "process_stats" => ProcessCommand::Stats {
            selection: crate::interface::cli::ContainerSelection {
                workspace: get.text("workspace"),
                execution: get.required("execution"),
                target: get.text("target"),
                service: get.text("service"),
            },
        },
        "process_url" => ProcessCommand::Url {
            page: crate::features::pagination::Arguments::from_json(get.0),
            workspace: get.text("workspace"),
        },
        "process_list" => ProcessCommand::List {
            page: crate::features::pagination::Arguments::from_json(get.0),
            workspace: get.text("workspace"),
            running: get.flag("running"),
        },
        "process_gateway_enable" => ProcessCommand::Gateway {
            command: GatewayCommand::Enable {
                port: get
                    .integer("port")
                    .and_then(|port| u16::try_from(port).ok()),
            },
        },
        "process_gateway_disable" => ProcessCommand::Gateway {
            command: GatewayCommand::Disable,
        },
        "process_gateway_status" => ProcessCommand::Gateway {
            command: GatewayCommand::Status,
        },
        _ => return None,
    })
}

/// Workspace inspection and administration.
#[expect(
    clippy::too_many_lines,
    reason = "The single workspace command mapping includes initial planning fields without duplicating command contracts"
)]
fn workspaces(name: &str, get: &Arguments<'_>) -> Option<Command> {
    let command = match name {
        "workspace_list" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::List {
                page: crate::features::pagination::Arguments::from_json(get.0),
                filters: crate::features::task::filter::Filters::from_json(get.0),
                removed: get.flag("removed"),
                details: get.flag("details"),
            },
        },
        "workspace_show" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Show {
                workspace: get.items("workspace", "workspaces"),
                workspaces: Vec::new(),
            },
        },
        "status" => Command::Status,
        "operation_show" => Command::Operation {
            command: OperationCommand::Show {
                ids: get.items("id", "ids"),
            },
        },
        "operation_list" => Command::Operation {
            command: OperationCommand::List {
                page: crate::features::pagination::Arguments::from_json(get.0),
                workspace: get.text("workspace"),
            },
        },
        "workspace_create" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Create {
                initial: initial(get.0),
                names: get.items("name", "names"),
                path: get.path("path"),
                branch: get.text("branch"),
                existing_branch: get.text("existing_branch"),
                from: get.text("from"),
                source: get.text("source"),
                copy_source: get.text("copy_source"),
                no_fetch: get.flag("no_fetch"),
                repo_from: get.repo_from(),
                request_id: get.text("request_id"),
                no_wait: get.flag("no_wait"),
                provider: get.text("provider"),
                no_copy: get.flag("no_copy"),
                shell: false,
                command: Vec::new(),
            },
        },
        "workspace_prepare" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Prepare {
                workspace: get.items("workspace", "workspaces"),
                workspaces: Vec::new(),
                operation: get.text("operation"),
                generation: get.text("generation"),
                request_id: get.text("request_id"),
                from: get.text("from"),
                repo_from: get.repo_from(),
                no_wait: get.flag("no_wait"),
            },
        },
        "workspace_attach" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Attach {
                initial: initial(get.0),
                name: get.required("name"),
                path: get.path("path").unwrap_or_default(),
                request_id: get.text("request_id"),
                no_wait: get.flag("no_wait"),
                provider: get.text("provider").unwrap_or_else(|| "directory".into()),
            },
        },
        "workspace_remove" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Remove {
                workspace: get.items("workspace", "workspaces"),
                workspaces: Vec::new(),
                removal: crate::interface::cli::RemovalOptions {
                    keep: get
                        .strings("keep")
                        .iter()
                        .filter_map(|resource| {
                            <crate::interface::cli::Keep as clap::ValueEnum>::from_str(
                                resource, false,
                            )
                            .ok()
                        })
                        .collect(),
                    discard_changes: get.flag("discard_changes"),
                    forget: get.flag("forget"),
                    reviewed_stops: None,
                    reviewed_batch: None,
                },
                dry_run: get.flag("dry_run"),
                confirm: None,
                request_id: get.text("request_id"),
                no_wait: get.flag("no_wait"),
                allow_self_stop: get.flag("allow_self_stop"),
            },
        },
        "workspace_data_reset" => Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::DataReset {
                workspace: get.items("workspace", "workspaces"),
                workspaces: Vec::new(),
                confirm: None,
                request_id: get.text("request_id"),
                no_wait: get.flag("no_wait"),
            },
        },
        "operation_cancel" => Command::Operation {
            command: OperationCommand::Cancel {
                ids: get.items("id", "ids"),
                generation: get.text("generation"),
                reason: get.text("reason"),
            },
        },
        _ => return None,
    };
    Some(command)
}

/// Project configuration, diagnostics and the manager.
fn project(name: &str, get: &Arguments<'_>) -> Option<Command> {
    let command = match name {
        "manager_blocker_list" => Command::Manager {
            command: ManagerCommand::Blocker {
                command: crate::interface::cli::BlockerCommand::List {
                    page: crate::features::pagination::Arguments::from_json(get.0),
                },
            },
        },
        "config_check" | "config_check_compose" => Command::Config {
            command: ConfigCommand::Check {
                set_env: get.strings("set_env"),
                lenient: name == "config_check_compose",
                secrets: false,
            },
        },
        "config_plan" => Command::Config {
            command: ConfigCommand::Plan {
                targets: get.strings("targets"),
                set_env: get.strings("set_env"),
            },
        },
        "config_schema" => Command::Config {
            command: ConfigCommand::Schema {
                local: get.flag("local"),
            },
        },
        "init" => Command::Init {
            local: get.flag("local"),
            provider: get.text("provider"),
        },
        "doctor" => Command::Doctor {
            execution: get.text("execution"),
        },
        "manager_status" => Command::Manager {
            command: ManagerCommand::Status,
        },
        "manager_stop" => Command::Manager {
            command: ManagerCommand::Stop,
        },
        "manager_drain" => Command::Manager {
            command: ManagerCommand::Drain,
        },
        _ => return None,
    };
    Some(command)
}

/// Reject argument combinations that the equivalent CLI command refuses.
#[expect(
    clippy::too_many_lines,
    reason = "One conflict table keeps CLI and MCP mutual-exclusion rules together"
)]
pub(crate) fn conflict(name: &str, arguments: &Value) -> Option<String> {
    /// Argument pairs: both given, or the first given without the second.
    type Pairs = &'static [(&'static str, &'static str)];
    // A call carries no client working directory to resolve a relative path
    // against, and the server's own directory is not the client's.
    for field in ["config", "agent_config"] {
        if arguments[field]
            .as_str()
            .is_some_and(|path| !std::path::Path::new(path).is_absolute())
        {
            return Some(format!("{name} needs an absolute {field} path."));
        }
    }
    if name == "workspace_remove"
        && let Some(crate::interface::cli::Command::Workspace {
            command: crate::interface::cli::WorkspaceCommand::Remove { removal, .. },
        }) = command(name, arguments)
        && let Err(message) = removal.validate()
    {
        return Some(format!(
            "workspace_remove: {}",
            message.replace("--", "").replace('-', "_")
        ));
    }
    let given = |field: &str| argument_given(arguments, field);
    let xor_required = |single: &str, plural: &str| -> Option<String> {
        match (given(single), given(plural)) {
            (true, true) => Some(format!(
                "{name} cannot combine {single} with {plural}; pass only one of them."
            )),
            (false, false) => Some(format!("{name} needs {single} or {plural}.")),
            _ => None,
        }
    };
    let xor_optional = |single: &str, plural: &str| -> Option<String> {
        (given(single) && given(plural)).then(|| {
            format!("{name} cannot combine {single} with {plural}; pass only one of them.")
        })
    };
    let multi = |plural: &str| {
        arguments[plural]
            .as_array()
            .is_some_and(|items| items.len() > 1)
    };
    match name {
        "workspace_create" => {
            if let Some(error) = xor_required("name", "names") {
                return Some(error);
            }
            if multi("names") {
                for field in [
                    "path",
                    "branch",
                    "existing_branch",
                    "request_id",
                    "deferred",
                ] {
                    if given(field) {
                        return Some(format!(
                            "workspace_create cannot combine multiple names with {field}."
                        ));
                    }
                }
            }
        }
        "workspace_remove" | "workspace_remove_preview" => {
            if let Some(error) = xor_optional("workspace", "workspaces") {
                return Some(error);
            }
            if multi("workspaces") {
                for field in ["request_id", "allow_self_stop"] {
                    if given(field) {
                        return Some(format!(
                            "{name} cannot combine multiple workspaces with {field}."
                        ));
                    }
                }
            }
        }
        "workspace_show" => {
            if let Some(error) = xor_optional("workspace", "workspaces") {
                return Some(error);
            }
        }
        "workspace_prepare" => {
            if let Some(error) = xor_optional("workspace", "workspaces") {
                return Some(error);
            }
            if multi("workspaces") {
                for field in ["operation", "generation", "request_id", "deferred"] {
                    if given(field) {
                        return Some(format!(
                            "workspace_prepare cannot combine multiple workspaces with {field}."
                        ));
                    }
                }
            }
        }
        "workspace_data_reset" => {
            if let Some(error) = xor_optional("workspace", "workspaces") {
                return Some(error);
            }
            if multi("workspaces") && given("request_id") {
                return Some(
                    "workspace_data_reset cannot combine multiple workspaces with request_id."
                        .to_owned(),
                );
            }
        }
        "operation_show" => {
            if let Some(error) = xor_required("id", "ids") {
                return Some(error);
            }
            if multi("ids") && arguments["wait_ms"].as_u64().is_some_and(|ms| ms > 0) {
                return Some("operation_show cannot combine multiple ids with wait_ms.".to_owned());
            }
        }
        "operation_cancel" => {
            if let Some(error) = xor_required("id", "ids") {
                return Some(error);
            }
            if multi("ids") && given("generation") {
                return Some(
                    "operation_cancel cannot combine multiple ids with generation.".to_owned(),
                );
            }
        }
        "report_show"
        | "task_step_remove"
        | "task_step_remove_preview"
        | "task_check_remove"
        | "task_check_remove_preview"
        | "task_note_remove"
        | "task_note_remove_preview" => {
            if let Some(error) = xor_required("id", "ids") {
                return Some(error);
            }
        }
        "agent_show" => {
            if let Some(error) = xor_required("agent", "agents") {
                return Some(error);
            }
        }
        "agent_stop" => {
            if let Some(error) = xor_required("agent", "agents") {
                return Some(error);
            }
            if multi("agents") {
                for field in ["if_operation_sequence", "request_id"] {
                    if given(field) {
                        return Some(format!(
                            "agent_stop cannot combine multiple agents with {field}."
                        ));
                    }
                }
            }
        }
        "plugin_show"
        | "plugin_disable"
        | "plugin_disable_preview"
        | "plugin_reset"
        | "plugin_reset_preview" => {
            if let Some(error) = xor_required("plugin", "plugins") {
                return Some(error);
            }
        }
        "plugin_binding_remove" | "plugin_binding_remove_preview" => {
            if let Some(error) = xor_required("binding", "bindings") {
                return Some(error);
            }
        }
        "plugin_workflow_show" | "plugin_workflow_abandon" => {
            if let Some(error) = xor_required("operation", "operations") {
                return Some(error);
            }
        }
        "proxy_disconnect" => {
            if let Some(error) = xor_required("connection_id", "connection_ids") {
                return Some(error);
            }
        }
        _ => {}
    }
    let (conflicts, requirements): (Pairs, Pairs) = match name {
        "workspace_remove" => (
            &[
                ("dry_run", "keep"),
                ("dry_run", "discard_changes"),
                ("dry_run", "forget"),
                ("dry_run", "request_id"),
                ("dry_run", "no_wait"),
                ("dry_run", "allow_self_stop"),
                ("allow_self_stop", "forget"),
                ("allow_self_stop", "no_wait"),
            ],
            &[],
        ),
        "process_stop" => (
            &[
                ("execution", "workspace"),
                ("execution", "workspaces"),
                ("executions", "workspace"),
                ("executions", "workspaces"),
                ("execution", "executions"),
                ("workspace", "workspaces"),
                ("execution", "request_id"),
                ("executions", "request_id"),
                ("workspaces", "request_id"),
                ("workspaces", "allow_self_stop"),
                ("executions", "allow_self_stop"),
            ],
            &[],
        ),
        "workspace_create" => (
            &[
                ("branch", "existing_branch"),
                ("from", "existing_branch"),
                ("repo_from", "from"),
            ],
            &[],
        ),
        "workspace_prepare" => (
            &[("from", "repo_from")],
            &[("operation", "generation"), ("generation", "operation")],
        ),
        "init" => (&[("provider", "local")], &[]),
        "setup" => (
            &[
                ("remove", "agents"),
                ("remove", "servers"),
                ("remove", "select_servers"),
                ("remove", "adopt"),
                ("remove", "repair_hooks"),
                ("select", "agents"),
                ("select", "remove"),
                ("select_servers", "servers"),
            ],
            &[],
        ),
        "process_logs" => (
            &[("service", "operation"), ("execution", "operation")],
            &[
                ("execution", "target"),
                ("execution", "service"),
                ("target", "execution"),
                ("since", "execution"),
            ],
        ),
        _ => return None,
    };
    if name == "process_logs" && !given("service") && !given("operation") {
        return Some("process_logs needs service or operation.".to_owned());
    }
    // Unlike the CLI, process_stop never selects the workspace containing the server's folder.
    if name == "process_stop" {
        if !given("workspace")
            && !given("workspaces")
            && !given("execution")
            && !given("executions")
        {
            return Some(
                "process_stop needs workspace, workspaces, execution or executions.".to_owned(),
            );
        }
        if given("check_replacement") && !given("execution") && !given("executions") {
            return Some(
                "process_stop needs execution or executions when check_replacement is given."
                    .to_owned(),
            );
        }
    }
    if name == "workspace_create" && given("repo_from") && given("existing_branch") {
        return Some(
            "workspace_create cannot combine repo_from with existing_branch; pass branch with repo_from instead. Gate reuses that branch where it exists and creates it elsewhere."
                .to_owned(),
        );
    }
    if let Some((first, second)) = conflicts
        .iter()
        .find(|(first, second)| given(first) && given(second))
    {
        return Some(format!(
            "{name} cannot combine {first} with {second}; pass only one of them."
        ));
    }
    requirements
        .iter()
        .find(|(field, needed)| given(field) && !given(needed))
        .map(|(field, needed)| format!("{name} needs {needed} when {field} is given."))
}

/// Whether an argument participates in conflicts and requirements.
fn argument_given(arguments: &Value, field: &str) -> bool {
    match &arguments[field] {
        Value::Null | Value::Bool(false) => false,
        Value::Object(map) => !map.is_empty(),
        Value::Array(items) => !items.is_empty(),
        _ => true,
    }
}

/// Typed reads of schema-checked arguments.
pub(super) struct Arguments<'a>(pub(super) &'a Value);

impl Arguments<'_> {
    pub(super) fn text(&self, name: &str) -> Option<String> {
        self.0[name].as_str().map(str::to_owned)
    }

    /// A field the schema requires; empty only if the schema was bypassed.
    pub(super) fn required(&self, name: &str) -> String {
        self.text(name).unwrap_or_default()
    }

    pub(super) fn path(&self, name: &str) -> Option<PathBuf> {
        self.text(name).map(PathBuf::from)
    }

    pub(super) fn flag(&self, name: &str) -> bool {
        self.0[name].as_bool().unwrap_or(false)
    }

    pub(super) fn integer(&self, name: &str) -> Option<u64> {
        self.0[name].as_u64()
    }

    /// The `repo_from` object as the CLI's `ID=REVISION` values.
    fn repo_from(&self) -> Vec<String> {
        self.0["repo_from"]
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(id, revision)| {
                revision.as_str().map(|revision| format!("{id}={revision}"))
            })
            .collect()
    }

    pub(super) fn strings(&self, name: &str) -> Vec<String> {
        self.0[name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    }

    /// Reads either the plural array field or the singular string field as a list.
    pub(super) fn items(&self, single: &str, plural: &str) -> Vec<String> {
        let many = self.strings(plural);
        if many.is_empty() {
            self.text(single).into_iter().collect()
        } else {
            many
        }
    }
}
