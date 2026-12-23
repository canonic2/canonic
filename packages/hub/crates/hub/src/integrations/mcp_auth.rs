//! Hub-held OAuth sessions for remote MCP servers: the per-user manager that
//! owns every login and its refresh, the loopback passthrough native agents
//! connect to, and the `hub mcp auth` and `hub mcp auth manager` commands.

mod access;
mod authority;
mod client;
mod commands;
mod entry;
mod home;
pub(crate) mod http;
mod key;
pub(crate) use key::valid_project_id;
mod handover;
mod launch;
mod manager;
pub(super) use canonic_connection_kit_oauth as oauth;
pub(crate) mod passthrough;
mod presence;
mod private_state;
mod private_wire;
mod protocol;
mod record;
mod relay;
mod schedule;
mod sessions;
mod settings;
mod setup;
pub(super) mod store;
mod transport;

pub(crate) use crate::integrations::mcp_auth::home::{Home, Overrides, account_home};
pub(crate) use crate::integrations::mcp_auth::setup::{helper_command, installed_hub};
use crate::integrations::mcp_options::{AuthCommand, ManagerCommand};
use anyhow::Result;

pub(crate) fn ensure_workspace_listener(port: u16, catalog: bool) -> Result<()> {
    client::available()?;
    commands::ensure_headers_listener(Some(port), catalog).map(drop)
}

pub(crate) fn workspace_publication_port(path: Option<&std::path::Path>) -> Result<u16> {
    match path {
        Some(path) => Ok(settings::Settings::load(path)?.port()),
        None => Ok(settings::DEFAULT_PORT),
    }
}

pub(crate) fn run(command: &AuthCommand, marker: Option<&std::path::Path>) -> Result<()> {
    if needs_manager(command) {
        client::available()?;
    }
    match command {
        AuthCommand::Setup(args) => setup::run(args, marker),
        AuthCommand::Logout(args) => commands::logout(args),
        AuthCommand::List(selection) => commands::list(selection),
        AuthCommand::Show(args) => commands::show(args),
        AuthCommand::Headers => commands::headers(),
        AuthCommand::Relay { address } => relay::run(address),
        AuthCommand::Manager { command } => manager_command(command),
    }
}

/// Commands whose result only a running manager can serve: setup that points
/// agents at the passthrough, and the headers helper and relay that start it. They are
/// refused up front where the manager cannot run, so setup writes no entry
/// nothing would answer. `setup --remove` restores direct URLs and stays
/// available; the other commands reach the manager themselves and report it
/// unavailable there.
fn needs_manager(command: &AuthCommand) -> bool {
    match command {
        AuthCommand::Setup(args) => !args.remove,
        AuthCommand::Headers | AuthCommand::Relay { .. } => true,
        _ => false,
    }
}

fn manager_command(command: &ManagerCommand) -> Result<()> {
    match command {
        ManagerCommand::Status(options) => commands::status(options),
        ManagerCommand::Stop(options) => commands::stop(options),
        ManagerCommand::Drain(options) => commands::drain(options),
        ManagerCommand::Serve => manager::serve(),
        ManagerCommand::Transport { bootstrap } => transport::serve(bootstrap),
        ManagerCommand::Standby { bootstrap } => handover::serve(bootstrap),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interface::cli::{Cli, Command, McpCommand};
    use clap::Parser;

    fn auth(args: &[&str]) -> AuthCommand {
        let cli = Cli::try_parse_from(["hub", "mcp", "auth"].iter().chain(args)).unwrap();
        let Command::Mcp {
            command: McpCommand::Auth { command },
        } = cli.command
        else {
            panic!("not an auth command");
        };
        command
    }

    #[test]
    fn setup_and_the_headers_helper_need_the_manager_and_remove_does_not() {
        assert!(needs_manager(&auth(&["setup", "acme"])));
        assert!(needs_manager(&auth(&[
            "setup",
            "https://mcp.example.com/mcp",
            "--name",
            "acme",
            "--dry-run",
        ])));
        assert!(needs_manager(&auth(&["headers"])));
        assert!(needs_manager(&auth(&[
            "relay",
            "http://127.0.0.1:4850/u/https/mcp.example.com/mcp"
        ])));
        assert!(!needs_manager(&auth(&["setup", "acme", "--remove"])));
        assert!(!needs_manager(&auth(&["list"])));
    }

    #[test]
    fn hub_login_bridge_and_secret_options_are_argument_errors() {
        for args in [
            vec!["hub", "mcp", "auth", "login", "acme"],
            vec![
                "hub",
                "mcp",
                "auth",
                "bridge",
                "--url",
                "https://mcp.example.com/mcp",
            ],
            vec![
                "hub",
                "mcp",
                "auth",
                "setup",
                "https://mcp.example.com/mcp",
                "--name",
                "acme",
                "--auth",
                "secret",
            ],
            vec![
                "hub",
                "mcp",
                "auth",
                "setup",
                "https://mcp.example.com/mcp",
                "--name",
                "acme",
                "--client-id",
                "1234.5678",
            ],
        ] {
            assert_eq!(Cli::try_parse_from(args).unwrap_err().exit_code(), 2);
        }
    }
}
