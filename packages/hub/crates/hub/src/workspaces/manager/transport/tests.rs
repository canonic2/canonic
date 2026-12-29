//! Client behavior against real runtime endpoints: offline fallbacks, error
//! mapping, ambiguous replies and startup refusals.
#![cfg(test)]

use super::*;
use crate::features::{pagination::Arguments, task::filter::Filters};
use crate::workspaces::model::id;
use canonic_supervisor_kit::{
    core::{Admission, ControlRole, Explicit},
    endpoint::Lease,
    protocol::{Identity, ProductError},
    server::{self, Context, Handler},
};
use std::{fs, thread::JoinHandle};

type Answer = fn(&Request, &Context<'_>) -> std::result::Result<Value, ProductError>;

#[test]
fn unknown_action_is_specific_to_the_control_reply_path() {
    let reply = Reply {
        control_version: 1,
        manager_id: "fixture".into(),
        request_id: "request".into(),
        accepted: Some(false),
        code: Some(Code::UnknownAction),
        data: Value::Null,
    };
    let ordinary = product_reply(reply.clone()).unwrap_err();
    assert_eq!(ordinary.code, "manager_protocol");
    assert!(!ordinary.message.contains("control"));
    assert_eq!(
        control_reply(reply).unwrap_err().code,
        "manager_control_unsupported"
    );
}

#[test]
fn checkout_deletion_deadlines_include_discard_previews_and_confirmations() {
    for discard_changes in [false, true] {
        for confirm in [None, Some("confirmed-inventory".to_owned())] {
            let action = Action::Remove {
                workspace: "acme".into(),
                delete_checkout: true,
                discard_changes,
                confirm,
                request_id: id().unwrap(),
            };
            assert!(provider_admission(&action));
            assert_eq!(reply_deadline(&action), Duration::from_secs(90));
            let close = crate::workspaces::closure::caller::Action::Close {
                workspace: "acme".into(),
                delete_checkout: true,
                discard_changes,
                selection: None,
                reviewed_stops: None,
                confirm: None,
                request_id: id().unwrap(),
            };
            assert_eq!(caller_deadline(&close), Duration::from_secs(90));
            // A close with a removal selection runs the same inventory checks.
            let selected = crate::workspaces::closure::caller::Action::Close {
                workspace: "acme".into(),
                delete_checkout: false,
                discard_changes,
                selection: Some(crate::workspaces::model::CleanupSelection {
                    discard_changes,
                    branches: true,
                    ..Default::default()
                }),
                reviewed_stops: None,
                confirm: None,
                request_id: id().unwrap(),
            };
            assert_eq!(caller_deadline(&selected), Duration::from_secs(90));
        }
    }
    let retirement = Action::Remove {
        workspace: "acme".into(),
        delete_checkout: false,
        discard_changes: false,
        confirm: None,
        request_id: id().unwrap(),
    };
    assert!(!provider_admission(&retirement));
    assert_eq!(reply_deadline(&retirement), IO_TIMEOUT);
}

#[test]
fn planning_and_cleanup_previews_stay_off_the_manager() {
    let (_temp, root) = profile();
    let _manager = FakeManager::start(&root, Value::Null, |_, _| {
        panic!("a preview must never be sent to the manager")
    });
    let previous = state_requirement(&root).unwrap();
    for action in [
        Action::Planning {
            name: "task_update".into(),
            input: crate::features::task::model::Input {
                workspace: "missing".into(),
                preview: true,
                ..Default::default()
            },
            origin: crate::workspaces::model::Origin::Mcp,
        },
        Action::Cleanup {
            workspace: "missing".into(),
            selection: crate::workspaces::model::CleanupSelection {
                data: true,
                ..Default::default()
            },
            confirm: None,
            request_id: id().unwrap(),
        },
        Action::DataReset {
            workspace: "missing".into(),
            confirm: None,
            request_id: id().unwrap(),
        },
    ] {
        assert!(!mutation(&action));
        let expected = crate::workspaces::inspection::inspect(&root, &action).unwrap_err();
        let result = request(&root, action, true).unwrap_err();
        assert_eq!(result.code, expected.code);
    }
    assert_eq!(state_requirement(&root).unwrap(), previous);
}

#[test]
fn each_writer_claims_a_new_capability_and_a_stale_one_is_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("state");
    let first = crate::workspaces::storage::Store::open(&root).unwrap();
    let claimed = first.manager_binding();
    assert_eq!(
        crate::workspaces::storage::manager_binding(&root)
            .unwrap()
            .unwrap(),
        claimed
    );
    drop(first);
    // A later writer, such as a manager started after the first exited,
    // holds a capability the earlier one cannot present.
    let second = crate::workspaces::storage::Store::open(&root).unwrap();
    assert_ne!(second.manager_binding().capability(), claimed.capability());
    assert_ne!(
        state_requirement(&root).unwrap(),
        claimed.capability(),
        "a stale manager's capability no longer matches"
    );
    assert_eq!(
        state_requirement(&root).unwrap(),
        second.manager_binding().capability()
    );
    // A client that read the earlier capability before the restart resends
    // once with the current one instead of reporting another project's state.
    let refused: std::result::Result<(), RuntimeError> = Err(RuntimeError::Incompatible);
    let mut required = claimed.capability();
    assert!(refreshed(&refused, &root, &mut required));
    assert_eq!(required, second.manager_binding().capability());
    assert!(!refreshed(&refused, &root, &mut required));
    let absent: std::result::Result<(), RuntimeError> = Err(RuntimeError::Absent);
    let mut required = claimed.capability();
    assert!(!refreshed(&absent, &root, &mut required));
    assert_eq!(required, claimed.capability());
}

#[test]
fn a_replaced_state_cannot_reuse_an_in_process_owner() {
    let (temp, root) = profile();
    let scope = Local::enter();
    assert!(matches!(
        open_local(&root, &runtime_root(&root).unwrap(), true).unwrap(),
        Owner::Local(_)
    ));
    fs::rename(&root, temp.path().join("old-state")).unwrap();
    drop(Engine::open(&root).unwrap());
    let result = request(&root, Action::List { removed: false }, false);
    drop(scope);
    assert_eq!(result.unwrap_err().code, "manager_identity_mismatch");
}

#[test]
fn overlapping_local_commands_observe_pending_preparation_without_recovery() {
    let (temp, root) = profile();
    let owner = Local::enter();
    let runtime = runtime_root(&root).unwrap();
    let Owner::Local(engine) = open_local(&root, &runtime, true).unwrap() else {
        panic!("expected an in-process owner");
    };
    let project = temp.path().join("project");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&checkout).unwrap();
    let (operation, _) = engine
        .reserve("acme".into(), &project, &checkout, &id().unwrap())
        .unwrap();
    engine.prepare_root(&operation.id, false).unwrap();
    let (_, workspace, data, root_id) = engine
        .begin(&operation.id, &operation.generation_id, false)
        .unwrap()
        .unwrap();

    let (sent, received) = std::sync::mpsc::channel();
    let observer_root = root.clone();
    let workspace_id = workspace.id.clone();
    let observer = std::thread::spawn(move || {
        let scope = Local::enter();
        let status = request(
            &observer_root,
            Action::Status {
                workspace: workspace_id,
            },
            false,
        );
        drop(scope);
        sent.send(status).unwrap();
    });
    // Completion of the read must not depend on completion of preparation.
    // Always finish preparation before asserting, including on regression.
    let status = received.recv_timeout(Duration::from_secs(5));
    let progress = request(
        &root,
        Action::OperationProgress {
            operation: operation.id.clone(),
        },
        false,
    );
    let receipt =
        crate::workspaces::engine::provision(&data, &root_id, &workspace, &operation, false)
            .unwrap();
    engine
        .finish_registration(&operation.id, &operation.generation_id, Some(receipt), None)
        .unwrap();
    drop(engine);
    observer.join().unwrap();
    let completed = request(
        &root,
        Action::OperationProgress {
            operation: operation.id,
        },
        false,
    )
    .unwrap();
    drop(owner);

    assert_eq!(status.unwrap().unwrap()["state"], "preparing");
    assert_eq!(progress.unwrap()["operation"]["phase"], "effect_pending");
    assert_eq!(completed["operation"]["phase"], "succeeded");
    assert_eq!(completed["workspace"]["state"], "stopped");
}

#[test]
fn overlapping_local_commands_keep_their_own_lifetimes() {
    let (_temp, root) = profile();
    let owner = Local::enter();
    let runtime = runtime_root(&root).unwrap();
    assert!(matches!(
        open_local(&root, &runtime, true).unwrap(),
        Owner::Local(_)
    ));
    assert!(local_active());

    let observed = std::thread::scope(|scope| {
        scope
            .spawn(|| {
                let observer = Local::enter();
                // Reads can observe an owner in another MCP worker, without owning
                // its cleanup or changing this command's bounded-wait policy.
                let active = local_active();
                let view = request(&root, Action::List { removed: false }, false).unwrap();
                drop(observer);
                (active, view)
            })
            .join()
            .unwrap()
    });
    assert!(
        local_active(),
        "an observer must not remove another call's owner"
    );
    assert!(
        !observed.0,
        "an observer must not inherit another call's wait policy"
    );
    // Only an offline snapshot marks its observation; the owner answers live.
    let list = || request(&root, Action::List { removed: false }, false).unwrap();
    assert_ne!(observed.1["observation"], "offline");
    assert_ne!(list()["observation"], "offline");
    assert_eq!(Engine::open(&root).err().unwrap().code, "manager_busy");

    drop(owner);
    assert!(!local_active());
    assert_eq!(list()["observation"], "offline");
    drop(Engine::open(&root).unwrap());
}

/// A manager on the runtime that answers Hub's `details` with `details`
/// and every ordinary request with `reply`.
struct Fake {
    details: Value,
    reply: Answer,
}

impl Handler for Fake {
    fn call(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        (self.reply)(request, context)
    }
    fn extensions(&self) -> &[&str] {
        &["details"]
    }
    fn control_role(&self, _: &Control) -> ControlRole {
        ControlRole::Inspection
    }
    fn control(&self, _: &Control, _: &Context<'_>) -> std::result::Result<Value, ProductError> {
        Ok(self.details.clone())
    }
}

struct FakeManager {
    runtime: Root,
    manager: String,
    serving: Option<JoinHandle<canonic_supervisor_kit::Result<()>>>,
}

impl FakeManager {
    fn start(root: &Path, details: Value, reply: Answer) -> Self {
        let identity = Identity::new(
            "1.0.0".into(),
            VERSION,
            vec![state_requirement(root).unwrap()],
        )
        .unwrap();
        Self::serve(root, identity, Admission::new(), details, reply)
    }

    /// A manager an older Hub build started: an earlier protocol and a state
    /// capability this build no longer derives. Every ordinary request panics.
    fn older(root: &Path, admission: Admission) -> Self {
        let identity = Identity::new(
            "0.1.0".into(),
            VERSION - 1,
            vec!["hub-state-0123456789abcdef0123456789abcdef".into()],
        )
        .unwrap();
        Self::serve(root, identity, admission, Value::Null, |_, _| {
            panic!("an older manager must not receive ordinary requests")
        })
    }

    fn serve(
        root: &Path,
        identity: Identity,
        admission: Admission,
        details: Value,
        reply: Answer,
    ) -> Self {
        storage::prepare(root).unwrap();
        let runtime = runtime_root(root).unwrap();
        let lease = Lease::acquire(&runtime, Duration::ZERO).unwrap();
        let manager = identity.manager_id.clone();
        let serving = std::thread::spawn(move || {
            server::serve(
                lease,
                identity,
                admission,
                Arc::new(Fake { details, reply }),
                &Explicit,
                server::Options::default(),
            )
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while client::connect(&runtime, None, &client::Options::default()).is_err() {
            assert!(Instant::now() < deadline, "fake manager did not start");
            std::thread::sleep(Duration::from_millis(5));
        }
        Self {
            runtime,
            manager,
            serving: Some(serving),
        }
    }
}

#[test]
fn workspace_runtime_uses_saved_state_when_the_manager_lacks_the_runtime_query() {
    let (_temp, root) = profile();
    let _manager = FakeManager::start(&root, Value::Null, |_, _| {
        panic!("task summaries must not fall back to the full status request")
    });
    let runtime = request(
        &root,
        Action::WorkspaceRuntime {
            workspace: "fixture".into(),
        },
        false,
    )
    .unwrap();
    assert_eq!(runtime, json!({"live":false}));
}

#[test]
fn agent_terminal_kind_reaches_only_managers_that_record_it() {
    let input = crate::workspaces::model::AdHoc {
        codex_hook_review: false,
        agent_kind: Some("claude".into()),
        secret_profile: None,
        compose: None,
        workspace: "acme".into(),
        request_id: id().unwrap(),
        kind: "exec".into(),
        argv: vec!["claude".into()],
        cwd: None,
        timeout_ms: None,
        execution: None,
        environment: std::collections::BTreeMap::new(),
        terminal: None,
        config: None,
    };
    let mut request = envelope(
        None,
        Payload::Action(Action::AdHoc { input }),
        vec!["state".into()],
    )
    .unwrap();
    let kind = request.payload.pointer("/action/input/agent_kind").cloned();
    assert_eq!(kind, Some(json!("claude")));
    let manager =
        |capabilities: Vec<String>| Identity::new("1.0.0".into(), VERSION, capabilities).unwrap();

    // An earlier manager refuses unknown fields: the kind is left out.
    fit_agent_kind(&mut request, &manager(vec![]), kind.as_ref());
    assert!(
        request
            .payload
            .pointer("/action/input/agent_kind")
            .is_none()
    );
    assert_eq!(request.requires, ["state"]);

    // A later selection of a recording manager restores it and requires it.
    request.requires = vec!["state".into()];
    fit_agent_kind(
        &mut request,
        &manager(vec![AGENT_TERMINAL_KIND.into()]),
        kind.as_ref(),
    );
    assert_eq!(request.payload["action"]["input"]["agent_kind"], "claude");
    assert_eq!(request.requires, ["state", AGENT_TERMINAL_KIND]);
}

#[test]
fn a_command_option_is_sent_only_to_managers_that_honor_it() {
    let request = |option: Option<(&str, Value)>| {
        let mut input = json!({
            "workspace":"acme", "request_id":id().unwrap(), "kind":"exec",
            "argv":["true"], "environment":{},
        });
        if let Some((name, value)) = option {
            input[name] = value;
        }
        let input = serde_json::from_value(input).unwrap();
        envelope(
            None,
            Payload::Action(Action::AdHoc { input }),
            vec!["state".into()],
        )
        .unwrap()
    };
    let manager =
        |capabilities: Vec<String>| Identity::new("1.0.0".into(), VERSION, capabilities).unwrap();
    let earlier = manager(vec![]);

    let member = |step: &str| json!({"target":"stack","service":"exporter","steps":[{(step):{"wait_ready":false}}]});
    for (name, value, capability) in [
        ("cwd", json!("sub"), EXEC_CWD),
        ("compose", member("recreate"), MEMBER_RECREATE),
    ] {
        let option = Some((name, value));
        let error = require_command_capability(&mut request(option.clone()), &earlier).unwrap_err();
        assert_eq!(error.code, "manager_upgrade_required", "{name}");
        assert_eq!(error.context["request_sent"], false, "{name}");

        let mut accepted = request(option);
        require_command_capability(&mut accepted, &manager(vec![capability.into()])).unwrap();
        assert_eq!(accepted.requires, ["state", capability]);
    }

    // Without either option the request stays one an earlier manager accepts.
    for option in [None, Some(("compose", member("restart")))] {
        let mut plain = request(option);
        require_command_capability(&mut plain, &earlier).unwrap();
        assert_eq!(plain.requires, ["state"]);
        assert!(plain.payload["action"]["input"].get("cwd").is_none());
    }
}

#[test]
fn an_earlier_managers_codex_hook_refusal_asks_to_update_the_manager() {
    let manager =
        |capabilities: Vec<String>| Identity::new("1.0.0".into(), VERSION, capabilities).unwrap();
    let refusal = |code: &str, manager: &Identity| {
        codex_hook_refusal(Error::new(code, "refused"), manager).code
    };
    let earlier = manager(vec![]);
    let current = manager(vec![CODEX_HOOK_APPROVAL.into()]);
    for code in ["agent_hook_review_required", "invocation"] {
        assert_eq!(refusal(code, &earlier), "manager_upgrade_required");
        assert_eq!(refusal(code, &current), code);
    }
    assert_eq!(
        refusal("workspace_not_ready", &earlier),
        "workspace_not_ready"
    );
}

#[test]
fn explicit_default_on_an_external_host_keeps_the_legacy_wire_input() {
    let input = crate::features::agents::model::Input {
        kind: Some("codex".into()),
        host: Some("unix:///tmp/fixture.sock".into()),
        shield_mode: Some("default".into()),
        ..Default::default()
    };
    let request = envelope(
        None,
        Payload::Action(Action::Agent {
            name: "agent_start".into(),
            input: Box::new(input),
        }),
        vec![],
    )
    .unwrap();
    assert!(
        request
            .payload
            .pointer("/action/input/shield_mode")
            .is_none()
    );
    assert_eq!(
        request.payload["action"]["input"]["host"],
        "unix:///tmp/fixture.sock"
    );
}

#[test]
fn retained_manager_uses_compatible_reads_for_new_compose_and_log_requests() {
    let (_temp, root) = profile();
    let identity = Identity::new(
        "1.0.0".into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            "hub-compose-replacement-v1".into(),
        ],
    )
    .unwrap();
    let manager = FakeManager::serve(
        &root,
        identity,
        Admission::new(),
        Value::Null,
        |request, _| {
            let action = &request.payload["action"];
            assert_eq!(action["command"], "log_page");
            assert_eq!(action["cursor"], "continuation");
            assert!(action.get("tail").is_none(), "{action}");
            Ok(json!({"legacy_page":true}))
        },
    );
    let assessment = Action::CheckReplacement {
        execution: id().unwrap(),
        environment: None,
        config: None,
    };
    let error = request(&root, assessment, false).unwrap_err();
    assert_eq!(error.code, "execution_missing", "{error}");

    let page = |cursor| Action::LogPage {
        workspace: "fixture".into(),
        operation: None,
        service: Some("worker".into()),
        stream: "stdout".into(),
        limit: Some(50),
        tail: Some(5),
        cursor,
    };
    let error = request(&root, page(None), false).unwrap_err();
    assert_eq!(error.code, "workspace_not_found", "{error}");
    let continued = request(&root, page(Some("continuation".into())), false).unwrap();
    assert_eq!(continued["legacy_page"], true);
    assert_eq!(
        identify(&manager.runtime).unwrap().0.manager_id,
        manager.manager
    );
}

#[test]
fn replacement_reads_keys_and_assesses_without_separate_execution_lookup() {
    let (_temp, root) = profile();
    let identity = Identity::new(
        "1.0.0".into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            COMPOSE_REPLACEMENT.into(),
        ],
    )
    .unwrap();
    let _manager = FakeManager::serve(
        &root,
        identity,
        Admission::new(),
        Value::Null,
        |request, _| {
            let action = &request.payload["action"];
            assert_eq!(action["command"], "check_replacement");
            if action["environment"].is_null() {
                return Ok(json!({"keys":[]}));
            }
            assert_eq!(action["environment"], json!({}));
            Ok(json!({"execution":action["execution"],"ok":true,"groups":[]}))
        },
    );
    let execution = id().unwrap();
    let view = crate::workspaces::check_compose_replacement(&root, &execution, None).unwrap();
    assert_eq!(view["execution"], execution);
    assert_eq!(view["ok"], true);
}

#[test]
fn workspace_runtime_preserves_a_connected_manager_refusal() {
    let (_temp, root) = profile();
    let identity = Identity::new(
        "1.0.0".into(),
        VERSION,
        vec![state_requirement(&root).unwrap(), WORKSPACE_RUNTIME.into()],
    )
    .unwrap();
    let _manager = FakeManager::serve(
        &root,
        identity,
        Admission::new(),
        Value::Null,
        |request, _| {
            assert_eq!(request.payload["action"]["command"], "workspace_runtime");
            Err(ProductError(json!(identity_mismatch())))
        },
    );
    let error = request(
        &root,
        Action::WorkspaceRuntime {
            workspace: "fixture".into(),
        },
        false,
    )
    .unwrap_err();
    assert_eq!(error.code, "manager_identity_mismatch");
}

impl Drop for FakeManager {
    fn drop(&mut self) {
        let _ = client::control(
            &self.runtime,
            &Control {
                control_version: 1,
                request_id: "fake-drain".into(),
                action: "drain".into(),
                requires: vec![],
                manager_id: Some(self.manager.clone()),
                arguments: Value::Null,
            },
            &client::Options::default(),
        );
        if let Some(serving) = self.serving.take() {
            serving.join().unwrap().unwrap();
        }
    }
}

/// Ends the connection before the manager's reply, as a crash would.
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the fake manager's answer signature"
)]
fn disconnect(_: &Request, context: &Context<'_>) -> std::result::Result<Value, ProductError> {
    let _ = context.stream.shutdown(std::net::Shutdown::Both);
    Ok(Value::Null)
}

/// A profile with committed state and no owner holding it.
fn profile() -> (assert_fs::TempDir, std::path::PathBuf) {
    let temp = assert_fs::TempDir::new_in("/tmp").unwrap();
    let root = temp.path().join("profile");
    drop(Engine::open(&root).unwrap());
    (temp, root)
}

fn receive_control(listener: &std::os::unix::net::UnixListener) -> (UnixStream, Control) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "expected a control request");
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("accept control: {error}"),
        }
    };
    // On macOS an accepted socket inherits the listener's O_NONBLOCK.
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
    stream.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
    let request = canonic_supervisor_kit::frame::read_json(
        &mut stream,
        canonic_supervisor_kit::frame::DEFAULT_LIMIT,
    )
    .unwrap();
    (stream, request)
}

fn control_listener(root: &Path) -> (std::path::PathBuf, std::os::unix::net::UnixListener) {
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};
    storage::prepare(root).unwrap();
    let socket = root.join("control.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    listener.set_nonblocking(true).unwrap();
    (socket, listener)
}

/// Answers status, then either removes the endpoint or refuses controls while
/// exiting. A drain also sees one draining identity before endpoint removal.
fn depart_after_status(root: &Path, draining: bool, drain: bool) -> JoinHandle<()> {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    let (socket, listener) = control_listener(root);
    std::thread::spawn(move || {
        let (mut stream, request) = receive_control(&listener);
        assert_eq!(request.action, "details");
        let mut reply = Reply {
            control_version: 1,
            manager_id: id().unwrap(),
            request_id: request.request_id,
            accepted: Some(true),
            code: None,
            data: Value::Null,
        };
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        // Absence is visible before status completes, making the race exact.
        if !draining {
            fs::remove_file(&socket).unwrap();
        }
        reply.accepted = None;
        reply.data = json!({"manager_id":reply.manager_id});
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        if draining {
            let actions: &[&str] = if drain {
                &["drain", "identity"]
            } else {
                &["retire_if_empty"]
            };
            for action in actions {
                let (mut stream, request) = receive_control(&listener);
                assert_eq!(request.action, *action);
                reply.request_id = request.request_id;
                reply.accepted = Some(false);
                reply.code = Some(Code::Draining);
                reply.data = Value::Null;
                write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
            }
            fs::remove_file(&socket).unwrap();
        }
    })
}

fn upon_drain_blocker_probe(
    root: &Path,
    probe: impl FnOnce(UnixStream, Reply) + Send + 'static,
) -> JoinHandle<()> {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    let (_, listener) = control_listener(root);
    let manager = id().unwrap();
    std::thread::spawn(move || {
        loop {
            let (mut stream, request) = receive_control(&listener);
            let mut reply = Reply {
                control_version: 1,
                manager_id: manager.clone(),
                request_id: request.request_id,
                accepted: Some(true),
                code: None,
                data: Value::Null,
            };
            if request.action == "blocker_page" {
                probe(stream, reply);
                return;
            }
            write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
            reply.accepted = None;
            reply.data = match request.action.as_str() {
                "details" => json!({"manager_id":manager}),
                "drain" => json!({"draining":true}),
                "identity" => json!({"manager_id":manager,"lifecycle":"draining"}),
                other => panic!("unexpected drain control {other}"),
            };
            write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        }
    })
}

#[test]
fn drain_cancellation_ends_a_stalled_blocker_probe_within_the_wait_budget() {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    use std::{
        io::Read,
        sync::atomic::{AtomicBool, Ordering},
    };

    let (_temp, root) = profile();
    let cancelled = Arc::new(AtomicBool::new(false));
    let from_probe = Arc::clone(&cancelled);
    let manager = upon_drain_blocker_probe(&root, move |mut stream, reply| {
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        from_probe.store(true, Ordering::Release);
        // Hold the reply open until drain drops the connection.
        assert_eq!(stream.read(&mut [0]).unwrap(), 0);
    });
    let limit = Duration::from_secs(2);
    let stopped = || cancelled.load(Ordering::Acquire);
    let wait = crate::workspaces::Wait::new(limit, &stopped);
    let started = Instant::now();
    let result = crate::workspaces::client::controls::drain(&root, None, Some(&wait));
    let elapsed = started.elapsed();
    manager.join().unwrap();
    assert_eq!(result.unwrap_err().code, "cancelled");
    assert!(elapsed < limit + Duration::from_millis(750), "{elapsed:?}");
}

#[test]
fn drain_progress_ignores_the_successor_that_answers_the_blocker_probe() {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    let (_temp, root) = profile();
    let manager = upon_drain_blocker_probe(&root, |mut stream, mut reply| {
        reply.manager_id = id().unwrap();
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        reply.accepted = None;
        reply.data = json!({"items_total":1,"items":[{"cleanup_errors":["successor_error"]}]});
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
    });
    let wait = crate::workspaces::Wait::new(Duration::from_secs(12), &|| false);
    let mut observations = Vec::new();
    let result = crate::workspaces::client::controls::drain(
        &root,
        Some(&mut |value| observations.push(value.clone())),
        Some(&wait),
    );
    manager.join().unwrap();
    assert_eq!(result.unwrap()["drained"], true);
    assert_eq!(observations, [json!({"manager_drain":"waiting"})]);
}

#[test]
fn drain_progress_reports_the_observed_blocker_count_and_cleanup_error() {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    let (_temp, root) = profile();
    let socket = root.join("control.sock");
    let manager = upon_drain_blocker_probe(&root, move |mut stream, mut reply| {
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        reply.accepted = None;
        reply.data =
            json!({"items_total":3,"items":[{}, {"cleanup_errors":["compose_engine_changed"]}]});
        write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        fs::remove_file(socket).unwrap();
    });
    let wait = crate::workspaces::Wait::new(Duration::from_secs(12), &|| false);
    let mut observations = Vec::new();
    let result = crate::workspaces::client::controls::drain(
        &root,
        Some(&mut |value| observations.push(value.clone())),
        Some(&wait),
    );
    manager.join().unwrap();
    assert_eq!(result.unwrap()["drained"], true);
    let cleanup = &observations[1];
    assert_eq!(cleanup["manager_drain"], "cleanup");
    assert_eq!(cleanup["blockers_total"], 3);
    assert_eq!(cleanup["cleanup_error"], "compose_engine_changed");
}

#[test]
fn stop_and_drain_tolerate_an_exit_between_status_and_the_control_request() {
    use crate::workspaces::client::controls;

    for drain in [false, true] {
        for draining in [false, true] {
            let temp = assert_fs::TempDir::new_in("/tmp").unwrap();
            let root = temp.path().join("profile");
            let manager = depart_after_status(&root, draining, drain);
            let result = if drain {
                controls::drain(&root, None, None)
            } else {
                controls::shutdown(&root)
            };
            manager.join().unwrap();
            let result = result.unwrap();
            assert_eq!(result[if drain { "drained" } else { "shutdown" }], true);
            assert_eq!(result["running"], false);
        }
    }
}

/// Answers `manager stop`: status, then a refused retirement and the blockers
/// for each of `refusals`, then an accepted retirement when `retires`.
fn refuse_retirement(root: &Path, refusals: Vec<Value>, retires: bool) -> JoinHandle<()> {
    use canonic_supervisor_kit::frame::{DEFAULT_LIMIT, write_json};
    let (_, listener) = control_listener(root);
    let manager = id().unwrap();
    let busy = json!({"retired":false,"blockers":{"message":"manager owns work"}});
    let mut replies = vec![("details", json!({"manager_id":manager}))];
    for items in refusals {
        replies.push(("retire_if_empty", busy.clone()));
        replies.push(("blockers", json!({"items":items,"continuation":null})));
    }
    if retires {
        replies.push(("retire_if_empty", json!({"retired":true})));
    }
    std::thread::spawn(move || {
        for (action, data) in replies {
            let (mut stream, request) = receive_control(&listener);
            assert_eq!(request.action, action);
            let mut reply = Reply {
                control_version: 1,
                manager_id: manager.clone(),
                request_id: request.request_id,
                accepted: Some(true),
                code: None,
                data: Value::Null,
            };
            write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
            reply.accepted = None;
            reply.data = data;
            write_json(&mut stream, &reply, DEFAULT_LIMIT).unwrap();
        }
    })
}

#[test]
fn stop_waits_for_ended_work_to_settle_and_refuses_active_work_at_once() {
    use crate::workspaces::client::controls;

    // A finished turn: its execution is ending, its generation not yet updated.
    let ended = json!([
        {"kind":"execution","phase":"stopping"},
        {"kind":"generation","state":"starting"},
    ]);
    let (_temp, root) = profile();
    let refusals = vec![ended.clone(), json!([]), json!([])];
    let manager = refuse_retirement(&root, refusals, true);
    assert_eq!(controls::shutdown(&root).unwrap()["shutdown"], true);
    manager.join().unwrap();

    // The manager exits while stop waits.
    let (_temp, root) = profile();
    let manager = refuse_retirement(&root, vec![ended], false);
    assert_eq!(controls::shutdown(&root).unwrap()["running"], false);
    manager.join().unwrap();

    // Work that settled before the first inspection lists nothing.
    let (_temp, root) = profile();
    let manager = refuse_retirement(&root, vec![json!([])], true);
    assert_eq!(controls::shutdown(&root).unwrap()["shutdown"], true);
    manager.join().unwrap();

    for active in [
        vec![
            json!([{"kind":"execution","phase":"stopping"},{"kind":"execution","phase":"running"}]),
        ],
        vec![json!([{"kind":"operation","phase":"effect_pending"}])],
        vec![json!([{"kind":"generation","state":"recovery_required"}])],
        // A request in flight or a handover holds the manager unlisted.
        vec![json!([]), json!([])],
    ] {
        let (_temp, root) = profile();
        let manager = refuse_retirement(&root, active, false);
        let error = controls::shutdown(&root).unwrap_err();
        assert_eq!(error.code, "manager_busy");
        manager.join().unwrap();
    }
}

#[test]
fn waiting_for_project_state_leaves_the_handover_budget_for_the_manager_that_serves() {
    let (_temp, root) = profile();
    let root = root.canonicalize().unwrap();
    let runtime = runtime_root(&root).unwrap();
    let lease = Lease::acquire(&runtime, Duration::ZERO).unwrap();
    let requires = vec![state_requirement(&root).unwrap()];
    let identity = Identity::new(env!("CARGO_PKG_VERSION").into(), VERSION, requires).unwrap();
    let manager = identity.manager_id.clone();
    let budget = Duration::from_secs(1);
    // The holder keeps the state for longer than the whole budget.
    let serving = std::thread::spawn(move || {
        std::thread::sleep(budget * 2);
        server::serve(
            lease,
            identity,
            Admission::new(),
            Arc::new(Fake {
                details: Value::Null,
                reply: |_, _| panic!("no request is sent"),
            }),
            &Explicit,
            server::Options::default(),
        )
    });
    let served = FakeManager {
        runtime: runtime.clone(),
        manager,
        serving: Some(serving),
    };
    let selected = launch_manager(
        &root,
        &runtime,
        &upgrade::Budget::until(Instant::now() + budget),
        upgrade::SelectionMode::BatchExec,
    )
    .unwrap();
    assert_eq!(selected.manager_id, served.manager);
}

#[test]
fn stop_and_drain_never_retire_a_successor_after_a_stale_manager_refusal() {
    use crate::workspaces::client::controls;

    let temp = assert_fs::TempDir::new_in("/tmp").unwrap();
    let root = temp.path().join("profile");
    let departed = id().unwrap();
    let manager = FakeManager::start(&root, json!({"manager_id":departed}), |_, _| {
        panic!("controls must not send ordinary requests")
    });
    for result in [
        controls::shutdown(&root),
        controls::drain(&root, None, None),
    ] {
        assert_eq!(result.unwrap()["running"], false);
        assert_eq!(
            running(&manager.runtime).unwrap().unwrap().manager_id,
            manager.manager
        );
    }
}

#[test]
fn an_idle_older_manager_hands_over_and_the_request_continues() {
    let (_temp, root) = profile();
    let older = FakeManager::older(&root, Admission::new());
    let listed = request(&root, Action::List { removed: false }, false).unwrap();
    assert!(listed.is_object(), "the request continued: {listed}");
    // The retired manager releases its lease once its exit completes.
    let deadline = Instant::now() + Duration::from_secs(5);
    while older.runtime.leased().unwrap() {
        assert!(
            Instant::now() < deadline,
            "the older manager kept its lease"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(!older.runtime.socket(true).exists());
}

#[test]
fn doctor_reads_gateway_status_from_a_wire_compatible_older_manager() {
    use crate::workspaces::inspection::doctor;

    let (_temp, root) = profile();
    let identity = Identity::new(
        "0.1.0".into(),
        VERSION,
        vec![state_requirement(&root).unwrap()],
    )
    .unwrap();
    let _older = FakeManager::serve(
        &root,
        identity,
        Admission::new(),
        Value::Null,
        |request, _| {
            assert!(matches!(
                serde_json::from_value::<Payload>(request.payload.clone()).unwrap(),
                Payload::Action(Action::GatewayStatus)
            ));
            Ok(json!({"running":true,"routes":[{"path":"/example"}]}))
        },
    );
    let manager = doctor::manager_status(Some(&root));
    assert_eq!(manager["code"], "manager_outdated");
    assert_eq!(
        doctor::gateway_status(&root, &manager).unwrap()["routes"][0]["path"],
        "/example"
    );
}

#[test]
fn a_busy_older_manager_keeps_its_work_until_the_user_drains_it() {
    use crate::workspaces::client::controls;

    let (_temp, root) = profile();
    let admission = Admission::new();
    let work = admission.hold().unwrap();
    let older = FakeManager::older(&root, admission);
    let drain = crate::workspaces::project::command(&root, "manager drain");
    // Saved state still answers inspection.
    assert!(
        request(&root, Action::List { removed: false }, false)
            .unwrap()
            .is_object()
    );
    for refused in [
        request(&root, Action::GatewayEnable { port: Some(0) }, true),
        controls::shutdown(&root),
    ] {
        let error = refused.unwrap_err();
        assert_eq!(error.code, "manager_outdated");
        assert_eq!(error.context["request_sent"], false);
        assert_eq!(error.context["manager_id"], json!(older.manager));
        assert_eq!(error.context["recovery_command"], json!(drain));
    }
    let status = controls::manager_status(&root).unwrap();
    assert_eq!(status["outdated"], true);
    assert_eq!(status["manager_id"], json!(older.manager));
    assert_eq!(status["binary_version"], "0.1.0");
    assert_eq!(status["recovery_command"], json!(drain));
    let doctor = crate::workspaces::inspection::doctor::manager_status(Some(&root));
    assert_eq!(doctor["binary_version"], "0.1.0");
    assert_eq!(doctor["protocol"], VERSION - 1);
    assert_eq!(doctor["code"], "manager_outdated");
    assert!(crate::workspaces::inspection::doctor::gateway_status(&root, &doctor).is_none());
    assert_eq!(doctor["recovery_command"], json!(drain));
    assert_eq!(
        running(&older.runtime).unwrap().unwrap().manager_id,
        older.manager,
        "refusals and status never retire a busy manager"
    );

    // Keep the manager alive until the drain reports an in-progress cleanup.
    let mut work = Some(work);
    let mut observations = Vec::new();
    let wait = crate::workspaces::Wait::new(Duration::from_secs(12), &|| false);
    let drained = controls::drain(
        &root,
        Some(&mut |value| {
            if value["manager_drain"] == "cleanup" {
                assert!(running(&older.runtime).unwrap().is_none());
                drop(work.take());
            }
            observations.push(value.clone());
        }),
        Some(&wait),
    )
    .unwrap();
    assert_eq!(drained["drained"], true);
    assert_eq!(observations.first().unwrap()["manager_drain"], "waiting");
    assert_eq!(observations.last().unwrap()["manager_drain"], "cleanup");
    assert!(
        observations.last().unwrap()["elapsed_seconds"]
            .as_u64()
            .unwrap()
            >= 5
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    while older.runtime.leased().unwrap() {
        assert!(
            Instant::now() < deadline,
            "the drained manager kept its lease"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_draining_older_manager_is_described_until_its_work_ends() {
    use crate::workspaces::client::controls;

    let (_temp, root) = profile();
    let admission = Admission::new();
    let work = admission.hold().unwrap();
    let older = FakeManager::older(&root, admission);
    // The runtime's own drain, as an earlier `hub manager drain` sends.
    super::built_in(&root, "drain", Some(&older.manager)).unwrap();
    // Status reads the draining manager's identity and committed state
    // instead of refusing it as another protocol.
    let status = controls::manager_status(&root).unwrap();
    assert_eq!(status["outdated"], true);
    assert_eq!(status["draining"], true);
    assert_eq!(status["binary_version"], "0.1.0");
    assert_eq!(status["protocol"], VERSION - 1);
    assert_eq!(status["recovery_command"], Value::Null);
    assert_eq!(status["waiting"], json!({"items":[],"total":0}));
    let error = super::control(
        &root,
        &crate::workspaces::manager::control::Action::Identity,
        None,
    )
    .unwrap_err();
    assert_eq!(error.code, "manager_outdated");
    assert_eq!(error.context["draining"], true);
    assert_eq!(error.context["request_sent"], false);
    assert!(
        error.message.contains("manager status"),
        "{}",
        error.message
    );
    drop(work);
    let deadline = Instant::now() + Duration::from_secs(5);
    while older.runtime.leased().unwrap() {
        assert!(
            Instant::now() < deadline,
            "the drained manager kept its lease"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn compatible_manager_receives_the_process_list_default_and_explicit_limits() {
    let (_temp, root) = profile();
    // Advertises only the state capability, as a manager before process-list pagination.
    let _manager = FakeManager::start(&root, Value::Null, |request, _| {
        let action = &request.payload["action"];
        assert_eq!(action["name"], "process_list");
        Ok(action["page"]["limit"].clone())
    });
    for (limit, expected) in [(None, 10), (Some(17), 17)] {
        let result = request(
            &root,
            Action::Collection {
                name: "process_list".into(),
                workspace: None,
                page: Arguments {
                    limit,
                    cursor: None,
                },
                filters: Filters::default(),
                removed: false,
                details: false,
            },
            false,
        )
        .unwrap();
        assert_eq!(result, expected);
    }
}

#[test]
fn running_process_list_refuses_when_a_live_manager_cannot_answer() {
    let (_temp, root) = profile();
    let list = || {
        request(
            &root,
            Action::Collection {
                name: "process_list_running".into(),
                workspace: None,
                page: Arguments::default(),
                filters: Filters::default(),
                removed: false,
                details: false,
            },
            false,
        )
    };
    assert_eq!(list().unwrap()["items"], json!([]));

    let runtime = runtime_root(&root).unwrap();
    let starting = Lease::acquire(&runtime, Duration::ZERO).unwrap();
    let starting_reply = list();
    drop(starting);

    let identity = Identity::new(
        "1.0.0".into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            PROCESS_LIST_RUNNING.to_owned(),
        ],
    )
    .unwrap();
    let admission = Admission::new();
    let manager = FakeManager::serve(&root, identity, admission.clone(), Value::Null, |_, _| {
        panic!("a draining manager must refuse before dispatch")
    });
    let work = admission.hold().unwrap();
    super::built_in(&root, "drain", Some(&manager.manager)).unwrap();
    let draining_reply = list();
    drop(work);

    for reply in [starting_reply, draining_reply] {
        let error = reply.unwrap_err();
        assert_eq!(error.code, "manager_unavailable");
        assert_eq!(error.context["request_sent"], false);
        assert!(error.message.contains("retry hub process list --running"));
    }
    drop(manager);

    let admission = Admission::new();
    let older = FakeManager::older(&root, admission.clone());
    let _work = admission.hold().unwrap();
    let error = list().unwrap_err();
    assert_eq!(error.code, "manager_outdated");
    assert_eq!(error.context["manager_id"], older.manager);
}

#[test]
fn a_newer_manager_is_never_retired_by_an_older_build() {
    let (_temp, root) = profile();
    let identity = Identity::new("9.0.0".into(), VERSION + 1, Vec::new()).unwrap();
    let newer = FakeManager::serve(&root, identity, Admission::new(), Value::Null, |_, _| {
        panic!("a newer manager must not receive this build's requests")
    });
    let error = request(&root, Action::List { removed: false }, false).unwrap_err();
    assert_eq!(error.code, "protocol_version");
    assert_eq!(error.context["manager_build"], "9.0.0");
    assert_eq!(
        request(
            &root,
            Action::WorkspaceRuntime {
                workspace: "fixture".into()
            },
            false
        )
        .unwrap(),
        json!({"live":false})
    );
    assert_eq!(
        running(&newer.runtime).unwrap().unwrap().manager_id,
        newer.manager
    );
}

#[test]
fn a_legacy_manager_is_refused_without_sending_requests_or_reporting_it_stopped() {
    use crate::features::task::{coordination, initial::Initial, model::Input};
    use std::os::unix::{fs::PermissionsExt, net::UnixListener};

    let (temp, root) = profile();
    let project = temp.path().join("project");
    let checkout = temp.path().join("checkout");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&checkout).unwrap();
    let engine = Engine::open(&root).unwrap();
    let (operation, _) = engine
        .reserve_attachment_with_content(
            "fixture".into(),
            &project,
            &checkout,
            &id().unwrap(),
            None,
            Some(Initial {
                goal: Some("Inspect saved work".into()),
                ..Initial::default()
            }),
        )
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, true)
        .unwrap();
    drop(engine);

    let runtime = runtime_root(&root).unwrap();
    let lease = Lease::acquire(&runtime, Duration::ZERO).unwrap();
    let ordinary = UnixListener::bind(root.join("manager.sock")).unwrap();
    let control = UnixListener::bind(root.join("ctl.sock")).unwrap();
    for path in [root.join("manager.sock"), root.join("ctl.sock")] {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let before = fs::read(root.join("journal.jsonl")).unwrap();
    let refused = |outcome: Result<Value>| {
        let error = outcome.unwrap_err();
        assert_eq!(error.code, "protocol_version");
        assert_eq!(error.context["request_sent"], false);
        assert!(
            error
                .message
                .contains("stop it with the Hub build that started it")
        );
    };
    refused(crate::workspaces::client::controls::manager_status(&root));
    refused(crate::workspaces::client::controls::shutdown(&root));
    refused(crate::workspaces::client::controls::drain(
        &root, None, None,
    ));
    refused(request(&root, Action::List { removed: false }, false));
    refused(request(
        &root,
        Action::GatewayEnable { port: Some(0) },
        true,
    ));
    let summary = coordination::inspect(
        &root,
        "task_show",
        &Input {
            workspace: "fixture".into(),
            section: "summary".into(),
            ..Input::default()
        },
    )
    .unwrap();
    assert_eq!(summary["goal"], "Inspect saved work");
    assert_eq!(summary["runtime_state"], "stopped");
    assert_eq!(summary["runtime_observation"], "saved");
    assert_eq!(fs::read(root.join("journal.jsonl")).unwrap(), before);
    assert!(runtime.leased().unwrap());
    for listener in [&ordinary, &control] {
        listener.set_nonblocking(true).unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
    // Stale endpoint names alone do not imply a live incompatible manager.
    drop(lease);
    assert!(runtime_root(&root).is_ok());
    assert!(running(&runtime).unwrap().is_none());
    // A current manager may bind its ordinary socket before its control one.
    let _starting = Lease::acquire(&runtime, Duration::ZERO).unwrap();
    fs::remove_file(root.join("ctl.sock")).unwrap();
    assert!(runtime_root(&root).is_ok());
}

#[test]
fn creation_validation_precedes_profile_access_or_manager_launch() {
    let temp = assert_fs::TempDir::new().unwrap();
    let root = temp.path().join("profile");
    let error = request(
        &root,
        Action::Attach {
            gate: false,
            initial: None,
            name: "x".repeat(256),
            project: temp.path().into(),
            checkout: temp.path().into(),
            request_id: id().unwrap(),
        },
        true,
    )
    .unwrap_err();
    assert_eq!(error.code, "workspace_name");
    assert!(error.message.contains("256"));
    assert!(!root.exists());
}

#[test]
fn an_unsupported_state_format_refuses_before_a_manager_starts() {
    let (_temp, root) = profile();
    let format = root.join("format.json");
    let mut receipt: Value = serde_json::from_slice(&fs::read(&format).unwrap()).unwrap();
    receipt["version"] = json!(999);
    fs::write(&format, serde_json::to_vec(&receipt).unwrap()).unwrap();
    let before = fs::read(&format).unwrap();
    let error = request(&root, Action::GatewayEnable { port: Some(1) }, true).unwrap_err();
    assert_eq!(error.code, "state_version");
    assert_eq!(error.context["observed_version"], 999);
    assert_eq!(
        error.context["supported_version"],
        crate::workspaces::model::STATE_VERSION
    );
    assert_eq!(error.context["path"], json!(root));
    assert_eq!(error.context["reason"], "newer_format");
    assert_eq!(
        error.context["recovery_command"],
        crate::workspaces::project::command(&root, "doctor")
    );
    assert!(
        error.context["recovery"].as_str().is_some_and(
            |recovery| recovery.contains("Install the Hub build that wrote format 999")
        )
    );
    assert_eq!(fs::read(&format).unwrap(), before);
    assert!(!root.join("manager.sock").exists());
    assert!(!root.join("control.sock").exists());
}

#[test]
fn an_unsent_permission_denial_reports_the_os_cause() {
    for errno in [nix::errno::Errno::EPERM, nix::errno::Errno::EACCES] {
        let cause = std::io::Error::from_raw_os_error(errno as i32);
        let os_message = cause.to_string();
        for (failure, code, message) in [
            (
                RuntimeError::Unix(errno),
                "manager_protocol",
                format!("manager system call: {errno}"),
            ),
            (RuntimeError::Io(cause), "io_error", os_message),
        ] {
            let error = exchange_error(&failure);
            assert_eq!(error.code, code);
            assert_eq!(error.context["request_sent"], false);
            assert_eq!(
                error.message,
                format!(
                    "OS denied access to the Hub manager before sending the request: {message}"
                )
            );
            assert!(error.manager_access_denied);
        }
    }

    let cause = std::io::Error::other("unrelated I/O failure");
    let error = exchange_error(&RuntimeError::Io(cause));
    assert_eq!(error.message, "unrelated I/O failure");
    assert!(!error.manager_access_denied);

    let missing = std::io::Error::from_raw_os_error(nix::errno::Errno::ENOENT as i32);
    let error = exchange_error(&RuntimeError::Io(missing));
    assert_eq!(error.code, "io_error");
    assert!(error.message.contains("the project's manager"), "{error}");
}

#[test]
fn a_malformed_reply_may_follow_admission() {
    let error = exchange_error(&RuntimeError::Envelope);
    assert_eq!(error.code, "manager_protocol");
    assert_eq!(error.context["request_sent"], true);
}

#[test]
fn a_failed_manager_start_reports_its_own_error() {
    let temp = assert_fs::TempDir::new().unwrap();
    let log = temp.path().join(STARTUP_LOG);
    fs::write(
        &log,
        "warming up\n{\"ok\":false,\"error\":{\"code\":\"state_version\",\"message\":\"unsupported state format\"}}\n",
    )
    .unwrap();
    assert_eq!(startup_error(&log), ": unsupported state format");
    fs::write(&log, "plain failure\n\n").unwrap();
    assert_eq!(startup_error(&log), ": plain failure");
    fs::write(&log, "").unwrap();
    assert_eq!(startup_error(&log), "");
    assert_eq!(startup_error(&temp.path().join("missing.log")), "");
}

#[test]
fn a_refused_retirement_keeps_its_blocking_executions() {
    let execution = id().unwrap();
    let refused = crate::workspaces::engine::busy_error(&json!({
        "owned_work": true,
        "message": "manager owns work",
        "blocking_executions": [execution],
    }));
    assert_eq!(refused.code, "manager_busy");
    assert_eq!(refused.context["blocking_executions"], json!([execution]));
    // A product refusal keeps its code and context.
    let product = product_reply(Reply {
        control_version: 1,
        manager_id: id().unwrap(),
        request_id: id().unwrap(),
        accepted: None,
        code: Some(Code::Product),
        data: json!(refused),
    })
    .unwrap_err();
    assert_eq!(product.code, "manager_busy");
    assert_eq!(product.context["blocking_executions"], json!([execution]));
}

#[test]
fn an_unknown_outcome_preserves_the_operation_handle_and_names_the_timeout() {
    let operation = id().unwrap();
    let error = reply_failure(
        exchange_error(&RuntimeError::OutcomeUnknown(operation.clone())),
        Some(&operation),
    );
    assert_eq!(error.code, "manager_timeout");
    assert_eq!(error.context["operation_id"], operation);
    assert!(
        error
            .message
            .contains(&format!("inspect hub operation show {operation}"))
    );
}

#[test]
fn repository_observations_get_the_provider_budget_but_progress_stays_short() {
    assert!(provider_admission(&Action::Status {
        workspace: "review".into()
    }));
    assert!(provider_admission(&Action::Operation {
        operation: id().unwrap()
    }));
    let progress = Action::OperationProgress {
        operation: id().unwrap(),
    };
    assert!(!provider_admission(&progress));
    assert!(!mutation(&progress));
    let list = Action::List { removed: false };
    assert!(!provider_admission(&list));
    assert!(!mutation(&list));
    let tail = Action::ReadTail {
        workspace: "acme".into(),
        operation: Some(id().unwrap()),
        service: None,
        stream: "stdout".into(),
        limit: u64::MAX,
    };
    assert!(!provider_admission(&tail));
    assert!(!mutation(&tail));
    assert!(crate::workspaces::inspection::supports(&tail));
}

#[test]
fn a_disconnected_progress_reply_keeps_the_operation_available_for_inspection() {
    let (_temp, root) = profile();
    let _manager = FakeManager::start(&root, json!({}), disconnect);
    let operation = id().unwrap();
    let error = request(
        &root,
        Action::OperationProgress {
            operation: operation.clone(),
        },
        false,
    )
    .unwrap_err();
    assert_eq!(error.code, "manager_timeout");
    assert_eq!(error.context["operation_id"], operation);
    assert!(
        error
            .message
            .contains(&format!("hub operation show {operation}"))
    );
}

#[test]
fn offline_snapshot_retries_a_partial_append_without_repairing_it() {
    let temp = assert_fs::TempDir::new().unwrap();
    let root = temp.path().join("profile");
    let engine = Engine::open(&root).unwrap();
    let journal = root.join("journal.jsonl");
    let original = fs::read(&journal).unwrap();
    let mut partial = original.clone();
    partial.extend_from_slice(b"{\"sequence\":");
    fs::write(&journal, &partial).unwrap();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(15));
            fs::write(&journal, &original).unwrap();
        });
        assert!(storage::Store::snapshot(&root).is_ok());
    });
    fs::write(&journal, &partial).unwrap();
    assert!(storage::Store::snapshot(&root).is_err());
    assert_eq!(fs::read(&journal).unwrap(), partial);
    drop(engine);
}

#[test]
fn a_broken_live_reply_does_not_silently_return_an_offline_snapshot() {
    let (_temp, root) = profile();
    let _manager = FakeManager::start(&root, json!({}), disconnect);
    // A truncated live response is a transport error, not absence.
    assert!(request(&root, Action::List { removed: false }, false).is_err());
}

#[test]
fn context_reads_saved_state_when_the_manager_cannot_answer() {
    fn draining(_: &Request, _: &Context<'_>) -> std::result::Result<Value, ProductError> {
        Err(ProductError(json!(Error::new(
            "manager_draining",
            "manager cannot answer now"
        ))))
    }
    fn full(_: &Request, _: &Context<'_>) -> std::result::Result<Value, ProductError> {
        Err(ProductError(json!(Error::new(
            "manager_capacity",
            "manager cannot answer now"
        ))))
    }
    let (_temp, root) = profile();
    let details = json!({});
    for reply in [draining as Answer, full as Answer] {
        let _manager = FakeManager::start(&root, details.clone(), reply);
        let view = crate::workspaces::closure::caller::context(&root).unwrap();
        assert_eq!(view["subject"], "this_process", "{view}");
    }
    // Without a manager, committed state gives the same report.
    let view = crate::workspaces::closure::caller::context(&root).unwrap();
    assert_eq!(view["subject"], "this_process", "{view}");
    // A broken live reply is not absence and still surfaces.
    let _manager = FakeManager::start(&root, details, disconnect);
    assert!(crate::workspaces::closure::caller::context(&root).is_err());
}

#[test]
fn confirmed_cleanup_and_reset_refuse_an_older_manager_without_removal_inventory_capability() {
    let (_temp, root) = profile();
    let older = Identity::new(
        "0.82.0".into(),
        VERSION,
        vec![state_requirement(&root).unwrap()],
    )
    .unwrap();
    let manager = FakeManager::serve(&root, older, Admission::new(), Value::Null, |_, _| {
        panic!("an older manager lacking removal-inventory must not receive confirmed cleanup")
    });
    let preflight = require_removal_inventory(&root).unwrap_err();
    assert_eq!(preflight.code, "manager_upgrade_required");
    assert_eq!(preflight.context["request_sent"], false);
    assert_eq!(preflight.context["manager_build"], "0.82.0");

    for action in [
        Action::Cleanup {
            workspace: "acme".into(),
            selection: crate::workspaces::model::CleanupSelection {
                data: true,
                ..Default::default()
            },
            confirm: Some("0".repeat(64)),
            request_id: id().unwrap(),
        },
        Action::DataReset {
            workspace: "acme".into(),
            confirm: Some("0".repeat(64)),
            request_id: id().unwrap(),
        },
    ] {
        let error = request(&root, action, false).unwrap_err();
        assert_eq!(error.code, "manager_upgrade_required");
        assert_eq!(error.context["request_sent"], false);
        assert_eq!(error.context["manager_id"], manager.manager);
    }
    drop(manager);

    let current = Identity::new(
        env!("CARGO_PKG_VERSION").into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            REMOVAL_INVENTORY.to_owned(),
        ],
    )
    .unwrap();
    let _manager = FakeManager::serve(&root, current, Admission::new(), Value::Null, |_, _| {
        Ok(Value::Null)
    });
    require_removal_inventory(&root).unwrap();
}

/// An earlier manager skips commands the user approved, without saying so.
#[test]
fn checkout_hook_commands_never_reach_a_manager_that_skips_approved_ones() {
    let (_temp, root) = profile();
    fs::write(
        root.join("hub.yml"),
        json!({"version":2,"hooks":{"after_checkout":[
            {"id":"install","action":"command","command":["/usr/bin/true"]}
        ]}})
        .to_string(),
    )
    .unwrap();
    let prepare = || Action::Prepare {
        workspace: "acme".into(),
        selection: crate::workspaces::model::PreparationRequest {
            operation: id().unwrap(),
            generation: id().unwrap(),
            from: None,
            repo_from: Vec::new(),
        },
        request_id: id().unwrap(),
    };
    let older = || {
        let capabilities = vec![state_requirement(&root).unwrap()];
        Identity::new("0.82.0".into(), VERSION, capabilities).unwrap()
    };
    let refuses: Answer = |_, _| panic!("the request must not reach this manager");

    let admission = Admission::new();
    let work = admission.hold().unwrap();
    let busy = FakeManager::serve(&root, older(), admission, Value::Null, refuses);
    // Where it could be replaced, its running work keeps it.
    for (launch, code) in [
        (true, "manager_outdated"),
        (false, "manager_upgrade_required"),
    ] {
        let error = request(&root, prepare(), launch).unwrap_err();
        assert_eq!(error.code, code, "{error:?}");
        assert_eq!(error.context["request_sent"], false);
        assert_eq!(error.context["manager_id"], busy.manager);
    }
    drop(work);
    drop(busy);

    // Without commands that need an answer, both builds do the same.
    fs::write(root.join("hub.yml"), "version: 2\n").unwrap();
    let _manager = FakeManager::serve(&root, older(), Admission::new(), Value::Null, |_, _| {
        Ok(json!("prepared"))
    });
    assert_eq!(request(&root, prepare(), false).unwrap(), "prepared");
}

#[test]
fn task_mutations_get_extended_deadline_and_reconcile_lost_replies() {
    use crate::features::task::model::{Change, Input};

    let note_action = |workspace: &str, request_id: Option<&str>| Action::Planning {
        name: "task_note_add".into(),
        input: Input {
            workspace: workspace.into(),
            if_revision: None,
            request_id: request_id.map(str::to_owned),
            changes: vec![Change {
                op: "note_add".into(),
                fields: json!({"text": "Saved before disconnect"}),
                key: None,
            }],
            ..Input::default()
        },
        origin: crate::workspaces::model::Origin::Mcp,
    };
    assert_eq!(reply_deadline(&note_action("w", None)), PROVIDER_ADMISSION);
    assert_eq!(
        reply_deadline(&Action::Planning {
            name: "task_show".into(),
            input: Input::default(),
            origin: crate::workspaces::model::Origin::Mcp,
        }),
        IO_TIMEOUT
    );

    let (temp, root) = profile();
    let checkout = temp.path().join("checkout");
    fs::create_dir(&checkout).unwrap();
    let engine = Engine::open(&root).unwrap();
    let (operation, _) = engine
        .reserve("acme".into(), &checkout, &checkout, &id().unwrap())
        .unwrap();
    engine
        .work(&operation.id, &operation.generation_id, false)
        .unwrap();
    let workspace = operation.workspace_id.clone();
    drop(engine);

    // 1. Disconnecting before the note is saved returns manager_timeout with
    // an auto-generated request_id so retrying cannot duplicate the write.
    let identity = Identity::new(
        env!("CARGO_PKG_VERSION").into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            TASK_OPTIONAL_REVISION.to_owned(),
        ],
    )
    .unwrap();
    let disconnected = FakeManager::serve(
        &root,
        identity.clone(),
        Admission::new(),
        Value::Null,
        disconnect,
    );
    let error = request(&root, note_action(&workspace, None), false).unwrap_err();
    assert_eq!(error.code, "manager_timeout", "{error:?}");
    assert_eq!(error.context["request_sent"], true);
    let generated = error.context["request_id"].as_str().unwrap();
    assert!(crate::workspaces::model::valid_id(generated), "{generated}");
    assert!(error.message.contains(generated), "{}", error.message);
    drop(disconnected);

    // 2. If the manager committed the note before dropping the reply,
    // reconciliation recovers the saved outcome directly instead of failing.
    let saved_request = id().unwrap();
    let engine = Engine::open(&root).unwrap();
    let saved_outcome = engine
        .planning(
            "task_note_add",
            &Input {
                workspace: workspace.clone(),
                if_revision: None,
                request_id: Some(saved_request.clone()),
                changes: vec![Change {
                    op: "note_add".into(),
                    fields: json!({"text": "Saved before disconnect"}),
                    key: None,
                }],
                ..Input::default()
            },
        )
        .unwrap();
    drop(engine);

    let refreshed_identity = Identity::new(
        env!("CARGO_PKG_VERSION").into(),
        VERSION,
        vec![
            state_requirement(&root).unwrap(),
            TASK_OPTIONAL_REVISION.to_owned(),
        ],
    )
    .unwrap();
    let _committed_then_lost = FakeManager::serve(
        &root,
        refreshed_identity,
        Admission::new(),
        Value::Null,
        disconnect,
    );
    let recovered = request(&root, note_action(&workspace, Some(&saved_request)), false).unwrap();
    assert_eq!(recovered, saved_outcome);
}
