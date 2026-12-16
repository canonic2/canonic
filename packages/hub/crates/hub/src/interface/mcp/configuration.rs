//! The `setup` tool: the same preparation as `hub setup`, confirmed through
//! the host's user instead of a terminal. The tool keeps no candidate after
//! the call; a declined or unavailable confirmation writes nothing.

use super::{commands::Arguments, envelopes};
use crate::integrations::agent_config;
use crate::integrations::agent_config::commands;
use crate::integrations::agent_config::commands::{Prepared, Publication};
use crate::integrations::agent_config::publication::Environment;
use crate::integrations::agent_config::publication::unfinished::Unfinished;
use crate::integrations::agent_config::summary;
use crate::integrations::agent_setup::Scope;
use crate::interface::{
    cli::{Cli, SetupArgs},
    output::shell_quote,
};
use canonic_mcp_kit::Decision;
use serde_json::{Value, json};
use std::{fmt::Write as _, path::Path};

const INSPECTION: &str = "Call setup_preview with details: true and the same setup options.";

pub(super) fn app_preview(cli: &Cli, arguments: &Value) -> Value {
    use crate::integrations::app_creation::{Request, preview};
    let get = Arguments(arguments);
    let Ok(preset) = serde_json::from_value(arguments["preset"].clone()) else {
        return envelopes::failure(2, "invocation", "Choose read-search or collaborate");
    };
    let app_only = get.flag("app_only");
    let request = Request {
        project: (get.path("project").is_some() || (!app_only && cli.root_explicit))
            .then(|| cli.root.clone()),
        agent_config: cli.agent_config.clone(),
        server_key: get.text("server_key"),
        app_id: get.text("app_id"),
        client_id: get.text("client_id"),
        name: get.text("name"),
        preset,
        app_only,
        no_browser: get.flag("no_browser"),
        ..Request::default()
    };
    match preview(&request, get.flag("details")) {
        Ok(review) => envelopes::success(2, review),
        Err(error) => envelopes::failure(2, "app_preview_failed", &format!("{error:#}")),
    }
}

/// A review retained only by this connection's human confirmation.
pub(super) struct Setup {
    pending: Pending,
    environment: Environment,
    terminal_command: String,
}

enum Pending {
    Publish(Box<Publication>),
    Discard(Box<Unfinished>),
}

pub(super) enum Step {
    Done(Value),
    Ask { message: String, setup: Box<Setup> },
}

fn result(value: agent_config::Result<Value>) -> Value {
    match value {
        Ok(data) => envelopes::success(2, data),
        Err(error) => envelopes::failure(2, error.code(), &error.to_string()),
    }
}

fn setup_report(review: Value, details: bool) -> Value {
    let mut report = summary::report(review, details);
    if !details {
        report["inspection"] = json!(INSPECTION);
    }
    report
}

fn scope(arguments: &Value) -> Scope {
    if arguments["scope"] == "user" {
        Scope::User
    } else {
        Scope::Project
    }
}

pub(super) struct CatalogProbe {
    pub(super) probe: agent_config::catalog::Probe,
    terminal_command: String,
}

impl CatalogProbe {
    pub(super) fn prepare(cli: &Cli, arguments: &Value) -> Result<Self, Value> {
        let id = arguments["server"]
            .as_str()
            .ok_or_else(|| envelopes::failure(2, "invocation", "Specify an MCP server ID"))?;
        let probe = agent_config::catalog::Probe::prepare(
            cli,
            scope(arguments),
            id,
            arguments["agent"].as_str(),
        )
        .map_err(|error| envelopes::failure(2, error.code(), &error.to_string()))?;
        let terminal_command = probe.recovery_command();
        Ok(Self {
            probe,
            terminal_command,
        })
    }

    pub(super) fn retained_bytes(&self) -> usize {
        self.probe.retained_bytes() + self.terminal_command.len()
    }

    pub(super) fn decide(self, decision: Decision) -> Value {
        match decision {
            Decision::Accepted => result(self.probe.run()),
            Decision::Unavailable => envelopes::failure(
                2,
                "confirmation_unavailable",
                &format!(
                    "This host cannot confirm catalog discovery. Run `{}` through an authorized terminal. Nothing changed.",
                    self.terminal_command
                ),
            ),
            Decision::Declined | Decision::Cancelled => envelopes::failure(
                2,
                "approval_declined",
                "Catalog discovery was declined or cancelled. Nothing changed.",
            ),
        }
    }
}

fn args(arguments: &Value) -> SetupArgs {
    SetupArgs {
        scope: scope(arguments),
        agents: Arguments(arguments).strings("agents"),
        servers: Arguments(arguments).strings("servers"),
        remove: arguments["remove"] == true,
        adopt: arguments["adopt"] == true,
        repair_hooks: arguments["repair_hooks"] == true,
        dry_run: arguments["dry_run"] == true,
        yes: false,
        details: arguments["details"] == true,
    }
}

pub(super) fn catalog_show(cli: &Cli, arguments: &Value) -> Value {
    match arguments["server"].as_str() {
        Some(server) => result(agent_config::catalog::inspect(
            cli,
            scope(arguments),
            server,
            arguments["agent"].as_str(),
            arguments["cursor"].as_str(),
            arguments["limit"].as_u64(),
        )),
        None => envelopes::failure(2, "invocation", "Specify an MCP server ID"),
    }
}

/// The agents `select: true` offers, and those it marks by default.
pub(super) fn choice_root(
    cli: &Cli,
    arguments: &Value,
) -> Result<agent_config::layout::Root, Value> {
    commands::root_for(cli, scope(arguments))
        .map_err(|error| envelopes::failure(2, error.code(), &error.to_string()))
}

pub(super) fn choices(
    root: &agent_config::layout::Root,
    scoped: bool,
) -> Result<(Vec<String>, Vec<String>), Value> {
    let offered =
        || commands::offered(root, crate::integrations::agent_setup::detection::installed);
    let choices = if scoped {
        agent_config::publication::state::receipts(root).and_then(|(previous, receipts)| {
            if previous.is_some() {
                Ok((receipts.agents.clone(), receipts.agents))
            } else {
                offered()
            }
        })
    } else {
        offered()
    };
    choices.map_err(|error| envelopes::failure(2, error.code(), &error.to_string()))
}

pub(super) fn server_choices(root: &agent_config::layout::Root) -> Result<Vec<String>, Value> {
    agent_config::sources::Snapshot::capture(root)
        .and_then(|snapshot| agent_config::resolve::resolve(snapshot.with_hub()))
        .map(|effective| effective.servers.into_keys().collect())
        .map_err(|error| envelopes::failure(2, error.code(), &error.to_string()))
}

pub(super) fn setup(cli: &Cli, arguments: &Value, selected: bool) -> Step {
    let step = match Environment::native() {
        Ok(environment) => setup_with(
            cli,
            &args(arguments),
            environment,
            crate::integrations::agent_setup::detection::installed,
            selected,
        ),
        Err(error) => Step::Done(result(Err(error))),
    };
    if arguments["compact"] == true
        && arguments["dry_run"] == true
        && arguments["details"] != true
        && let Step::Done(value) = &step
        && value["ok"] == true
        && summary::quiet(&value["data"])
    {
        return Step::Done(envelopes::success(2, json!({"state":"unchanged"})));
    }
    step
}

fn setup_with(
    cli: &Cli,
    args: &SetupArgs,
    environment: Environment,
    installed: commands::Installed,
    selected: bool,
) -> Step {
    let pending = match commands::prepare(cli, args, &environment, installed, None) {
        Ok(Prepared::Report(review)) => {
            return Step::Done(envelopes::success(2, setup_report(review, args.details)));
        }
        Ok(Prepared::Publish(publication)) if args.dry_run => {
            return Step::Done(envelopes::success(
                2,
                setup_report(publication.review(), args.details),
            ));
        }
        Ok(Prepared::Publish(publication))
            if !(publication.requires_confirmation() || selected && publication.changes()) =>
        {
            return Step::Done(result(
                publication
                    .apply(&environment)
                    .map(|review| setup_report(review, false)),
            ));
        }
        Ok(Prepared::Discard(unfinished)) => Pending::Discard(unfinished),
        Ok(Prepared::Publish(publication)) => Pending::Publish(publication),
        Err(error) => return Step::Done(setup_failure(cli, args, error)),
    };
    Setup::ask(pending, environment, cli, args)
}

fn setup_failure(cli: &Cli, args: &SetupArgs, error: agent_config::Error) -> Value {
    let agent_config::Error::OwnedHooksRemoved { root, .. } = &error else {
        return result(Err(error));
    };
    let mut retry = json!({"adopt":true});
    if args.scope == Scope::User {
        retry["scope"] = json!("user");
    } else {
        retry["project"] = json!(root);
    }
    if !args.agents.is_empty() {
        retry["agents"] = json!(args.agents);
    }
    if !args.servers.is_empty() {
        retry["servers"] = json!(args.servers);
    }
    if args.repair_hooks {
        retry["repair_hooks"] = json!(true);
    }
    for (key, path) in [("agent_config", &cli.agent_config), ("config", &cli.config)] {
        if let Some(path) = path {
            retry[key] = json!(path);
        }
    }
    let mut failure = result(Err(error));
    failure["error"]["context"]["next"] = json!({"server":"hub","tool":"setup","arguments":retry});
    failure
}

/// Repeat the selection in a terminal for a fresh review. The command carries
/// no approval and never uses --yes on behalf of the unavailable form.
fn terminal_command(cli: &Cli, args: &SetupArgs, root: &Path, agents: &[String]) -> String {
    let mut command = if args.scope == Scope::User {
        "hub setup --scope user".to_owned()
    } else {
        format!(
            "hub --project {} setup",
            shell_quote(&root.to_string_lossy())
        )
    };
    for (flag, path) in [
        ("--agent-config", &cli.agent_config),
        ("--config", &cli.config),
    ] {
        if let Some(path) = path {
            let _ = write!(command, " {flag} {}", shell_quote(&path.to_string_lossy()));
        }
    }
    if args.remove {
        command.push_str(" --remove");
    } else {
        for agent in agents {
            let _ = write!(command, " --agent {}", shell_quote(agent));
        }
        for server in &args.servers {
            let _ = write!(command, " --server {}", shell_quote(server));
        }
        if args.adopt {
            command.push_str(" --adopt");
        }
        if args.repair_hooks {
            command.push_str(" --repair-hooks");
        }
    }
    command
}

#[cfg(test)]
mod tests;

impl Setup {
    pub(super) fn retained_bytes(&self, limit: usize) -> usize {
        self.terminal_command.len()
            + match &self.pending {
                Pending::Publish(publication) => publication.retained_bytes(limit),
                Pending::Discard(unfinished) => unfinished.retained_bytes(limit),
            }
    }

    fn ask(pending: Pending, environment: Environment, cli: &Cli, args: &SetupArgs) -> Step {
        let (message, terminal_command) = match &pending {
            Pending::Discard(unfinished) => (
                format!(
                    "{}\n\nDiscard this unfinished publication and keep the changed entries?",
                    summary::human(
                        &json!({"unfinished_publication": unfinished.review(), "inspection": INSPECTION})
                    )
                ),
                terminal_command(cli, args, &unfinished.root().path, &args.agents),
            ),
            Pending::Publish(publication) => {
                let review = publication.review();
                let question = if review["entries"].as_array().is_some_and(Vec::is_empty)
                    && review["files"].as_array().is_some_and(Vec::is_empty)
                    && review.get("creates").is_none()
                {
                    "Update only Hub's records for this agent configuration?"
                } else {
                    "Publish these agent configuration changes?"
                };
                let terminal_command = terminal_command(
                    cli,
                    args,
                    Path::new(review["root"].as_str().expect("review has a resolved root")),
                    &if args.servers.is_empty() {
                        Arguments(&review).strings("agents")
                    } else {
                        args.agents.clone()
                    },
                );
                (
                    format!(
                        "{question}\n\n{}",
                        summary::human(&setup_report(review, false))
                    ),
                    terminal_command,
                )
            }
        };
        Step::Ask {
            message,
            setup: Box::new(Self {
                pending,
                environment,
                terminal_command,
            }),
        }
    }

    pub(super) fn review_too_large(&self) -> Value {
        self.needs_review(
            "confirmation_review_too_large",
            "The setup summary exceeds this host's form limit.",
        )
    }

    pub(super) fn review_exceeds_retention(&self) -> Value {
        envelopes::failure(
            2,
            "confirmation_capacity",
            &format!(
                "This setup plan exceeds the connection's pending confirmation storage limit. Run `{}` in a terminal for a fresh review. {INSPECTION}",
                self.terminal_command
            ),
        )
    }

    fn needs_review(&self, code: &str, reason: &str) -> Value {
        envelopes::failure(
            2,
            code,
            &format!(
                "{reason} Run `{}` in a terminal to review the requested setup, or use a session with MCP confirmation prompts. {INSPECTION}",
                self.terminal_command
            ),
        )
    }

    pub(super) fn decide(self, decision: Decision) -> Value {
        match decision {
            Decision::Accepted => match self.pending {
                Pending::Publish(publication) => result((*publication).apply(&self.environment).map(|review| setup_report(review, false))),
                // Discarding is its own confirmed step; the publication that
                // follows needs a fresh review and confirmation.
                Pending::Discard(unfinished) => result((*unfinished).discard(&self.environment).map(
                    |discarded| {
                        json!({
                            "unfinished_publication": discarded,
                            "next": "Call setup again to review the publication against the current files",
                        })
                    },
                )),
            },
            Decision::Declined | Decision::Cancelled => {
                envelopes::success(2, json!({"cancelled_by_user":true}))
            }
            Decision::Unavailable => self.needs_review(
                "confirmation_unavailable",
                "The host did not provide setup confirmation.",
            ),
        }
    }
}
