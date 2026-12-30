//! Managed applications exercise native processes, private profiles and live sockets.
use super::fixtures::{self, wait};
use canonic_supervisor_kit::{
    application::{
        Application, Context, Controller, Failure, Group, Launch, Manager, Observation, Phase,
        Policy, Presentation, Probe, Profile, Program, Queue, Restart, Result,
    },
    core::Admission,
    endpoint::{self, Lease},
    server,
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

fn deadline() -> Instant {
    Instant::now() + Duration::from_secs(10)
}

fn policy() -> Policy {
    Policy {
        grace: Duration::from_millis(100),
        health_interval: Duration::from_millis(25),
        ..Policy::default()
    }
}

const CHILD_ARGS: [&str; 3] = ["--exact", "applications::child", "--nocapture"];

fn program(probe: Probe) -> Program {
    let mut helper = Program::new(std::env::current_exe().unwrap(), probe);
    helper.args = CHILD_ARGS.map(Into::into).into();
    helper
        .environment
        .push(("ACME_CHILD".into(), "serve".into()));
    helper
}

#[test]
fn child() {
    let Ok(mode) = std::env::var("ACME_CHILD") else {
        return;
    };
    if mode == "exit" {
        std::process::exit(11);
    }
    if let Some(profile) = std::env::var_os("SUPERVISOR_PROFILE") {
        assert_eq!(
            std::env::current_dir().unwrap().canonicalize().unwrap(),
            std::path::Path::new(&profile).canonicalize().unwrap()
        );
        std::fs::write("prepared", b"ok").unwrap();
    }
    if mode == "dialog" {
        assert!(std::env::args().any(|arg| arg == "--quiet"));
        assert_eq!(std::fs::read("settings").unwrap(), b"private");
        std::fs::write("prompt", b"initialize").unwrap();
        wait(|| std::path::Path::new("confirmed").exists().then_some(()));
        std::fs::write("available", b"ok").unwrap();
        wait(|| std::path::Path::new("close").exists().then_some(()));
        std::fs::write("closed", b"ok").unwrap();
        return;
    }
    let mut descendant = None;
    if mode == "tree" || mode == "escape" {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(CHILD_ARGS).env("ACME_CHILD", "descendant");
        #[cfg(unix)]
        if mode == "escape" {
            use std::os::unix::process::CommandExt;
            command.process_group(0).env("ACME_CHILD", "escaped");
        }
        descendant = Some(command.spawn().unwrap());
    }
    if mode == "descendant" || mode == "escaped" {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        std::fs::write("address", listener.local_addr().unwrap().to_string()).unwrap();
        if mode == "escaped" {
            listener.set_nonblocking(true).unwrap();
            let until = deadline();
            while Instant::now() < until && listener.accept().is_err() {
                std::thread::sleep(Duration::from_millis(10));
            }
            std::process::exit(0);
        }
        std::thread::park();
        drop(listener);
    }
    print!("acme-");
    std::io::stdout().flush().unwrap();
    println!("ready");
    println!("{}", "x".repeat(4096));
    std::thread::park();
    if let Some(mut child) = descendant {
        let _ = child.wait();
    }
}

#[test]
fn shared_start_bounded_diagnostics_persistent_and_temporary_profiles() {
    let (temp, _) = fixtures::root();
    let parent = temp.path().join("store");
    let config = Policy {
        profile: Some(Profile::Persistent(parent.clone())),
        output_bytes: 32,
        ..policy()
    };
    let helper = program(Probe::Output(b"acme-ready".to_vec()));
    let app = Application::new(helper.clone(), config.clone()).unwrap();
    let session = std::thread::scope(|scope| {
        let first = scope.spawn(|| app.ensure_running(deadline()).unwrap());
        let second = app.ensure_running(deadline()).unwrap();
        assert!(Arc::ptr_eq(&first.join().unwrap(), &second));
        second
    });
    assert!(session.pid.is_some());
    let conflict = Application::new(helper.clone(), config).unwrap();
    assert_eq!(
        conflict.ensure_running(deadline()).unwrap_err(),
        Failure::Profile
    );
    app.stop(deadline()).unwrap();
    assert!(app.current().is_none());
    assert_eq!(app.output().len(), 32);
    assert_eq!(std::fs::read(parent.join("data/prepared")).unwrap(), b"ok");

    let private = temp.path().join("temporary");
    let temporary = Application::new(
        helper,
        Policy {
            profile: Some(Profile::Temporary(private.clone())),
            ..policy()
        },
    )
    .unwrap();
    temporary.ensure_running(deadline()).unwrap();
    temporary.stop(deadline()).unwrap();
    assert_eq!(std::fs::read_dir(private).unwrap().count(), 0);
}

#[test]
fn stopping_the_tree_releases_a_descendant_listener() {
    let (temp, _) = fixtures::root();
    let mut helper = program(Probe::Output(b"acme-ready".to_vec()));
    helper.environment[0].1 = "tree".into();
    let app = Application::new(
        helper,
        Policy {
            profile: Some(Profile::Persistent(temp.path().join("tree"))),
            ..policy()
        },
    )
    .unwrap();
    app.ensure_running(deadline()).unwrap();
    let addr = wait(|| {
        std::fs::read_to_string(temp.path().join("tree/data/address"))
            .ok()?
            .parse::<std::net::SocketAddr>()
            .ok()
    });
    assert!(TcpListener::bind(addr).is_err());
    app.stop(deadline()).unwrap();
    drop(wait(|| TcpListener::bind(addr).ok()));
}

#[test]
fn early_exit_exhausts_retry_budget_and_cancellation_interrupts_backoff() {
    let mut helper = program(Probe::Output(b"never".to_vec()));
    helper.environment[0].1 = "exit".into();
    let mut config = policy();
    config.restart = Restart {
        retries: 2,
        initial: Duration::from_millis(5),
        ..Restart::default()
    };
    let app = Application::new(helper.clone(), config.clone()).unwrap();
    assert_eq!(app.ensure_running(deadline()).unwrap_err(), Failure::Exited);
    let events = app.events();
    assert_eq!(events.last().unwrap().generation, 3);
    assert_eq!(
        events
            .iter()
            .filter(|e| e.phase == Phase::Restarting)
            .count(),
        2
    );
    config.restart.initial = Duration::from_secs(10);
    let app = Application::new(helper, config).unwrap();
    app.start().unwrap();
    wait(|| (app.events().last()?.phase == Phase::Restarting).then_some(()));
    app.stop(deadline()).unwrap();
    assert_eq!(app.events().last().unwrap().generation, 1);
}

#[test]
fn activation_requires_a_peer_and_socket_probes_wait_for_readiness() {
    let (_temp, root) = fixtures::root();
    let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let endpoint = lease.bind(false).unwrap();
    let app = Application::new(program(Probe::Local(endpoint.path().into())), policy()).unwrap();
    assert!(app.accept(&endpoint, deadline()).unwrap().is_none());
    assert_eq!(app.events().len(), 1);
    let mut client = endpoint::connect(&root, false, Duration::from_secs(1)).unwrap();
    let mut connection = wait(|| app.accept(&endpoint, deadline()).unwrap());
    connection.stream.set_nonblocking(false).unwrap();
    connection.stream.write_all(b"started").unwrap();
    let mut reply = [0; 7];
    client.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"started");
    app.stop(deadline()).unwrap();
}

#[test]
fn http_requires_success_even_when_tcp_is_ready() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let app = Application::new(
        program(Probe::Http {
            address,
            path: "/ready".into(),
        }),
        policy(),
    )
    .unwrap();
    listener.set_nonblocking(true).unwrap();
    app.start().unwrap();
    for status in ["503 Busy", "200 OK"] {
        let (mut peer, _) = wait(|| listener.accept().ok());
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut request = [0; 10];
        peer.read_exact(&mut request).unwrap();
        assert_eq!(&request, b"GET /ready");
        let mut headers = Vec::new();
        while !headers.ends_with(b"\r\n\r\n") {
            let mut byte = [0];
            peer.read_exact(&mut byte).unwrap();
            headers.push(byte[0]);
        }
        assert!(app.current().is_none());
        write!(peer, "HTTP/1.1 {status}\r\n\r\n").unwrap();
    }
    app.ensure_running(deadline()).unwrap();
    app.stop(deadline()).unwrap();
}

#[test]
fn upgraded_hosts_reattach_without_taking_ownership() {
    let (_temp, root) = fixtures::root();
    let gate = Admission::new();
    let server = fixtures::thread_server(
        &root,
        &gate,
        Arc::new(fixtures::Acme::default()),
        server::Options::default(),
    );
    let identity = fixtures::ready(&root);
    for _ in 0..2 {
        let host = Application::new(
            Manager {
                root: root.clone(),
                protocol: identity.protocol,
                requires: identity.capabilities.clone(),
                launcher: None,
            },
            policy(),
        )
        .unwrap();
        let session = host.ensure_running(deadline()).unwrap();
        assert!(session.pid.is_none());
        assert_eq!(session.connection.manager_id, identity.manager_id);
        host.stop(deadline()).unwrap();
        assert_eq!(fixtures::ready(&root).manager_id, identity.manager_id);
    }
    assert!(gate.drain());
    server.join().unwrap().unwrap();
}

#[test]
fn tcp_readiness_observes_a_listening_service() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let app = Application::new(program(Probe::Tcp(address)), policy()).unwrap();
    app.ensure_running(deadline()).unwrap();
    app.stop(deadline()).unwrap();
}

#[test]
fn missing_banner_times_out_and_cleans_up() {
    let waiting = Application::new(
        program(Probe::Output(b"never-ready".to_vec())),
        Policy {
            startup: Duration::from_millis(250),
            ..policy()
        },
    )
    .unwrap();
    assert_eq!(
        waiting.ensure_running(deadline()).unwrap_err(),
        Failure::Timeout
    );
    assert_eq!(waiting.events().last().unwrap().phase, Phase::Failed);
}

#[derive(Default)]
struct External {
    launches: AtomicUsize,
    waiting: AtomicBool,
    unhealthy: AtomicBool,
    never_healthy: AtomicBool,
}

struct Adapter(Arc<External>);

impl Controller for Adapter {
    type Connection = usize;
    fn launch(&self, _: &Context<'_>) -> Result<Launch> {
        self.0.launches.fetch_add(1, Ordering::SeqCst);
        Ok(Launch::Attached)
    }

    fn observe(&self, _: &Context<'_>) -> Result<Observation<usize>> {
        if self.0.waiting.load(Ordering::SeqCst) {
            Ok(Observation::WaitingForUser)
        } else {
            Ok(Observation::Ready(self.0.launches.load(Ordering::SeqCst)))
        }
    }

    fn healthy(&self, _: &Context<'_>, _: &usize) -> Result<bool> {
        Ok(!self.0.never_healthy.load(Ordering::SeqCst)
            && !self.0.unhealthy.swap(false, Ordering::SeqCst))
    }
}

#[test]
fn health_failure_revokes_a_session_and_publishes_a_new_generation() {
    let controller = Arc::new(External::default());
    let mut config = policy();
    config.failures = 1;
    config.restart.retries = 1;
    let app = Application::new(Adapter(controller.clone()), config).unwrap();
    controller.waiting.store(true, Ordering::SeqCst);
    app.start().unwrap();
    wait(|| (app.events().last()?.phase == Phase::WaitingForUser).then_some(()));
    assert_eq!(
        app.ensure_until(deadline(), || true).unwrap_err(),
        Failure::Cancelled
    );
    controller.waiting.store(false, Ordering::SeqCst);
    let old = app.ensure_running(deadline()).unwrap();
    controller.unhealthy.store(true, Ordering::SeqCst);
    let new = wait(|| app.current().filter(|s| s.generation > old.generation));
    assert_eq!((old.connection, new.connection), (1, 2));
    assert!(
        app.events()
            .iter()
            .any(|event| event.phase == Phase::Degraded)
    );
    app.stop(deadline()).unwrap();
}

/// Observes a separately running manager and never owns it.
struct Daemon {
    root: endpoint::Root,
    unhealthy: Arc<AtomicBool>,
}

impl Controller for Daemon {
    type Connection = String;
    fn launch(&self, _: &Context<'_>) -> Result<Launch> {
        Ok(Launch::Attached)
    }

    fn observe(&self, _: &Context<'_>) -> Result<Observation<String>> {
        Ok(Observation::Ready(fixtures::ready(&self.root).manager_id))
    }

    fn healthy(&self, _: &Context<'_>, _: &String) -> Result<bool> {
        Ok(!self.unhealthy.swap(false, Ordering::SeqCst))
    }
}

#[test]
fn an_attached_daemon_outlives_its_withdrawn_sessions_and_its_monitor() {
    let (_temp, root) = fixtures::root();
    let mut daemon = fixtures::child(&root, "manager");
    let unhealthy = Arc::new(AtomicBool::new(false));
    let app = Application::new(
        Daemon {
            root: root.clone(),
            unhealthy: unhealthy.clone(),
        },
        Policy {
            failures: 1,
            restart: Restart {
                retries: 1,
                ..Restart::default()
            },
            ..policy()
        },
    )
    .unwrap();
    let old = app.ensure_running(deadline()).unwrap();
    unhealthy.store(true, Ordering::SeqCst);
    let new = wait(|| app.current().filter(|s| s.generation > old.generation));
    assert_eq!(new.connection, old.connection);
    drop(app);
    assert_eq!(fixtures::ready(&root).manager_id, old.connection);
    assert!(daemon.0.try_wait().unwrap().is_none());
}

#[test]
fn queue_shares_only_concurrent_identical_jobs_and_rejects_overload() {
    let app = Arc::new(Application::new(Adapter(Arc::new(External::default())), policy()).unwrap());
    let queue = Queue::new(app.clone(), 1).unwrap();
    let (tx, rx) = mpsc::channel();
    let first = queue
        .submit("a", deadline(), move |_, _| {
            rx.recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(42)
        })
        .unwrap();
    let duplicate = queue
        .submit("a", deadline(), |_, _| panic!("must share"))
        .unwrap();
    assert!(matches!(
        queue.submit("b", deadline(), |_, _| Ok(0)),
        Err(Failure::Capacity)
    ));
    tx.send(()).unwrap();
    assert!(Arc::ptr_eq(
        &first.wait(deadline()).unwrap(),
        &duplicate.wait(deadline()).unwrap()
    ));
    assert_eq!(
        *queue
            .submit("a", deadline(), |_, _| Ok(9))
            .unwrap()
            .wait(deadline())
            .unwrap(),
        9
    );
    app.stop(deadline()).unwrap();
}

struct Ordered(&'static str, Arc<Mutex<Vec<String>>>);

impl Controller for Ordered {
    type Connection = ();
    fn launch(&self, _: &Context<'_>) -> Result<Launch> {
        self.1.lock().unwrap().push(format!("start {}", self.0));
        if self.0 == "broken" {
            return Err(Failure::Controller);
        }
        let mut command = Command::new(std::env::current_exe()?);
        command.args(CHILD_ARGS).env("ACME_CHILD", "serve");
        Ok(Launch::owned(command))
    }

    fn observe(&self, _: &Context<'_>) -> Result<Observation<()>> {
        Ok(Observation::Ready(()))
    }

    fn request_stop(&self, _: &Context<'_>) -> bool {
        self.1.lock().unwrap().push(format!("stop {}", self.0));
        false
    }
}

#[test]
fn group_orders_startup_reverse_shutdown_and_failure_rollback() {
    for dependent in ["web", "broken"] {
        let trace = Arc::new(Mutex::new(Vec::new()));
        let use_app =
            |name| Arc::new(Application::new(Ordered(name, trace.clone()), policy()).unwrap());
        let mut group = Group::default();
        assert_eq!(
            group.add("web", use_app("web"), &["db"]),
            Err(Failure::Invalid)
        );
        group.add("db", use_app("db"), &[]).unwrap();
        group.add(dependent, use_app(dependent), &["db"]).unwrap();
        let result = group.start(deadline());
        if dependent == "broken" {
            assert_eq!(result, Err(Failure::Controller));
            assert_eq!(
                *trace.lock().unwrap(),
                ["start db", "start broken", "stop db"]
            );
        } else {
            result.unwrap();
            group.stop(deadline()).unwrap();
            assert_eq!(
                *trace.lock().unwrap(),
                ["start db", "start web", "stop web", "stop db"]
            );
        }
    }
}

#[test]
fn a_transient_health_failure_restores_the_same_session() {
    let controller = Arc::new(External::default());
    let app = Application::new(Adapter(controller.clone()), policy()).unwrap();
    let original = app.ensure_running(deadline()).unwrap();
    controller.unhealthy.store(true, Ordering::SeqCst);
    wait(|| {
        let events = app.events();
        (events.iter().any(|event| event.phase == Phase::Degraded)
            && events.last()?.phase == Phase::Ready)
            .then_some(())
    });
    assert!(Arc::ptr_eq(&original, &app.current().unwrap()));
    app.stop(deadline()).unwrap();
}

#[test]
fn invalid_probe_is_refused_before_starting_the_program() {
    let mut helper = program(Probe::Running);
    helper.health = Some(Probe::Http {
        address: "127.0.0.1:1".parse().unwrap(),
        path: "/ready\r\ninvalid".into(),
    });
    let app = Application::new(helper, policy()).unwrap();
    assert_eq!(
        app.ensure_running(deadline()).unwrap_err(),
        Failure::Invalid
    );
    assert!(
        !app.events()
            .iter()
            .any(|event| event.phase == Phase::Initializing)
    );
}

#[test]
fn dependency_loss_stops_transitive_dependents_only() {
    let member =
        || Arc::new(Application::new(Adapter(Arc::new(External::default())), policy()).unwrap());
    let db = member();
    let api = member();
    let web = member();
    let log = member();
    let mut group = Group::default();
    group.add("db", db.clone(), &[]).unwrap();
    group.add("api", api.clone(), &["db"]).unwrap();
    group.add("web", web.clone(), &["api"]).unwrap();
    group.add("log", log.clone(), &[]).unwrap();
    group.start(deadline()).unwrap();
    db.stop(deadline()).unwrap();
    group.reconcile(deadline()).unwrap();
    assert!(api.current().is_none() && web.current().is_none());
    assert!(log.current().is_some());
    group.stop(deadline()).unwrap();
}

#[cfg(unix)]
#[test]
fn escaped_writer_does_not_block_cleanup() {
    let (temp, _) = fixtures::root();
    let mut helper = program(Probe::Output(b"acme-ready".to_vec()));
    helper.environment[0].1 = "escape".into();
    let app = Application::new(
        helper,
        Policy {
            profile: Some(Profile::Persistent(temp.path().join("tree"))),
            ..policy()
        },
    )
    .unwrap();
    app.ensure_running(deadline()).unwrap();
    let addr = wait(|| {
        std::fs::read_to_string(temp.path().join("tree/data/address"))
            .ok()?
            .parse::<std::net::SocketAddr>()
            .ok()
    });
    let result = app.stop(Instant::now() + Duration::from_secs(3));
    drop(std::net::TcpStream::connect(addr).unwrap());
    result.unwrap();
}

struct UnavailableManager(Arc<AtomicUsize>);

impl canonic_supervisor_kit::launch::Launcher for UnavailableManager {
    fn start(&self) -> canonic_supervisor_kit::Result<()> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

#[test]
fn cancellation_interrupts_manager_readiness_after_one_activation() {
    let (_temp, root) = fixtures::root();
    let launches = Arc::new(AtomicUsize::default());
    let app = Application::new(
        Manager {
            root,
            protocol: 1,
            requires: vec![],
            launcher: Some(Box::new(UnavailableManager(launches.clone()))),
        },
        policy(),
    )
    .unwrap();
    app.start().unwrap();
    wait(|| (launches.load(Ordering::SeqCst) > 0).then_some(()));
    app.stop(deadline()).unwrap();
    assert_eq!(launches.load(Ordering::SeqCst), 1);
}

#[test]
fn waiting_call_does_not_follow_a_new_run_after_stop() {
    let app = Application::new(Adapter(Arc::default()), policy()).unwrap();
    let count = AtomicUsize::new(0);
    let result = app.ensure_until(deadline(), || {
        if count.fetch_add(1, Ordering::SeqCst) == 1 {
            app.stop(deadline()).unwrap();
            app.ensure_running(deadline()).unwrap();
        }
        false
    });
    assert_eq!(result.unwrap_err(), Failure::Stopped);
    assert!(app.current().is_some());
    app.stop(deadline()).unwrap();
}

#[test]
fn degraded_intervals_do_not_replenish_retries() {
    let service = Arc::new(External::default());
    service.never_healthy.store(true, Ordering::SeqCst);
    let mut config = policy();
    config.failures = 12;
    config.restart.retries = 1;
    config.restart.reset_after = Duration::from_millis(200);
    let app = Application::new(Adapter(service.clone()), config).unwrap();
    app.start().unwrap();
    wait(|| (app.events().last()?.phase == Phase::Failed).then_some(()));
    assert_eq!(service.launches.load(Ordering::SeqCst), 2);
}

#[test]
fn deadline_and_prerequisite_loss_roll_back_the_group() {
    for lose_dependency in [true, false] {
        let db = Arc::new(Application::new(Adapter(Arc::default()), policy()).unwrap());
        let service = Arc::new(External::default());
        service.waiting.store(true, Ordering::SeqCst);
        let web = Arc::new(Application::new(Adapter(service.clone()), policy()).unwrap());
        let mut group = Group::default();
        group.add("db", db.clone(), &[]).unwrap();
        group.add("web", web.clone(), &["db"]).unwrap();
        if lose_dependency {
            std::thread::scope(|scope| {
                let pending = scope.spawn(|| group.start(deadline()));
                wait(|| (web.events().last()?.phase == Phase::WaitingForUser).then_some(()));
                db.stop(deadline()).unwrap();
                service.waiting.store(false, Ordering::SeqCst);
                assert_eq!(pending.join().unwrap(), Err(Failure::Unhealthy));
            });
        } else {
            assert_eq!(
                group.start(Instant::now() + Duration::from_millis(500)),
                Err(Failure::Timeout)
            );
        }
        assert!(db.current().is_none() && web.current().is_none());
        assert_eq!(web.events().last().unwrap().phase, Phase::Stopped);
    }
}

struct Desktop(Program);

impl Controller for Desktop {
    type Connection = ();

    fn launch(&self, context: &Context<'_>) -> Result<Launch> {
        std::fs::write(context.profile.unwrap().join("settings"), b"private")?;
        self.0.launch(context)
    }

    fn observe(&self, context: &Context<'_>) -> Result<Observation<()>> {
        let profile = context.profile.unwrap();
        if profile.join("available").exists() {
            return Ok(Observation::Ready(()));
        }
        if std::fs::read(profile.join("prompt")).is_ok_and(|s| s == b"initialize") {
            std::fs::write(profile.join("confirmed"), b"ok")?;
        }
        Ok(Observation::Pending)
    }

    fn request_stop(&self, context: &Context<'_>) -> bool {
        std::fs::write(context.profile.unwrap().join("close"), b"stop").is_ok()
    }
}

#[test]
fn controller_prepares_profile_answers_prompt_and_shuts_down_gracefully() {
    let (temp, _) = fixtures::root();
    let root = temp.path().join("desktop");
    let mut helper = program(Probe::Running);
    helper.presentation = Presentation::Hidden(vec!["--quiet".into()]);
    helper.environment[0].1 = "dialog".into();
    let app = Application::new(
        Desktop(helper),
        Policy {
            profile: Some(Profile::Persistent(root.clone())),
            grace: Duration::from_secs(3),
            ..policy()
        },
    )
    .unwrap();
    app.ensure_running(deadline()).unwrap();
    app.stop(deadline()).unwrap();
    assert_eq!(std::fs::read(root.join("data/closed")).unwrap(), b"ok");
}
