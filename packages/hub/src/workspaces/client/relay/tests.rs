//! Scoped signal defaults and exit status after a failed stop request.

use super::*;

#[test]
fn relay_signal_defaults_resume_after_guard_drop() {
    use std::os::unix::process::ExitStatusExt;
    const CHILD: &str = "HUB_TEST_RELAY_SIGNAL";
    if let Ok(signal) = std::env::var(CHILD) {
        for _ in 0..2 {
            drop(Signals::register().unwrap());
        }
        signal_hook::low_level::raise(signal.parse().unwrap()).unwrap();
        panic!("default signal action was ignored");
    }
    for signal in [
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGINT,
    ] {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workspaces::client::relay::tests::relay_signal_defaults_resume_after_guard_drop",
            ])
            .env(CHILD, signal.to_string())
            .status()
            .unwrap();
        assert_eq!(status.signal(), Some(signal));
    }
}

#[test]
fn relay_stop_errors_preserve_term_hup_and_interrupt_status() {
    for status in [143, 129, 130] {
        let signals = Signals::default();
        match status {
            143 => &signals.terminated,
            129 => &signals.hungup,
            _ => &signals.interrupted,
        }
        .store(true, Ordering::SeqCst);
        let (stream, _peer) = UnixStream::pair().unwrap();
        assert_eq!(
            run(stream, &[], (None, true), &signals, None, |_| {
                Err(crate::workspaces::model::Error::new(
                    "manager_unavailable",
                    "test stop could not reach the manager",
                ))
            })
            .unwrap(),
            Some(status)
        );
    }
}
