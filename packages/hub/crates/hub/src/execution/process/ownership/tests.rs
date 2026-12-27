//! Executable aliases, birth-keyed membership and abandoned endpoint retention.

use super::*;

fn report() -> Report {
    serde_json::from_value(serde_json::json!({
        "generation_id":"fixture", "service":"session", "guard":birth(0),
        "phase":"running", "application":native::identity(std::process::id()).unwrap(),
        "members":[], "exit_code":null, "signal":null, "healthy":null,
        "cleaned":false, "issues":[]
    }))
    .unwrap()
}

fn submit(
    server: &Transfers,
    report: &mut Report,
    closing: bool,
    transfer: &Transfer,
) -> (u8, bool) {
    submit_after(server, report, closing, transfer, Duration::ZERO)
}

fn submit_after(
    server: &Transfers,
    report: &mut Report,
    closing: bool,
    transfer: &Transfer,
    delay: Duration,
) -> (u8, bool) {
    let path = server.path.clone();
    let bytes = storage::encode(transfer).unwrap();
    let (sent, ready) = std::sync::mpsc::channel();
    let client = std::thread::spawn(move || {
        let mut stream = UnixStream::connect(path).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        sent.send(()).unwrap();
        // Exercise a connected peer that has not written yet.
        std::thread::sleep(delay);
        stream.write_all(&bytes).unwrap();
        stream.shutdown(std::net::Shutdown::Write).unwrap();
        let mut ack = [0];
        stream.read_exact(&mut ack).unwrap();
        ack[0]
    });
    ready.recv_timeout(Duration::from_secs(5)).unwrap();
    let published = std::cell::Cell::new(false);
    server
        .poll(report, closing, |_| {
            published.set(true);
            Ok(())
        })
        .unwrap();
    (client.join().unwrap(), published.get())
}

/// A server whose client limit only bounds a hang, so a client thread the
/// machine is slow to schedule still gets its answer.
fn patient_server(directory: &Path) -> Transfers {
    let mut server = Transfers::open(&directory.join("guard.sock")).unwrap();
    server.client_timeout = Duration::from_secs(5);
    server
}

#[test]
fn handoff_delayed_and_disconnected_clients_do_not_end_supervision() {
    let temp = tempfile::tempdir_in("/private/tmp").unwrap();
    let root = Root::explicit(temp.path().join("owner")).unwrap();
    let _lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let server = patient_server(temp.path());
    drop(UnixStream::connect(&server.path).unwrap());
    let mut report = report();
    server
        .poll(&mut report, false, |_| panic!("dead client"))
        .unwrap();
    let transfer = Transfer {
        process: native::identity(std::process::id()).unwrap().unwrap(),
        owner: "user_manager".into(),
        endpoint: root.path().into(),
    };
    assert_eq!(
        submit_after(
            &server,
            &mut report,
            false,
            &transfer,
            Duration::from_millis(20)
        ),
        (1, true)
    );
}

#[test]
fn handoff_refusals_preserve_receipts_after_cleanup_starts_and_at_capacity() {
    let temp = tempfile::tempdir_in("/private/tmp").unwrap();
    let root = Root::explicit(temp.path().join("owner")).unwrap();
    let _lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let server = patient_server(temp.path());
    let transfer = Transfer {
        process: native::identity(std::process::id()).unwrap().unwrap(),
        owner: "user_manager".into(),
        endpoint: root.path().into(),
    };
    let mut report = report();
    let before = report.clone();
    assert_eq!(submit(&server, &mut report, true, &transfer), (2, false));
    // This request overfills the socket's buffer, so its client is still
    // writing when the refusal is due.
    let oversized = Transfer {
        endpoint: "x".repeat(12 * 1024).into(),
        ..transfer.clone()
    };
    assert_eq!(submit(&server, &mut report, true, &oversized), (2, false));
    assert_eq!(report, before);
    report.transferred = (0..128)
        .map(|index| self::transfer(birth(index + 1000)))
        .collect();
    let before = report.clone();
    assert_eq!(submit(&server, &mut report, false, &transfer), (3, false));
    assert_eq!(report, before);
    report.transferred.pop();
    assert_eq!(
        submit(&server, &mut report, false, &transfer),
        (1, true),
        "all other admission prerequisites must be valid"
    );
    assert_eq!(report.transferred.len(), 128);
    assert_eq!(report.transferred.last(), Some(&transfer));
}

#[test]
fn handoff_refuses_a_non_hub_native_peer_even_with_a_matching_birth_and_lease() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let temp = tempfile::tempdir_in("/private/tmp").unwrap();
    let root = Root::explicit(temp.path().join("owner")).unwrap();
    let _lease = Lease::acquire(&root, Duration::ZERO).unwrap();
    let server = Transfers::open(&temp.path().join("guard.sock")).unwrap();
    let fixture =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ownership-transfer.py");
    let mut child = Child(
        Command::new("python3")
            .arg(fixture)
            .arg(&server.path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let peer = native::identity(child.0.id()).unwrap().unwrap();
    let transfer = Transfer {
        process: peer.clone(),
        owner: "user_manager".into(),
        endpoint: root.path().into(),
    };
    let mut input = child.0.stdin.take().unwrap();
    input
        .write_all(&storage::encode(&transfer).unwrap())
        .unwrap();
    input.write_all(b"\n").unwrap();
    drop(input);
    let mut output = BufReader::new(child.0.stdout.take().unwrap());
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "sent\n");
    let mut report = report();
    report.application = Some(peer);
    let before = report.clone();
    server
        .poll(&mut report, false, |_| {
            panic!("non-Hub peer cannot publish a transfer")
        })
        .unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line, "0\n");
    assert!(child.0.wait().unwrap().success());
    assert_eq!(report, before);
}

fn birth(pid: u32) -> Native {
    Native {
        pid,
        birth_seconds: 1,
        birth_micros: 0,
    }
}

fn transfer(process: Native) -> Transfer {
    Transfer {
        process,
        owner: "project_manager".into(),
        endpoint: "/private/tmp/acme-owner".into(),
    }
}

#[test]
fn handoff_executable_identity_accepts_symlinked_installations() {
    let temp = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let alias = temp.path().join("hub");
    std::os::unix::fs::symlink(&executable, &alias).unwrap();
    assert!(same_program(&executable, &alias));
    assert!(same_program(&alias, &executable));
    assert!(!same_program(
        &temp.path().join("missing"),
        &temp.path().join("missing")
    ));
}

#[test]
fn handoff_membership_cache_reuses_births_and_invalidates_new_transfers() {
    let guard = birth(1);
    let member = birth(2);
    let mut transfers = vec![transfer(birth(3))];
    let mut cache = Membership::default();
    let observations = std::cell::Cell::new(0);
    let observe = |member: &Native| {
        observations.set(observations.get() + 1);
        native::Ancestry {
            processes: vec![member.clone(), guard.clone()],
            stopped: None,
        }
    };
    for _ in 0..100 {
        assert!(!cache.contains(&transfers, &guard, &member, observe));
    }
    assert_eq!(observations.get(), 1);
    let reused = Native {
        birth_micros: 1,
        ..member.clone()
    };
    assert!(!cache.contains(&transfers, &guard, &reused, observe));
    assert_eq!(observations.get(), 2);
    transfers.push(transfer(reused.clone()));
    assert!(cache.contains(&transfers, &guard, &reused, |_| panic!(
        "direct birth needs no ancestry"
    )));
    assert!(!cache.contains(&transfers, &guard, &member, observe));
    assert_eq!(observations.get(), 3);
    let unknown = birth(4);
    for _ in 0..2 {
        assert!(!cache.contains(&transfers, &guard, &unknown, |member| {
            observations.set(observations.get() + 1);
            native::Ancestry {
                processes: vec![member.clone()],
                stopped: Some(Error::new("process_identity", "unobservable parent")),
            }
        }));
    }
    assert_eq!(observations.get(), 5, "uncertain ancestry must be retried");
    let child = birth(5);
    for _ in 0..100 {
        assert!(cache.contains(&transfers, &guard, &child, |member| {
            observations.set(observations.get() + 1);
            native::Ancestry {
                processes: vec![member.clone(), transfers[0].process.clone()],
                stopped: None,
            }
        }));
    }
    assert_eq!(
        observations.get(),
        6,
        "verified transferred descendants are cached too"
    );
}

#[test]
fn abandoned_handoff_sockets_retire_only_after_the_recorded_birth_is_absent() {
    let temp = tempfile::tempdir_in("/private/tmp").unwrap();
    let owner = native::identity(std::process::id()).unwrap().unwrap();
    let socket = |birth: &Native| {
        temp.path().join(format!(
            "{}-{:x}-{:x}.sock",
            birth.pid, birth.birth_seconds, birth.birth_micros
        ))
    };
    let live = socket(&owner);
    let _listener = UnixListener::bind(&live).unwrap();
    let stale = socket(&Native {
        birth_micros: owner.birth_micros + 1,
        ..owner
    });
    drop(UnixListener::bind(&stale).unwrap());
    let unknown = temp.path().join("legacy.sock");
    drop(UnixListener::bind(&unknown).unwrap());
    let ordinary = temp.path().join("1-1-1.sock");
    std::fs::write(&ordinary, "not a socket").unwrap();
    stale_sockets(temp.path()).unwrap();
    assert!(live.exists());
    assert!(!stale.exists());
    assert!(unknown.exists());
    assert_eq!(std::fs::read_to_string(ordinary).unwrap(), "not a socket");
}
