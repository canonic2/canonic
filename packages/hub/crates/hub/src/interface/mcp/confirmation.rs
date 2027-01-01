//! Asks the host's user before the commands the CLI confirms at a terminal.
//!
//! Each flow runs the CLI's own preview, shows it in the CLI's plain text and
//! applies exactly the previewed digest only after the host reports Accept.

use super::envelopes;
use crate::interface::cli::WorkspaceCommand;
use crate::interface::cli::{Cli, Command};
use canonic_mcp_kit::Decision;
use serde_json::{Value, json};
use std::fmt::Write as _;

/// The question before a stop or remove that may end the agent's own session.
pub(super) const SELF_STOP: &str = "This may end the agent session this tool runs in, if that session \
runs inside the selected workspace. End it?";

/// What a call needs before it may run.
pub(super) enum Step {
    /// Run the command as given.
    Run(Cli),
    /// The preview's envelope is the result: it failed or needs no confirmation.
    Done(Value),
    /// Ask with this message; on Accept run the confirmed command.
    Ask { message: String, confirmed: Cli },
}

/// Decides how `cli` proceeds, running any preview. `review` runs the preview of
/// a removal or data reset before the host confirms it.
pub(super) fn step(cli: Cli, review: &dyn Fn(&Cli) -> Value) -> Step {
    match &cli.command {
        Command::Process {
            command: crate::interface::cli::ProcessCommand::Forget { .. },
        } => forget(&cli),
        Command::Plugin {
            command:
                crate::features::plugins::api::Command::Workflow {
                    command:
                        crate::features::plugins::api::WorkflowCommand::Run { effect, .. }
                        | crate::features::plugins::api::WorkflowCommand::Resume { effect, .. },
                },
        } if !effect.dry_run => workflow(&cli),
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    removal,
                    dry_run: false,
                    ..
                },
        } if !removal.selection().is_empty() => digest(&cli, review),
        Command::Workspace {
            command: WorkspaceCommand::DataReset { .. },
        } => digest(&cli, review),
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    allow_self_stop: true,
                    dry_run: false,
                    ..
                },
        } => Step::Ask {
            message: SELF_STOP.into(),
            confirmed: cli.clone(),
        },
        _ => Step::Run(cli),
    }
}

fn forget(cli: &Cli) -> Step {
    let mut confirmed = cli.clone();
    if let Err(envelope) = pin_project(&mut confirmed) {
        return Step::Done(envelope);
    }
    let preview = crate::envelope(&confirmed);
    let data = &preview["data"];
    let Some(digest) = data["digest"]
        .as_str()
        .filter(|_| data["confirmation_required"] == true)
    else {
        return Step::Done(preview);
    };
    if let Command::Process {
        command: crate::interface::cli::ProcessCommand::Forget { confirm, .. },
    } = &mut confirmed.command
    {
        *confirm = Some(digest.to_owned());
    }
    Step::Ask {
        message: format!(
            "{}\n\nHave you handled these leftovers? Release the execution's ports and references?",
            crate::interface::output::config(data)
        ),
        confirmed,
    }
}

fn workflow(cli: &Cli) -> Step {
    use crate::features::plugins::api::{Command as Plugin, WorkflowCommand};
    let mut preview = cli.clone();
    if let Err(envelope) = pin_project(&mut preview) {
        return Step::Done(envelope);
    }
    if let Command::Plugin {
        command:
            Plugin::Workflow {
                command:
                    WorkflowCommand::Run { effect, .. } | WorkflowCommand::Resume { effect, .. },
            },
    } = &mut preview.command
    {
        effect.dry_run = true;
    }
    let envelope = crate::envelope(&preview);
    let data = &envelope["data"];
    if envelope["ok"] != true || data["dry_run"] != true {
        return Step::Done(envelope);
    }
    let operation = &data["workflow_operation"];
    let (Some(workspace), Some(digest), Ok(argv)) = (
        data["workspace_id"].as_str(),
        operation["source_digest"].as_str(),
        serde_json::from_value::<Vec<String>>(operation["argv"].clone()),
    ) else {
        return Step::Done(envelopes::failure(
            2,
            "plugin_review_unavailable",
            "The workflow review did not identify the workspace, context and program. Nothing ran.",
        ));
    };
    let mut confirmed = Cli {
        root: preview.root,
        root_explicit: true,
        ..cli.clone()
    };
    if let Command::Plugin {
        command:
            Plugin::Workflow {
                command:
                    WorkflowCommand::Run { effect, .. } | WorkflowCommand::Resume { effect, .. },
            },
    } = &mut confirmed.command
    {
        effect.reviewed_digest = Some(digest.to_owned());
        effect.reviewed_argv = Some(argv.clone());
        effect.read.workspace = Some(workspace.to_owned());
    }
    Step::Ask {
        message: format!(
            "{}\n\nRun this workflow with exactly this program and arguments?",
            crate::features::plugins::render(
                &json!({"workspace":workspace,"program_and_arguments":argv,"workflow":data["workflow_operation"]["workflow"]})
            )
        ),
        confirmed,
    }
}

/// Whether the connected MCP host is an observed client build that advertises
/// form elicitation without a usable confirmation or selection UI. Sending a
/// form to these builds either cancels silently, fails to decode the reply, or
/// hangs until the host's tool timeout.
///
/// Observed builds (retire each entry once a newer verified host version fixes
/// native form elicitation and no longer reports that `clientInfo.version`):
/// - Antigravity CLI (`1.5.1`, `1.5.28` reporting `v1.0.0`, and `1.6.4`)
/// - Gemini CLI (`0.67.0`)
pub(super) fn native_forms_unavailable(name: Option<&str>, version: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    let version = version.map(|value| value.strip_prefix('v').unwrap_or(value));
    match name {
        "antigravity-client" | "antigravity" | "antigravity-cli" | "agy" => {
            matches!(version, Some("1.0.0" | "1.5.1" | "1.6.4"))
        }
        "gemini-cli" | "gemini" => version == Some("0.67.0"),
        _ => false,
    }
}

/// The result for the user's `decision` on a confirmation for tool `name`.
pub(super) fn decide(name: &str, arguments: &Value, decision: Decision, confirmed: &Cli) -> Value {
    let version = envelopes::version(name);
    match decision {
        Decision::Accepted => crate::envelope(confirmed),
        Decision::Declined | Decision::Cancelled => {
            envelopes::success(version, json!({"cancelled_by_user": true}))
        }
        Decision::Unavailable => {
            let message = match terminal_command(name, arguments, confirmed) {
                Ok(command) => format!(
                    "This host cannot ask the user to confirm. Ask the user to run `{command}` in a terminal; nothing changed."
                ),
                Err(error) => format!(
                    "This host cannot ask the user to confirm, and the terminal command's paths could not be resolved: {error}; nothing changed."
                ),
            };
            envelopes::failure(version, "confirmation_unavailable", &message)
        }
    }
}

/// Previews a digest-confirmed command and asks when the preview requires it.
fn digest(cli: &Cli, review: &dyn Fn(&Cli) -> Value) -> Step {
    let mut confirmed = cli.clone();
    if let Err(envelope) = pin_project(&mut confirmed) {
        return Step::Done(envelope);
    }
    let preview = review(&confirmed);
    let data = &preview["data"];
    let pending = data["confirmation_required"] == true;
    let Some(digest) = data["digest"]
        .as_str()
        .filter(|_| preview["ok"] == true && pending)
    else {
        return Step::Done(preview);
    };
    if let Command::Workspace {
        command: WorkspaceCommand::Remove { removal, .. },
    } = &mut confirmed.command
    {
        if data["batch"] == true {
            removal.reviewed_batch =
                Some(crate::interface::batch::cleanup::Approval::new(data, digest).into());
        } else {
            removal.reviewed_stops = Some(super::commands::Arguments(data).strings("stops"));
        }
    }
    let pinned_workspaces: Vec<String> = if data["review_selectors"].is_array() {
        super::commands::Arguments(data).strings("review_selectors")
    } else if data["batch"] == true {
        super::commands::Arguments(data).strings("workspace_ids")
    } else {
        data["workspace_id"]
            .as_str()
            .map_or_default(|id| vec![id.to_owned()])
    };
    match &mut confirmed.command {
        Command::Workspace {
            command:
                WorkspaceCommand::Remove {
                    confirm,
                    workspace,
                    workspaces,
                    ..
                }
                | WorkspaceCommand::DataReset {
                    confirm,
                    workspace,
                    workspaces,
                    ..
                },
        } => {
            *confirm = Some(digest.to_owned());
            *workspace = pinned_workspaces;
            workspaces.clear();
        }
        _ => unreachable!("only digest-confirmed commands are previewed"),
    }
    let mut message = if data["batch"] == true {
        crate::interface::batch::render(data).0
    } else {
        crate::interface::output::cleanup_review(
            &cli.command,
            data,
            crate::interface::output::Style::plain(true),
        )
    };
    if data["batch"] != true
        && let Some(workspace) = data["workspace_id"].as_str()
        && let Some(details) =
            crate::interface::output::cleanup_command(&confirmed, &cli.command, &[workspace], true)
        && details.len() <= 4096
    {
        let _ = write!(message, "\nDetails: {details}");
    }
    message.push_str("\n\nApply exactly this change?");
    Step::Ask { message, confirmed }
}

/// Hold the project selected for the preview even if discovery changes while waiting.
pub(super) fn pin_project(cli: &mut Cli) -> Result<(), Value> {
    let project = crate::workspaces::project::locate(&cli.root, cli.root_explicit)
        .map_err(|error| envelopes::workspace_error(&error))?;
    cli.root = project.root;
    cli.root_explicit = true;
    Ok(())
}

/// The CLI command a user can run instead, for hosts that cannot ask.
fn terminal_command(name: &str, arguments: &Value, cli: &Cli) -> std::io::Result<String> {
    let field = |key: &str| {
        shell_quote(
            super::commands::Arguments(arguments)
                .text(key)
                .as_deref()
                .unwrap_or("…"),
        )
    };
    let command = match name {
        "plugin_workflow_run" | "plugin_workflow_resume" => workflow_terminal(&cli.command)?,
        "workspace_remove" | "workspace_data_reset" => {
            let workspaces = match &cli.command {
                Command::Workspace {
                    command:
                        WorkspaceCommand::Remove {
                            workspace,
                            workspaces,
                            ..
                        }
                        | WorkspaceCommand::DataReset {
                            workspace,
                            workspaces,
                            ..
                        },
                } => crate::interface::batch::combine_selectors(workspace, workspaces),
                _ => Vec::new(),
            };
            if workspaces.is_empty() {
                return Err(std::io::Error::other("reviewed workspace is missing"));
            }
            return crate::interface::output::cleanup_command(
                cli,
                &cli.command,
                &workspaces,
                false,
            )
            .ok_or_else(|| std::io::Error::other("could not resolve the cleanup command"));
        }
        "process_stop" => match arguments["execution"].as_str() {
            Some(execution) => format!(
                "process stop --execution {} --allow-self-stop",
                shell_quote(execution)
            ),
            None => format!(
                "process stop --workspace {} --allow-self-stop",
                field("workspace")
            ),
        },
        "process_forget" => format!("process forget {}", field("execution")),
        _ => name.replace('_', " "),
    };
    let root = std::path::absolute(&cli.root)?;
    Ok(format!(
        "hub --project {} {command}",
        shell_quote(&root.to_string_lossy())
    ))
}

fn workflow_terminal(command: &Command) -> std::io::Result<String> {
    use crate::features::plugins::api::{Command as Plugin, WorkflowCommand};
    let (mut command, effect, inputs) = match command {
        Command::Plugin {
            command:
                Plugin::Workflow {
                    command:
                        WorkflowCommand::Run {
                            plugin,
                            workflow,
                            effect,
                            inputs,
                        },
                },
        } => (
            format!(
                "plugin workflow run {} {}",
                shell_quote(plugin),
                shell_quote(workflow)
            ),
            effect,
            inputs,
        ),
        Command::Plugin {
            command:
                Plugin::Workflow {
                    command:
                        WorkflowCommand::Resume {
                            operation,
                            effect,
                            inputs,
                        },
                },
        } => (
            format!("plugin workflow resume {}", shell_quote(operation)),
            effect,
            inputs,
        ),
        _ => return Err(std::io::Error::other("not a workflow command")),
    };
    let _ = write!(
        command,
        " --request-id {} --timeout-ms {}",
        shell_quote(&effect.request_id),
        effect.timeout_ms
    );
    for (flag, value) in [
        ("workspace", effect.read.workspace.as_deref()),
        ("binding", effect.read.binding.as_deref()),
        (
            "if-digest",
            effect
                .reviewed_digest
                .as_deref()
                .or(effect.if_digest.as_deref()),
        ),
    ] {
        if let Some(value) = value {
            let _ = write!(command, " --{flag} {}", shell_quote(value));
        }
    }
    for input in inputs {
        let _ = write!(command, " --input {}", shell_quote(input));
    }
    Ok(command)
}

use crate::interface::output::shell_quote;
