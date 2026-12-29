//! Real control sockets exercise client selection and no-replay behavior.
//! These coordinators simulate release identities; native guard adoption and
//! independently built release compatibility have separate acceptance coverage.
use super::super::{Arc, Mutex, Request, identify, runtime_root};
use super::*;
use crate::workspaces::manager::handover::{CandidateStamp, DeferredRetry};
use canonic_supervisor_kit::{
    connection::Handoff,
    core::{Admission, ControlRole, Explicit},
    endpoint::Lease,
    protocol::ProductError,
    server::{self, Context, Handler},
};
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

#[test]
fn activation_projection_reuses_unchanged_state_and_reloads_after_commit() {
    let temp = tempfile::tempdir().unwrap();
    let mut store = storage::Store::open(&temp.path().join("state")).unwrap();
    let reads = std::cell::Cell::new(0);
    let read = || {
        reads.set(reads.get() + 1);
        Ok(None)
    };
    let mut activation = Activation::default();
    for _ in 0..100 {
        assert!(activation.observe(&store.root, read).is_none());
    }
    assert_eq!(reads.get(), 1);
    let mut state = store.state.clone();
    state.gateway_port = Some(4780);
    store.commit(state).unwrap();
    activation.observe(&store.root, read);
    assert_eq!(reads.get(), 2);
    let missing = temp.path().join("missing");
    activation.observe(&missing, read);
    activation.observe(&missing, read);
    assert_eq!(
        reads.get(),
        4,
        "missing metadata cannot authorize cache reuse"
    );
}

#[derive(Default)]
struct Observations {
    progress: Mutex<Value>,
    preparations: AtomicUsize,
    offers: AtomicUsize,
    retry: Mutex<Option<DeferredRetry>>,
    calls: AtomicUsize,
    lookups: AtomicUsize,
    request: Mutex<String>,
    closing: AtomicBool,
    lose_status: AtomicBool,
    defer: AtomicBool,
    installation_anchor: Mutex<Option<std::path::PathBuf>>,
    calls_at_prepare: AtomicUsize,
    /// While set, status controls hold the control lane's only worker.
    hold_status: Mutex<bool>,
    status_released: std::sync::Condvar,
}
struct Coordinator {
    admission: Admission,
    observations: Arc<Observations>,
    lose_reply: bool,
}
impl Handler for Coordinator {
    fn extensions(&self) -> &[&str] {
        &["handover_prepare", "handover_status", "operation"]
    }
    fn control_role(&self, request: &Control) -> ControlRole {
        if request.action == "handover_prepare" {
            ControlRole::Work
        } else {
            ControlRole::Inspection
        }
    }
    fn control(
        &self,
        request: &Control,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        match request.action.as_str() {
            "handover_status" => {
                let mut held = self.observations.hold_status.lock().unwrap();
                while *held {
                    held = self.observations.status_released.wait(held).unwrap();
                }
                drop(held);
                if self.observations.lose_status.swap(false, Ordering::SeqCst) {
                    context.stream.shutdown(std::net::Shutdown::Both).unwrap();
                }
                Ok(self.observations.progress.lock().unwrap().clone())
            }
            "handover_prepare" => {
                self.observations.offers.fetch_add(1, Ordering::SeqCst);
                let mut progress = self.observations.progress.lock().unwrap();
                let now = Instant::now();
                let mut retry = self.observations.retry.lock().unwrap();
                let stamp = request.arguments["candidate"]
                    .as_str()
                    .and_then(|candidate| CandidateStamp::read(Path::new(candidate)));
                if progress.is_null()
                    || (progress["phase"] == "deferred"
                        && retry
                            .as_ref()
                            .is_none_or(|retry| !retry.applies(stamp.as_ref(), now)))
                {
                    self.observations
                        .preparations
                        .fetch_add(1, Ordering::SeqCst);
                    self.observations.calls_at_prepare.store(
                        self.observations.calls.load(Ordering::SeqCst),
                        Ordering::SeqCst,
                    );
                    if self.observations.defer.load(Ordering::SeqCst) {
                        *retry = Some(DeferredRetry::new(stamp, now));
                        let installation = self.observations.installation_anchor.lock().unwrap();
                        let reason = installation.as_ref().map_or_else(
                            || crate::interface::mcp::HANDOVER_IMAGE_OUTSIDE_INSTALLATION.into(),
                            |anchor| {
                                let candidate =
                                    Path::new(request.arguments["candidate"].as_str().unwrap());
                                crate::interface::mcp::verify_handover_image(
                                    anchor,
                                    candidate,
                                    now + IO_TIMEOUT,
                                )
                                .expect_err("the current receipt selects a different image")
                                .to_string()
                            },
                        );
                        *progress = json!({"id":request.request_id,"phase":"deferred","error":{"message":reason}});
                        return Ok(progress.clone());
                    }
                    *progress = json!({"id":request.request_id,"phase":"preparing","selection":request.arguments["selection"]});
                    let admission = self.admission.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(200));
                        let _ = admission.drain();
                    });
                }
                Ok(progress.clone())
            }
            "operation" => {
                self.observations.lookups.fetch_add(1, Ordering::SeqCst);
                assert_eq!(
                    request.arguments["operation"],
                    *self.observations.request.lock().unwrap()
                );
                Ok(
                    json!({"operation_id":request.arguments["operation"],"phase":"accepted","live":true}),
                )
            }
            _ => panic!("unexpected control"),
        }
    }
    fn call(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Value, ProductError> {
        self.observations.calls.fetch_add(1, Ordering::SeqCst);
        *self.observations.request.lock().unwrap() = request.request_id.clone();
        if self.lose_reply {
            context.stream.shutdown(std::net::Shutdown::Both).unwrap();
        }
        Ok(json!({"received":request.payload}))
    }

    fn open(
        &self,
        request: &Request,
        context: &Context<'_>,
    ) -> std::result::Result<Handoff, ProductError> {
        self.call(request, context)?;
        Err(ProductError(Value::Null))
    }
}

struct Fixture {
    _temporary: tempfile::TempDir,
    root: std::path::PathBuf,
    runtime: Root,
    observations: Arc<Observations>,
    original_admission: Admission,
    successor_admission: Admission,
    serving: Option<std::thread::JoinHandle<()>>,
}
impl Fixture {
    fn new(source: &str, successor: &str, lose_reply: bool) -> Self {
        Self::with_protocol(source, VERSION, successor, lose_reply)
    }

    fn with_protocol(
        source: &str,
        source_protocol: u32,
        successor: &str,
        lose_reply: bool,
    ) -> Self {
        let temporary = tempfile::tempdir_in("/tmp").unwrap();
        let root = temporary.path().canonicalize().unwrap().join("state");
        drop(storage::Store::open(&root).unwrap());
        let runtime = runtime_root(&root).unwrap();
        let observations = Arc::new(Observations::default());
        let shared = Arc::clone(&observations);
        let source = source.to_owned();
        let successor = successor.to_owned();
        let path = root.clone();
        let endpoints = runtime.clone();
        let original_admission = Admission::new();
        let successor_admission = Admission::new();
        let managers = [
            (source, original_admission.clone()),
            (successor, successor_admission.clone()),
        ];
        let serving = std::thread::spawn(move || {
            // Both simulated managers run in this process. Hold its lease
            // across the switch so clients can follow the in-flight handover.
            // Readiness probes can briefly hold the lock during startup.
            let lease = Arc::new(
                Lease::acquire(&endpoints, IO_TIMEOUT)
                    .expect("fixture coordinator could not acquire its lease"),
            );
            for (index, (build, admission)) in managers.into_iter().enumerate() {
                if shared.closing.load(Ordering::SeqCst) {
                    break;
                }
                if index == 1 {
                    drop(storage::Store::open_leased(&path, &lease).unwrap());
                    *shared.progress.lock().unwrap() = json!({"phase":"active"});
                }
                let identity = Identity::new(
                    build,
                    if index == 0 { source_protocol } else { VERSION },
                    vec![
                        state_requirement(&path).unwrap(),
                        CAPABILITY.into(),
                        UPGRADE_CAPABILITY.into(),
                    ],
                )
                .unwrap();
                server::serve(
                    Arc::clone(&lease),
                    identity,
                    admission.clone(),
                    Arc::new(Coordinator {
                        admission,
                        observations: Arc::clone(&shared),
                        lose_reply,
                    }),
                    &Explicit,
                    server::Options::default(),
                )
                .unwrap();
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while identify(&runtime).is_none() {
            assert!(Instant::now() < deadline, "coordinator did not bind");
            std::thread::sleep(Duration::from_millis(5));
        }
        Self {
            _temporary: temporary,
            root,
            runtime,
            observations,
            original_admission,
            successor_admission,
            serving: Some(serving),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.observations.closing.store(true, Ordering::SeqCst);
        let _ = self.original_admission.drain();
        let _ = self.successor_admission.drain();
        if let Some(serving) = self.serving.take() {
            serving.join().unwrap();
        }
    }
}

fn select_fixture(fixture: &Fixture, build: &str, until: Instant) -> Result<Option<Identity>> {
    ensure_build(
        &fixture.root,
        &fixture.runtime,
        build,
        until,
        SelectionMode::Compatible,
        None,
    )
}

#[test]
fn automatic_upgrade_concurrent_clients_join_one_attempt_and_ready_writer() {
    let fixture = Fixture::with_protocol("0.1.0", VERSION - 1, "0.2.0", false);
    std::thread::scope(|scope| {
        let barrier = Arc::new(std::sync::Barrier::new(4));
        for _ in 0..4 {
            let barrier = Arc::clone(&barrier);
            let fixture = &fixture;
            scope.spawn(move || {
                barrier.wait();
                select_fixture(fixture, "0.2.0", deadline()).unwrap();
                assert_eq!(identify(&fixture.runtime).unwrap().0.build, "0.2.0");
            });
        }
    });
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn automatic_upgrade_lost_status_observation_retries_without_sending_work() {
    let fixture = Fixture::with_protocol("0.1.0", VERSION - 1, "0.2.0", false);
    fixture
        .observations
        .lose_status
        .store(true, Ordering::SeqCst);
    select_fixture(&fixture, "0.2.0", deadline()).unwrap();
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn automatic_upgrade_a_full_control_lane_delays_selection_instead_of_skipping_it() {
    let fixture = Fixture::new("0.2.0", "0.2.0", false);
    *fixture.observations.hold_status.lock().unwrap() = true;
    let refused = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        // One held worker plus its queue; the surplus is refused at once.
        for _ in 0..12 {
            scope.spawn(|| {
                let request = built_in_request("handover_status", None).unwrap();
                match client::control(&fixture.runtime, &request, &options(IO_TIMEOUT)) {
                    Ok(reply) if reply.code.is_none() => {}
                    _ => {
                        refused.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        }
        let until = Instant::now() + Duration::from_secs(5);
        while refused.load(Ordering::SeqCst) == 0 {
            assert!(Instant::now() < until, "the control lane did not fill");
            std::thread::sleep(Duration::from_millis(5));
        }
        let observations = Arc::clone(&fixture.observations);
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            *observations.hold_status.lock().unwrap() = false;
            observations.status_released.notify_all();
        });
        let selected = select_fixture(&fixture, "0.2.0", deadline()).unwrap();
        assert_eq!(
            selected.map(|manager| manager.build).as_deref(),
            Some("0.2.0")
        );
    });
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn automatic_upgrade_an_exhausted_wait_budget_is_not_renewed() {
    let fixture = Fixture::new("0.1.0", "0.2.0", false);
    let expired = Instant::now();
    for _ in 0..2 {
        let error = select_fixture(&fixture, "0.2.0", expired).unwrap_err();
        assert_eq!(error.code, "handover_timeout");
        assert_eq!(error.context["request_sent"], false);
    }
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn automatic_upgrade_uses_release_precedence_and_inspection_never_selects() {
    for (running, client) in [
        ("1.0.0", "1.0.0"),
        ("1.0.0+old", "1.0.0+new"),
        ("1.1.0", "1.0.0"),
        ("development", "1.0.0"),
    ] {
        let fixture = Fixture::new(running, client, false);
        select_fixture(&fixture, client, deadline()).unwrap();
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    }
    let fixture = Fixture::new("0.0.1", env!("CARGO_PKG_VERSION"), false);
    super::super::request_with(&fixture.root, Action::List { removed: false }, false, false)
        .unwrap();
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
    for action in [
        Action::Collection {
            name: "workspace_list".into(),
            workspace: None,
            page: crate::features::pagination::Arguments::default(),
            filters: crate::features::task::filter::Filters::default(),
            removed: false,
            details: false,
        },
        Action::LogPage {
            workspace: "acme".into(),
            operation: None,
            service: Some("worker".into()),
            stream: "stdout".into(),
            cursor: None,
            limit: None,
            tail: None,
        },
    ] {
        let fixture = Fixture::new("0.0.1", env!("CARGO_PKG_VERSION"), false);
        super::super::request_with(&fixture.root, action, true, false).unwrap();
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn automatic_upgrade_lost_mutation_reply_queries_stable_id_without_replay() {
    let fixture = Fixture::new(env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_VERSION"), true);
    let request = crate::workspaces::model::id().unwrap();
    let error = super::super::request_with(
        &fixture.root,
        Action::StopWorkspace {
            workspace: "acme".into(),
            request_id: request.clone(),
        },
        true,
        false,
    )
    .unwrap_err();
    assert_eq!(error.context["replayed"], false);
    assert_eq!(error.context["admission"], "admitted");
    assert_eq!(error.context["operation_id"], request);
    assert!(error.message.contains(&format!("operation show {request}")));
    assert_eq!(error.context["observed_outcome"]["operation_id"], request);
    assert_eq!(error.context["reconciliation"], "observed");
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.observations.lookups.load(Ordering::SeqCst), 1);
}

#[test]
fn lost_mutation_reply_without_a_record_does_not_offer_an_operation_id() {
    let temporary = tempfile::tempdir_in("/tmp").unwrap();
    let root = temporary.path().canonicalize().unwrap().join("state");
    drop(storage::Store::open(&root).unwrap());
    let request = crate::workspaces::model::id().unwrap();
    let error = reconcile(
        &root,
        exchange_error(&RuntimeError::OutcomeUnknown(request.clone())),
        &request,
    );
    assert_eq!(error.context["request_id"], request);
    assert_eq!(error.context["admission"], "unknown");
    assert_eq!(error.context["reconciliation"], "unavailable");
    assert!(!error.context.contains_key("operation_id"));
    assert!(error.message.contains("may have been admitted"));
    assert!(!error.message.contains("operation show"));
}

#[test]
fn lost_mutation_reply_resolves_a_saved_request_to_its_operation_id() {
    let temporary = tempfile::tempdir_in("/tmp").unwrap();
    let root = temporary.path().canonicalize().unwrap().join("state");
    let checkout = temporary.path().join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    let request = crate::workspaces::model::id().unwrap();
    let operation = {
        let engine = crate::workspaces::engine::Engine::open(&root).unwrap();
        let original = crate::workspaces::model::id().unwrap();
        engine
            .reserve("acme".into(), &checkout, &checkout, &original)
            .unwrap();
        engine
            .reserve("acme".into(), &checkout, &checkout, &request)
            .unwrap()
            .0
            .id
    };
    assert_ne!(operation, request);
    let error = reconcile(
        &root,
        exchange_error(&RuntimeError::OutcomeUnknown(request.clone())),
        &request,
    );
    assert_eq!(error.context["request_id"], request);
    assert_eq!(error.context["admission"], "admitted");
    assert_eq!(error.context["operation_id"], operation);
    assert!(
        error
            .message
            .contains(&format!("operation show {operation}"))
    );
}

#[test]
fn automatic_upgrade_distinguishes_a_fenced_failure_from_reconciled_history() {
    for current in [true, false] {
        let fixture = Fixture::new(env!("CARGO_PKG_VERSION"), env!("CARGO_PKG_VERSION"), false);
        *fixture.observations.progress.lock().unwrap() =
            json!({"phase":"failed","current":current});
        let result = ensure(
            &fixture.root,
            &fixture.runtime,
            deadline(),
            SelectionMode::Compatible,
        );
        if current {
            assert_eq!(result.unwrap_err().code, "handover_failed");
        } else {
            result.unwrap();
        }
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn process_run_selects_the_newer_manager_before_inputs_or_dispatch() {
    for action in [
        Action::TargetInputs {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            config: None,
        },
        Action::RunTargets {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            request_id: crate::workspaces::model::id().unwrap(),
            detach: true,
            show_private: true,
            environment: BTreeMap::new(),
            overrides: BTreeMap::new(),
            config: None,
            reviewed_startup: None,
        },
    ] {
        let fixture = Fixture::new("0.56.0", env!("CARGO_PKG_VERSION"), false);
        let doctor = crate::workspaces::inspection::doctor::manager_status(Some(&fixture.root));
        assert_eq!(doctor["binary_version"], "0.56.0");
        assert_eq!(doctor["protocol"], VERSION);
        assert_eq!(doctor["code"], "manager_outdated");
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
        super::super::request_with(&fixture.root, action, true, false).unwrap();
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
        assert_eq!(
            fixture.observations.calls_at_prepare.load(Ordering::SeqCst),
            0
        );
        assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            identify(&fixture.runtime).unwrap().0.build,
            env!("CARGO_PKG_VERSION")
        );
    }
}

#[test]
fn process_run_selects_the_pinned_worker_release() {
    let worker = "99.0.0";
    let fixture = Fixture::new(env!("CARGO_PKG_VERSION"), worker, false);
    let image = std::env::current_exe().unwrap();
    super::super::request_for_run(
        &fixture.root,
        Action::TargetInputs {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            config: None,
        },
        Some((worker, &image)),
    )
    .unwrap();
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.observations.calls_at_prepare.load(Ordering::SeqCst),
        0
    );
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
    assert_eq!(identify(&fixture.runtime).unwrap().0.build, worker);
}

#[test]
fn process_run_reselects_after_a_replacement_refuses_the_selected_capability() {
    use super::super::{RunSelection, envelope};

    for owner in [false, true] {
        let build = env!("CARGO_PKG_VERSION");
        let older = "0.56.0";
        let fixture = Fixture::new(build, older, false);
        let original = identify(&fixture.runtime).unwrap().0;
        let required = state_requirement(&fixture.root).unwrap();
        fixture.observations.defer.store(true, Ordering::SeqCst);
        let selection = RunSelection {
            root: &fixture.root,
            runtime: &fixture.runtime,
            budget: Budget::new(),
            admission: SelectionMode::ProcessRun(None),
        };
        let action = Action::RunTargets {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            request_id: crate::workspaces::model::id().unwrap(),
            detach: !owner,
            show_private: false,
            environment: BTreeMap::new(),
            overrides: BTreeMap::new(),
            config: None,
            reviewed_startup: None,
        };
        let mut request = envelope(
            None,
            crate::workspaces::manager::transport::Payload::Action(action),
            vec![],
        )
        .unwrap();
        let exchanges = std::cell::Cell::new(0);
        let error = selection
            .deliver(&mut request, true, owner, |request| {
                exchanges.set(exchanges.get() + 1);
                assert_eq!(request.requires[0], required);
                client::control(
                    &fixture.runtime,
                    &built_in_request("drain", Some(&original.manager_id)).unwrap(),
                    &options(IO_TIMEOUT),
                )
                .unwrap();
                let until = Instant::now() + Duration::from_secs(5);
                loop {
                    if identify(&fixture.runtime).is_some_and(|(manager, _)| manager.build == older)
                    {
                        break;
                    }
                    assert!(Instant::now() < until, "replacement did not bind");
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_ne!(state_requirement(&fixture.root).unwrap(), required);
                *fixture.observations.progress.lock().unwrap() = Value::Null;
                let reply = if owner {
                    client::open(&fixture.runtime, request, &options(IO_TIMEOUT))
                        .map(|(reply, _)| reply)
                } else {
                    client::call(&fixture.runtime, request, &options(IO_TIMEOUT))
                };
                assert!(
                    matches!(reply, Err(RuntimeError::Incompatible)),
                    "{reply:?}"
                );
                reply
            })
            .unwrap_err();
        assert_eq!(error.code, "handover_deferred");
        assert_eq!(error.context["request_sent"], false);
        assert_eq!(exchanges.get(), 1);
        assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn process_run_from_a_superseded_worker_requests_mcp_reconnect() {
    let fixture = Fixture::new("1.0.0", "2.0.0", false);
    let installation = fixture.root.parent().unwrap();
    let anchor = installation.join("hub");
    let store = installation.join(".hub-mcp");
    let worker = store.join("a".repeat(64)).join("hub");
    std::fs::create_dir_all(worker.parent().unwrap()).unwrap();
    std::fs::write(&worker, b"retained worker image").unwrap();
    let digest = "b".repeat(64);
    let receipt = json!({
        "format":1,"anchor":anchor,"image":store.join(&digest).join("hub"),
        "digest":digest,"build":"3.0.0","resident":"fixture",
        "wire":canonic_mcp_kit::worker::wire::VERSION
    });
    // Owner-only, as the installer writes it; MCP Kit refuses a receipt that
    // the host umask left group- or world-writable.
    crate::workspaces::storage::atomic(
        &installation.join("hub.mcp-update.json"),
        &serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    *fixture.observations.installation_anchor.lock().unwrap() = Some(anchor);
    fixture.observations.defer.store(true, Ordering::SeqCst);
    let error = super::super::request_for_run(
        &fixture.root,
        Action::TargetInputs {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            config: None,
        },
        Some(("2.0.0", &worker)),
    )
    .unwrap_err();
    assert_eq!(error.code, "handover_deferred");
    assert_eq!(error.context["request_sent"], false);
    assert_eq!(error.context["recovery_action"], "reconnect_mcp");
    assert_eq!(
        error.context["handover"]["error"]["message"],
        crate::interface::mcp::HANDOVER_IMAGE_OUTSIDE_INSTALLATION
    );
    assert!(error.message.contains("Reconnect the Hub MCP session"));
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
    assert_eq!(identify(&fixture.runtime).unwrap().0.build, "1.0.0");
}

#[test]
fn process_run_reports_handover_deferral_before_reading_inputs() {
    let fixture = Fixture::new("0.56.0", env!("CARGO_PKG_VERSION"), false);
    fixture.observations.defer.store(true, Ordering::SeqCst);
    let error = super::super::request_with(
        &fixture.root,
        Action::TargetInputs {
            workspace: "acme".into(),
            targets: vec!["worker".into()],
            config: None,
        },
        true,
        false,
    )
    .unwrap_err();
    assert_eq!(error.code, "handover_deferred");
    assert_eq!(error.context["request_sent"], false);
    assert_eq!(error.message, "candidate is outside this Hub installation");
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
    assert_eq!(identify(&fixture.runtime).unwrap().0.build, "0.56.0");
}

#[test]
fn process_run_selection_can_continue_after_idle_retirement_refuses_identity() {
    let build = env!("CARGO_PKG_VERSION");
    let fixture = Fixture::new(build, build, false);
    let original = identify(&fixture.runtime).unwrap().0;
    // Finish a pre-existing read after retirement has closed new controls.
    let observer = fixture.original_admission.control().unwrap();
    assert!(fixture.original_admission.retire_if_empty());
    assert!(fixture.runtime.leased().unwrap());
    let admission = SelectionMode::ProcessRun(None);
    assert!(
        ensure(&fixture.root, &fixture.runtime, deadline(), admission)
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
    drop(observer);

    let until = Instant::now() + Duration::from_secs(5);
    loop {
        if identify(&fixture.runtime)
            .is_some_and(|(current, _)| current.manager_id != original.manager_id)
        {
            break;
        }
        assert!(Instant::now() < until, "successor did not serve");
        std::thread::sleep(Duration::from_millis(5));
    }
    let action = Action::TargetInputs {
        workspace: "acme".into(),
        targets: vec!["worker".into()],
        config: None,
    };
    super::super::request_for_run(&fixture.root, action, None).unwrap();
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn process_run_identity_query_failure_reports_safe_retry() {
    let temporary = tempfile::tempdir_in("/tmp").unwrap();
    let root = temporary.path().canonicalize().unwrap().join("state");
    let runtime = runtime_root(&root).unwrap();
    let lease = Lease::acquire(&runtime, Duration::ZERO).unwrap();
    let endpoint = lease.bind(true).unwrap();
    let error = std::thread::scope(|scope| {
        scope.spawn(move || {
            let listener = endpoint.listener();
            listener.set_nonblocking(true).unwrap();
            let until = Instant::now() + IO_TIMEOUT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until, "client did not send the probe");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            // On macOS the accepted socket inherits the listener's nonblocking mode.
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
            let request: Control =
                canonic_supervisor_kit::frame::read_json(&mut stream, 4096).unwrap();
            assert_eq!(request.action, "identity");
            // Drop the probe after receiving it but before acknowledging it.
        });
        ensure(&root, &runtime, deadline(), SelectionMode::ProcessRun(None)).unwrap_err()
    });
    assert_eq!(error.code, "manager_timeout");
    assert_eq!(error.context["request_sent"], false);
    assert!(error.message.contains("No process run request was sent"));
    assert!(error.message.contains("Retry the same run"));
}

#[test]
fn compatible_manager_serves_command_inputs_without_offering_an_upgrade() {
    let fixture = Fixture::new("0.0.1", env!("CARGO_PKG_VERSION"), false);
    super::super::request_with(
        &fixture.root,
        Action::CommandInputs {
            workspace: "acme".into(),
            named_command: None,
            config: None,
        },
        true,
        false,
    )
    .unwrap();
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 1);
    assert_eq!(identify(&fixture.runtime).unwrap().0.build, "0.0.1");
}

#[test]
fn a_legacy_shield_launch_token_is_never_forwarded_to_a_retained_manager() {
    let fixture = Fixture::new("0.0.1", env!("CARGO_PKG_VERSION"), false);
    let input = serde_json::from_value(json!({
        "workspace": "acme",
        "request_id": crate::workspaces::model::id().unwrap(),
        "kind": "shell",
        "argv": ["claude"],
        "environment": {"SHIELD_LAUNCH_TOKEN":"fixture-token"},
        "terminal": {"rows": 24, "cols": 80}
    }))
    .unwrap();
    let result = super::super::begin_execution_cancellable(
        &fixture.root,
        Action::AdHoc { input },
        None,
        None,
    );
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 0);
    let error = result.unwrap_err();
    assert_eq!(error.code, "shield_mode_retired");
    assert_eq!(error.context["request_sent"], false);
}

#[test]
fn compatible_manager_admits_work_before_a_deferred_upgrade() {
    let fixture = Fixture::new("0.0.1", env!("CARGO_PKG_VERSION"), false);
    fixture.observations.defer.store(true, Ordering::SeqCst);
    for _ in 0..2 {
        super::super::request_with(
            &fixture.root,
            Action::GatewayEnable { port: None },
            true,
            false,
        )
        .unwrap();
    }
    assert_eq!(
        fixture.observations.calls_at_prepare.load(Ordering::SeqCst),
        1
    );
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.observations.offers.load(Ordering::SeqCst), 2);
    assert_eq!(fixture.observations.preparations.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture.observations.progress.lock().unwrap()["phase"],
        "deferred"
    );

    // Stops can clear the reason for deferral without first offering another upgrade.
    super::super::request_with(
        &fixture.root,
        Action::StopWorkspace {
            workspace: "acme".into(),
            request_id: crate::workspaces::model::id().unwrap(),
        },
        true,
        false,
    )
    .unwrap();
    assert_eq!(fixture.observations.calls.load(Ordering::SeqCst), 3);
    assert_eq!(fixture.observations.offers.load(Ordering::SeqCst), 2);
    assert_eq!(identify(&fixture.runtime).unwrap().0.build, "0.0.1");
}
