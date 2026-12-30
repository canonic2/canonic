//! Installed Git reads a disposable repository over loopback HTTP.
//! Only the fixture's advertised files and loose objects are served.
use super::Git;
use crate::{
    git::base,
    test_support::{Fixture, git},
};
use canonic_hub_configuration::model::Base;
use std::{
    collections::BTreeMap,
    fs,
    io::{BufRead, BufReader, ErrorKind, Write},
    net::{TcpListener, TcpStream},
    sync::mpsc,
    thread,
    time::Duration,
};

type Files = BTreeMap<String, Vec<u8>>;

fn files(source: &Fixture) -> Files {
    let git_dir = source.source.join(".git");
    git(&source.source, &["update-server-info"]);
    let mut entries = Files::new();
    for name in ["info/refs", "HEAD", "objects/info/packs"] {
        entries.insert(
            name.into(),
            fs::read(git_dir.join(name)).expect("Git server info"),
        );
    }
    for line in git(&source.source, &["rev-list", "--objects", "HEAD"]).lines() {
        let oid = line.split_whitespace().next().expect("object name");
        let name = format!("objects/{}/{}", &oid[..2], &oid[2..]);
        entries.insert(
            name.clone(),
            fs::read(git_dir.join(name)).expect("loose object"),
        );
    }
    entries
}

#[derive(Clone, Copy)]
enum Fault {
    Drop(usize),
    Always,
    Reject,
}

fn respond(mut stream: TcpStream, files: &Files, fault: Fault, requests: &mut usize) {
    // On macOS the accepted socket can inherit the listener's polling mode.
    stream.set_nonblocking(false).expect("blocking HTTP reads");
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .expect("socket timeout");
    let mut headers = BufReader::new(&stream).lines();
    let line = headers.next().expect("HTTP request").expect("request line");
    for header in headers {
        if header.expect("header").is_empty() {
            break;
        }
    }
    let path = line.split_whitespace().nth(1).expect("path");
    let name = path
        .split('?')
        .next()
        .expect("route")
        .strip_prefix("/private-name/")
        .expect("fixture");
    if name == "info/refs" {
        *requests += 1;
        if matches!(fault, Fault::Always) || matches!(fault,Fault::Drop(n) if n == *requests) {
            return;
        }
    }
    let (status, body) = match files.get(name) {
        _ if matches!(fault, Fault::Reject) => {
            ("503 Service Unavailable", b"private-response".as_slice())
        }
        Some(data) => ("200 OK", data.as_slice()),
        None => ("404 Not Found", b"".as_slice()),
    };
    write!(stream,"HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",body.len()).expect("response");
    stream.write_all(body).expect("Git data");
}

fn with_remote<T>(
    local: &Fixture,
    files: &Files,
    fault: Fault,
    read: impl FnOnce() -> T,
) -> (T, usize) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback HTTP");
    let url = format!(
        "http://{}/private-name",
        listener.local_addr().expect("port")
    );
    git(&local.source, &["remote", "add", "origin", &url]);
    git(&local.source, &["config", "remote.origin.proxy", ""]);
    listener.set_nonblocking(true).expect("polling");
    thread::scope(|scope| {
        let (stop, done) = mpsc::channel::<()>();
        let server = scope.spawn(move || {
            let mut requests = 0;
            while matches!(done.try_recv(), Err(mpsc::TryRecvError::Empty)) {
                match listener.accept() {
                    Ok((stream, _)) => respond(stream, files, fault, &mut requests),
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(error) => panic!("listener: {error}"),
                }
            }
            requests
        });
        let result = read();
        drop(stop);
        (result, server.join().expect("server"))
    })
}

#[test]
fn a_drop_during_discovery_or_the_fetch_still_pins_the_fresh_remote_object() {
    let source = Fixture::new();
    fs::write(source.source.join("tracked"), "new version").unwrap();
    git(&source.source, &["commit", "-am", "fresh"]);
    let fresh = git(&source.source, &["rev-parse", "HEAD"]);
    let files = files(&source);
    for failure in [1, 2] {
        let local = Fixture::new();
        let (selected, attempts) = with_remote(&local, &files, Fault::Drop(failure), || {
            base::resolve(&local.source, &Base::default(), Some("origin/main"), false)
        });
        let selected = selected.unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(selected.commit, fresh);
        assert_eq!(selected.freshness, "fetched");
        assert_eq!(
            git(&local.source, &["rev-parse", "refs/remotes/origin/main"]),
            fresh
        );
        assert_eq!(
            git(&local.source, &["show", "origin/main:tracked"]),
            "new version"
        );
        assert_eq!(git(&local.source, &["rev-parse", "HEAD"]), local.commit);
    }
}

#[test]
fn a_second_drop_or_first_http_rejection_stops_and_preserves_cached_refs() {
    for (fault, expected) in [(Fault::Always, 2), (Fault::Reject, 1)] {
        let local = Fixture::new();
        git(
            &local.source,
            &["update-ref", "refs/remotes/origin/main", &local.commit],
        );
        let (result, attempts) = with_remote(&local, &Files::new(), fault, || {
            base::resolve(&local.source, &Base::default(), Some("origin/main"), false)
        });
        let error = result.unwrap_err();
        assert_eq!(error.code, "git_failed");
        assert!(error.message.contains("--no-fetch"));
        assert!(!error.message.contains("private-"));
        assert!(!error.message.contains("127.0.0.1"));
        assert_eq!(attempts, expected);
        assert_eq!(
            git(&local.source, &["rev-parse", "refs/remotes/origin/main"]),
            local.commit
        );
    }
}

#[test]
fn no_process_is_started_outside_the_transport_budget() {
    let f = Fixture::new();
    let git = Git {
        executable: f.path("missing"),
    };
    let error = git
        .network(&f.source, &["fetch"], Duration::ZERO)
        .unwrap_err();
    assert_eq!(error.code, "git_timeout");
    assert_eq!(
        git.network(&f.source, &["push"], Duration::from_secs(1))
            .unwrap_err()
            .code,
        "git_failed"
    );
}
