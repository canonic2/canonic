//! Real workers, helpers and applications losing and regaining each other.
#![cfg(any(target_os = "macos", target_os = "linux"))]

mod roles;

use super::fixtures::{self, ChildGuard, wait};
use canonic_supervisor_kit::{
    Error,
    endpoint::{Lease, Root},
    frame,
    rejoin::{Code, Failure, Inspection, Mismatch, Outcome, Process, Registration, State, Target},
};
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use roles::{
    Setup, armed, gone, helper, launches, never, reported, reports, slot, soon, target, worker,
};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::{
        fs::{MetadataExt, PermissionsExt, symlink},
        net::{UnixListener, UnixStream},
    },
    time::{Duration, Instant},
};

pub(super) use roles::entry;

const LIMIT: usize = 8 * 1024;

fn lease(root: &Root) -> Lease {
    Lease::acquire(root, Duration::from_secs(5)).unwrap()
}

fn exchange(stream: &UnixStream, message: &Value) -> Value {
    let mut wire = frame::Deadline::new(stream, soon());
    frame::write_json(&mut wire, message, LIMIT).unwrap();
    frame::read_json(&mut wire, LIMIT).unwrap()
}

/// Speak to a helper directly, as a program in another language would.
fn call(root: &Root, key: &str, message: &Value) -> (UnixStream, Value) {
    let path = slot(root, key, "sock");
    let stream = wait(|| UnixStream::connect(&path).ok());
    let reply = exchange(&stream, message);
    (stream, reply)
}

fn launch(key: &str) -> Value {
    json!({"type": "launch", "versions": [1], "key": key, "policy": "acme-policy-1"})
}

fn record(root: &Root, key: &str) -> Value {
    serde_json::from_slice(&fs::read(slot(root, key, "json")).unwrap()).unwrap()
}

/// Check that the helper's first controller is still its only one.
#[track_caller]
fn undisturbed(root: &Root, key: &str) {
    let reports = reports(root, key);
    assert!(
        matches!(&reports[..], [(outcome, 1)] if outcome == "registered"),
        "{reports:?}"
    );
}

#[test]
fn successive_killed_workers_leave_the_same_application_to_a_successor() {
    let (_temp, root) = fixtures::root();
    // Each worker dies by SIGKILL when its guard drops: once armed, while it
    // validates the evidence, and twice while it holds control.
    let (first, generation) = worker(&root, "armed");
    assert_eq!(generation, 1);
    assert!(matches!(
        Lease::acquire(&root, Duration::ZERO),
        Err(Error::AlreadyRunning)
    ));
    drop(first);
    drop(worker(&root, "joining"));
    for expected in [2, 3] {
        let (held, generation) = worker(&root, "rejoined");
        assert_eq!(generation, expected);
        drop(held);
    }

    let lease = lease(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let [application] = launches(&root)[..] else {
        panic!("one launch");
    };
    let State::Eligible(processes) = registration.inspect().unwrap().state else {
        panic!("eligible");
    };
    assert_eq!(processes.application.pid(), application);
    let mut session = registration
        .rejoin(soon(), &never, |evidence| {
            evidence.processes == processes && evidence.detail["native"] == application
        })
        .unwrap();
    assert_eq!(session.report().outcome, Outcome::Rejoined);
    assert_eq!(session.report().generation, 4);
    assert_eq!(session.processes(), &processes);
    assert_eq!(session.stop(soon()).unwrap().outcome, Outcome::Stopped);
    assert_eq!(Process::observe(application).unwrap(), None);
    wait(|| registration.inspect().unwrap().vacant().then_some(()));
    assert_eq!(launches(&root), [application]);
    reported(&root, "acme", "stopped", 4);
}

#[test]
fn a_launch_that_was_never_armed_ends_with_its_worker() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();

    // The worker dies before it records anything.
    let unrecorded = helper(&root, "acme", Setup::default());
    let (worker, accepted) = call(&root, "acme", &launch("acme"));
    assert_eq!(accepted, json!({"type": "accepted", "version": 1}));
    let launched: Value =
        frame::read_json(&mut frame::Deadline::new(&worker, soon()), LIMIT).unwrap();
    assert_eq!(launched["application"]["pid"], launches(&root)[0]);
    let found = registration.inspect().unwrap();
    assert!(found.state == State::Absent && !found.vacant());
    assert!(matches!(registration.retire(), Err(Failure::Running)));
    drop(worker);
    reported(&root, "acme", "aborted", 0);
    gone(launches(&root)[0]);
    drop(unrecorded);

    // The worker dies between recording the launch and arming it.
    let recorded = helper(&root, "acme", Setup::default());
    let pending = registration
        .publish(recorded.0.id(), soon(), &never)
        .unwrap();
    let application = pending.processes().application;
    assert!(matches!(
        registration.inspect().unwrap().state,
        State::Eligible(_)
    ));
    drop(pending);
    wait(|| registration.inspect().unwrap().vacant().then_some(()));
    assert!(!application.alive().unwrap());
    drop(recorded);

    // The slot is reusable, and nothing here ever armed a helper.
    assert!(
        reports(&root, "acme")
            .iter()
            .all(|(outcome, _)| outcome == "aborted")
    );
    let (_helper, mut session) = armed(&lease, &root, "acme", Setup::default());
    session.stop(soon()).unwrap();
}

#[test]
fn an_application_that_dies_during_launch_leaves_a_vacant_slot() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let setup = Setup {
        brief: true,
        ..Setup::default()
    };
    // The exit lands before, during or after publication. Every order must
    // end without a record that claims a lost application.
    for _ in 0..5 {
        let helper = helper(&root, "acme", setup);
        let armed = registration
            .publish(helper.0.id(), soon(), &never)
            .and_then(|pending| pending.arm(soon()));
        drop(armed);
        wait(|| registration.inspect().unwrap().vacant().then_some(()));
    }
    assert_eq!(launches(&root).len(), 5);
}

#[test]
fn a_failed_publication_leaves_no_record_and_no_application() {
    let (_temp, root) = fixtures::root();
    root.prepare().unwrap();
    let staged = slot(&root, "acme", "new");
    let clean = || {
        gone(*launches(&root).last().unwrap());
        assert!(!slot(&root, "acme", "json").exists());
    };

    // Every write fails, as on a full disk.
    let full = helper(&root, "acme", Setup::default());
    assert_eq!(roles::run_unwritable(&root, full.0.id()), Some(75));
    clean();
    assert!(!staged.exists());
    drop(full);

    let lease = lease(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let cancelled = helper(&root, "acme", Setup::default());
    let result = registration.publish(cancelled.0.id(), soon(), &|| staged.exists());
    assert!(matches!(result, Err(Failure::Cancelled)));
    clean();
    assert!(!staged.exists());
    drop(cancelled);

    // Something else occupies the staging path. It is not ours to remove.
    fs::create_dir(&staged).unwrap();
    let blocked = helper(&root, "acme", Setup::default());
    let result = registration.publish(blocked.0.id(), soon(), &never);
    assert!(matches!(result, Err(Failure::Kit(Error::PrivatePath))));
    clean();
    assert!(staged.is_dir());
}

#[test]
fn racing_successors_leave_one_controller_and_fence_the_others() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let (_helper, mut first) = armed(&lease, &root, "acme", Setup::default());
    first.check(soon()).unwrap();
    let rejoin = || {
        Registration::new(&lease, target("acme"))
            .unwrap()
            .rejoin(soon(), &never, |_| true)
            .unwrap()
    };
    let mut successors = std::thread::scope(|scope| {
        let racer = scope.spawn(rejoin);
        [rejoin(), racer.join().unwrap()]
    });
    successors.sort_by_key(|session| session.report().generation);
    let [older, current] = &mut successors;
    assert_eq!(older.report().generation, 2);
    assert_eq!(current.report().generation, 3);
    // A late stop from either fenced controller must not reach the application.
    for stale in [&mut first, older] {
        assert!(matches!(
            stale.stop(soon()),
            Err(Failure::Refused(Code::Fenced))
        ));
        assert!(matches!(stale.stop(soon()), Err(Failure::Lost)));
    }
    current.check(soon()).unwrap();
    assert!(current.processes().application.alive().unwrap());
    current.stop(soon()).unwrap();
}

#[test]
fn a_substituted_identity_never_gains_control() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let (_helper, mut session) = armed(&lease, &root, "acme", Setup::default());
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let path = slot(&root, "acme", "json");
    let original = fs::read(&path).unwrap();
    let edited = |pointer: &str, value: Value| {
        let mut record = record(&root, "acme");
        *record.pointer_mut(pointer).unwrap() = value;
        serde_json::to_vec(&record).unwrap()
    };
    let refuse = |registration: &Registration<'_>, expected: &Failure| {
        let failure = registration
            .rejoin(soon(), &never, |_| panic!("nothing to validate"))
            .err()
            .unwrap();
        assert_eq!(format!("{failure:?}"), format!("{expected:?}"));
        assert!(matches!(registration.retire(), Err(Failure::Running)));
        assert!(matches!(
            registration.publish(std::process::id(), soon(), &never),
            Err(Failure::Occupied)
        ));
    };
    let other = "0".repeat(32);
    for (contents, expected) in [
        (
            edited("/launch", json!(other)),
            Failure::Refused(Code::Launch),
        ),
        (
            edited("/secret", json!(other.repeat(2))),
            Failure::Mismatch(Mismatch::Proof),
        ),
        (
            edited("/application/started", json!("0.0")),
            Failure::Mismatch(Mismatch::Application),
        ),
        (
            edited("/helper/started", json!("0.0")),
            Failure::Mismatch(Mismatch::Helper),
        ),
        (
            edited("/root/object", json!("0")),
            Failure::Mismatch(Mismatch::Root),
        ),
        (edited("/version", json!(2)), Failure::Incompatible),
        (b"{".to_vec(), Failure::Mismatch(Mismatch::Record)),
        (vec![b' '; 5000], Failure::Mismatch(Mismatch::Record)),
    ] {
        fs::write(&path, contents).unwrap();
        refuse(&registration, &expected);
    }
    fs::write(&path, &original).unwrap();

    // Another policy, and the record under another profile's name.
    let policy = Target::new("acme", "acme-policy-2").unwrap();
    refuse(
        &Registration::new(&lease, policy).unwrap(),
        &Failure::Mismatch(Mismatch::Policy),
    );
    fs::copy(&path, slot(&root, "other", "json")).unwrap();
    refuse(
        &Registration::new(&lease, target("other")).unwrap(),
        &Failure::Mismatch(Mismatch::Key),
    );

    // A record other users can read, and a link to the genuine one.
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    refuse(&registration, &Failure::Mismatch(Mismatch::Record));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let moved = root.path().join("moved");
    fs::rename(&path, &moved).unwrap();
    symlink(&moved, &path).unwrap();
    refuse(&registration, &Failure::Mismatch(Mismatch::Record));
    fs::remove_file(&path).unwrap();
    fs::rename(&moved, &path).unwrap();

    // None of that disturbed the controller, the application or the record.
    session.check(soon()).unwrap();
    assert!(matches!(
        registration.rejoin(soon(), &never, |_| false),
        Err(Failure::Rejected)
    ));
    session.check(soon()).unwrap();
    let mut successor = registration.rejoin(soon(), &never, |_| true).unwrap();
    assert_eq!(successor.report().generation, 2);
    assert_eq!(launches(&root).len(), 1);
    successor.stop(soon()).unwrap();
}

#[test]
fn a_helper_refuses_callers_that_are_not_its_leased_successor() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let (_helper, _session) = armed(&lease, &root, "acme", Setup::default());
    let genuine = json!({
        "type": "join", "versions": [1], "key": "acme", "policy": "acme-policy-1",
        "launch": record(&root, "acme")["launch"], "nonce": "0".repeat(32),
    });
    let refused = |message: &Value, code: &str| {
        let (_, reply) = call(&root, "acme", message);
        assert_eq!(reply, json!({"type": "refused", "code": code}));
    };
    let with = |name: &str, value: Value| {
        let mut message = genuine.clone();
        message[name] = value;
        message
    };
    refused(&launch("acme"), "busy");
    refused(&json!({"type": "check"}), "invalid");
    refused(&with("versions", json!([2])), "incompatible");
    refused(&with("key", json!("other")), "key");
    refused(&with("policy", json!("other")), "policy");
    refused(&with("launch", json!("0".repeat(32))), "launch");
    refused(&with("nonce", json!("short")), "invalid");

    let (stream, challenge) = call(&root, "acme", &genuine);
    assert_eq!(challenge["type"], "challenge");
    assert_eq!(challenge["generation"], 2);
    // Echoing the helper's own proof proves nothing.
    let reply = exchange(
        &stream,
        &json!({"type": "prove", "proof": challenge["proof"]}),
    );
    assert_eq!(reply, json!({"type": "refused", "code": "proof"}));

    drop(lease);
    refused(&genuine, "root");
    undisturbed(&root, "acme");
}

#[test]
fn a_lost_helper_leaves_evidence_and_an_untouched_application() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let (helper, mut session) = armed(&lease, &root, "acme", Setup::default());
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let processes = session.processes().clone();
    drop(helper);
    // The application inherited neither the lifetime lock nor the connection:
    // both would otherwise make its dead helper look alive.
    assert_eq!(
        registration.inspect().unwrap(),
        Inspection {
            state: State::Stale(processes.clone()),
            helper_alive: false,
        }
    );
    assert!(matches!(session.check(soon()), Err(Failure::Lost)));
    assert!(matches!(
        registration.rejoin(soon(), &never, |_| true),
        Err(Failure::Stale)
    ));
    assert!(matches!(
        registration.publish(std::process::id(), soon(), &never),
        Err(Failure::Occupied)
    ));
    assert!(matches!(registration.retire(), Err(Failure::Running)));
    assert!(processes.application.alive().unwrap());

    // Only the test may end it. The library has no way to.
    let pid = i32::try_from(processes.application.pid()).unwrap();
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    gone(processes.application.pid());
    registration.retire().unwrap();
    assert!(registration.inspect().unwrap().vacant());
}

#[test]
fn a_file_in_place_of_the_socket_is_refused_and_preserved() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let setup = Setup {
        window: Duration::from_millis(300),
        ..Setup::default()
    };
    let (_helper, session) = armed(&lease, &root, "acme", setup);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let socket = slot(&root, "acme", "sock");
    fs::remove_file(&socket).unwrap();
    fs::write(&socket, b"not a socket").unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(matches!(
        registration.rejoin(soon(), &never, |_| true),
        Err(Failure::Kit(Error::PrivatePath))
    ));
    drop(session);
    wait(|| registration.inspect().unwrap().vacant().then_some(()));
    assert_eq!(fs::read(&socket).unwrap(), b"not a socket");
}

#[test]
fn an_unanswered_window_expires_whoever_else_calls() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let setup = Setup {
        window: Duration::from_millis(400),
        ..Setup::default()
    };
    let (_helper, session) = armed(&lease, &root, "acme", setup);
    let application = session.processes().application.clone();
    assert_eq!(session.handoff(soon()).unwrap().outcome, Outcome::Waiting);
    // Callers without proof keep arriving, and never extend the window.
    let path = slot(&root, "acme", "sock");
    wait(|| {
        if let Ok(stream) = UnixStream::connect(&path) {
            let mut wire = frame::Deadline::new(&stream, soon());
            let _ = frame::write_json(&mut wire, &launch("acme"), LIMIT);
        }
        reports(&root, "acme")
            .contains(&("timed_out".into(), 1))
            .then_some(())
    });
    assert!(!application.alive().unwrap());
    let registration = Registration::new(&lease, target("acme")).unwrap();
    wait(|| registration.inspect().unwrap().vacant().then_some(()));

    // An application that will not stop is a different outcome, and its
    // record stays behind.
    let stubborn = Setup {
        refusals: 1,
        ..setup
    };
    let (_other, session) = armed(&lease, &root, "other", stubborn);
    let application = session.processes().application.clone();
    drop(session);
    reported(&root, "other", "unverified", 1);
    let registration = Registration::new(&lease, target("other")).unwrap();
    wait(|| matches!(registration.inspect().unwrap().state, State::Stale(_)).then_some(()));
    assert!(application.alive().unwrap());
}

#[test]
fn an_unconfirmed_stop_keeps_control_until_a_confirmed_one() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let setup = Setup {
        refusals: 1,
        ..Setup::default()
    };
    let (_helper, mut session) = armed(&lease, &root, "acme", setup);
    let first = session.stop(soon()).unwrap();
    assert_eq!((first.outcome, first.generation), (Outcome::Unverified, 1));
    session.check(soon()).unwrap();
    assert_eq!(session.stop(soon()).unwrap().outcome, Outcome::Stopped);
    assert!(matches!(session.check(soon()), Err(Failure::Lost)));
}

#[test]
fn an_application_that_exits_by_itself_frees_its_slot() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let (_helper, mut session) = armed(&lease, &root, "acme", Setup::default());
    let pid = i32::try_from(session.processes().application.pid()).unwrap();
    kill(Pid::from_raw(pid), Signal::SIGKILL).unwrap();
    reported(&root, "acme", "exited", 1);
    assert!(matches!(
        session.check(soon()),
        Err(Failure::Refused(Code::Exited))
    ));
    let registration = Registration::new(&lease, target("acme")).unwrap();
    wait(|| registration.inspect().unwrap().vacant().then_some(()));
}

#[test]
fn profiles_recover_and_stop_without_affecting_each_other() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let mut profiles: Vec<_> = ["one", "two", "three"]
        .into_iter()
        .map(|key| armed(&lease, &root, key, Setup::default()))
        .collect();
    let sockets =
        || ["one", "three"].map(|key| fs::metadata(slot(&root, key, "sock")).unwrap().ino());
    let before = sockets();
    let one = profiles[0].1.processes().clone();
    let three = profiles[2].1.processes().clone();

    let mut recovered = Registration::new(&lease, target("one"))
        .unwrap()
        .rejoin(soon(), &never, |evidence| evidence.processes == one)
        .unwrap();
    profiles[1].1.stop(soon()).unwrap();

    recovered.check(soon()).unwrap();
    profiles[2].1.check(soon()).unwrap();
    assert_eq!(sockets(), before);
    assert!(one.application.alive().unwrap() && three.application.alive().unwrap());
    undisturbed(&root, "three");
    recovered.stop(soon()).unwrap();
    profiles[2].1.stop(soon()).unwrap();
}

/// Stand in for a helper inside this process, so the test decides each reply.
fn scripted(root: &Root) -> UnixListener {
    let path = slot(root, "acme", "sock");
    let listener = UnixListener::bind(&path).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    listener
}

#[test]
fn every_wait_on_a_silent_helper_ends() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let _listener = scripted(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let publish = |deadline, cancelled: &dyn Fn() -> bool| {
        registration
            .publish(std::process::id(), deadline, cancelled)
            .err()
            .unwrap()
    };
    let started = Instant::now();
    let short = started + Duration::from_millis(200);
    assert!(matches!(publish(short, &never), Failure::Timeout));
    let cancelled = || started.elapsed() > Duration::from_millis(400);
    assert!(matches!(
        publish(started + Duration::from_secs(60), &cancelled),
        Failure::Cancelled
    ));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!slot(&root, "acme", "json").exists());
}

#[test]
fn a_lost_stop_reply_is_unverified_rather_than_stopped() {
    let (_temp, root) = fixtures::root();
    let lease = lease(&root);
    let listener = scripted(&root);
    let registration = Registration::new(&lease, target("acme")).unwrap();
    let own = Process::observe(std::process::id()).unwrap().unwrap();
    std::thread::scope(|scope| {
        let helper = scope.spawn(|| {
            let (stream, _) = listener.accept().unwrap();
            let mut wire = frame::Deadline::new(&stream, soon());
            let read = |wire: &mut frame::Deadline<'_>| -> Value {
                frame::read_json(wire, LIMIT).unwrap()
            };
            assert_eq!(read(&mut wire), launch("acme"));
            for reply in [
                json!({"type": "accepted", "version": 1}),
                json!({"type": "launched", "application": own}),
            ] {
                frame::write_json(&mut wire, &reply, LIMIT).unwrap();
            }
            assert_eq!(read(&mut wire)["type"], "arm");
            let armed = json!({"type": "armed", "generation": 1, "window_ms": 1000});
            frame::write_json(&mut wire, &armed, LIMIT).unwrap();
            // The request arrives, and the connection dies before the reply.
            assert_eq!(read(&mut wire)["type"], "stop");
        });
        let mut session = registration
            .publish(std::process::id(), soon(), &never)
            .unwrap()
            .arm(soon())
            .unwrap();
        assert_eq!(session.window(), Duration::from_secs(1));
        assert_eq!(session.stop(soon()).unwrap().outcome, Outcome::Unverified);
        assert!(matches!(session.stop(soon()), Err(Failure::Lost)));
        helper.join().unwrap();
    });
}

#[test]
fn a_process_id_alone_does_not_identify_a_process() {
    let own = Process::observe(std::process::id()).unwrap().unwrap();
    assert!(own.alive().unwrap());
    let reused: Process =
        serde_json::from_value(json!({"pid": own.pid(), "started": "0.0"})).unwrap();
    assert!(!reused.alive().unwrap());

    let mut child = ChildGuard(std::process::Command::new("/usr/bin/true").spawn().unwrap());
    let pid = child.0.id();
    // An exited child that nobody has reaped yet still holds its process ID.
    gone(pid);
    child.0.wait().unwrap();
    assert_eq!(Process::observe(0).unwrap(), None);
    if !nix::unistd::geteuid().is_root() {
        assert!(matches!(
            Process::observe(1),
            Err(Failure::Kit(Error::Peer))
        ));
    }
}

#[test]
fn keys_that_could_name_another_path_are_refused() {
    for (key, policy) in [
        ("", "policy"),
        ("Upper", "policy"),
        ("../escape", "policy"),
        ("a.b", "policy"),
        ("acme", ""),
        ("acme", "a\nb"),
    ] {
        assert!(matches!(Target::new(key, policy), Err(Failure::Target)));
    }
    assert!(Target::new("a".repeat(32), "policy").is_ok());
    assert!(Target::new("a".repeat(33), "policy").is_err());
}
