//! Child lifecycle and framing at the public process boundary.
use super::*;
use crate::{ClaudeDecoder, Turn};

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
