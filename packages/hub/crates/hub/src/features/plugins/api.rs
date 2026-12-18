//! CLI and MCP normalization for the same workflow-plugin service.

use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::Value;

#[derive(Clone, Debug, Default, Args, Serialize)]
pub struct Read {
    /// Select a registered workspace; otherwise infer the current checkout.
    #[arg(long)]
    pub(crate) workspace: Option<String>,
    /// Select a binding when several belong to this plugin.
    #[arg(long)]
    pub(crate) binding: Option<String>,
}

#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// List compiled workflow and secret provider adapters without running tools.
    List {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
        #[arg(long)]
        workspace: Option<String>,
        /// Inspect this checkout-relative member root instead of configured roots.
        #[arg(long, id = "tool_root")]
        root: Option<String>,
    },
    /// Inspect one or more plugins' capabilities and selection.
    Show {
        #[arg(required = true, num_args = 1.., value_name = "PLUGIN")]
        plugins: Vec<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long, id = "tool_root")]
        root: Option<String>,
    },
    /// Enable an adapter for this project; runs no tool and publishes no agent files.
    Enable {
        plugin: String,
        /// Select tool roots relative to each workspace checkout.
        #[arg(long = "root")]
        roots: Vec<String>,
        /// Set an adapter-declared option, as KEY=VALUE.
        #[arg(long = "option")]
        options: Vec<String>,
        #[arg(long)]
        local: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Disable new plugin actions while retaining bindings and external artifacts.
    Disable {
        #[arg(required = true, num_args = 1.., value_name = "PLUGIN")]
        plugins: Vec<String>,
        #[arg(long)]
        local: bool,
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove this developer's override and restore shared selection.
    Reset {
        #[arg(required = true, num_args = 1.., value_name = "PLUGIN")]
        plugins: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Add or remove workspace bindings to external work.
    Binding {
        #[command(subcommand)]
        command: BindingCommand,
    },
    /// Read bounded external artifacts for a workspace handoff.
    Context {
        #[command(subcommand)]
        command: ContextCommand,
    },
    /// Prepare literal launch arguments and environment without executing them.
    Prepare {
        plugin: String,
        #[command(flatten)]
        read: Read,
        #[arg(long)]
        if_digest: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Run an explicitly named native tool in Hub's existing workspace terminal.
    Launch {
        plugin: String,
        #[command(flatten)]
        read: Read,
        #[arg(long)]
        if_digest: Option<String>,
        #[arg(last = true, required = true)]
        command: Vec<String>,
    },
    /// Run, resume, inspect and reconcile external workflow operations.
    Workflow {
        #[command(subcommand)]
        command: WorkflowCommand,
    },
    /// Run a finite Hub command and record its result as evidence on a task check of open work.
    Check {
        plugin: String,
        target: String,
        /// The task check that receives the evidence; marking it met stays your decision.
        #[arg(long)]
        check: String,
        #[command(flatten)]
        effect: Effect,
        #[arg(long)]
        workflow_operation: Option<String>,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum BindingCommand {
    /// Page retained workspace bindings by identity.
    List {
        #[arg(long)]
        workspace: Option<String>,
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
    },
    /// Bind a workspace to explicitly selected external work at a content revision.
    Add {
        plugin: String,
        work: String,
        #[arg(long, id = "tool_root", default_value = ".")]
        root: String,
        #[command(flatten)]
        mutation: crate::features::task::api::MutationArgs,
    },
    /// Remove one or more bindings without changing the external tool or its artifacts.
    Remove {
        #[arg(required = true, num_args = 1.., value_name = "BINDING")]
        bindings: Vec<String>,
        #[command(flatten)]
        mutation: crate::features::task::api::MutationArgs,
    },
}

#[derive(Clone, Debug, Subcommand)]
pub enum ContextCommand {
    /// List bound artifact references or read one artifact by path.
    Show {
        plugin: String,
        #[command(flatten)]
        read: Read,
        #[command(flatten)]
        artifact: ArtifactSelection,
    },
}

#[derive(Clone, Debug, Default, Args)]
pub struct ArtifactSelection {
    /// Read one artifact using its exact path from the context result.
    #[arg(long)]
    pub(crate) artifact: Option<String>,
    /// Continue the selected artifact at its returned UTF-8 byte offset.
    #[arg(long, requires = "artifact")]
    pub(crate) offset: Option<usize>,
    /// Refuse if the active source digest changed after inspection.
    #[arg(long)]
    pub(crate) if_digest: Option<String>,
}

#[derive(Clone, Debug, Args, Serialize)]
pub struct Effect {
    /// Internal confirmation guard; it does not change the caller's retry identity.
    #[arg(skip)]
    #[serde(skip)]
    pub(crate) reviewed_digest: Option<String>,
    #[arg(skip)]
    #[serde(skip)]
    pub(crate) reviewed_argv: Option<Vec<String>>,
    #[command(flatten)]
    pub(crate) read: Read,
    /// Stable operation identity; retries inspect the accepted attempt instead of rerunning it.
    #[arg(long)]
    pub(crate) request_id: String,
    #[arg(long, default_value_t = 600_000, value_parser = clap::value_parser!(u64).range(1..=3_600_000))]
    pub(crate) timeout_ms: u64,
    #[arg(long)]
    pub(crate) dry_run: bool,
    #[arg(long)]
    pub(crate) if_digest: Option<String>,
}

#[derive(Clone, Debug, Subcommand)]
pub enum WorkflowCommand {
    /// Run a selected native workflow through Hub's owned command runtime.
    Run {
        plugin: String,
        workflow: String,
        #[command(flatten)]
        effect: Effect,
        #[arg(long = "input")]
        inputs: Vec<String>,
    },
    /// Resume the exact external run associated with an earlier operation.
    Resume {
        operation: String,
        #[command(flatten)]
        effect: Effect,
        #[arg(long = "input")]
        inputs: Vec<String>,
    },
    /// Read retained workflow/check operations without starting a process.
    List {
        #[command(flatten)]
        page: crate::features::pagination::Arguments,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Inspect one or more operations, including external run and runtime references.
    Show {
        #[arg(required = true, num_args = 1.., value_name = "OPERATION")]
        operations: Vec<String>,
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Recover an accepted operation's outcome without replaying its effects.
    Reconcile {
        operation: String,
        #[arg(long)]
        workspace: Option<String>,
        /// Explicitly associate an external run when interrupted output cannot identify it.
        #[arg(long)]
        external_run: Option<String>,
    },
    /// Acknowledge one or more unresolved outcomes after their Hub executions have stopped.
    Abandon {
        #[arg(required = true, num_args = 1.., value_name = "OPERATION")]
        operations: Vec<String>,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        reason: String,
    },
}

pub(crate) fn read_only(name: &str) -> bool {
    matches!(
        name,
        "plugin_list"
            | "plugin_show"
            | "plugin_context_show"
            | "plugin_prepare"
            | "plugin_workflow_list"
            | "plugin_workflow_show"
            | "plugin_binding_list"
    )
}

#[expect(
    clippy::too_many_lines,
    reason = "One mapping keeps plugin MCP tool arguments and CLI variants aligned"
)]
pub(crate) fn tool(name: &str, value: &Value) -> Option<crate::interface::cli::Command> {
    let string = |name: &str| value[name].as_str().map(str::to_owned);
    let list_or_single = |single: &str, plural: &str| -> Vec<String> {
        if let Some(items) = value[plural].as_array() {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        } else {
            string(single).into_iter().collect()
        }
    };
    let offset = value["offset"]
        .as_u64()
        .and_then(|offset| usize::try_from(offset).ok());
    let plugin = string("plugin").unwrap_or_default();
    let read = Read {
        workspace: string("workspace"),
        binding: string("binding"),
    };
    let mutation = crate::features::task::api::MutationArgs {
        workspace: string("workspace"),
        if_revision: value["if_revision"].as_u64().unwrap_or(0),
        request_id: string("request_id"),
        preview: value["dry_run"] == true,
        preview_digest: string("preview_digest"),
        inspect: string("inspect"),
        offset,
    };
    let command = match name {
        "plugin_list" => Command::List {
            page: crate::features::pagination::Arguments::from_json(value),
            root: string("root"),
            workspace: string("workspace"),
        },
        "plugin_show" => Command::Show {
            plugins: list_or_single("plugin", "plugins"),
            root: string("root"),
            workspace: string("workspace"),
        },
        "plugin_enable" => Command::Enable {
            plugin,
            options: value["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            roots: value["roots"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            local: value["local"] == true,
            dry_run: value["dry_run"] == true,
        },
        "plugin_disable" => Command::Disable {
            plugins: list_or_single("plugin", "plugins"),
            local: value["local"] == true,
            dry_run: value["dry_run"] == true,
        },
        "plugin_reset" => Command::Reset {
            plugins: list_or_single("plugin", "plugins"),
            dry_run: value["dry_run"] == true,
        },
        "plugin_binding_add" => Command::Binding {
            command: BindingCommand::Add {
                plugin,
                work: string("work").unwrap_or_default(),
                root: string("root").unwrap_or_else(|| ".".into()),
                mutation,
            },
        },
        "plugin_binding_list" => Command::Binding {
            command: BindingCommand::List {
                workspace: string("workspace"),
                page: crate::features::pagination::Arguments::from_json(value),
            },
        },
        "plugin_binding_remove" => Command::Binding {
            command: BindingCommand::Remove {
                bindings: list_or_single("binding", "bindings"),
                mutation,
            },
        },
        "plugin_context_show" => Command::Context {
            command: ContextCommand::Show {
                plugin,
                read,
                artifact: ArtifactSelection {
                    artifact: string("artifact"),
                    offset,
                    if_digest: string("if_digest"),
                },
            },
        },
        "plugin_prepare" => Command::Prepare {
            plugin,
            read,
            if_digest: string("if_digest"),
            command: value["command"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        },
        _ => return super::operations::tool(name, value),
    };
    Some(crate::interface::cli::Command::Plugin { command })
}
