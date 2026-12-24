//! Child lifecycle and framing at the public process boundary.
use super::*;
use crate::{ClaudeDecoder, Turn};

#[test]
fn private_stderr_is_opt_in_and_separate_from_the_reply_budget() {
    use std::io::{Read, Seek};
    runtime().block_on(async {
        let mut file = tempfile::tempfile().expect("private output");
        for enabled in [false, true] {
            let mut cmd = Command::new("/bin/sh");
            cmd.current_dir("/")
                .env_clear()
                .args(["-c", "printf private >&2; printf ok; exit 5"]);
            let output = file.try_clone().expect("diagnostics handle");
            let child = if enabled {
                NativeProcess::spawn_with_stderr(cmd, output)
            } else {
                cmd.stderr(output);
                NativeProcess::spawn(cmd)
            }
            .expect("launch fixture");
            let limits = Limits {
                output_bytes: 2,
                ..Limits::default()
            };
            let (status, reply) = child.capture(vec![], limits).await.expect("capture");
            assert_eq!(status.code(), Some(5));
            assert_eq!(reply, b"ok");
            file.rewind().expect("rewind");
            let mut raw = String::new();
            file.read_to_string(&mut raw).expect("diagnostics");
            assert_eq!(raw, if enabled { "private" } else { "" });
        }
    });
}

#[test]
fn capture_drains_before_waiting_and_retains_native_status() {
    runtime().block_on(async {
        let spawn = || {
            let mut cmd = Command::new("/bin/sh");
            cmd.current_dir("/").env_clear().args(["-c", "cat; exit 2"]);
            NativeProcess::spawn(cmd).expect("start fixture")
        };
        let input = vec![b'x'; 256 * 1024];
        let (status, bytes) = spawn()
            .capture(input.clone(), Limits::default())
            .await
            .expect("full duplex capture");
        assert_eq!(status.code(), Some(2));
        assert_eq!(bytes, input);
        let small = Limits {
            output_bytes: 3,
            ..Limits::default()
        };
        assert!(matches!(
            spawn().capture(input, small).await,
            Err(Error::Limit)
        ));
    });
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("create the fixture runtime")
}

fn start(script: &str, mode: InputMode, limits: Limits) -> Exchange {
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir("/").env_clear().args(["-c", script]);
    NativeProcess::spawn(cmd)
        .expect("launch the shell fixture")
        .exchange(vec![], mode, limits)
        .expect("start the bounded exchange")
}

#[test]
fn eof_is_distinct_from_a_partial_or_malformed_record_and_always_retires_the_child() {
    runtime().block_on(async {
        let mut child = start("echo '{}'", InputMode::Interactive, Limits::default());
        assert_eq!(
            child.next_record_or_eof().await.unwrap(),
            Some(serde_json::json!({}))
        );
        assert_eq!(child.next_record_or_eof().await.unwrap(), None);
        assert!(child.finish().await.is_err());
        for script in ["printf '{'", "echo ' '", "echo malformed"] {
            let mut child = start(script, InputMode::Interactive, Limits::default());
            assert!(matches!(
                child.next_record_or_eof().await,
                Err(Error::Response)
            ));
            assert!(child.finish().await.is_err());
        }
        let mut child = start("exit 0", InputMode::Interactive, Limits::default());
        assert!(matches!(child.next_record().await, Err(Error::Response)));
    });
}

#[test]
fn invalid_or_oversized_records_and_timeout_cannot_return_a_worker() {
    runtime().block_on(async {
        let small = Limits {
            record_bytes: 3,
            ..Limits::default()
        };
        let mut exchange = start("echo '{}'; echo '123'", InputMode::Interactive, small);
        assert_eq!(exchange.next_record().await.unwrap(), serde_json::json!({}));
        assert!(matches!(exchange.next_record().await, Err(Error::Limit)));
        assert!(exchange.finish().await.is_err());
        let mut exchange = start("echo 'not json'", InputMode::Interactive, Limits::default());
        assert!(matches!(exchange.next_record().await, Err(Error::Response)));
        assert!(exchange.finish().await.is_err());
        let expired = Limits {
            timeout: Some(Duration::ZERO),
            ..Limits::default()
        };
        let mut exchange = start("read -r line", InputMode::Interactive, expired);
        assert!(matches!(exchange.next_record().await, Err(Error::Timeout)));
        assert!(exchange.finish().await.is_err());
    });
}

#[test]
fn renewal_preserves_the_output_limit_and_cannot_revive_expired_time() {
    runtime().block_on(async {
        let mut io = start(
            "printf '{}\\n{}\\n'; read -r end",
            InputMode::Interactive,
            Limits {
                output_bytes: 5,
                timeout: Some(Duration::from_secs(90)),
                ..Limits::default()
            },
        );
        io.next_record().await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(60)).await;
        io.renew_timeout().unwrap();
        tokio::time::advance(Duration::from_secs(60)).await;
        tokio::time::resume();
        assert!(matches!(io.next_record().await, Err(Error::Limit)));
        assert!(matches!(io.renew_timeout(), Err(Error::Process)));
        let mut expired = start(
            "read -r line",
            InputMode::Interactive,
            Limits {
                timeout: Some(Duration::ZERO),
                ..Limits::default()
            },
        );
        assert!(matches!(expired.renew_timeout(), Err(Error::Timeout)));
        assert!(expired.finish().await.is_err());
    });
}

#[test]
fn human_wait_pauses_only_the_unused_execution_budget() {
    runtime().block_on(async {
        let mut io = start(
            "echo '{}'; read -r line; echo '42'; read -r end",
            InputMode::Interactive,
            Limits {
                timeout: Some(Duration::from_mins(5)),
                ..Limits::default()
            },
        );
        io.next_record().await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(100)).await;
        let answer = io
            .wait_for_input(async {
                tokio::time::advance(Duration::from_hours(2)).await;
                "deny"
            })
            .await
            .unwrap();
        tokio::time::resume();
        assert!(matches!(answer, Wait::Input("deny")));
        io.send(b"deny\n").await.unwrap();
        assert_eq!(io.next_record().await.unwrap(), 42);
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(210)).await;
        assert!(matches!(io.next_record().await, Err(Error::Timeout)));
        assert!(io.finish().await.is_err());
    });
}

#[test]
fn observation_windows_keep_partial_data_and_charge_elapsed_time() {
    runtime().block_on(async {
        let mut io = start(
            "printf '{}\\n['; read -r line; echo ']'; read -r end",
            InputMode::Interactive,
            Limits {
                timeout: Some(Duration::from_mins(5)),
                ..Limits::default()
            },
        );
        io.next_record().await.unwrap();
        tokio::time::pause();
        assert!(
            io.next_record_within(Duration::from_secs(100))
                .await
                .unwrap()
                .is_none()
        );
        tokio::time::resume();
        io.send(b"continue\n").await.unwrap();
        assert_eq!(io.next_record().await.unwrap(), serde_json::json!([]));
        tokio::time::pause();
        assert!(matches!(
            io.next_record_within(Duration::from_secs(210)).await,
            Err(Error::Timeout)
        ));
        assert!(io.finish().await.is_err());
    });
}

#[test]
fn answering_preserves_partial_records_and_their_original_byte_limit() {
    runtime().block_on(async {
        for budget in [5, 6] {
            let mut io = start(
                "printf '{}\\n['; read -r line; echo ']'",
                InputMode::Interactive,
                Limits {
                    output_bytes: budget,
                    ..Limits::default()
                },
            );
            io.next_record().await.unwrap();
            assert!(matches!(
                io.wait_for_input(std::future::ready(())).await.unwrap(),
                Wait::Input(())
            ));
            io.send(b"no\n").await.unwrap();
            let result = io.next_record().await;
            if budget == 5 {
                assert!(matches!(result, Err(Error::Limit)));
            } else {
                assert_eq!(result.unwrap(), serde_json::json!([]));
            }
        }
    });
}

#[test]
fn dropping_a_partial_read_discards_the_worker() {
    runtime().block_on(async {
        let mut exchange = start(
            "echo '{}'; printf '{'; read -r line",
            InputMode::Interactive,
            Limits::default(),
        );
        exchange.next_record().await.unwrap();
        {
            let mut next = std::pin::pin!(exchange.next_record());
            std::future::poll_fn(|cx| {
                assert!(next.as_mut().poll(cx).is_pending());
                std::task::Poll::Ready(())
            })
            .await;
        }
        assert!(exchange.finish().await.is_err());
    });
}

#[test]
fn a_success_record_cannot_mask_failed_exit_or_excess_trailing_bytes() {
    runtime().block_on(async {
        let line = r#"{"type":"result","subtype":"success","is_error":false,"result":"ok"}"#;
        for (tail, expected_limit) in [("exit 1", false), ("echo extra", true)] {
            let limits = Limits {
                output_bytes: line.len() as u64 + 1,
                ..Limits::default()
            };
            let exchange = start(&format!("echo '{line}'; {tail}"), InputMode::Once, limits);
            let mut turn = Turn::new(exchange, ClaudeDecoder::default());
            let error = turn.next_event().await.unwrap_err();
            assert!(matches!(
                (error, expected_limit),
                (Error::Limit, true) | (Error::Response, false)
            ));
            assert!(turn.into_process().is_none());
        }
    });
}
