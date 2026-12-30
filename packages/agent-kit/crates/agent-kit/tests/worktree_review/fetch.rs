use canonic_agent_kit::worktree::fetch::{Attempt, Failure, retry_once};

#[test]
fn an_interrupted_request_can_repeat_once_without_the_initial_speed_limit() {
    for message in [
        "fatal: unable to access 'https://example.invalid/': Recv failure: Connection reset by peer",
        "fatal: unable to access 'https://example.invalid/': Empty reply from server",
        "fatal: unable to access 'https://example.invalid/': HTTP/2 stream 1 was not closed cleanly: INTERNAL_ERROR (err 2)",
        "fatal: unable to access 'https://example.invalid/': end of response with 50 bytes missing",
        "error: RPC failed; curl 28 Operation too slow.\nfatal: expected flush after ref listing",
        "error: RPC failed; curl 92 HTTP/2 stream closed\nfatal: the remote end hung up unexpectedly",
        "kex_exchange_identification: read: Connection reset by peer\nConnection reset by 192.0.2.1 port 22",
        "Connection to server.invalid closed by remote host.\nfatal: Could not read from remote repository.",
        "Read from remote host server.invalid: Connection reset by peer",
        "client_loop: send disconnect: Broken pipe",
    ] {
        let mut calls = Vec::new();
        let answer = retry_once(|attempt| {
            calls.push(attempt.t3_http());
            match attempt {
                Attempt::First => Err((Failure::git(message), "interrupted")),
                Attempt::Retry => Ok(9),
            }
        });
        assert_eq!(answer, Ok(9), "{message}");
        assert_eq!(calls.len(), 2);
        assert_eq!(
            calls[0],
            [("http.lowSpeedLimit", "1000"), ("http.lowSpeedTime", "30")]
        );
        assert_eq!(calls[1], []);
    }
}

#[test]
fn a_second_failure_is_final_and_ref_updates_do_not_schedule_network_recovery() {
    let mut calls = 0;
    let answer: Result<(), _> = retry_once(|attempt| {
        calls += 1;
        Err((Failure::Interrupted, attempt))
    });
    assert_eq!(answer, Err(Attempt::Retry));
    assert_eq!(calls, 2);
    for diagnostic in [
        "error: fetching ref refs/remotes/origin/main failed: incorrect old value provided",
        "error: cannot lock ref 'refs/remotes/origin/main': is at abc but expected def",
    ] {
        let failure = Failure::git(diagnostic);
        assert_eq!(failure, Failure::RefChanged);
        let answer = retry_once(|attempt| match attempt {
            Attempt::First => Err((failure, ())),
            Attempt::Retry => Ok(1),
        });
        assert_eq!(answer, Ok(1));
        #[cfg(feature = "relay")]
        {
            use canonic_agent_kit::dispatch::workflow::schedule::FetchFailure;
            assert_eq!(FetchFailure::git(diagnostic), FetchFailure::Other);
        }
    }
}

#[test]
fn unreachable_hosts_and_rejections_never_get_an_immediate_retry() {
    for (message, expected) in [
        (
            "ssh: connect to host example.invalid port 22: Connection refused",
            Failure::Unavailable,
        ),
        (
            "fatal: unable to access 'https://example.invalid/': Could not resolve host: example.invalid",
            Failure::Unavailable,
        ),
        (
            "remote: Connection reset by 192.0.2.1 port 22\nfatal: Could not read from remote repository.",
            Failure::Other,
        ),
        (
            "fatal: unable to access 'https://example.invalid/Empty reply from server': The requested URL returned error: 503",
            Failure::Other,
        ),
        (
            "fatal: unable to access 'https://example.invalid/': SSL certificate problem: self-signed certificate",
            Failure::Other,
        ),
        (
            "error: RPC failed; HTTP 401 curl 22 The requested URL returned error: 401",
            Failure::Other,
        ),
        ("error: RPC failed; curl 60 Bad certificate", Failure::Other),
        (
            "Host key verification failed.\nConnection closed by 192.0.2.1 port 22",
            Failure::Other,
        ),
        (
            "Permission denied (publickey).\nConnection reset by 192.0.2.1 port 22",
            Failure::Other,
        ),
        (
            "error: RPC failed; curl 56 Recv failure\nfatal: Authentication failed",
            Failure::Other,
        ),
        (
            "fatal: cannot lock ref 'refs/heads/task': permission denied",
            Failure::Other,
        ),
    ] {
        let kind = Failure::git(message);
        assert_eq!(kind, expected, "{message}");
        let answer: Result<(), _> = retry_once(|attempt| Err((kind, attempt)));
        assert_eq!(answer, Err(Attempt::First));
    }
}
