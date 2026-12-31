//! Composes Shield's supported application entry points.

mod agents;
mod application;
pub mod cli;
mod diagnostics;
pub mod enforcement;
mod execution;
mod failure_cause;
mod mcp;
mod mcp_connections {
    pub(crate) use shield_policy::mcp_connections::*;
    pub(crate) mod launcher;
}
mod mcp_io;
mod review;
mod reviewer;
pub mod runtime;
mod runtime_protocol;

use shield_json as json;
#[cfg(windows)]
use shield_native::{windows_console, windows_security};
use shield_policy::{
    agent_message, evidence, http_client, layout, location, policy_files, proposal_draft,
};
pub use shield_policy::{configuration, effects, policy, shell};
#[cfg(test)]
use shield_test_support as test_support;

/// Runs the selected CLI command.
pub fn run(cli: &cli::Cli) -> std::process::ExitCode {
    if let Some(config) = &cli.config {
        // Launchers agent setup writes resolve their argument against the
        // project they serve; operator commands against their own cwd.
        let launched = matches!(cli.command, cli::PublicCommand::Internal(_))
            || cli.command.mcp_serve().is_some();
        layout::bind(
            config,
            if launched {
                layout::Base::Project
            } else {
                layout::Base::Invocation
            },
        );
    }
    if let Some(input) = cli.command.mcp_serve()
        && let Some(exit) = mcp_io::internal(input)
    {
        return exit;
    }
    #[cfg(debug_assertions)]
    if let cli::PublicCommand::Internal(command) = &cli.command
        && let cli::Command::TestInit(input) = command.as_ref()
    {
        return run_json(review::test_init::run(
            input,
            cli.cache_dir.as_deref(),
            cli.debug_log_dir.as_deref(),
        ));
    }
    if (!matches!(cli.command, cli::PublicCommand::Internal(_))
        || cli.command.mcp_serve().is_some())
        && let Err(error) = review::pack_updates::enabled()
    {
        return review::operator::startup_error(cli, &error);
    }
    // Shared so the MCP server's frame observer can outlive one borrow.
    let log = std::sync::Arc::new(diagnostics::Log::open(cli));
    let serve = cli.command.mcp_serve();
    // Internal callbacks already record fixed hook stages. They must not start
    // an asynchronous request writer whose shutdown can delay or warn on hooks.
    let operation = match (&cli.command, serve) {
        (_, Some(_)) => None,
        (cli::PublicCommand::Internal(command), None) => {
            matches!(command.as_ref(), cli::Command::Run(_)).then_some("checked_run")
        }
        _ => Some("command"),
    };
    let trace = operation.and_then(|operation| log.request("command", operation, None, None));
    let _trace_scope = trace.as_ref().map(diagnostics::trace::Request::enter);
    if !matches!(cli.command, cli::PublicCommand::Internal(_))
        && serve.is_none()
        && let Some(path) = log.path()
    {
        eprintln!("Shield debug log: {}", path.display());
    }
    let exit = match (&cli.command, serve) {
        (_, Some(input)) => mcp_io::run(cli.project.as_deref(), input, &log),
        (cli::PublicCommand::Internal(command), None) => run_internal(command, &log),
        _ => review::operator::run(cli),
    };
    log.event(
        "run_end",
        || serde_json::json!({"success":exit == std::process::ExitCode::SUCCESS}),
    );
    if let Some(trace) = &trace {
        trace.finish(if exit == std::process::ExitCode::SUCCESS {
            "success"
        } else {
            "failure"
        });
    }
    exit
}

fn run_json(result: Result<serde_json::Value, review::Error>) -> std::process::ExitCode {
    let (value, code) = result.map_or_else(
        |error| {
            (
                serde_json::json!({"schema_version":1,"error":{"code":error.code(),"message":error.to_string()}}),
                2,
            )
        },
        |value| (value, 0),
    );
    println!("{value}");
    std::process::ExitCode::from(code)
}

fn run_internal(
    command: &cli::Command,
    log: &std::sync::Arc<diagnostics::Log>,
) -> std::process::ExitCode {
    let result = match command {
        cli::Command::Mcp(_) => unreachable!("MCP launches are routed by PublicCommand::mcp_serve"),
        #[cfg(debug_assertions)]
        cli::Command::TestInit(_) => unreachable!("test-init is routed by run"),
        cli::Command::Run(input) => return execution::run(input),
        cli::Command::EnforceRequest(input) => return enforcement::protocol::run(&input.project),
        cli::Command::RuntimeRequest(input) => {
            return runtime_protocol::run(&input.project, input.timeout_ms);
        }
        cli::Command::SdkReadOpen(input) => {
            return if review::sdk_read::serve_owner(&input.project, &input.mapping_digest).is_ok() {
                std::process::ExitCode::SUCCESS
            } else {
                std::process::ExitCode::from(2)
            };
        }
        cli::Command::SdkReadClose(input) => {
            return if review::sdk_read::close(&input.project).is_ok() {
                std::process::ExitCode::SUCCESS
            } else {
                std::process::ExitCode::from(2)
            };
        }
        cli::Command::NativeHook(input) => return agents::run(input, log),
        cli::Command::McpConnect(input) => return mcp_connections::launcher::run(input),
        cli::Command::HistoryEvents(input) => {
            return run_json(review::history_events(&input.project));
        }
        cli::Command::Validate(selection) => application::validate(selection)
            .map(|value| (value, 0))
            .map_err(|error| (error.code(), error.to_string())),
        cli::Command::TestPack(input) => {
            application::test_pack(input).map_err(|error| (error.code(), error.to_string()))
        }
    };
    let (value, code) = result.unwrap_or_else(|(code, message)| (serde_json::json!({"schema_version":1,"mode":"preview","decision":"deny","error":{"code":code,"message":message}}), 2));
    println!("{value}");
    std::process::ExitCode::from(code)
}
