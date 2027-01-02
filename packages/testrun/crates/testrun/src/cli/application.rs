//! CLI run acquisition, command orchestration and owned cleanup.
use super::{
    Action, AppCommand, AudioCommand, BrowserCommand, ClipboardCommand, CommandLine,
    ControlCommand, DeveloperModeCommand, DeveloperSupportCommand, MediaCommand, Mobile,
    NetworkCommand, PreviewCommand, RecordingCommand, TargetCommand, UiCommand, VolumeCommand,
};
use super::{
    arguments::{BuildCommand, Command, McpCommand, SigningCommand, TaskCommand},
    presentation::{print_result, work},
};
use crate::{
    error::{Error, Result},
    protocol,
    qa::Server,
};
use serde_json::{Value, json};

/// Runs one device command through the user's manager, on the connected
/// device `--target` names or the only connected device. Discovery and
/// `doctor` run in this process; device preparation is sent to the manager,
/// which runs it in the device's queue.
pub async fn execute(input: Mobile) -> Result<Value> {
    execute_ref(&input).await
}

pub(super) async fn execute_ref(input: &Mobile) -> Result<Value> {
    if let Some(result) = super::browser::execute(input).await {
        return result;
    }
    if let Some(result) = crate::interactive::execute(input).await {
        return result;
    }
    let owned = matches!(
        input.command,
        Action::Target(_) | Action::Doctor | Action::DeveloperMode(_) | Action::DeveloperSupport(_)
    );
    if !owned && let Some(result) = crate::managed::execute(input).await {
        return result;
    }
    let mut server = Server::new();
    server.managed = crate::managed::Client::new();
    let result = execute_owned(&mut server, input).await;
    let cleanup = server.shutdown().await;
    match (result, cleanup) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), _) => Err(error),
        (_, Err(error)) => Err(error),
    }
}

async fn execute_owned(server: &mut Server, input: &Mobile) -> Result<Value> {
    let operation = match &input.command {
        Action::Target(TargetCommand::List {
            kind,
            probe,
            compact,
            page,
            state,
        }) => {
            let mut args = page.arguments();
            args["probe"] = json!(probe);
            if let Some(state) = state {
                args["state"] = json!(state);
            }
            if let Some(kind) = kind {
                args["kind"] = json!(kind);
            }
            args["compact"] = json!(compact);
            let listed = server.call("target_list", args).await?;
            return Ok(if *compact {
                compact_targets(listed)
            } else {
                server.managed.with_held_capabilities(listed).await
            });
        }
        Action::Doctor if input.target.is_none() => return server.call("doctor", json!({})).await,
        Action::Doctor => "doctor",
        Action::DeveloperMode(DeveloperModeCommand::Reveal) => "developer_mode_reveal",
        Action::DeveloperSupport(DeveloperSupportCommand::Install) => "developer_support_install",
        _ => {
            return Err(Error::new(
                "INTERNAL",
                "This command runs through the manager",
            ));
        }
    };
    let target = input
        .target
        .as_deref()
        .ok_or_else(|| Error::invalid("--target must name the device"))?;
    server.call(operation, json!({"targetId":target})).await
}

fn compact_targets(mut value: Value) -> Value {
    // Keep the CLI's osVersion fallback and nullable unavailable field.
    for target in value["targets"].as_array_mut().into_iter().flatten() {
        if let Some(fields) = target.as_object_mut()
            && let Some(runtime) = fields.remove("runtime")
        {
            fields.entry("osVersion").or_insert(runtime);
        }
    }
    value
        .as_object_mut()
        .unwrap()
        .entry("unavailable")
        .or_insert(Value::Null);
    value
}
#[expect(
    clippy::too_many_lines,
    reason = "Top-level CLI dispatch keeps single-target validation and subcommand routing together"
)]
pub async fn run(input: CommandLine) -> Result<()> {
    validate_setup_selectors(&input)?;
    let machine = input.machine_output();
    let targets = input.targets;
    let single_target = |targets: Vec<String>| -> Result<Option<String>> {
        if targets.len() > 1 {
            return Err(Error::invalid("This command accepts at most one --target"));
        }
        Ok(targets.into_iter().next())
    };
    let no_target = |targets: &[String], command: &str| {
        if targets.is_empty() {
            return Ok(());
        }
        Err(Error::invalid(format!(
            "{command} runs on this host and takes no --target"
        )))
    };
    match input.command {
        Command::Update { check } => {
            no_target(&targets, "update")?;
            let data =
                canonic_cli_update::hosted("testrun", env!("CARGO_PKG_VERSION"), check, machine)
                    .map_err(|error| Error::new("UPDATE_FAILED", format!("{error:#}")))?;
            if machine {
                print_result(data, true, "Update")
            } else {
                super::presentation::line(canonic_cli_update::human(&data).trim_end())
            }
        }
        Command::Docs(command) => {
            single_target(targets)?;
            run_documentation(command, machine).await
        }
        Command::Init(options) => {
            single_target(targets)?;
            super::init::run(options, machine)
        }
        Command::Credential(command) => {
            no_target(&targets, "credential")?;
            super::credential::run(command, machine)
        }
        Command::Storage(command) => {
            no_target(&targets, "storage")?;
            super::storage::run(command, machine)
        }
        Command::Config {
            project,
            config,
            command,
        } => {
            single_target(targets)?;
            super::builds::config(project, config, command, machine)
        }
        Command::Project { config, command } => {
            super::projects::run(command, config, targets, machine).await
        }
        Command::Diagnostics(command) => {
            single_target(targets)?;
            super::diagnostics::run(command, machine).await
        }
        Command::Suite(command) => {
            single_target(targets)?;
            super::suites::run(command, machine).await
        }
        Command::Snapshot(command) => {
            single_target(targets)?;
            super::suites::snapshot(command, machine).await
        }
        Command::Build(command) => {
            run_build_command(command, single_target(targets)?, machine).await
        }
        Command::Setup(options) => super::setup::run_mcp(options, machine, true).await,
        Command::Mcp(McpCommand::Setup(options)) => {
            super::setup::run_mcp(options, machine, false).await
        }
        Command::Signing(SigningCommand::Setup {
            runner_team_id,
            runner_bundle_id,
            default_runner_bundle_id,
            non_interactive,
        }) => {
            single_target(targets)?;
            let bundle = match runner_bundle_id {
                Some(id) => crate::host_setup::BundleChange::Set(id),
                None if default_runner_bundle_id => crate::host_setup::BundleChange::Reset,
                None => crate::host_setup::BundleChange::Keep,
            };
            super::setup::run_signing(runner_team_id, bundle, non_interactive, machine).await
        }
        Command::Mobile(command) => {
            if targets.len() > 1 {
                run_mobile_multi(targets, command, machine).await
            } else {
                run_mobile(
                    Mobile {
                        target: targets.into_iter().next(),
                        command,
                    },
                    machine,
                )
                .await
            }
        }
        #[cfg(target_os = "macos")]
        Command::NativeIdentity(native) => {
            crate::native::worker_identity(&native.developer, &native.id)
        }
        #[cfg(not(target_os = "macos"))]
        Command::NativeIdentity(_) => Err(Error::new(
            "UNSUPPORTED_HOST",
            "Simulator identity requires macOS",
        )),
        #[cfg(target_os = "macos")]
        Command::NativeInput { native, identity } => {
            crate::native::worker_input(&native.developer, &native.id, &identity)
        }
        #[cfg(not(target_os = "macos"))]
        Command::NativeInput { .. } => Err(Error::new(
            "UNSUPPORTED_HOST",
            "Simulator input requires macOS",
        )),
        #[cfg(target_os = "macos")]
        Command::NativeSource(native) => {
            crate::native::worker_source(&native.developer, &native.id)
        }
        #[cfg(not(target_os = "macos"))]
        Command::NativeSource(_) => Err(Error::new(
            "UNSUPPORTED_HOST",
            "Simulator capture requires macOS",
        )),
        Command::Task(TaskCommand::Stop) => {
            single_target(targets)?;
            print_result(
                crate::managed::Client::new().end_task().await?,
                machine,
                "Task stop",
            )
        }
        Command::Manager { command } => print_result(
            crate::managed::manager_command(&command, &targets).await?,
            machine,
            "Manager",
        ),
        #[cfg(target_os = "macos")]
        Command::NativeVerifyVideo { path } => verify_video(&path),
        #[cfg(not(target_os = "macos"))]
        Command::NativeVerifyVideo { .. } => Err(crate::error::Error::new(
            "UNSUPPORTED_HOST",
            "Native video verification requires macOS",
        )),
        #[cfg(target_os = "macos")]
        Command::NativeAccessibility(native) => write_accessibility(&native),
        #[cfg(not(target_os = "macos"))]
        Command::NativeAccessibility(_) => Err(crate::error::Error::new(
            "UNSUPPORTED_HOST",
            "Simulator accessibility requires macOS",
        )),
        Command::Mcp(McpCommand::Serve { check }) => {
            single_target(targets)?;
            run_server(check, machine).await
        }
    }
}

async fn run_documentation(command: super::arguments::DocsCommand, machine: bool) -> Result<()> {
    let (name, args) = command.tool();
    let data = crate::documentation::call(
        name,
        &args,
        Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
    )
    .await?;
    if machine {
        print_result(data, true, "Documentation")
    } else {
        use std::io::Write as _;
        let mut data = data;
        data["next_cursor"] = data["nextCursor"].clone();
        let shown = canonic_mcp_kit::docs::human(
            &format!("testrun docs {}", name.trim_start_matches("docs_")),
            &args,
            &data,
        );
        std::io::stdout()
            .lock()
            .write_all(shown.as_bytes())
            .map_err(super::presentation::output_error)
    }
}

async fn run_build_command(
    command: BuildCommand,
    target: Option<String>,
    machine: bool,
) -> Result<()> {
    match command {
        BuildCommand::Start(options) => run_build(*options, target, machine).await,
        BuildCommand::Log {
            operation_id,
            cursor,
            limit,
        } => {
            build_operation(
                "build_log",
                build_arguments(
                    Some(operation_id),
                    None,
                    json!({"cursor":cursor,"limit":limit}),
                ),
                machine,
            )
            .await
        }
        BuildCommand::Status {
            operation_id,
            submission_id,
            limit,
            cursor,
        } => {
            let args = build_arguments(
                operation_id,
                submission_id,
                json!({"limit":limit,"cursor":cursor}),
            );
            build_operation("build_status", args, machine).await
        }
        BuildCommand::Cancel {
            operation_ids,
            submission_ids,
        } => {
            let args = if !operation_ids.is_empty() {
                let ids = crate::batch::validate_items(&operation_ids)?;
                if ids.len() == 1 {
                    json!({"operationId": ids[0]})
                } else {
                    json!({"operationIds": ids})
                }
            } else {
                let ids = crate::batch::validate_items(&submission_ids)?;
                if ids.len() == 1 {
                    json!({"submissionId": ids[0]})
                } else {
                    json!({"submissionIds": ids})
                }
            };
            if let Some(items) = crate::batch::expand_mcp("build_cancel", &args)? {
                let outcomes = crate::batch::parallel_map(items, |item_args| async move {
                    crate::managed::Client::new()
                        .call("build_cancel", item_args)
                        .await
                })
                .await;
                print_result(
                    crate::batch::envelope(outcomes),
                    machine,
                    "Build cancellation",
                )
            } else {
                build_operation("build_cancel", args, machine).await
            }
        }
    }
}

async fn run_build(
    options: super::builds::Options,
    target: Option<String>,
    machine: bool,
) -> Result<()> {
    let result = work("Build app", machine, super::builds::run(options, target)).await?;
    print_result(result, machine, "Build app")
}

async fn run_server(check: bool, machine: bool) -> Result<()> {
    if check {
        protocol::check()?;
        print_result(
            json!({"ok":true,"server":"canonic-testrun","tools":protocol::tools().listing()["tools"]}),
            machine,
            "MCP registration",
        )
    } else {
        let mut server = Server::new();
        server.managed = crate::managed::Client::new();
        protocol::serve(server).await
    }
}

fn build_arguments(
    operation_id: Option<String>,
    submission_id: Option<String>,
    mut arguments: Value,
) -> Value {
    if let Some(id) = operation_id {
        arguments["operationId"] = json!(id);
    }
    if let Some(id) = submission_id {
        arguments["submissionId"] = json!(id);
    }
    arguments
        .as_object_mut()
        .expect("arguments")
        .retain(|_, value| !value.is_null());
    arguments
}

async fn build_operation(name: &str, arguments: Value, machine: bool) -> Result<()> {
    let title = match name {
        "build_status" => "Build status",
        "build_log" => "Operation log",
        _ => "Build cancellation",
    };
    let mut client = crate::managed::Client::new();
    print_result(client.call(name, arguments).await?, machine, title)
}

#[cfg(target_os = "macos")]
fn verify_video(path: &std::path::Path) -> Result<()> {
    let result = crate::native::verify_video_track(path);
    match &result {
        Ok(value) => println!("{value}"),
        Err(error) => println!("{}", json!({"error":error})),
    }
    result?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn write_accessibility(native: &super::arguments::Native) -> Result<()> {
    use std::io::Write;
    std::io::stdout()
        .write_all(&crate::native::accessibility(
            &native.developer,
            &native.id,
        )?)
        .map_err(|_| {
            crate::error::Error::new("TRANSPORT_IO", "Cannot write accessibility response")
        })?;
    Ok(())
}

fn validate_setup_selectors(input: &CommandLine) -> Result<()> {
    if matches!(
        &input.command,
        Command::Setup(_) | Command::Mcp(McpCommand::Setup(_))
    ) && !input.targets.is_empty()
    {
        return Err(Error::invalid("Setup does not accept --target"));
    }
    Ok(())
}

#[expect(
    clippy::too_many_lines,
    reason = "Multi-target mobile CLI commands share one argument mapping and dispatch table"
)]
async fn run_mobile_multi(targets: Vec<String>, command: Action, machine: bool) -> Result<()> {
    let targets = crate::batch::validate_items(&targets)?;
    let title = operation_name(&command);
    let (name, args) = match &command {
        Action::Doctor => ("doctor", json!({"targetIds": targets})),
        Action::DeveloperMode(DeveloperModeCommand::Reveal) => {
            ("developer_mode_reveal", json!({"targetIds": targets}))
        }
        Action::DeveloperSupport(DeveloperSupportCommand::Install) => {
            ("developer_support_install", json!({"targetIds": targets}))
        }
        Action::Connect {
            program,
            engine,
            mode,
            context,
            proxy,
            android_capture,
            boot,
            window,
            control_path,
            app_id,
            setup,
            prepare_support,
            runner_team_id,
            runner_bundle_id,
            ..
        } => {
            if program.kind.is_some() || engine.is_some() {
                return Err(Error::invalid(
                    "Multiple --target flags apply only to mobile targets, not browser or program connects",
                ));
            }
            if mode.is_some() || context.is_some() || proxy.is_some() {
                return Err(Error::invalid(
                    "--mode, --context and --proxy require --engine",
                ));
            }
            let mut args = json!({"targetIds": targets, "boot": boot, "window": window, "setup": setup, "prepareSupport": prepare_support});
            for (field, value) in [
                ("androidCapture", android_capture),
                ("controlPath", control_path),
                ("appId", app_id),
                ("runnerTeamId", runner_team_id),
                ("runnerBundleId", runner_bundle_id),
            ] {
                if let Some(value) = value {
                    args[field] = json!(value);
                }
            }
            ("connect", args)
        }
        Action::Disconnect {
            save_goal: None,
            keep_root: false,
        } => ("disconnect", json!({"targetIds": targets})),
        Action::Disconnect { .. } => {
            return Err(Error::invalid(
                "--save-goal and --keep-root apply only to a single program --target",
            ));
        }
        Action::Browser(BrowserCommand::Disconnect) => {
            for target in &targets {
                if !target.starts_with(crate::browser::runtime::TARGET_PREFIX) {
                    return Err(Error::invalid(
                        "Browser disconnect takes browser: --target IDs from `testrun browser connect`",
                    ));
                }
            }
            ("browser_disconnect", json!({"targetIds": targets}))
        }
        Action::Network(NetworkCommand::Set {
            mode,
            method,
            timeout_ms,
        }) => {
            let mut args = json!({"targetIds": targets, "mode": mode});
            if let Some(method) = method {
                args["method"] = json!(method);
            }
            if let Some(timeout) = timeout_ms {
                args["timeoutMs"] = json!(timeout);
            }
            ("network_set", args)
        }
        Action::App(AppCommand::Install {
            paths,
            artifact_ref,
            replace,
            play_protect,
        }) => {
            let mut args =
                json!({"targetIds": targets, "replace": replace, "playProtect": play_protect});
            if paths.len() == 1 {
                args["path"] = json!(&paths[0]);
            } else if paths.len() > 1 {
                let raw: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                args["paths"] = json!(crate::batch::validate_items(&raw)?);
            }
            if let Some(reference) = artifact_ref {
                args["artifactRef"] = json!(reference);
            }
            ("app_install", args)
        }
        Action::App(AppCommand::Uninstall { app_ids }) => {
            let ids = crate::batch::validate_items(app_ids)?;
            let mut args = json!({"targetIds": targets});
            if ids.len() == 1 {
                args["appId"] = json!(ids[0]);
            } else {
                args["appIds"] = json!(ids);
            }
            ("app_uninstall", args)
        }
        Action::Preview(PreviewCommand::Start { format }) => {
            let mut args = json!({"targetIds": targets});
            if let Some(format) = format {
                args["format"] = json!(format);
            }
            ("preview_start", args)
        }
        Action::Recording(RecordingCommand::Start { max_duration_ms }) => {
            let mut args = json!({"targetIds": targets});
            if let Some(ms) = max_duration_ms {
                args["maxDurationMs"] = json!(ms);
            }
            ("recording_start", args)
        }
        _ => {
            return Err(Error::invalid("This command accepts at most one --target"));
        }
    };
    let mut server = Server::new();
    server.managed = crate::managed::Client::new();
    let result = if long_operation(&command) {
        work(title, machine, server.call(name, args)).await
    } else {
        server.call(name, args).await
    };
    let cleanup = server.shutdown().await;
    let value = match (result, cleanup) {
        (Ok(value), Ok(())) => value,
        (Err(error), _) => return Err(error),
        (_, Err(error)) => return Err(error),
    };
    print_result(value, machine, title)
}

async fn run_mobile(mut mobile: Mobile, machine: bool) -> Result<()> {
    if !machine
        && let Action::Target(TargetCommand::List {
            probe: false,
            compact,
            ..
        }) = &mut mobile.command
    {
        *compact = true;
    }
    let title = operation_name(&mobile.command);
    let value = if long_operation(&mobile.command) {
        work(title, machine, super::setup::execute(&mobile, machine)).await
    } else {
        super::setup::execute(&mobile, machine).await
    };
    let value = match value {
        Err(error)
            if !machine
                && error.code == "BROWSER_DOWNLOAD_REQUIRED"
                && error
                    .details
                    .as_ref()
                    .is_some_and(|details| details["dispatched"] == false) =>
        {
            use std::io::IsTerminal;
            if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
                return Err(Error::new(
                    "BROWSER_DOWNLOAD_REQUIRED",
                    format!(
                        "{} Run again with --download-runtime to continue.",
                        error.message
                    ),
                ));
            }
            let (Action::Connect {
                browser_connection, ..
            }
            | Action::Browser(BrowserCommand::Connect {
                browser_connection, ..
            })) = &mut mobile.command
            else {
                return Err(error);
            };
            let question = format!("{} Download and continue?", error.message);
            if canonic_tui_kit::runtime::prompts::choose(
                &question,
                vec!["Cancel".into(), "Download and continue".into()],
                Some(0),
            )
            .map_err(super::presentation::output_error)?
                != Some(1)
            {
                return Err(Error::new("SETUP_CANCELLED", "Browser launch cancelled."));
            }
            browser_connection.download_runtime = true;
            work(title, machine, super::setup::execute(&mobile, machine)).await?
        }
        result => result?,
    };
    if matches!(mobile.command, Action::Act { .. }) {
        super::presentation::print_keyboard_notice(&value, machine)?;
    }
    if !machine && matches!(mobile.command, Action::Doctor) && mobile.target.is_none() {
        return super::presentation::line(if value["configuration"] == "valid" {
            "Project configuration is valid. No target checked."
        } else {
            "No project configuration. Connect directly to test a target."
        });
    }
    if !machine
        && matches!(
            mobile.command,
            Action::Target(TargetCommand::List { probe: false, .. })
        )
    {
        return super::presentation::targets(&value);
    }
    if !machine
        && matches!(mobile.command, Action::Connect { .. })
        && matches!(value["kind"].as_str(), Some("command" | "terminal" | "mcp"))
    {
        return super::presentation::program(&value);
    }
    print_result(value, machine, title)
}

fn long_operation(action: &Action) -> bool {
    matches!(
        action,
        Action::Connect { .. }
            | Action::App(AppCommand::Install { .. })
            | Action::DeveloperSupport(_)
            | Action::Browser(BrowserCommand::Connect { .. })
            | Action::Wait { .. }
            | Action::Audio(_)
            | Action::Network(_)
    )
}

fn operation_name(action: &Action) -> &'static str {
    match action {
        Action::Target(TargetCommand::List { .. }) => "Targets",
        Action::Doctor => "Device readiness",
        Action::DeveloperMode(DeveloperModeCommand::Reveal) => "Developer Mode",
        Action::DeveloperSupport(DeveloperSupportCommand::Install) => "Install developer support",
        Action::Connect { .. } => "Connect",
        Action::Disconnect { .. } => "Disconnect",
        Action::Status { .. } => "Status",
        Action::Observe { .. } => "Observation",
        Action::Act { .. } => "Actions",
        Action::Cancel { .. } => "Cancel action",
        Action::Wait { .. } => "Wait for conditions",
        Action::Ui(UiCommand::Snapshot { .. }) => "Accessibility snapshot",
        Action::Ui(UiCommand::Find { .. }) => "Accessibility matches",
        Action::Ui(UiCommand::Read { .. }) => "Accessibility element",
        Action::App(AppCommand::List { .. }) => "Apps",
        Action::App(AppCommand::Install { .. }) => "Install app",
        Action::App(AppCommand::Uninstall { .. }) => "Uninstall app",
        Action::Control(ControlCommand::Status) => "Input control",
        Action::Control(ControlCommand::Acquire { .. }) => "Acquire input control",
        Action::Control(ControlCommand::Release { .. }) => "Release input control",
        Action::Audio(AudioCommand::Probe { .. }) => "Measure audio",
        Action::Media(MediaCommand::Status) => "Media status",
        Action::Media(MediaCommand::Send { .. }) => "Media command",
        Action::Volume(VolumeCommand::Set { .. }) => "Set volume",
        Action::Volume(VolumeCommand::Get { .. }) => "Volume",
        Action::Network(NetworkCommand::Set { .. }) => "Set network",
        Action::Clipboard(ClipboardCommand::Read) => "Clipboard",
        Action::Preview(PreviewCommand::Start { .. }) => "Start preview",
        Action::Preview(PreviewCommand::Status { .. }) => "Preview",
        Action::Preview(PreviewCommand::Stop { .. }) => "Stop preview",
        Action::Recording(RecordingCommand::Start { .. }) => "Start recording",
        Action::Recording(RecordingCommand::Status { .. }) => "Recording",
        Action::Recording(RecordingCommand::Stop { .. }) => "Stop recording",
        Action::Browser(BrowserCommand::List { .. }) => "Browsers",
        Action::Browser(BrowserCommand::Doctor { .. }) => "Browser readiness",
        Action::Browser(BrowserCommand::Connect { .. }) => "Prepare and connect browser",
        Action::Browser(BrowserCommand::FixtureRegister { .. }) => "Register browser fixture",
        Action::Browser(BrowserCommand::Status { .. }) => "Browser status",
        Action::Browser(BrowserCommand::Send { .. }) => "Browser request",
        Action::Browser(BrowserCommand::Cancel { .. }) => "Cancel browser operation",
        Action::Browser(BrowserCommand::Disconnect) => "Disconnect browser",
        Action::ManagedOwner { .. }
        | Action::Session { .. }
        | Action::Batch { .. }
        | Action::Close { .. } => "Retained session",
        #[cfg(target_os = "macos")]
        Action::ManagedProgram { .. }
        | Action::ManagedDevice { .. }
        | Action::ManagedBrowser { .. }
        | Action::ManagedPublish => "Manager installation and ownership",
    }
}
