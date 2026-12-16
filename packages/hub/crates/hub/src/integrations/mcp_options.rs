//! Options for managed MCP logins and app provisioning.

use clap::{Args, Subcommand};
use std::path::PathBuf;

pub use crate::integrations::agent_setup::Scope;

/// Hub-held OAuth session commands.
#[derive(Debug, Clone, Subcommand)]
pub enum AuthCommand {
    /// Share one remote MCP login through Hub or use --remove for each agent's own login.
    Setup(AuthSetup),
    /// Delete a server's Hub-held login and revoke its tokens; its agent entries stay.
    Logout(AuthServer),
    /// Show every Hub-held login and its refresh state.
    List(AuthList),
    /// Show one Hub-held login in detail.
    Show(AuthServer),
    /// Start the credential manager if needed and print {}; agents run this as their headers helper.
    Headers,
    /// Start the credential manager if needed and relay MCP messages to a passthrough address; agents without a headers helper run this as a stdio server.
    Relay {
        /// Passthrough address, as `hub setup` writes it.
        address: String,
    },
    /// Inspect or stop the MCP credential manager.
    Manager {
        /// Credential manager operation.
        #[command(subcommand)]
        command: ManagerCommand,
    },
}

#[derive(Debug, Clone, Args)]
pub struct AuthList {
    #[command(flatten)]
    pub selection: AuthSelection,
    #[command(flatten)]
    pub page: crate::features::pagination::Arguments,
}

/// Project or user selection shared by session commands.
#[derive(Debug, Clone, Args)]
pub struct AuthSelection {
    /// Project directory; otherwise discover from the current directory.
    #[arg(skip)]
    pub project: Option<PathBuf>,
    /// Select the project's or the user's agent configuration.
    #[arg(long, value_enum)]
    pub scope: Option<Scope>,
    /// Print one versioned JSON result.
    #[arg(skip)]
    pub json: bool,
}

/// A server key from a passthrough entry in the selected agent configuration.
#[derive(Debug, Clone, Args)]
pub struct AuthServer {
    /// Server key of a passthrough entry.
    pub server: String,
    #[command(flatten)]
    pub selection: AuthSelection,
}

/// Options for routing servers through Hub's passthrough.
#[derive(Debug, Clone, Args)]
pub struct AuthSetup {
    /// Server key to move, or the URL of a new server; omit to choose from a list.
    pub server: Option<String>,
    /// Server key for a new server given by URL.
    #[arg(long)]
    pub name: Option<String>,
    /// Agent whose configuration changes; repeat for several.
    #[arg(long, value_enum)]
    pub(crate) agent: Vec<crate::integrations::native_client::Client>,
    /// Use each agent's own login instead of a Hub-held login.
    #[arg(long)]
    pub remove: bool,
    /// Show the review without writing anything.
    #[arg(long)]
    pub dry_run: bool,
    /// Accept the review without a terminal confirmation.
    #[arg(long)]
    pub yes: bool,
    #[command(flatten)]
    pub selection: AuthSelection,
}

/// Background manager commands. None of them starts a manager.
#[derive(Debug, Clone, Subcommand)]
pub enum ManagerCommand {
    /// Show whether the manager runs and what it holds.
    Status(ManagerOptions),
    /// Stop the manager unless a request, login or token refresh is under way.
    Stop(ManagerOptions),
    /// Refuse new connections, finish requests in flight, then stop.
    Drain(ManagerOptions),
    /// Run the manager in this process.
    #[command(hide = true)]
    Serve,
    /// Private retained HTTP/TLS transport owner.
    #[command(hide = true)]
    Transport {
        #[arg(long)]
        bootstrap: PathBuf,
    },
    /// Inert private auth-manager successor.
    #[command(hide = true)]
    Standby {
        #[arg(long)]
        bootstrap: PathBuf,
    },
}

/// Output options for manager commands.
#[derive(Debug, Clone, Args)]
pub struct ManagerOptions {
    /// Print one versioned JSON result.
    #[arg(skip)]
    pub json: bool,
}

/// Provider app commands.
#[derive(Debug, Clone, Subcommand)]
pub enum AppCommand {
    /// Create a provider app after a review and write its project MCP configuration.
    Create(AppCreate),
}

/// Reviewed app-provisioning options. Secrets are accepted only through hidden input.
#[derive(Debug, Clone, Args)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Clap records the independent public CLI flags and validates their combinations"
)]
pub struct AppCreate {
    /// Installed Claude Code executable used for capability checks and OAuth.
    #[arg(long, default_value = "claude", value_name = "PATH")]
    pub claude_bin: PathBuf,
    /// Provider to provision.
    #[arg(value_parser = ["slack"])]
    pub provider: String,
    /// Project directory; otherwise discover from the current directory.
    #[arg(skip)]
    pub project: Option<PathBuf>,
    /// Stable project MCP server key. Defaults to `slack-<folder>`.
    #[arg(long)]
    pub server_key: Option<String>,
    /// Slack app name; defaults to the recorded app name or a name from the folder.
    #[arg(long)]
    pub name: Option<String>,
    /// Slack access; defaults to the recorded access or read-search.
    #[arg(long, value_enum)]
    pub(crate) preset: Option<crate::integrations::app_creation::Preset>,
    /// Preview the app and return the terminal review command without contacting Slack.
    #[arg(long)]
    pub dry_run: bool,
    /// Include redirect URLs, OAuth scopes and the publication inventory in the preview.
    #[arg(long, requires = "dry_run")]
    pub details: bool,
    /// Agent whose native configuration receives the server.
    #[arg(long, value_enum)]
    pub(crate) agent: Option<crate::integrations::native_client::Client>,
    /// Create the app and print its MCP configuration without a project or any file writes.
    #[arg(long, conflicts_with_all = ["agent", "claude_bin"])]
    pub app_only: bool,
    /// Existing app ID for recovery after an uncertain create result.
    #[arg(long)]
    pub app_id: Option<String>,
    /// Public OAuth client ID for recovery when the create response was lost.
    #[arg(long, requires = "app_id")]
    pub client_id: Option<String>,
    /// Use native browser-free OAuth and display manual addresses.
    #[arg(long)]
    pub no_browser: bool,
}

impl AppCreate {
    pub(crate) fn request(&self) -> crate::integrations::app_creation::Request {
        crate::integrations::app_creation::Request {
            project: self.project.clone(),
            server_key: self.server_key.clone(),
            name: self.name.clone(),
            preset: self.preset,
            claude_bin: (self.claude_bin != std::path::Path::new("claude"))
                .then(|| self.claude_bin.clone()),
            agent: self.agent,
            app_only: self.app_only,
            app_id: self.app_id.clone(),
            client_id: self.client_id.clone(),
            no_browser: self.no_browser,
            agent_config: None,
        }
    }
}

/// The user cancelled an interactive command; Hub exits with status 130.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Cancelled(pub(crate) &'static str);

/// Route CLI-only MCP capabilities before workspace/project runtime discovery.
pub(crate) fn dispatch(cli: &crate::interface::cli::Cli) -> Option<std::process::ExitCode> {
    use crate::interface::cli::{Command, McpCommand};
    if let Some(code) = crate::integrations::agent_config::commands::dispatch(cli) {
        return Some(code);
    }
    let result = match &cli.command {
        Command::Mcp {
            command:
                McpCommand::App {
                    command: AppCommand::Create(args),
                },
        } => {
            if cli.json && !args.dry_run {
                Err(anyhow::anyhow!(
                    "App creation requires an interactive terminal. Use --dry-run --json for the review command."
                ))
            } else if args.app_only && cli.root_explicit {
                Err(anyhow::anyhow!(
                    "--app-only writes no project configuration; omit --project"
                ))
            } else {
                let mut args = args.clone();
                args.project = cli.root_explicit.then(|| cli.root.clone());
                let request = crate::integrations::app_creation::Request {
                    agent_config: cli.agent_config.clone(),
                    ..args.request()
                };
                if args.dry_run {
                    crate::integrations::app_creation::render_preview(
                        &request,
                        args.details,
                        cli.json,
                    )
                } else {
                    crate::integrations::app_creation::run(&request, &args.claude_bin)
                }
            }
        }
        Command::Mcp {
            command: McpCommand::Auth { command },
        } => {
            let mut command = command.clone();
            match &mut command {
                AuthCommand::Setup(args) => select(cli, &mut args.selection),
                AuthCommand::Logout(args) | AuthCommand::Show(args) => {
                    select(cli, &mut args.selection);
                }
                AuthCommand::List(arguments) => select(cli, &mut arguments.selection),
                AuthCommand::Manager { command } => match command {
                    ManagerCommand::Status(options)
                    | ManagerCommand::Stop(options)
                    | ManagerCommand::Drain(options) => options.json = cli.json,
                    ManagerCommand::Serve
                    | ManagerCommand::Transport { .. }
                    | ManagerCommand::Standby { .. } => {}
                },
                AuthCommand::Headers | AuthCommand::Relay { .. } => {}
            }
            #[cfg(any(unix, windows))]
            {
                crate::integrations::mcp_auth::run(&command, cli.agent_config.as_deref())
            }
            #[cfg(not(any(unix, windows)))]
            {
                Err(anyhow::anyhow!(
                    "Managed MCP logins are unavailable on this platform"
                ))
            }
        }
        _ => return None,
    };
    Some(match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            let cancelled = error.chain().any(<dyn std::error::Error>::is::<Cancelled>);
            let paging = error.downcast_ref::<crate::workspaces::Error>();
            if cli.json {
                println!(
                    "{}",
                    serde_json::json!({"version":2,"ok":false,"error":{"code":if cancelled { "cancelled" } else { paging.map_or("mcp_error",|error|error.code.as_str()) },"context":{"message":format!("{error:#}")}}})
                );
            } else {
                eprintln!("hub: {error:#}");
            }
            std::process::ExitCode::from(if cancelled {
                130
            } else {
                paging.map_or(1, crate::workspaces::Error::exit_code)
            })
        }
    })
}

fn select(cli: &crate::interface::cli::Cli, selection: &mut AuthSelection) {
    selection.project = cli.root_explicit.then(|| cli.root.clone());
    selection.json = cli.json;
}

/// Use Hub's single-result envelope for credential commands too.
pub(crate) fn json_result(data: serde_json::Value) -> serde_json::Value {
    let mut result = serde_json::json!({"version":2,"ok":true});
    result["data"] = data;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::cli::{Cli, Command, McpCommand};
    use clap::{CommandFactory, Parser};

    #[test]
    fn remote_mcp_commands_coexist_with_hub_registration_and_workspace_commands() {
        Cli::command().debug_assert();
        assert!(matches!(
            Cli::try_parse_from(["hub", "mcp", "setup", "--dry-run"])
                .unwrap()
                .command,
            Command::Mcp {
                command: McpCommand::Setup(_)
            }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hub", "manager", "status"])
                .unwrap()
                .command,
            Command::Manager { .. }
        ));
        assert!(matches!(
            Cli::try_parse_from(["hub", "mcp", "auth", "manager", "status"])
                .unwrap()
                .command,
            Command::Mcp {
                command: McpCommand::Auth {
                    command: AuthCommand::Manager { .. }
                }
            }
        ));
    }

    #[test]
    fn global_selection_preserves_explicit_project_and_user_scope_conflict() {
        for args in [
            vec![
                "hub",
                "--project",
                "/acme",
                "--json",
                "mcp",
                "auth",
                "list",
                "--scope",
                "user",
            ],
            vec![
                "hub",
                "mcp",
                "auth",
                "list",
                "--scope",
                "user",
                "--project",
                "/acme",
                "--json",
            ],
        ] {
            let cli = Cli::try_parse_from(args).unwrap();
            let Command::Mcp {
                command:
                    McpCommand::Auth {
                        command: AuthCommand::List(mut arguments),
                    },
            } = cli.command.clone()
            else {
                panic!("auth list")
            };
            select(&cli, &mut arguments.selection);
            let selection = arguments.selection;
            assert_eq!(selection.project, Some(PathBuf::from("/acme")));
            assert!(selection.json);
            assert_eq!(selection.scope, Some(Scope::User));
        }
    }

    #[test]
    fn app_creation_has_its_own_native_executable_selection() {
        let cli = Cli::try_parse_from([
            "hub",
            "mcp",
            "app",
            "create",
            "slack",
            "--claude-bin",
            "/acme/claude",
            "--agent",
            "claude",
        ])
        .unwrap();
        let Command::Mcp {
            command:
                McpCommand::App {
                    command: AppCommand::Create(args),
                },
        } = cli.command
        else {
            panic!("app create")
        };
        assert_eq!(args.claude_bin, PathBuf::from("/acme/claude"));
        assert_eq!(
            args.request().agent,
            Some(crate::integrations::native_client::Client::Claude)
        );
    }

    #[test]
    fn app_only_refuses_agent_selection_and_a_native_executable() {
        let cli =
            Cli::try_parse_from(["hub", "mcp", "app", "create", "slack", "--app-only"]).unwrap();
        let Command::Mcp {
            command:
                McpCommand::App {
                    command: AppCommand::Create(args),
                },
        } = cli.command
        else {
            panic!("app create")
        };
        assert!(args.request().app_only);
        for flag in [["--agent", "claude"], ["--claude-bin", "/acme/claude"]] {
            let mut arguments = vec!["hub", "mcp", "app", "create", "slack", "--app-only"];
            arguments.extend(flag);
            assert_eq!(
                Cli::try_parse_from(arguments).unwrap_err().exit_code(),
                2,
                "{flag:?}"
            );
        }
        let cli = Cli::try_parse_from([
            "hub",
            "--project",
            "/acme",
            "mcp",
            "app",
            "create",
            "slack",
            "--app-only",
        ])
        .unwrap();
        assert_eq!(dispatch(&cli), Some(std::process::ExitCode::FAILURE));
    }

    #[test]
    fn unsupported_app_command_spellings_are_argument_errors() {
        for args in [
            vec!["hub", "mcp", "create-app", "slack"],
            vec!["hub", "mcp", "app", "create", "slack", "--client", "claude"],
        ] {
            assert_eq!(Cli::try_parse_from(args).unwrap_err().exit_code(), 2);
        }
    }
}
