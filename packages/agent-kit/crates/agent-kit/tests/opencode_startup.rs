use canonic_agent_kit::opencode::cli::{Error, Listener, Password, Pipe, Startup};
use serde_json::json;

fn listener() -> Listener<'static> {
    Listener {
        bind: "127.0.0.1:0".parse().expect("local"),
        cors: &[],
    }
}

#[test]
fn separate_private_pipes_require_an_approved_origin_and_matching_process() {
    let listener = listener();
    let mut startup = Startup::new(&listener, None, 128, 512);
    startup.push(Pipe::Stderr, b"notice\nserver pass").unwrap();
    startup
        .push(Pipe::Stdout, b"server listening on http://127.0.0.1:30")
        .unwrap();
    startup.push(Pipe::Stderr, b"word generated\r\n").unwrap();
    assert!(!startup.can_probe());
    startup.push(Pipe::Stdout, b"01\n").unwrap();
    assert!(startup.can_probe());
    let running = startup
        .confirm(
            42,
            |url| url.port() == Some(3001),
            |url, password| {
                assert_eq!(url.host_str(), Some("127.0.0.1"));
                assert_eq!(
                    password.authorization(),
                    Password::new("generated".into()).unwrap().authorization()
                );
                Ok(json!({"version":"test","pid":42,"urls":["https://elsewhere.example"]}))
            },
            |info| info["version"] == "test",
        )
        .unwrap();
    assert_eq!(running.url.as_str(), "http://127.0.0.1:3001/");
    assert_eq!(running.info["pid"], 42);
}

#[test]
fn a_banner_never_overrides_the_supplied_password_or_process_identity() {
    let listener = listener();
    let observed = || {
        let password = Password::new("configured".into()).unwrap();
        let mut startup = Startup::new(&listener, Some(password), 64, 512);
        startup
            .push(Pipe::Stdout, b"server listening on http://127.0.0.1:3001\n")
            .unwrap();
        startup
    };
    assert!(
        observed()
            .confirm(42, |_| false, |_, _| panic!(), |_| panic!())
            .is_err()
    );
    assert!(
        observed()
            .confirm(
                42,
                |_| true,
                |_, _| Ok(json!({"version":"v","pid":41})),
                |_| panic!()
            )
            .is_err()
    );
    assert!(
        observed()
            .confirm(
                42,
                |_| true,
                |_, _| Ok(json!({"version":"v","pid":42})),
                |_| false
            )
            .is_err()
    );
    for change in [
        "server password different\n",
        "server listening on http://127.0.0.1:3002\n",
    ] {
        let mut startup = observed();
        assert!(startup.push(Pipe::Stderr, change.as_bytes()).is_err());
        assert!(!startup.can_probe());
        assert!(
            startup
                .confirm(42, |_| panic!(), |_, _| panic!(), |_| panic!())
                .is_err()
        );
    }
}

#[test]
fn both_pipes_share_a_total_limit_and_reject_oversized_partial_lines() {
    let listener = listener();
    let mut startup = Startup::new(&listener, None, 4, 6);
    startup.push(Pipe::Stdout, b"abc\n").unwrap();
    assert_eq!(startup.push(Pipe::Stderr, b"def"), Err(Error::Limit));
    let mut startup = Startup::new(&listener, None, 4, 32);
    startup.push(Pipe::Stdout, b"abcd").unwrap();
    assert_eq!(startup.push(Pipe::Stdout, b"e"), Err(Error::Limit));
    assert_eq!(startup.push(Pipe::Stdout, b"\n"), Err(Error::Output));
}
