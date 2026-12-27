//! Translate managed CLI arguments into the same manager workflows as MCP.
//! `--target` is the tool's `targetId`: a connected target. Without it a
//! command uses the only connected target.
use super::Client;
use crate::error::{Error, Result};
use serde_json::{Value, json};

#[expect(
    clippy::too_many_lines,
    reason = "One CLI dispatch maps the managed command families without acquiring separate ownership"
)]
pub(crate) async fn execute(input: &crate::cli::Mobile) -> Option<Result<Value>> {
    use crate::cli::{
        Action, AppCommand, AudioCommand, ClipboardCommand, ControlCommand, MediaCommand,
        NetworkCommand, PreviewCommand, RecordingCommand, UiCommand, VolumeCommand,
    };
    let (name, args) = match &input.command {
        Action::App(AppCommand::Install {
            paths,
            artifact_ref,
            replace,
            play_protect,
        }) => ("app_install", {
            let mut args =
                json!({"targetId":input.target,"replace":replace,"playProtect":play_protect});
            if paths.len() == 1 {
                args["path"] = json!(&paths[0]);
            } else if paths.len() > 1 {
                let raw: Vec<String> = paths
                    .iter()
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect();
                match crate::batch::validate_items(&raw) {
                    Ok(valid) => args["paths"] = json!(valid),
                    Err(error) => return Some(Err(error)),
                }
            }
            if let Some(reference) = artifact_ref {
                args["artifactRef"] = json!(reference);
            }
            args
        }),
        Action::App(AppCommand::Uninstall { app_ids }) => {
            let ids = match crate::batch::validate_items(app_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                (
                    "app_uninstall",
                    json!({"targetId":input.target,"appId":ids[0]}),
                )
            } else {
                (
                    "app_uninstall",
                    json!({"targetId":input.target,"appIds":ids}),
                )
            }
        }
        Action::ManagedOwner {
            root,
            #[cfg(target_os = "macos")]
            handover,
        } => {
            #[cfg(target_os = "macos")]
            return Some(super::host::serve(root, *handover).await);
            #[cfg(not(target_os = "macos"))]
            return Some(super::host::serve(root).await);
        }
        #[cfg(target_os = "macos")]
        Action::ManagedProgram {
            root,
            generation,
            target_id,
        }
        | Action::ManagedDevice {
            root,
            generation,
            target_id,
        }
        | Action::ManagedBrowser {
            root,
            generation,
            target_id,
        } => {
            return Some(super::retained::serve(root, *generation, target_id.clone()).await);
        }
        #[cfg(target_os = "macos")]
        Action::ManagedPublish => return Some(super::handover::publish()),
        Action::Connect { program, .. } if program.kind.is_some() => {
            if input.target.is_some() {
                return Some(Err(Error::invalid(
                    "Program connect starts a new target; drop --target",
                )));
            }
            let args = match program.arguments()? {
                Ok(args) => args,
                Err(error) => return Some(Err(error)),
            };
            return Some(Client::new().call("connect", args).await);
        }
        Action::Connect {
            engine,
            mode,
            browser_connection,
            context,
            proxy,
            media_fixtures,
            android_capture,
            boot,
            window,
            control_path,
            app_id,
            setup,
            prepare_support,
            runner_team_id,
            runner_bundle_id,
            program: _,
        } => {
            if let Some(engine) = engine {
                if input.target.is_some()
                    || *boot
                    || *window
                    || *setup
                    || *prepare_support
                    || android_capture.is_some()
                    || control_path.is_some()
                    || app_id.is_some()
                    || runner_team_id.is_some()
                    || runner_bundle_id.is_some()
                {
                    return Some(Err(Error::invalid(
                        "Browser connect takes --engine and --mode; device options are not accepted",
                    )));
                }
                let mut args =
                    json!({"engine":engine,"mode":mode.as_deref().unwrap_or("headless")});
                media_fixtures.add_to(&mut args);
                browser_connection.add_to(&mut args);
                if let Some(context) = context {
                    match serde_json::from_str::<Value>(context) {
                        Ok(context) => args["context"] = context,
                        Err(_) => return Some(Err(Error::invalid("--context must be JSON"))),
                    }
                }
                if let Some(proxy) = proxy {
                    match serde_json::from_str::<Value>(proxy) {
                        Ok(proxy) => args["proxy"] = proxy,
                        Err(_) => return Some(Err(Error::invalid("--proxy must be JSON"))),
                    }
                }
                return Some(Client::new().call("connect", args).await);
            }
            if mode.is_some() || context.is_some() || proxy.is_some() {
                return Some(Err(Error::invalid(
                    "--mode, --context and --proxy require --engine",
                )));
            }
            let mut args = json!({"targetId":input.target,"boot":boot,"window":window,"setup":setup,"prepareSupport":prepare_support});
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
        Action::Act {
            actions,
            final_only,
            profile,
            action_id,
            timeout_ms,
        } => {
            let value = match serde_json::from_str::<Value>(actions) {
                Ok(value) => value,
                Err(_) => return Some(Err(Error::invalid("Actions must be JSON"))),
            };
            if program_target(input) {
                if *final_only || profile.is_some() || action_id.is_some() || timeout_ms.is_some() {
                    return Some(Err(Error::invalid(
                        "Program act takes only the JSON actions; put timeoutMs inside MCP actions",
                    )));
                }
                let actions = if value.is_array() {
                    value
                } else {
                    json!([value])
                };
                ("act", json!({"actions":actions}))
            } else {
                let browser = input
                    .target
                    .as_deref()
                    .is_some_and(|target| target.starts_with("browser:"));
                if browser && (*final_only || profile.is_some())
                    || !browser && (action_id.is_some() || timeout_ms.is_some())
                {
                    return Some(Err(Error::invalid(
                        "Browser act takes --action-id/--timeout-ms; mobile act takes --final-only/--profile",
                    )));
                }
                let mut args = json!({"actions":if value.is_array(){value}else{json!([value])}});
                if !browser {
                    args["observeAfterEach"] = json!(!final_only);
                }
                if let Some(id) = action_id {
                    args["actionId"] = json!(id);
                }
                if let Some(timeout) = timeout_ms {
                    args["timeoutMs"] = json!(timeout);
                }
                if let Some(profile) = profile {
                    args["profile"] = json!(profile);
                }
                ("act", args)
            }
        }
        Action::Observe {
            profile,
            page,
            cursor,
            limit,
            screenshot,
        } if program_target(input) => {
            if profile.is_some() || page.is_some() {
                return Some(Err(Error::invalid(
                    "Program observe takes --cursor, --limit and --screenshot",
                )));
            }
            let mut args = json!({});
            if *screenshot {
                args["screenshot"] = json!(true);
            }
            if let Some(cursor) = cursor {
                args["cursor"] = json!(cursor);
            }
            if let Some(limit) = limit {
                args["limit"] = json!(limit);
            }
            ("observe", args)
        }
        Action::Observe {
            screenshot: true, ..
        } => {
            return Some(Err(Error::invalid(
                "--screenshot needs a terminal or command --target",
            )));
        }
        Action::Observe {
            cursor: Some(_), ..
        }
        | Action::Observe { limit: Some(_), .. } => {
            return Some(Err(Error::invalid(
                "--cursor and --limit need a program --target",
            )));
        }
        Action::Observe { profile, page, .. } => {
            let mut args = profile
                .as_ref()
                .map_or(json!({}), |profile| json!({"profile":profile}));
            if let Some(page) = page {
                match serde_json::from_str::<Value>(page) {
                    Ok(page) => args["page"] = page,
                    Err(_) => return Some(Err(Error::invalid("--page must be a JSON reference"))),
                }
            }
            ("observe", args)
        }
        Action::Ui(UiCommand::Snapshot {
            scope,
            allow_partial,
            page,
        }) => ("ui_snapshot", {
            let mut args = json!({"scope":scope.value(),"allowPartial":allow_partial});
            page.add_to(&mut args);
            args
        }),
        Action::Ui(UiCommand::Find {
            identifier,
            role,
            label,
            page,
            scope,
            allow_partial,
        }) => {
            let query = crate::cli::find_query(identifier.clone(), role.clone(), label.clone());
            ("ui_find", {
                let mut args =
                    json!({"scope":scope.value(),"query":query,"allowPartial":allow_partial});
                page.add_to(&mut args);
                args
            })
        }
        Action::Ui(UiCommand::Read {
            element,
            allow_partial,
        }) => {
            let element = match serde_json::from_str::<Value>(element) {
                Ok(value) => value,
                Err(_) => return Some(Err(Error::invalid("The element must be JSON"))),
            };
            (
                "ui_read",
                json!({"element":element,"allowPartial":allow_partial}),
            )
        }
        Action::Wait {
            conditions,
            timeout_ms,
            allow_partial,
        } if program_target(input) => {
            let Ok(Value::Object(mut args)) = serde_json::from_str::<Value>(conditions) else {
                return Some(Err(Error::invalid(
                    "A program wait takes one JSON object, such as {\"text\":\"Ready\"}",
                )));
            };
            if *allow_partial {
                return Some(Err(Error::invalid(
                    "--allow-partial applies to device waits",
                )));
            }
            args.insert("timeoutMs".into(), json!(timeout_ms.max(&1)));
            ("wait", Value::Object(args))
        }
        Action::Wait { timeout_ms, .. } if *timeout_ms > 30_000 => {
            return Some(Err(Error::invalid(
                "Device waits take --timeout-ms up to 30000",
            )));
        }
        Action::Wait {
            conditions,
            timeout_ms,
            allow_partial,
        } => {
            let conditions = match serde_json::from_str::<Value>(conditions) {
                Ok(value) => value,
                Err(_) => return Some(Err(Error::invalid("Conditions must be a JSON array"))),
            };
            (
                "wait",
                json!({"conditions":conditions,"timeoutMs":timeout_ms,"allowPartial":allow_partial}),
            )
        }
        Action::App(AppCommand::List { all, name, page }) => {
            let mut args = json!({"all":all});
            page.add_to(&mut args);
            if let Some(name) = name {
                args["name"] = json!({"text":name,"mode":"substring"});
            }
            ("app_list", args)
        }
        Action::Clipboard(ClipboardCommand::Read) => ("clipboard_read", json!({})),
        Action::Preview(PreviewCommand::Start { format }) => (
            "preview_start",
            format
                .as_ref()
                .map_or(json!({}), |format| json!({"format":format})),
        ),
        Action::Preview(PreviewCommand::Status { preview_ids }) => {
            let ids = match crate::batch::validate_items(preview_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                ("preview_status", json!({"previewId":ids[0]}))
            } else {
                ("preview_status", json!({"previewIds":ids}))
            }
        }
        Action::Preview(PreviewCommand::Stop { preview_ids }) => {
            let ids = match crate::batch::validate_items(preview_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                ("preview_stop", json!({"previewId":ids[0]}))
            } else {
                ("preview_stop", json!({"previewIds":ids}))
            }
        }
        Action::Recording(RecordingCommand::Start { max_duration_ms }) => (
            "recording_start",
            max_duration_ms.map_or(json!({}), |ms| json!({"maxDurationMs":ms})),
        ),
        Action::Recording(RecordingCommand::Status { recording_ids }) => {
            let ids = match crate::batch::validate_items(recording_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                ("recording_status", json!({"recordingId":ids[0]}))
            } else {
                ("recording_status", json!({"recordingIds":ids}))
            }
        }
        Action::Recording(RecordingCommand::Stop { recording_ids }) => {
            let ids = match crate::batch::validate_items(recording_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                ("recording_stop", json!({"recordingId":ids[0]}))
            } else {
                ("recording_stop", json!({"recordingIds":ids}))
            }
        }
        Action::Status {
            page,
            action_id,
            wait_ms,
            include_details,
            history,
            endpoint: None,
            command_id: None,
        } => {
            let mut args = action_id
                .as_ref()
                .map_or(json!({}), |id| json!({"actionId":id}));
            page.add_to(&mut args);
            if let Some(wait) = wait_ms {
                args["waitMs"] = json!(wait);
            }
            if *include_details {
                args["includeDetails"] = json!(true);
            }
            if *history {
                args["history"] = json!(true);
            }
            ("status", args)
        }
        Action::Cancel { action_ids } => {
            let ids = match crate::batch::validate_items(action_ids) {
                Ok(ids) => ids,
                Err(error) => return Some(Err(error)),
            };
            if ids.len() == 1 {
                ("cancel", json!({"actionId":ids[0]}))
            } else {
                ("cancel", json!({"actionIds":ids}))
            }
        }
        Action::Disconnect {
            save_goal,
            keep_root,
        } if program_target(input) => {
            let mut args = json!({"keepRoot":keep_root});
            if let Some(path) = save_goal {
                args["saveGoal"] = json!(path);
            }
            ("disconnect", args)
        }
        Action::Disconnect {
            save_goal: None,
            keep_root: false,
        } => ("disconnect", json!({})),
        Action::Disconnect { .. } => {
            return Some(Err(Error::invalid(
                "--save-goal and --keep-root need a program --target",
            )));
        }
        Action::Control(ControlCommand::Status) => ("control_status", json!({})),
        Action::Control(ControlCommand::Acquire {
            page,
            owner,
            viewer_id,
            expected_version,
        }) => {
            let mut args = json!({"owner":owner,"expectedVersion":expected_version});
            if let Some(page) = page {
                match serde_json::from_str::<Value>(page) {
                    Ok(page) => args["page"] = page,
                    Err(_) => return Some(Err(Error::invalid("--page must be a JSON reference"))),
                }
            }
            if let Some(viewer) = viewer_id {
                args["viewerId"] = json!(viewer);
            }
            ("control_acquire", args)
        }
        Action::Control(ControlCommand::Release { expected_version }) => (
            "control_release",
            json!({"expectedVersion":expected_version}),
        ),
        Action::Audio(AudioCommand::Probe {
            duration_ms,
            retain_clip,
            accept_route_change,
        }) => {
            let mut args = json!({"durationMs":duration_ms,"retainClip":retain_clip});
            if *accept_route_change {
                args["acceptRouteChange"] = json!(true);
            }
            ("audio_probe", args)
        }
        Action::Media(MediaCommand::Status) => ("media_status", json!({})),
        Action::Media(MediaCommand::Send {
            command,
            media_session,
            system_player: _,
            observe_for_ms,
        }) => {
            let mut args = json!({"command":command,"destination":destination(media_session.as_ref(), "system_player")});
            if let Some(window) = observe_for_ms {
                args["observeForMs"] = json!(window);
            }
            ("media_send", args)
        }
        Action::Volume(VolumeCommand::Get { media_session }) => (
            "volume_get",
            json!({"destination":destination(media_session.as_ref(), "music_stream")}),
        ),
        Action::Volume(VolumeCommand::Set {
            media_session,
            value,
            adjust,
            observe_for_ms,
        }) => {
            let mut args =
                json!({"destination":destination(media_session.as_ref(), "music_stream")});
            if let Some(value) = value {
                args["value"] = json!(value);
            }
            if let Some(adjust) = adjust {
                args["adjust"] = json!(adjust);
            }
            if let Some(window) = observe_for_ms {
                args["observeForMs"] = json!(window);
            }
            ("volume_set", args)
        }
        Action::Network(NetworkCommand::Set {
            mode,
            method,
            timeout_ms,
        }) => {
            let mut args = json!({"mode":mode});
            if let Some(method) = method {
                args["method"] = json!(method);
            }
            if let Some(timeout) = timeout_ms {
                args["timeoutMs"] = json!(timeout);
            }
            ("network_set", args)
        }
        _ => return None,
    };
    let mut args = args;
    if let Some(target) = &input.target {
        args["targetId"] = json!(target);
    }
    if let Some(map) = args.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    match crate::batch::expand_mcp(name, &args) {
        Err(error) => return Some(Err(error)),
        Ok(Some(items)) => {
            let outcomes = crate::batch::parallel_map(items, |item_args| async move {
                let mut client = Client::new();
                crate::device_setup::managed_call(&mut client, name, item_args).await
            })
            .await;
            return Some(Ok(crate::batch::envelope(outcomes)));
        }
        Ok(None) => {}
    }
    let mut client = Client::new();
    Some(crate::device_setup::managed_call(&mut client, name, args).await)
}

/// The manager's control subset: its pool, blockers, release retry, stop
/// and drain.
pub(crate) async fn manager(
    command: &crate::cli::ManagerCommand,
    targets: &[String],
) -> Result<Value> {
    use crate::cli::{ManagerCommand, ManagerOperationCommand};
    let client = Client::new();
    match command {
        ManagerCommand::Status => {
            if !targets.is_empty() {
                return Err(Error::invalid("manager status does not accept --target"));
            }
            client.control("pool", json!({})).await
        }
        ManagerCommand::Blockers => {
            if !targets.is_empty() {
                return Err(Error::invalid("manager blockers does not accept --target"));
            }
            client.control("blockers", json!({})).await
        }
        ManagerCommand::Retry => {
            if targets.is_empty() {
                return client.control("retry", json!({})).await;
            }
            let targets = crate::batch::validate_items(targets)?;
            if targets.len() == 1 {
                return client
                    .control("retry", json!({"targetId":targets[0]}))
                    .await;
            }
            let items = targets.into_iter().map(|t| (t.clone(), t)).collect();
            let outcomes = crate::batch::parallel_map(items, |target| async move {
                Client::new()
                    .control("retry", json!({"targetId":target}))
                    .await
            })
            .await;
            Ok(crate::batch::envelope(outcomes))
        }
        ManagerCommand::Operation(ManagerOperationCommand::Show { operation_ids }) => {
            if !targets.is_empty() {
                return Err(Error::invalid(
                    "manager operation show does not accept --target",
                ));
            }
            let ids = crate::batch::validate_items(operation_ids)?;
            if ids.len() == 1 {
                return client
                    .control("operation", json!({"operationId":ids[0]}))
                    .await;
            }
            let items = ids.into_iter().map(|id| (id.clone(), id)).collect();
            let outcomes = crate::batch::parallel_map(items, |operation_id| async move {
                Client::new()
                    .control("operation", json!({"operationId":operation_id}))
                    .await
            })
            .await;
            Ok(crate::batch::envelope(outcomes))
        }
        ManagerCommand::Stop => {
            if !targets.is_empty() {
                return Err(Error::invalid("manager stop does not accept --target"));
            }
            client.control("retire", json!({})).await
        }
        ManagerCommand::Drain => {
            if !targets.is_empty() {
                return Err(Error::invalid("manager drain does not accept --target"));
            }
            client.control("drain", json!({})).await
        }
    }
}

/// Whether `--target` names a command, terminal or MCP program.
fn program_target(input: &crate::cli::Mobile) -> bool {
    input.target.as_deref().is_some_and(|target| {
        ["command:", "terminal:", "mcp:"]
            .iter()
            .any(|p| target.starts_with(p))
    })
}

/// A media destination: the named Android media session, or `fallback`.
fn destination(media_session: Option<&String>, fallback: &str) -> Value {
    media_session.map_or(
        json!({"kind":fallback}),
        |id| json!({"kind":"media_session","id":id}),
    )
}
