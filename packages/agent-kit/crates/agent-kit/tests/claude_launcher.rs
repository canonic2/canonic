//! Launcher classification stays independent of command selection and retry.
use canonic_agent_kit::claude::launcher::{Refusal, refusal};

fn time(token: &str) -> Option<i64> {
    match token {
        "2026-12-28T05:00:00Z" => Some(5),
        "2026-12-28T08:00+01:00" => Some(7),
        "2026-12-28T09:00:00.100Z" => Some(9),
        _ => None,
    }
}

#[test]
fn classify_only_a_refused_launch_before_the_first_message() {
    let quota =
        b"acme: no other accounts have room under the configured threshold, refusing to launch";
    assert_eq!(
        refusal(Some(7), false, quota, 5, time),
        Some(Refusal::Usage { reset_ms: None })
    );
    assert_eq!(refusal(Some(0), false, quota, 5, time), None);
    assert_eq!(refusal(None, false, quota, 5, time), None);
    assert_eq!(refusal(Some(7), true, quota, 5, time), None);
    for line in [
        "usage limit reached, refused to run",
        "refuses to start: rate limits exceeded",
        "Quota exhausted. Refusing to launch",
    ] {
        let found = refusal(Some(1), false, line.as_bytes(), 5, time);
        assert_eq!(found, Some(Refusal::Usage { reset_ms: None }));
    }
    for unrelated in [
        "private hook rate limit exceeded",
        "no account selected, refused to start",
        "rate limit reached\nrefused to start",
        "quota exhausted, refused to launchpad",
        "refusing to run: quota details unavailable",
        "refusing to start: usage limit exceeded\nno credentials",
        "refused to launch: quota exhausted, re-login",
        "token expired\nrefuses to launch: quota exhausted",
    ] {
        assert_eq!(refusal(Some(2), false, unrelated.as_bytes(), 5, time), None);
    }
}

#[test]
fn reset_selection_requires_a_future_zoned_timestamp_and_never_returns_diagnostic_text() {
    let stderr=b"acme private text: refusing to launch, quota exceeded\nnot signed in\nresets 2026-12-28T05:00:00Z\nresets at 2026-12-28T09:00:00.100Z, resets 2026-12-28T08:00+01:00\nresets 2026-12-28T06:00:00\nresets private";
    let mut parsed = 0;
    let result = refusal(Some(9), false, stderr, 5, |candidate| {
        parsed += 1;
        time(candidate)
    });
    assert_eq!(parsed, 3);
    assert_eq!(result, Some(Refusal::Usage { reset_ms: Some(7) }));
    assert!(!format!("{result:?}").contains("private"));
    assert_eq!(refusal(Some(9), false, stderr, 9, time), None);
}

#[test]
fn access_mode_refusal_is_separate_from_account_state() {
    let stderr=b"private: --dangerously-skip-permissions cannot be used with root/sudo privileges for security reasons";
    assert_eq!(
        refusal(Some(1), false, stderr, 0, time),
        Some(Refusal::Root)
    );
    assert_eq!(refusal(Some(1), true, stderr, 0, time), None);
}

#[cfg(all(unix, feature = "sessions"))]
mod process {
    use super::{Refusal, refusal, time};
    use canonic_agent_kit::sessions::{Error, Limits, NativeProcess};
    use tokio::process::Command;

    fn command(script: &str) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir("/").env_clear().args(["-c", script]);
        cmd
    }

    #[test]
    fn a_noisy_launcher_can_close_input_early_without_hiding_the_reason() {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async {
            let cmd=command("exec 0<&-; printf '%262144s\\n%s' private 'quota exceeded, refusing to start' >&2; exit 37");
            let limits=Limits {output_bytes:1,..Limits::default()};
            let result=NativeProcess::capture_with_tail(cmd,vec![0;4*1024*1024],limits,64).await.unwrap();
            assert_eq!(result.status.code(),Some(37));
            assert!(!result.input_written && result.truncated);
            assert_eq!(result.stdout.len(),0);
            assert_eq!(result.stderr.len(),64);
            assert!(result.stderr.ends_with(b"quota exceeded, refusing to start"));
            assert_eq!(refusal(result.status.code(),false,&result.stderr,5,time),Some(Refusal::Usage{reset_ms:None}));
        });
    }

    #[test]
    fn diagnostics_preserve_exact_bytes_and_never_replace_output_limits() {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let limits = Limits {
                    output_bytes: 2,
                    ..Limits::default()
                };
                for (limit, tail, truncated) in [
                    (2, &b"ef"[..], true),
                    (6, &b"abcdef"[..], false),
                    (7, &b"abcdef"[..], false),
                ] {
                    let cmd = command("printf abc >&2; printf ok; printf def >&2");
                    let got = NativeProcess::capture_with_tail(cmd, vec![], limits, limit)
                        .await
                        .unwrap();
                    assert!(got.status.success() && got.input_written);
                    assert_eq!(got.stdout, b"ok");
                    assert_eq!(got.stderr, tail);
                    assert_eq!(got.truncated, truncated);
                }
                let cmd = command("printf private >&2; printf too-long");
                assert!(matches!(
                    NativeProcess::capture_with_tail(cmd, vec![], limits, 100).await,
                    Err(Error::Limit)
                ));
                let cmd = command("exit 1");
                assert!(matches!(
                    NativeProcess::capture_with_tail(cmd, vec![], limits, 0).await,
                    Err(Error::Configuration)
                ));
            });
    }
}
