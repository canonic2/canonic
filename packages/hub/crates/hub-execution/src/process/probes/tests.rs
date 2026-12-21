//! Listener field interpretation keeps IPv4 ownership distinct from other addresses/families.

use super::*;

#[test]
fn polling_an_inflight_probe_does_not_wait_or_launch_a_second_attempt() {
    let (release, held) = std::sync::mpsc::channel();
    let task = std::thread::spawn(move || {
        held.recv_timeout(Duration::from_secs(5)).unwrap();
        Ok(())
    });
    let mut answer = Answer(Some(task));
    assert!(answer.poll(0, None, Duration::from_secs(2)).is_none());
    assert!(answer.poll(0, None, Duration::from_secs(2)).is_none());
    release.send(()).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(result) = answer.poll(0, None, Duration::from_secs(2)) {
            result.unwrap();
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

#[test]
fn http_attempt_obeys_a_shorter_readiness_budget() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (release, held) = std::sync::mpsc::channel();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut request = [0; 1024];
        let _ = socket.read(&mut request);
        let _ = held.recv_timeout(Duration::from_secs(1));
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
    });
    let result = answer_until(port, Some("/"), Instant::now() + Duration::from_millis(50));
    release.send(()).unwrap();
    server.join().unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.code, "runtime_probe");
    assert!(unanswered(&error));
    // The listener is gone, so the next attempt is refused rather than late.
    assert!(!unanswered(&answer(port, Some("/")).unwrap_err()));
}

#[test]
fn http_probe_accepts_a_dev_server_that_needs_more_than_200_ms_to_answer() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut request = [0; 1024];
        assert!(socket.read(&mut request).unwrap() > 0);
        // This delay is the workload being tested, not fixture synchronization.
        std::thread::sleep(Duration::from_millis(300));
        let _ = socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n");
    });
    let result = answer(port, Some("/health"));
    server.join().unwrap();
    result.unwrap();
}

#[test]
fn native_listener_inventory_distinguishes_exact_wildcard_and_ipv6_binds() {
    let own = native::identity(std::process::id()).unwrap().unwrap();
    for (bind, expected) in [
        ("127.0.0.1:0", "verified"),
        ("0.0.0.0:0", "unsafe_bind"),
        ("[::1]:0", "verified_ipv6"),
    ] {
        let listener = std::net::TcpListener::bind(bind).unwrap();
        let port = listener.local_addr().unwrap().port();
        let fields = listener_pids(port)
            .unwrap()
            .expect("bounded native inventory");
        assert_eq!(
            listener_status(port, &fields, std::slice::from_ref(&own)).unwrap(),
            expected,
            "{bind}"
        );
        if expected == "verified" {
            assert_eq!(listener_status(port, &fields, &[]).unwrap(), "foreign");
        }
    }
}

#[test]
fn listeners_require_exact_addresses_families_and_live_native_receipts() {
    let own = native::identity(std::process::id()).unwrap().unwrap();
    for (family, address, expected) in [
        ("IPv4", "127.0.0.1:41000", "verified"),
        ("IPv4", "*:41000", "unsafe_bind"),
        ("IPv4", "127.0.0.2:41000", "unsafe_bind"),
        ("IPv6", "*:41000", "unsafe_bind"),
        ("IPv6", "[::1]:41000", "verified_ipv6"),
    ] {
        let fields = format!("p{}\nf5\nt{family}\nn{address}\n", own.pid);
        assert_eq!(
            listener_status(41000, fields.as_bytes(), std::slice::from_ref(&own)).unwrap(),
            expected
        );
    }
    for (fields, expected) in [
        ("p1\nf5\ntIPv4\nn127.0.0.1:41000\n", "foreign"),
        ("p1\nf5\ntIPv4\nn*:41000\n", "foreign"),
        ("p1\nf5\ntIPv6\nn*:41000\n", "waiting"),
        ("p1\nf5\ntIPv4\nn127.0.0.2:41000\n", "waiting"),
        ("p1\nf5\nn*:41000\n", "unobservable"),
        ("", "waiting"),
    ] {
        assert_eq!(
            listener_status(41000, fields.as_bytes(), &[]).unwrap(),
            expected
        );
    }
    let fields = format!("p{}\nf5\ntIPv4\nn127.0.0.1:41000\n", own.pid);
    let mut stale = own;
    stale.birth_micros = stale.birth_micros.wrapping_add(1);
    assert_eq!(
        listener_status(41000, fields.as_bytes(), &[stale]).unwrap(),
        "foreign"
    );
}

#[test]
fn slow_inspections_are_unobserved_while_failures_and_empty_matches_stay_distinct() {
    use std::{process::Command, time::Instant};
    let mut slow = Command::new("/bin/sleep");
    slow.arg("5");
    let started = Instant::now();
    assert_eq!(inspect(slow).unwrap(), None);
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    let mut empty = Command::new("/bin/sh");
    empty.args(["-c", "exit 1"]);
    assert_eq!(inspect(empty).unwrap(), Some(Vec::new()));
    let mut listed = Command::new("/bin/sh");
    listed.args(["-c", "printf 'p1\\n'"]);
    assert_eq!(inspect(listed).unwrap(), Some(b"p1\n".to_vec()));
    let mut failed = Command::new("/bin/sh");
    failed.args(["-c", "exit 2"]);
    assert_eq!(
        inspect(failed).unwrap_err().code,
        "runtime_probe_observation"
    );
}
