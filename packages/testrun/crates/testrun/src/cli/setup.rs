//! Terminal presentation for MCP and signing setup; shared signing workflows never prompt.
use super::{Action, Mobile};
use crate::{
    error::{Error, Result},
    host_setup,
};
use serde_json::{Value, json};
use std::io::{self, IsTerminal};

pub(super) fn interactive() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

#[derive(clap::Args, Debug, Clone)]
pub(super) struct SetupOptions {
    #[command(flatten)]
    pub(super) options: crate::agent_setup::Options,
    /// Project folder to configure; defaults to the current directory.
    #[arg(long, value_name = "PATH")]
    pub(super) project: Option<std::path::PathBuf>,
}

fn setup_policy() -> crate::agent_setup::SetupPolicy {
    crate::agent_setup::SetupPolicy {
        exclusive_routes: true,
        ..crate::agent_setup::SetupPolicy::default()
    }
}

fn resolve_setup_context(
    project: Option<std::path::PathBuf>,
) -> Result<crate::agent_setup::Context> {
    match project {
        Some(path) => {
            let abs =
                std::path::absolute(&path).map_err(|e| Error::new("HOST_IO", e.to_string()))?;
            let meta = std::fs::metadata(&abs).map_err(|_| {
                Error::new(
                    "AGENT_SETUP_INVALID_SELECTION",
                    format!("Project folder does not exist: {}", abs.display()),
                )
            })?;
            if !meta.is_dir() {
                return Err(Error::new(
                    "AGENT_SETUP_INVALID_SELECTION",
                    format!("Project path is not a directory: {}", abs.display()),
                ));
            }
            let root = abs
                .canonicalize()
                .map_err(|e| Error::new("HOST_IO", e.to_string()))?;
            mcp_setup_context_at(&root, true)
        }
        None => {
            let cwd = std::env::current_dir().map_err(|e| Error::new("HOST_IO", e.to_string()))?;
            mcp_setup_context(&cwd)
        }
    }
}

pub(super) async fn run_mcp(setup: SetupOptions, machine: bool, project_setup: bool) -> Result<()> {
    let offer = project_setup && !machine && setup.options.agents.is_empty();
    let context = resolve_setup_context(setup.project)?;
    let options = setup.options;
    let result =
        tokio::task::spawn_blocking(move || register(&context, options, machine, project_setup))
            .await
            .map_err(|e| Error::new("HOST_IO", e.to_string()))?;
    let value = mcp_setup_result(result)?;
    if offer && canonic_agent_kit::offer_hub_publication(&value).map_err(mcp_setup_error)? {
        return Ok(());
    }
    if machine {
        return super::presentation::print_result(value, true, "MCP setup");
    }
    if project_setup
        && value["status"] == "unchanged"
        && value["other_scopes"].as_array().is_none_or(Vec::is_empty)
    {
        let hub = value["registrations"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["agents"] == json!(["hub"])));
        return super::presentation::line(if hub {
            "Testrun's Hub definition is current."
        } else {
            "Testrun registration is current."
        });
    }
    use std::io::Write;
    writeln!(
        std::io::stdout().lock(),
        "{}",
        crate::agent_setup::human(&value)
    )
    .map_err(super::presentation::output_error)
}

fn register(
    context: &crate::agent_setup::Context,
    options: crate::agent_setup::Options,
    machine: bool,
    project_setup: bool,
) -> crate::agent_setup::Result<Value> {
    let policy = setup_policy();
    // Only reuse a selection if Agent Kit verifies the entire plan. Detection
    // alone never authorizes a new registration, repair or permission.
    if project_setup
        && options.agents.is_empty()
        && !options.yes
        && !options.remove
        && !options.tool_permissions
        && !options.reset_tool_permissions
        && !options.dry_run
    {
        let agents = canonic_agent_kit::setup_defaults(context, &options);
        if !agents.is_empty()
            && let Ok(plan) = canonic_agent_kit::prepare_with_policy(
                context,
                &crate::agent_setup::Options {
                    agents,
                    ..options.clone()
                },
                policy,
            )
            && !plan.has_changes()
        {
            return plan.apply();
        }
    }
    let explicit_install = project_setup
        && options.yes
        && !options.agents.is_empty()
        && !options.remove
        && !options.dry_run
        && !options.tool_permissions
        && !options.reset_tool_permissions;
    let result = crate::agent_setup::run_with_policy(context, options.clone(), machine, policy);
    // An identical concurrent installer can win between planning and locking.
    // Accept only a newly verified no-op. Never retry writes or partial repairs.
    if explicit_install && matches!(result, Err(crate::agent_setup::Error::Conflict(_))) {
        use std::time::{Duration, Instant};
        // The other writer may still hold the lock between the file and receipt
        // writes. Bound the read-only reconciliation and preserve real conflicts.
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut delay = Duration::from_millis(10);
        loop {
            match canonic_agent_kit::prepare_with_policy(context, &options, policy) {
                Ok(plan) if !plan.has_changes() => match plan.apply() {
                    Err(crate::agent_setup::Error::Conflict(_)) => {}
                    verified => return verified,
                },
                Ok(_) | Err(crate::agent_setup::Error::Conflict(_)) => {}
                Err(_) => break,
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            std::thread::sleep(delay.min(remaining));
            delay = (delay * 2).min(Duration::from_millis(200));
        }
    }
    result
}

fn mcp_setup_context(root: &std::path::Path) -> Result<crate::agent_setup::Context> {
    mcp_setup_context_at(root, false)
}

fn mcp_setup_context_at(
    root: &std::path::Path,
    exact_root: bool,
) -> Result<crate::agent_setup::Context> {
    // Every Testrun tool is approved by default; the permissions page can ask instead.
    let tools = crate::catalog::catalog()
        .iter()
        .map(|tool| {
            crate::agent_setup::Tool::new(
                tool["name"].as_str().expect("tool name"),
                tool["description"].as_str().expect("tool description"),
                true,
            )
        })
        .collect();
    let context = if exact_root {
        crate::agent_setup::Context::local_at_root(
            "testrun",
            root,
            vec!["mcp".into(), "serve".into()],
        )
    } else {
        crate::agent_setup::Context::local("testrun", root, vec!["mcp".into(), "serve".into()])
    };
    let mut context = context.map_err(mcp_setup_error)?.with_tools(tools);
    context.check_arguments.push("--json".into());
    Ok(context)
}

pub(super) async fn run_signing(
    runner_team_id: Option<String>,
    bundle: host_setup::BundleChange,
    non_interactive: bool,
    machine: bool,
) -> Result<()> {
    let selection = select_default(
        runner_team_id,
        !machine && !non_interactive && interactive(),
        host_setup::inspect,
        |requested| async move { host_setup::setup(requested.as_deref(), bundle).await },
        prompt,
    )
    .await?;
    super::presentation::print_result(
        json!({"platform":"ios","signing":selection}),
        machine,
        "iOS signing setup",
    )
}

fn mcp_setup_error(error: crate::agent_setup::Error) -> Error {
    use crate::agent_setup::Error as SetupError;
    let code = match &error {
        SetupError::Invalid(_) => "AGENT_SETUP",
        SetupError::InvalidSelection(_) => "AGENT_SETUP_INVALID_SELECTION",
        SetupError::Io(_) => "AGENT_SETUP_IO",
        SetupError::Conflict(_) => "AGENT_SETUP_CONFLICT",
        SetupError::ConfirmationRequired(_) => "AGENT_SETUP_CONFIRMATION_REQUIRED",
        SetupError::CatalogCheck(_) => "AGENT_SETUP_CATALOG_CHECK",
        SetupError::Partial { .. } => "AGENT_SETUP_PARTIAL",
    };
    let mapped = Error::new(code, error.to_string());
    if let SetupError::Partial {
        completed,
        pending,
        source,
    } = error
    {
        return mapped.details(json!({
            "completed":completed,
            "pending":pending,
            "cause":mcp_setup_error(*source),
        }));
    }
    mapped
}

fn mcp_setup_result(result: crate::agent_setup::Result<Value>) -> Result<Value> {
    let value = result.map_err(mcp_setup_error)?;
    if value["cancelled_by_user"] == true {
        return Err(Error::new("SETUP_CANCELLED", "MCP setup cancelled"));
    }
    Ok(value)
}

async fn select_default<I, Inspect, S, Setup, P, Prompt>(
    requested: Option<String>,
    may_prompt: bool,
    inspect: I,
    setup: S,
    prompt: P,
) -> Result<host_setup::Selection>
where
    I: FnOnce() -> Inspect,
    Inspect: std::future::Future<Output = Result<Value>>,
    S: FnOnce(Option<String>) -> Setup,
    Setup: std::future::Future<Output = Result<host_setup::Selection>>,
    P: FnOnce(Value) -> Prompt,
    Prompt: std::future::Future<Output = Result<String>>,
{
    if let Some(team) = requested {
        setup(Some(team)).await
    } else if may_prompt {
        let report = inspect().await?;
        let teams = report["availableTeams"].as_object().unwrap();
        let saved_valid = report["savedTeamId"]
            .as_str()
            .is_some_and(|team| teams.contains_key(team));
        if !saved_valid
            && (teams.len() > 1 || !teams.is_empty() && report["savedTeamId"].is_string())
        {
            let selected = prompt(report).await?;
            setup(Some(selected)).await
        } else {
            setup(None).await
        }
    } else {
        setup(None).await
    }
}

fn needs_signing(input: &Mobile) -> bool {
    input
        .target
        .as_deref()
        .is_some_and(|target| target.starts_with("device:"))
        && matches!(
            &input.command,
            Action::Connect {
                setup: true,
                runner_team_id: None,
                ..
            } | Action::Session {
                setup: true,
                runner_team_id: None,
                ..
            }
        )
}

/// The runner owns first-use discovery, persistence and source reporting. Only
/// a refused signing selection may prompt and retry connection startup; input
/// actions and all other failures are returned without replay.
pub(super) async fn execute(input: &Mobile, machine: bool) -> Result<Value> {
    execute_with_selection(
        !machine && interactive() && needs_signing(input),
        || super::application::execute_ref(input),
        |report| async move {
            let selected = prompt(report).await?;
            host_setup::setup(Some(&selected), host_setup::BundleChange::Keep).await?;
            Ok(())
        },
    )
    .await
}

async fn execute_with_selection<F, Fut, P, Prompt>(
    may_prompt: bool,
    mut execute: F,
    select: P,
) -> Result<Value>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
    P: FnOnce(Value) -> Prompt,
    Prompt: std::future::Future<Output = Result<()>>,
{
    match execute().await {
        Err(error)
            if may_prompt
                && error.code == "SIGNING_TEAM_REQUIRED"
                && error.details.as_ref().is_some_and(|details| {
                    details["availableTeamIds"]
                        .as_array()
                        .is_some_and(|teams| teams.len() > 1)
                }) =>
        {
            select(error.details.unwrap()).await?;
            execute().await
        }
        result => result,
    }
}

async fn prompt(report: Value) -> Result<String> {
    tokio::task::spawn_blocking(move || {
        let context = prompt_context(&report);
        prompt_with(&report, |title, labels, saved| {
            choose_team(title, labels, saved, &context)
        })
    })
    .await
    .map_err(|_| Error::new("HOST_IO", "Signing selection prompt failed"))?
}

fn choose_team(
    title: &str,
    labels: Vec<String>,
    saved: Option<usize>,
    context: &str,
) -> io::Result<Option<usize>> {
    use canonic_tui_kit::{picker::Choice, runtime::prompts::choose_choices};
    let choices = labels
        .into_iter()
        .enumerate()
        .map(|(index, label)| {
            let (id, identity) = label.split_once(" — ").unwrap_or((&label, ""));
            let mut choice = Choice::new(index.to_string(), id);
            choice.detail = identity.into();
            choice.current = Some(index) == saved;
            choice
        })
        .collect();
    choose_choices(
        title,
        context,
        choices,
        saved.map(|index| index.to_string()).as_deref(),
    )?
    .map(|id| id.parse().map_err(io::Error::other))
    .transpose()
}

fn prompt_context(report: &Value) -> String {
    match report["savedTeamId"].as_str() {
        Some(team) if report["availableTeams"].get(team).is_none() => format!(
            "Saved team {team} is unavailable. Choose a replacement for this OS user or cancel to preserve it."
        ),
        Some(team) => format!(
            "Saved default: {team} (*). Applies to this OS user across projects; device preparation is separate."
        ),
        None => {
            "Choose the default for this OS user across projects. Device preparation is separate."
                .into()
        }
    }
}

fn prompt_with(
    report: &Value,
    choose: impl FnOnce(&str, Vec<String>, Option<usize>) -> io::Result<Option<usize>>,
) -> Result<String> {
    let teams = report["availableTeams"]
        .as_object()
        .ok_or_else(|| Error::new("INTERNAL", "Signing choices are unavailable"))?;
    let choices: Vec<_> = teams.keys().collect();
    let saved = choices
        .iter()
        .position(|team| Some(team.as_str()) == report["savedTeamId"].as_str());
    let labels = teams
        .iter()
        .map(|(team, name)| format!("{team} — {}", name.as_str().unwrap_or("")))
        .collect();
    let selected = choose("Choose a signing team", labels, saved).map_err(|error| {
        Error::new("HOST_IO", "Cannot display signing selection").details(json!({
            "cause": error.to_string(),
            "manualAction": "Use a cursor-capable terminal, or run testrun signing setup --runner-team-id TEAM_ID --non-interactive"
        }))
    })?;
    let selected = selected.ok_or_else(|| {
        Error::new(
            "SETUP_CANCELLED",
            "Signing setup cancelled; the saved default was preserved",
        )
    })?;
    choices
        .get(selected)
        .map(|team| (*team).clone())
        .ok_or_else(|| Error::new("INTERNAL", "Signing selection is unavailable"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host_setup::tests::Fixture;

    #[test]
    fn mcp_setup_retains_product_tool_defaults_and_json_catalog_probe() {
        let temp = tempfile::tempdir().unwrap();
        let context = mcp_setup_context(temp.path()).unwrap();
        assert_eq!(context.product, "testrun");
        assert_eq!(context.arguments, ["mcp", "serve"]);
        assert_eq!(context.check_arguments, ["--check", "--json"]);
        assert!(context.launch_command.is_none());
        for tool in crate::documentation::tools() {
            let found = context
                .tools
                .iter()
                .find(|candidate| candidate.name == tool["name"].as_str().unwrap())
                .unwrap();
            assert!(found.approved);
        }
    }

    #[test]
    fn resolve_setup_context_honors_explicit_project_and_rejects_missing_or_file() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        std::fs::create_dir(base.join(".git")).unwrap();
        let nested = base.join("apps/mobile");
        std::fs::create_dir_all(&nested).unwrap();

        let explicit = resolve_setup_context(Some(nested.clone())).unwrap();
        assert_eq!(explicit.root, nested);

        let regular_file = base.join("notes.txt");
        std::fs::write(&regular_file, "acme").unwrap();
        assert_eq!(
            resolve_setup_context(Some(regular_file)).unwrap_err().code,
            "AGENT_SETUP_INVALID_SELECTION"
        );

        let missing = base.join("does-not-exist");
        assert_eq!(
            resolve_setup_context(Some(missing)).unwrap_err().code,
            "AGENT_SETUP_INVALID_SELECTION"
        );
    }

    #[test]
    fn mcp_setup_policy_forbids_mixing_hub_and_native_agents_on_install() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let project = base.join("project");
        let hub_dir = project.join(".hub");
        std::fs::create_dir_all(&hub_dir).unwrap();
        std::fs::write(hub_dir.join("config.yml"), "schema_version: 1\n").unwrap();
        let mut context = mcp_setup_context(&project).unwrap();
        context.home = base.join("home");
        context.state = base.join("state");
        context.agent_homes.clear();

        let install = crate::agent_setup::Options {
            agents: vec!["hub".into(), "codex".into()],
            dry_run: true,
            ..Default::default()
        };
        let error = crate::agent_setup::run_with_policy(&context, install, true, setup_policy())
            .unwrap_err();
        assert_eq!(mcp_setup_error(error).code, "AGENT_SETUP_INVALID_SELECTION");

        let remove = crate::agent_setup::Options {
            agents: vec!["hub".into(), "codex".into()],
            remove: true,
            dry_run: true,
            ..Default::default()
        };
        let preview =
            crate::agent_setup::run_with_policy(&context, remove, true, setup_policy()).unwrap();
        assert_eq!(preview["operation"], "remove");
    }

    #[test]
    fn mcp_setup_maps_cancellation_and_preserves_other_results() {
        assert_eq!(
            mcp_setup_result(Ok(json!({"cancelled_by_user":true})))
                .unwrap_err()
                .code,
            "SETUP_CANCELLED"
        );
        let applied = json!({"applied":true});
        assert_eq!(mcp_setup_result(Ok(applied.clone())).unwrap(), applied);
        let error = mcp_setup_result(Err(crate::agent_setup::Error::Invalid(
            "Configuration changed".into(),
        )))
        .unwrap_err();
        assert_eq!(error.code, "AGENT_SETUP");
        assert_eq!(error.message, "Configuration changed");
    }

    #[test]
    fn mcp_setup_maps_failure_kinds_and_partial_progress() {
        use crate::agent_setup::Error as SetupError;
        for (error, code) in [
            (
                SetupError::Conflict("Edited entry".into()),
                "AGENT_SETUP_CONFLICT",
            ),
            (
                SetupError::ConfirmationRequired("Use a terminal".into()),
                "AGENT_SETUP_CONFIRMATION_REQUIRED",
            ),
            (
                SetupError::InvalidSelection("Unknown agent".into()),
                "AGENT_SETUP_INVALID_SELECTION",
            ),
            (
                SetupError::CatalogCheck("Invalid catalog".into()),
                "AGENT_SETUP_CATALOG_CHECK",
            ),
            (
                SetupError::Io(io::Error::other("Cannot read settings")),
                "AGENT_SETUP_IO",
            ),
        ] {
            assert_eq!(mcp_setup_error(error).code, code);
        }
        let error = mcp_setup_error(SetupError::Partial {
            completed: vec!["codex".into()],
            pending: vec!["qwen".into()],
            source: Box::new(SetupError::Conflict("Concurrent edit".into())),
        });
        assert_eq!(error.code, "AGENT_SETUP_PARTIAL");
        let details = error.details.unwrap();
        assert_eq!(details["completed"], json!(["codex"]));
        assert_eq!(details["pending"], json!(["qwen"]));
        assert_eq!(details["cause"]["code"], "AGENT_SETUP_CONFLICT");
        assert_eq!(details["cause"]["message"], "Concurrent edit");
    }

    #[tokio::test]
    async fn terminal_first_connection_reports_automatic_from_real_settings() {
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path(), &["ACME000001"]);
        for (source, lookups) in [("automatic", 1), ("saved", 2)] {
            let result = execute_with_selection(
                true,
                || std::future::ready(fixture.connect()),
                |_| async { panic!("A sole or saved team does not require a prompt") },
            )
            .await
            .unwrap();
            assert_eq!(result["runnerSetup"]["signing"]["source"], source);
            assert_eq!(
                result["runnerSetup"]["signing"]["runnerTeamId"],
                "ACME000001"
            );
            assert_eq!(fixture.discoveries.get(), lookups);
        }
    }

    #[tokio::test]
    async fn setup_command_selects_silently_and_reports_automatic_setup_or_saved() {
        for (may_prompt, requested, expected, lookups) in [
            (true, None, "automatic", 2),
            (false, None, "automatic", 1),
            (true, Some("ACME000001"), "setup", 1),
            (false, Some("ACME000001"), "setup", 1),
        ] {
            let root = tempfile::tempdir().unwrap();
            let fixture = Fixture::new(root.path(), &["ACME000001"]);
            let selected = select_default(
                requested.map(str::to_owned),
                may_prompt,
                || std::future::ready(fixture.inspect()),
                |requested| std::future::ready(fixture.setup(requested.as_deref())),
                |_| async { panic!("A sole team or explicit selection must not prompt") },
            )
            .await
            .unwrap();
            let result = json!({"signing":selected});
            assert_eq!(result["signing"]["source"], expected);
            assert_eq!(fixture.discoveries.get(), lookups);
            let before = std::fs::read(fixture.path()).unwrap();
            let saved = select_default(
                None,
                false,
                || async {
                    panic!("Unattended setup must not inspect to decide whether to prompt")
                },
                |requested| std::future::ready(fixture.setup(requested.as_deref())),
                |_| async { panic!("Unattended setup must not prompt") },
            )
            .await
            .unwrap();
            assert_eq!(json!(saved)["source"], "saved");
            assert_eq!(std::fs::read(fixture.path()).unwrap(), before);
        }
    }

    #[tokio::test]
    async fn setup_command_reuses_valid_team_until_explicit_replacement() {
        for (requested, team, source) in [
            (None, "ACME000001", "saved"),
            (Some("ACME000002"), "ACME000002", "setup"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let fixture = Fixture::new(root.path(), &["ACME000001", "ACME000002"]);
            fixture.setup(Some("ACME000001")).unwrap();
            let before = std::fs::read(fixture.path()).unwrap();
            #[cfg(unix)]
            let metadata = std::fs::metadata(fixture.path()).unwrap();
            let selected = select_default(
                requested.map(str::to_owned),
                true,
                || std::future::ready(fixture.inspect()),
                |requested| std::future::ready(fixture.setup(requested.as_deref())),
                |_| async { panic!("a valid saved team or explicit selection needs no picker") },
            )
            .await
            .unwrap();
            let result = json!({"signing":selected});
            assert_eq!(result["signing"]["source"], source);
            assert_eq!(result["signing"]["runnerTeamId"], team);
            if source == "saved" {
                assert_eq!(std::fs::read(fixture.path()).unwrap(), before);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::MetadataExt;
                    assert_eq!(
                        std::fs::metadata(fixture.path()).unwrap().ino(),
                        metadata.ino()
                    );
                }
            } else {
                assert_ne!(std::fs::read(fixture.path()).unwrap(), before);
            }
        }
    }

    #[tokio::test]
    async fn setup_command_can_prompt_for_replacing_an_unavailable_saved_team() {
        let root = tempfile::tempdir().unwrap();
        Fixture::new(root.path(), &["ACME000001"])
            .setup(Some("ACME000001"))
            .unwrap();
        let fixture = Fixture::new(root.path(), &["ACME000002"]);
        let selected = select_default(
            None,
            true,
            || std::future::ready(fixture.inspect()),
            |requested| std::future::ready(fixture.setup(requested.as_deref())),
            |report| {
                assert_eq!(report["savedTeamId"], "ACME000001");
                std::future::ready(prompt_with(&report, |_, _, saved| {
                    assert_eq!(saved, None);
                    Ok(Some(0))
                }))
            },
        )
        .await
        .unwrap();
        assert_eq!(json!(selected)["source"], "setup");
        assert_eq!(fixture.inspect().unwrap()["savedTeamId"], "ACME000002");
    }

    #[tokio::test]
    async fn setup_command_returns_unattended_choices_and_never_saves_on_cancel_or_inspection_failure()
     {
        for (ids, may_prompt, expected) in [
            (vec![], true, "SIGNING_TEAM_REQUIRED"),
            (
                vec!["ACME000001", "ACME000002"],
                false,
                "SIGNING_TEAM_REQUIRED",
            ),
            (vec!["ACME000001", "ACME000002"], true, "SETUP_CANCELLED"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let fixture = Fixture::new(root.path(), &ids);
            let error = select_default(
                None,
                may_prompt,
                || std::future::ready(fixture.inspect()),
                |requested| std::future::ready(fixture.setup(requested.as_deref())),
                |report| {
                    assert!(may_prompt && ids.len() > 1);
                    std::future::ready(prompt_with(&report, |_, _, _| Ok(None)))
                },
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, expected);
            assert!(!fixture.path().exists());
        }
        let root = tempfile::tempdir().unwrap();
        let fixture = Fixture::new(root.path(), &["ACME000001"]);
        fixture.setup(None).unwrap();
        std::fs::write(fixture.path(), b"invalid settings").unwrap();
        let error = select_default(
            None,
            true,
            || std::future::ready(fixture.inspect()),
            |_| async { panic!("Failed inspection must stop before setup") },
            |_| async { panic!("Failed inspection must not prompt") },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "SIGNING_PREFERENCE_INVALID");
        assert_eq!(std::fs::read(fixture.path()).unwrap(), b"invalid settings");
    }
    #[tokio::test]
    async fn successful_connections_preserve_the_runner_source_without_preflight_or_retry() {
        use std::cell::Cell;
        for source in ["automatic", "saved", "override"] {
            let calls = Cell::new(0);
            let expected =
                json!({"runnerSetup":{"signing":{"runnerTeamId":"ACME000001","source":source}}});
            let actual = execute_with_selection(
                true,
                || {
                    calls.set(calls.get() + 1);
                    std::future::ready(Ok(expected.clone()))
                },
                |_| async { panic!("Successful signing must not prompt or select again") },
            )
            .await
            .unwrap();
            assert_eq!(actual, expected);
            assert_eq!(calls.get(), 1);
        }
    }

    fn signing_choices() -> Error {
        Error::new("SIGNING_TEAM_REQUIRED", "Choose a team").details(json!({"availableTeamIds":["ACME000001","ACME000002"],"availableTeams":{"ACME000001":"Acme One","ACME000002":"Acme Two"}}))
    }

    #[tokio::test]
    async fn ambiguous_signing_prompts_then_retries_connection_exactly_once() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let prompts = Cell::new(0);
        let result = execute_with_selection(
            true,
            || {
                calls.set(calls.get() + 1);
                std::future::ready(if calls.get() == 1 {
                    Err(signing_choices())
                } else {
                    Ok(json!({"runnerSetup":{"signing":{"source":"saved"}}}))
                })
            },
            |report| {
                assert_eq!(calls.get(), 1);
                assert_eq!(
                    report["availableTeamIds"],
                    json!(["ACME000001", "ACME000002"])
                );
                prompts.set(prompts.get() + 1);
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap();
        assert_eq!(calls.get(), 2);
        assert_eq!(prompts.get(), 1);
        assert_eq!(result["runnerSetup"]["signing"]["source"], "saved");
    }

    #[tokio::test]
    async fn cancellation_unattended_use_and_other_errors_never_retry() {
        use std::cell::Cell;
        for (may_prompt, code, expected) in [
            (false, "SIGNING_TEAM_REQUIRED", "SIGNING_TEAM_REQUIRED"),
            (true, "SIGNING_TEAM_REQUIRED", "SETUP_CANCELLED"),
            (
                true,
                "SIGNING_IDENTITY_REQUIRED",
                "SIGNING_IDENTITY_REQUIRED",
            ),
            (true, "OUTCOME_UNKNOWN", "OUTCOME_UNKNOWN"),
        ] {
            let calls = Cell::new(0);
            let error = execute_with_selection(
                may_prompt,
                || {
                    calls.set(calls.get() + 1);
                    let mut error = signing_choices();
                    error.code = code.into();
                    std::future::ready(Err(error))
                },
                |_| async { Err(Error::new("SETUP_CANCELLED", "Cancelled")) },
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, expected);
            assert_eq!(calls.get(), 1);
        }
    }

    #[tokio::test]
    async fn failed_selection_retry_is_returned_without_another_prompt() {
        use std::cell::Cell;
        let calls = Cell::new(0);
        let prompts = Cell::new(0);
        let error = execute_with_selection(
            true,
            || {
                calls.set(calls.get() + 1);
                std::future::ready(Err(signing_choices()))
            },
            |_| {
                prompts.set(prompts.get() + 1);
                std::future::ready(Ok(()))
            },
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, "SIGNING_TEAM_REQUIRED");
        assert_eq!(calls.get(), 2);
        assert_eq!(prompts.get(), 1);
    }
    #[test]
    fn selection_maps_shared_picker_choices_defaults_cancellation_and_errors() {
        let report = json!({"savedTeamId":"ACME000001","availableTeams":{"ACME000001":"Acme One","ACME000002":"Acme Two"}});
        for (choice, expected) in [(0, "ACME000001"), (1, "ACME000002")] {
            assert_eq!(
                prompt_with(&report, |title, labels, saved| {
                    assert_eq!(title, "Choose a signing team");
                    assert_eq!(labels, ["ACME000001 — Acme One", "ACME000002 — Acme Two"]);
                    assert_eq!(saved, Some(0));
                    Ok(Some(choice))
                })
                .unwrap(),
                expected
            );
        }
        assert_eq!(
            prompt_with(&report, |_, _, _| Ok(None)).unwrap_err().code,
            "SETUP_CANCELLED"
        );
        assert_eq!(
            prompt_with(&report, |_, _, _| Ok(Some(2)))
                .unwrap_err()
                .code,
            "INTERNAL"
        );
        let error = prompt_with(&report, |_, _, _| {
            Err(io::Error::other("terminal unavailable"))
        })
        .unwrap_err();
        assert_eq!(error.code, "HOST_IO");
        assert_eq!(error.details.unwrap()["cause"], "terminal unavailable");
        assert_eq!(
            prompt_with(&json!({}), |_, _, _| panic!(
                "Invalid choices must not open the terminal"
            ))
            .unwrap_err()
            .code,
            "INTERNAL"
        );
        let unavailable =
            json!({"savedTeamId":"ACME000003","availableTeams":{"ACME000001":"Acme"}});
        assert_eq!(
            prompt_with(&unavailable, |_, _, saved| {
                assert_eq!(saved, None);
                Ok(None)
            })
            .unwrap_err()
            .code,
            "SETUP_CANCELLED"
        );
    }
    #[cfg(unix)]
    #[test]
    fn shared_terminal_signing_selection() {
        let Ok(mode) = std::env::var("TESTRUN_SIGNING_PROMPT_PROBE") else {
            let status = std::process::Command::new("python3")
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/fixtures/signing_prompt.py"
                ))
                .arg(std::env::current_exe().unwrap())
                .status()
                .unwrap();
            assert!(status.success());
            return;
        };
        let report = json!({
            "savedTeamId": if mode == "first" { Value::Null } else { json!("ACME000001") },
            "availableTeams": {"ACME000001":"Acme One", "ACME000002":"Acme Two"}
        });
        let result = prompt_with(&report, |title, labels, saved| {
            choose_team(title, labels, saved, &prompt_context(&report))
        });
        match mode.as_str() {
            "saved" | "rgb" | "ascii" => assert_eq!(result.unwrap(), "ACME000001"),
            "replace" | "number" | "narrow" => assert_eq!(result.unwrap(), "ACME000002"),
            "first" => assert_eq!(result.unwrap(), "ACME000001"),
            "unsupported" => assert_eq!(result.unwrap_err().code, "HOST_IO"),
            _ => assert_eq!(result.unwrap_err().code, "SETUP_CANCELLED"),
        }
    }
    #[test]
    fn only_runner_preparation_without_an_override_can_prompt() {
        use clap::Parser;
        for (args, expected) in [
            (vec!["connect", "--target", "device:Acme", "--setup"], true),
            (vec!["connect", "--target", "device:Acme"], false),
            (
                vec!["connect", "--target", "simulator:Acme", "--setup"],
                false,
            ),
            (vec!["connect", "--target", "android:Acme"], false),
            (
                vec![
                    "connect",
                    "--target",
                    "device:Acme",
                    "--setup",
                    "--runner-team-id",
                    "ACME000001",
                ],
                false,
            ),
        ] {
            let super::super::CommandLine {
                targets,
                command: super::super::arguments::Command::Mobile(command),
                ..
            } = super::super::CommandLine::try_parse_from(std::iter::once("testrun").chain(args))
                .unwrap()
            else {
                panic!("Expected mobile command");
            };
            let target = targets.into_iter().next();
            assert_eq!(needs_signing(&Mobile { target, command }), expected);
        }
    }
}
