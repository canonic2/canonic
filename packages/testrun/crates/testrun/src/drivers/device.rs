//! Map the shared device operations to the local manager.
use crate::error::Error;
use crate::goal::run::device_session::{Backend, Capabilities};
use canonic_driver_kit::capability::{Profile, Request, Scope};
use canonic_driver_kit::device::{Action, Connection, Refusal, Replacement, Screen};
use serde_json::{Value, json};
type Result<T, E = Refusal> = std::result::Result<T, E>;

/// Use the same signing context and manager as the command-line client.
pub struct Device(crate::managed::remote::Client);

impl Device {
    /// Run a Testrun diagnostic against this device or an existing investigation.
    pub async fn diagnose(
        &self,
        target: &str,
        operation: crate::diagnostics::Diagnostic,
        options: Value,
    ) -> Result<Value> {
        self.call(
            operation.name(),
            diagnostic_options(target, operation, options)?,
        )
        .await
    }

    pub fn for_project(root: &std::path::Path, config: Option<&std::path::Path>) -> Self {
        Self(crate::managed::remote::Client::for_project(root, config))
    }
}

impl Device {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        // Build the manager client's deep future on the blocking pool.
        let mut client = self.0.clone();
        let name = name.to_owned();
        crate::managed::service::detached(move || async move { client.call(&name, args).await })
            .await
            .unwrap_or_else(|_| Err(Error::new("CLIENT_STOPPED", "the device request stopped")))
            .map_err(refusal)
    }
}

fn refusal(error: Error) -> Refusal {
    let uncertain = matches!(
        error.code.as_str(),
        "BATCH_OUTCOME_UNKNOWN"
            | "BATCH_FAILED"
            | "SESSION_UNCERTAIN"
            | "SESSION_NOT_FOUND"
            | "TRANSPORT_IO"
            | "RECOVERING"
            | "CLIENT_STOPPED"
            | "CONNECTION_CLOSED"
    );
    // The manager's message names the recovery; the platform's first
    // error line, such as Xcode's signing refusal, says what went wrong.
    let diagnostic = error
        .details
        .as_ref()
        .and_then(|details| details["result"]["diagnostic"].as_str())
        .and_then(|text| text.lines().find(|line| line.contains("error:")))
        .map(|line| line.rsplit("error: ").next().unwrap_or(line).trim())
        .map(|line| line.chars().take(300).collect::<String>());
    let message = match diagnostic {
        Some(cause) => format!("{} ({}: {cause})", error.message, error.code),
        None => format!("{} ({})", error.message, error.code),
    };
    Refusal {
        code: error.code,
        message,
        uncertain,
    }
}

pub fn restart_action(target: &str, app: &str) -> Value {
    let mut action = json!({"action":"app_restart","appId":app});
    // Physical iOS launches through CoreDevice; its adapter refuses
    // the simulator/Android readiness option before dispatching any action.
    if !target.starts_with("device:") {
        action["readiness"] = json!({"timeoutMs":30_000});
    }
    action
}

fn action_result(result: &Value) -> Result<(), Refusal> {
    // Client::call returns the batch itself, not its transport envelope.
    let status = &result["status"];
    if status == "completed" {
        return Ok(());
    }
    Err(Refusal {
        code: status.as_str().unwrap_or("UNKNOWN").to_owned(),
        message: format!("the device reported {status}"),
        uncertain: true,
    })
}

fn snapshot_request(target: &str, app: &str) -> Request {
    let scope = if target.starts_with("device:") {
        Scope::App { app_id: app.into() }
    } else {
        Scope::Display
    };
    Request::UiSnapshot {
        scope,
        allow_partial: true,
        max_bytes: None,
        limit: Some(1),
    }
}

/// The manager has already resolved any install artifact to a local path.
/// Keep caller metadata and paging fields on the original host envelope.
pub(super) fn validate_managed(name: &str, args: &Value) -> crate::error::Result<()> {
    if !crate::managed::selected_operation(name)
        && !crate::playback::operation(name)
        && !crate::network::operation(name)
        && !matches!(
            name,
            "app_install"
                | "app_uninstall"
                | "observe"
                | "control_status"
                | "control_acquire"
                | "control_release"
        )
    {
        return Ok(());
    }
    if crate::playback::operation(name) {
        canonic_driver_kit::capability::validate_playback(name, args)?;
    }
    // A missing app identifier has a different refusal on each platform.
    // Leave that and installation source selection to their owning adapters.
    if (matches!(name, "ui_snapshot" | "ui_find")
        && args["scope"]["kind"] == "app"
        && args["scope"].get("appId").is_none())
        || (name == "app_install" && args.get("path").is_none())
    {
        return Ok(());
    }
    let request: Request = serde_json::from_value(json!({(name):args}))
        .map_err(|_| Error::invalid("Arguments do not match the tool schema"))?;
    request.validate()
}

fn diagnostic_options(
    target: &str,
    operation: crate::diagnostics::Diagnostic,
    mut options: Value,
) -> Result<Value> {
    use crate::diagnostics::Diagnostic;
    // Existing investigation handles own retained reads. Only a binding,
    // a live source or a plan can name a device directly.
    for field in ["/targetId", "/binding/targetId", "/source/targetId"] {
        if options.pointer(field).is_some_and(|id| id != target) {
            return Err(Refusal::new(
                "FOREIGN_TARGET",
                "the diagnostic target differs from the selected device",
            ));
        }
    }
    if !options.is_object() {
        return Err(Refusal::new(
            "INVALID_ARGUMENT",
            "expected diagnostic options",
        ));
    }
    match operation {
        Diagnostic::Open if options["binding"].is_null() || options["binding"].is_object() => {
            options["binding"]["targetId"] = json!(target)
        }
        Diagnostic::Plan => options["targetId"] = json!(target),
        _ => {}
    }
    Ok(options)
}

fn arguments(target: &str, request: Request) -> Result<(String, Value)> {
    request.validate().map_err(refusal)?;
    let encoded = serde_json::to_value(request)
        .map_err(|_| Refusal::new("INVALID_ARGUMENT", "invalid device options"))?;
    let (name, body) = encoded
        .as_object()
        .and_then(|fields| fields.iter().next())
        .ok_or_else(|| Refusal::new("INVALID_ARGUMENT", "missing device operation"))?;
    let mut args = body
        .as_object()
        .cloned()
        .ok_or_else(|| Refusal::new("INVALID_ARGUMENT", "invalid device arguments"))?;
    args.retain(|_, value| !value.is_null());
    // Preview and recording handles already identify their owning target.
    if !matches!(
        name.as_str(),
        "preview_stop" | "preview_status" | "recording_stop" | "recording_status"
    ) {
        args.insert("targetId".into(), json!(target));
    }
    Ok((name.clone(), Value::Object(args)))
}

impl Capabilities for Device {
    type Output = Value;
    async fn execute(&self, target: &str, request: Request) -> Result<Value> {
        let (name, args) = arguments(target, request)?;
        self.call(&name, args).await
    }
}

fn encode(target: &str, action: &Action) -> Result<Value> {
    Ok(match action {
        Action::Mouse(_) | Action::Swipe { natural: true, .. } => {
            return Err(Refusal::new(
                "CAPABILITY_UNAVAILABLE",
                "Testrun does not play mouse actions or natural swipes on devices",
            ));
        }
        Action::Tap(point) => json!({"action":"tap","point":point}),
        Action::LongPress { point, duration_ms } => {
            json!({"action":"long_press","point":point,"durationMs":duration_ms})
        }
        Action::Swipe {
            from,
            to,
            duration_ms,
            natural: false,
        } => json!({"action":"swipe","from":from,"to":to,"durationMs":duration_ms}),
        Action::Key { key, modifiers } => json!({"action":"key","key":key,"modifiers":modifiers}),
        Action::Text {
            text,
            replace,
            query,
        } => {
            let mut value = json!({"action":"type_text","text":text,"replace":replace});
            if let Some(query) = query {
                value["element"] = json!({"query":query});
            }
            value
        }
        Action::Restart(app) => restart_action(target, app),
        Action::Launch(app) => json!({"action":"app_launch","appId":app}),
        Action::Terminate(app) => json!({"action":"app_terminate","appId":app}),
        Action::OpenUrl(url) => json!({"action":"open_url","url":url}),
        Action::Delay(duration) => json!({"action":"delay","durationMs":duration.as_millis()}),
    })
}

impl Backend for Device {
    async fn connect(&self, target: &str, app: &str) -> Result<Connection> {
        let mut connect = json!({"targetId":target});
        if target.starts_with("simulator:") || target.starts_with("android:avd:") {
            connect["boot"] = json!(true);
        }
        if target.starts_with("device:") {
            // Elements on an iPhone come from its XCTest runner, which `setup`
            // prepares with the host's saved signing team when it is missing.
            connect["controlPath"] = json!("xctest");
            connect["appId"] = json!(app);
            connect["setup"] = json!(true);
        }
        let connected = self.call("connect", connect).await?;
        let (Some(resolved), Some(reused)) = (
            connected["targetId"].as_str().filter(|id| !id.is_empty()),
            connected["reused"].as_bool(),
        ) else {
            return Err(Refusal {
                code: "OWNERSHIP_UNKNOWN".into(),
                message: "the device manager did not identify the connection owner".into(),
                uncertain: true,
            });
        };

        Ok(Connection {
            target: resolved.to_owned(),
            borrowed: reused,
        })
    }
    async fn disconnect(&self, target: &str) -> Result<()> {
        self.call("disconnect", json!({"targetId":target}))
            .await
            .map(drop)
    }
    async fn install(&self, target: &str, app: &str, path: &std::path::Path) -> Result<()> {
        if let Err(error) = self
            .execute(target, Request::AppUninstall { app_id: app.into() })
            .await
            && error.code != "APP_NOT_INSTALLED"
        {
            return Err(error);
        }
        self.execute(
            target,
            Request::AppInstall {
                path: path.into(),
                replace: true,
            },
        )
        .await
        .map(drop)
    }
}

impl canonic_driver_kit::device::Backend for Device {
    async fn observe(&self, target: &str, app: &str) -> Result<Screen> {
        let found = self.execute(target, snapshot_request(target, app)).await?;
        let path = found["artifactPath"]
            .as_str()
            .ok_or_else(|| Refusal::new("UI_UNREADABLE", "the device returned no element tree"))?;
        let mut snapshot: Value = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or_else(|| Refusal::new("UI_UNREADABLE", "the element tree could not be read"))?;

        Ok(Screen {
            root: snapshot["root"].take(),
            display: snapshot["display"].take(),
            complete: snapshot["quality"] == "complete",
            truncated: snapshot["truncated"] == true,
        })
    }
    async fn screenshot(&self, target: &str) -> Result<Vec<u8>> {
        let observed = self
            .execute(
                target,
                Request::Observe {
                    profile: Profile::Evidence,
                },
            )
            .await?;
        let image = if observed["observation"].is_object() {
            &observed["observation"]
        } else {
            &observed
        };
        if image["mimeType"] != "image/png" {
            return Err(Refusal::new(
                "CAPTURE_FORMAT",
                "the device's screenshot is not a PNG",
            ));
        }
        image["path"]
            .as_str()
            .and_then(|path| std::fs::read(path).ok())
            .ok_or_else(|| Refusal::new("CAPTURE_UNREADABLE", "the screenshot could not be read"))
    }

    fn replacement(&self, target: &str) -> Replacement {
        if target.starts_with("android:") {
            Replacement::FreshQuery
        } else if target.starts_with("simulator:") {
            Replacement::Focused
        } else {
            Replacement::Unsupported
        }
    }

    fn validate(&self, target: &str, action: &Action) -> Result<()> {
        let value = encode(target, action)?;
        // The manager owns live capability checks such as Android key chords.
        let name = value["action"].as_str().unwrap_or_default();
        let kind = target
            .split_once(':')
            .map(|(kind, _)| kind)
            .unwrap_or_default();
        if kind == "android" {
            crate::mobile::validate_android(name, &value, true)
        } else {
            crate::mobile::validate_backend_options(kind, Some("xctest"), name, &value)
        }
        .map_err(refusal)
    }

    async fn perform(&self, target: &str, action: Action) -> Result<()> {
        let action = encode(target, &action)?;
        let result = self
            .call(
                "act",
                json!({"targetId":target,"actions":[action],"observeAfterEach":false}),
            )
            .await?;
        action_result(&result)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_iphone_snapshots_name_the_app_instead_of_the_display() {
        assert_eq!(
            arguments(
                "device:acme",
                snapshot_request("device:acme", "com.acme.app")
            )
            .unwrap()
            .1["scope"],
            json!({"kind":"app","appId":"com.acme.app"})
        );
        for target in ["simulator:acme", "android:acme"] {
            assert_eq!(
                arguments(target, snapshot_request(target, "com.acme.app"))
                    .unwrap()
                    .1["scope"],
                json!({"kind":"display"})
            );
        }
    }

    #[test]
    fn a_natural_swipe_is_refused_instead_of_becoming_a_plain_one() {
        let point = |y| canonic_driver_kit::ui::Point { x: 0.5, y };
        let swipe = |natural| Action::Swipe {
            from: point(0.8),
            to: point(0.2),
            duration_ms: 300,
            natural,
        };
        assert!(encode("android:demo", &swipe(false)).is_ok());
        let refused = encode("android:demo", &swipe(true)).unwrap_err();
        assert_eq!(refused.code, "CAPABILITY_UNAVAILABLE");
        assert!(!refused.uncertain);
    }

    #[test]
    fn a_completed_action_uses_the_managers_batch_status() {
        assert!(action_result(&json!({"status":"completed","results":[]})).is_ok());
        for result in [
            json!({"status":"unknown"}),
            json!({"state":"recorded"}),
            json!({}),
        ] {
            assert!(action_result(&result).unwrap_err().uncertain);
        }
    }

    #[test]
    fn a_device_failure_says_what_the_platform_refused() {
        let mut error = Error::new("RUNNER_BUILD_FAILED", "Runner setup failed.");
        error.details = Some(json!({"result":{"diagnostic":
            "/tmp/Runner.xcodeproj: error: Failed Registering Bundle Identifier: not available.\nmore"}}));
        assert_eq!(
            refusal(error).message,
            "Runner setup failed. (RUNNER_BUILD_FAILED: Failed Registering Bundle Identifier: not available.)"
        );
    }

    #[test]
    fn restart_uses_only_the_platforms_supported_launch_options() {
        for target in ["device:acme", "simulator:acme", "android:acme"] {
            let action = restart_action(target, "com.acme.app");
            assert_eq!(action["action"], "app_restart");
            assert_eq!(action["appId"], "com.acme.app");
            assert_eq!(
                action.get("readiness").is_some(),
                !target.starts_with("device:")
            );
            crate::mobile::validate_backend_options(
                target.split(':').next().unwrap(),
                Some("xctest"),
                "app_restart",
                &action,
            )
            .unwrap();
        }
    }

    #[test]
    fn android_goal_edits_pass_the_same_admission_as_direct_actions() {
        let query = canonic_driver_kit::ui::Query {
            identifier: Some("acme.email".into()),
            role: Some("text_field".into()),
            label: None,
            value: None,
        };
        let edit = Action::Text {
            text: "hello".into(),
            replace: true,
            query: Some(query),
        };
        let action = encode("android:demo", &edit).unwrap();
        let steps = crate::managed::action_steps(&json!({"actions":[action]})).unwrap();
        let args = &steps[0]["arguments"];
        assert_eq!(args["element"]["query"]["identifier"], "acme.email");
        crate::mobile::validate_android("type_text", args, false).unwrap();
        assert_eq!(
            crate::mobile::validate_backend_options("device", Some("xctest"), "type_text", args)
                .unwrap_err()
                .code,
            "CAPABILITY_UNAVAILABLE"
        );
    }

    #[test]
    fn typed_capabilities_preserve_target_and_omit_unspecified_options() {
        use crate::diagnostics::Diagnostic;
        use canonic_driver_kit::capability::Mode;
        let (name, args) = arguments(
            "demo",
            Request::NetworkSet {
                mode: Mode::Offline,
                method: None,
                timeout_ms: None,
            },
        )
        .unwrap();
        assert_eq!(name, "network_set");
        assert_eq!(args, json!({"targetId":"demo","mode":"offline"}));
        let (name, args) = arguments(
            "demo",
            Request::RecordingStart {
                max_duration_ms: Some(1200),
            },
        )
        .unwrap();
        assert_eq!(name, "recording_start");
        assert_eq!(args, json!({"targetId":"demo","maxDurationMs":1200}));
        for &op in Diagnostic::ALL {
            let name = op.name();
            let args = diagnostic_options("demo", op, json!({})).unwrap();
            assert!(crate::diagnostics::definition(name).is_some(), "{name}");
            match op {
                Diagnostic::Open => assert_eq!(args["binding"]["targetId"], "demo"),
                Diagnostic::Plan => assert_eq!(args["targetId"], "demo"),
                _ => assert_eq!(args, json!({})),
            }
        }
        for options in [
            json!({"targetId":"other"}),
            json!({"binding":{"targetId":"other"}}),
            json!({"source":{"targetId":"other"}}),
        ] {
            assert_eq!(
                diagnostic_options("demo", Diagnostic::Start, options)
                    .unwrap_err()
                    .code,
                "FOREIGN_TARGET"
            );
        }
    }

    #[test]
    fn managed_arguments_keep_specific_platform_and_playback_guidance() {
        let scope = json!({"scope":{"kind":"app"}});
        assert!(validate_managed("ui_snapshot", &scope).is_ok());
        assert!(validate_managed("app_install", &json!({})).is_ok());
        let media = json!({"destination":{"kind":"media_session"}});
        let error = validate_managed("volume_get", &media).unwrap_err();
        assert!(error.message.contains("destination needs an id"));
        let volume = json!({"destination":{"kind":"music_stream"}});
        let error = validate_managed("volume_set", &volume).unwrap_err();
        assert!(error.message.contains("exactly one of value or adjust"));
    }

    fn device_requests() -> impl IntoIterator<Item = Request> {
        use canonic_driver_kit::capability::{Button, Destination, Mode, Owner};
        use canonic_driver_kit::ui::{
            Query,
            semantic::{Condition, Target},
        };
        let field = || Query {
            identifier: Some("acme".into()),
            role: None,
            label: None,
            value: None,
        };
        [
            Request::AppList {
                all: false,
                name: None,
            },
            Request::AppInstall {
                path: "/tmp/acme.apk".into(),
                replace: true,
            },
            Request::AppUninstall {
                app_id: "com.example.acme".into(),
            },
            Request::Observe {
                profile: Profile::Evidence,
            },
            Request::ClipboardRead {},
            snapshot_request("android:demo", "com.example.acme"),
            Request::UiFind {
                scope: Scope::Display,
                allow_partial: false,
                query: field(),
                limit: Some(5),
            },
            Request::UiRead {
                element: Target::Query { query: field() },
                allow_partial: false,
            },
            Request::Wait {
                conditions: vec![Condition::Exists { query: field() }],
                timeout_ms: 500,
                allow_partial: false,
            },
            Request::ControlStatus {},
            Request::ControlAcquire {
                owner: Owner::Agent,
                viewer_id: None,
                expected_version: 1,
            },
            Request::ControlRelease {
                expected_version: 1,
            },
            Request::PreviewStart { format: None },
            Request::PreviewStatus {
                preview_id: "preview".into(),
            },
            Request::PreviewStop {
                preview_id: "preview".into(),
            },
            Request::RecordingStart {
                max_duration_ms: Some(1000),
            },
            Request::RecordingStatus {
                recording_id: "recording".into(),
            },
            Request::RecordingStop {
                recording_id: "recording".into(),
            },
            Request::NetworkSet {
                mode: Mode::Online,
                method: None,
                timeout_ms: Some(1000),
            },
            Request::MediaStatus {},
            Request::MediaSend {
                destination: Destination::SystemPlayer,
                command: Button::Pause,
                observe_for_ms: None,
            },
            Request::VolumeGet {
                destination: Destination::MusicStream,
            },
            Request::VolumeSet {
                destination: Destination::MusicStream,
                value: Some(5),
                adjust: None,
                observe_for_ms: None,
            },
            Request::AudioProbe {
                duration_ms: Some(1000),
                retain_clip: false,
                accept_route_change: None,
            },
        ]
    }

    #[test]
    fn library_operations_fit_the_published_device_tools_and_manager() {
        let catalog = crate::catalog::tools();
        for request in device_requests() {
            let (name, args) = arguments("android:demo", request).unwrap();
            let tool = catalog.iter().find(|entry| entry["name"] == name).unwrap();
            crate::schema::validate(&tool["inputSchema"], &args)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            validate_managed(&name, &args).unwrap();
        }
        assert!(validate_managed("recording_start", &json!({"maxDurationMs":10})).is_err());
        assert!(
            validate_managed("network_set", &json!({"mode":"offline","timeoutMs":20})).is_err()
        );
    }
}
