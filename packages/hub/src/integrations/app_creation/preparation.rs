//! Builds the same Slack app review for the terminal, CLI preview and MCP.

use super::{Plan, Preset, Request, slack, state::Checkpoint, suggested_name, workflow};
use crate::integrations::agent_config::{
    model::Callback, publication, remote::RemoteSource, sources::Snapshot, summary,
};
use crate::integrations::{
    mcp_config::{Client, native},
    mcp_project::Project,
};
use crate::interface::output::shell_quote;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{env, fmt::Write as _};

pub(super) const URL: &str = "https://mcp.slack.com/mcp";
pub(super) const APP_SETTINGS: &str = "https://api.slack.com/apps";

pub(super) struct Prepared {
    pub(super) state: Checkpoint,
    pub(super) target: Option<Target>,
    pub(super) report: Value,
}

pub(super) struct Target {
    pub(super) project: Project,
    pub(super) saved: Option<Checkpoint>,
    pub(super) source: RemoteSource,
    pub(super) before: Snapshot,
    pub(super) publication: publication::Plan,
    pub(super) environment: publication::Environment,
    pub(super) alias: String,
}

pub(crate) fn preview(args: &Request, details: bool) -> Result<Value> {
    Ok(prepare(args, true, details)?.report)
}

pub(super) fn prepare(args: &Request, preview: bool, details: bool) -> Result<Prepared> {
    prepare_with(args, preview, details, publication::Environment::native)
}

fn suggested_key(folder_name: &str) -> String {
    let slug: String = folder_name
        .chars()
        .take(40)
        .map(|ch| {
            if ch.is_ascii_alphanumeric() {
                ch.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("slack-{slug}")
}

pub(super) fn prepare_with(
    args: &Request,
    preview: bool,
    details: bool,
    environment: impl FnOnce() -> crate::integrations::agent_config::Result<publication::Environment>,
) -> Result<Prepared> {
    ensure!(
        args.client_id.is_none() || args.app_id.is_some(),
        "Client ID recovery requires --app-id"
    );
    ensure!(
        !args.app_only
            || (args.project.is_none() && args.agent_config.is_none() && args.agent.is_none()),
        "--app-only uses the current folder for defaults; omit project, agent-config and agent"
    );
    let cwd = env::current_dir()?;
    let project = if args.app_only {
        None
    } else {
        let project = Project::discover(
            args.project.as_deref().unwrap_or(&cwd),
            args.project.is_some(),
            args.agent_config.as_deref(),
        )?;
        ensure!(
            args.agent.unwrap_or(Client::Claude) == Client::Claude
                && project.clients.contains(&Client::Claude),
            "Slack app provisioning requires Claude Code in this project; run `hub setup --agent claude`"
        );
        Some(project)
    };
    let folder = project
        .as_ref()
        .map_or(cwd.as_path(), |project| &project.root);
    let folder_name = folder
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("project");
    let key = args
        .server_key
        .clone()
        .unwrap_or_else(|| suggested_key(folder_name));
    Plan::validate_key(&key)?;
    let saved = project
        .as_ref()
        .map(|project| Checkpoint::load(&project.root, &key))
        .transpose()?
        .flatten();
    let saved_plan = saved.as_ref().map(|saved| &saved.plan);
    let port = saved_plan.map(|plan| plan.callback_port);
    // A dry-run with no checkpoint carries a placeholder only for native preflight.
    let (callback_url, callback_port) = if preview {
        let port = port.unwrap_or(1);
        (format!("http://localhost:{port}/callback"), port)
    } else {
        native::callback(Client::Claude, port)?
    };
    let plan = Plan {
        name: args.name.clone().unwrap_or_else(|| {
            saved_plan.map_or_else(|| suggested_name(folder_name), |plan| plan.name.clone())
        }),
        key,
        preset: args
            .preset
            .or_else(|| saved_plan.map(|plan| plan.preset))
            .unwrap_or(Preset::ReadSearch),
        clients: vec![Client::Claude],
        callback_url,
        callback_port,
    };
    plan.validate()?;
    let mut state = saved
        .clone()
        .unwrap_or_else(|| Checkpoint::new(plan.clone()));
    workflow::reconcile(args, &mut state)?;
    if let Some(id) = &state.app_id {
        ensure!(
            state.client_id.is_some(),
            "Get the public client ID from {APP_SETTINGS}/{id} and rerun with --app-id {id} --client-id CLIENT_ID"
        );
    }
    if state.app_id.is_some() && state.plan != plan {
        state.phase = super::state::Phase::Created;
    }
    state.plan = plan;
    let target = project
        .map(|project| target(project, saved, &state, environment()?))
        .transpose()?;
    let report = review(
        args,
        &state,
        target.as_ref(),
        preview && port.is_none(),
        details,
    );
    Ok(Prepared {
        state,
        target,
        report,
    })
}

fn target(
    project: Project,
    saved: Option<Checkpoint>,
    state: &Checkpoint,
    environment: publication::Environment,
) -> Result<Target> {
    let source = RemoteSource::read_in(&project.sources, &state.plan.key)?;
    ensure!(
        state.app_id.is_some() || saved.is_some() || !source.exists(),
        "This server key already has project configuration but no local app checkpoint; choose another --server-key or recover the existing app with --app-id and --client-id"
    );
    let (before, publication) = source.plan(
        &project.root,
        URL,
        state.client_id.as_deref().unwrap_or("pending-client-id"),
        &callback(&state.plan),
        &["claude".into()],
        &environment,
    )?;
    let review = publication.review();
    let alias = review["entries"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|entry| {
            entry["server"] == state.plan.key
                && entry["destination"] == ".mcp.json"
                && !matches!(entry["action"].as_str(), Some("remove" | "forget"))
        })
        .and_then(|entry| entry["alias"].as_str())
        .context("The app must publish an active Claude Code MCP entry")?
        .to_owned();
    Ok(Target {
        project,
        saved,
        source,
        before,
        publication,
        environment,
        alias,
    })
}

pub(super) fn callback(plan: &Plan) -> Callback {
    Callback {
        callback_url: plan.callback_url.clone(),
        callback_port: plan.callback_port,
    }
}

fn review(
    args: &Request,
    state: &Checkpoint,
    target: Option<&Target>,
    draft_port: bool,
    details: bool,
) -> Value {
    let plan = &state.plan;
    let redirects = slack::redirect_urls(plan);
    let terminal_command = command(args, plan, target);
    let publication = target.map(|target| {
        let mut report = target.publication.review();
        report["agents"] = json!(plan.clients);
        report["changed"] = json!(target.publication.changes());
        let mut report = summary::report(report, details);
        if let Some(report) = report.as_object_mut() {
            report.remove("inspection");
        }
        report
    });
    let mut report = json!({
        "provider": "slack", "operation": if state.app_id.is_some() { "verify_or_repair" } else { "create" },
        "app": plan.name, "app_id": state.app_id, "server": plan.key, "access": plan.preset,
        "access_summary": plan.preset.description(), "project": target.map(|target| &target.project.root),
        "source": target.map(|target| &target.source.path), "publication": publication,
        "redirects": {"callback": (!draft_port).then_some(&plan.callback_url), "required_count": redirects.len(),
            "existing": if state.app_id.is_some() { "keep" } else { "new_app" }},
        "next": {"action": "terminal_review", "command": terminal_command,
            "instruction": "Run the command in your terminal, review the app and enter the Slack configuration token at the hidden prompt.",
            "token_settings": APP_SETTINGS},
    });
    if details {
        report["user_scopes"] = json!(plan.preset.scopes());
        report["redirects"]["urls"] = json!(if draft_port {
            &redirects[2..]
        } else {
            &redirects[..]
        });
    }
    report
}

fn command(args: &Request, plan: &Plan, target: Option<&Target>) -> String {
    let mut command = String::from("hub");
    if let Some(target) = target {
        let _ = write!(
            command,
            " --project {}",
            shell_quote(&target.project.root.to_string_lossy())
        );
        if let Some(marker) = &args.agent_config {
            let _ = write!(
                command,
                " --agent-config {}",
                shell_quote(&marker.to_string_lossy())
            );
        }
    }
    let _ = write!(
        command,
        " mcp app create slack --server-key={} --name={} --preset={}",
        shell_quote(&plan.key),
        shell_quote(&plan.name),
        plan.preset.argument()
    );
    if args.app_only {
        command.push_str(" --app-only");
    }
    if let Some(id) = &args.app_id {
        let _ = write!(command, " --app-id={}", shell_quote(id));
    }
    if let Some(id) = &args.client_id {
        let _ = write!(command, " --client-id={}", shell_quote(id));
    }
    if let Some(path) = &args.claude_bin {
        let _ = write!(
            command,
            " --claude-bin={}",
            shell_quote(&path.to_string_lossy())
        );
    }
    if args.no_browser {
        command.push_str(" --no-browser");
    }
    command
}

pub(super) fn human(report: &Value) -> String {
    let string = |key: &str| report[key].as_str().unwrap_or("");
    let mut lines = vec![format!(
        "{} Slack app {}",
        if string("operation") == "create" {
            "Create"
        } else {
            "Verify or repair"
        },
        string("app")
    )];
    if let Some(id) = report["app_id"].as_str() {
        lines.push(format!("Existing app {id}"));
    }
    lines.push(format!("Slack access: {}", string("access_summary")));
    let redirects = &report["redirects"];
    lines.push(format!(
        "{} required redirects. Project callback: {}.",
        redirects["required_count"],
        redirects["callback"]
            .as_str()
            .unwrap_or("chosen during terminal review")
    ));
    if redirects["existing"] == "keep" {
        lines.push("Keep existing redirects and add any required URLs that are missing.".into());
    }
    if let Some(project) = report["project"].as_str() {
        lines.push(format!(
            "Publish {} to Claude Code in {project} via {}.",
            string("server"),
            string("source")
        ));
        let compact;
        let mut publication = &report["publication"];
        if publication.get("changes").is_none() {
            compact = summary::compact(publication);
            publication = &compact;
        }
        lines.extend(
            publication["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned),
        );
    } else {
        lines.push(format!(
            "Print the Claude Code entry for {}.",
            string("server")
        ));
    }
    lines.join("\n")
}
