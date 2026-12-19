//! Real subprocess bounds, controlled environment, cancellation and executable pinning.
#![cfg(test)]

use super::*;
use assert_fs::TempDir;
use std::{collections::BTreeMap, path::Path};

fn command(root: &Path) -> Command {
    Command {
        executable: crate::execution::process::plan::executable_receipt(Path::new("/bin/sh"))
            .unwrap(),
        arguments: Vec::new(),
        cwd: crate::workspaces::storage::binding(root).unwrap(),
        environment: BTreeMap::from([
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("DOCKER_HOST".into(), "must-not-leak".into()),
            ("COMPOSE_FILE".into(), "must-not-leak".into()),
            ("EXPLICIT".into(), "present".into()),
        ]),
        program: None,
        sandbox: None,
    }
}

#[test]
fn subprocess_environment_and_output_are_bounded_and_explicit() {
    let root = TempDir::new().unwrap();
    let mut command = command(root.path());
    let bytes = run(
        &command,
        "",
        &[
            "-c",
            "test -z \"$DOCKER_HOST$COMPOSE_FILE\" && test \"$EXPLICIT\" = present && printf ready",
        ],
        Duration::from_secs(2),
        &|| false,
    )
    .unwrap();
    assert_eq!(bytes, b"ready");
    let (stdout, stderr) = streams(
        &command,
        "",
        &["-c", "printf out; printf err >&2"],
        Duration::from_secs(2),
    )
    .unwrap();
    assert_eq!(stdout, b"out");
    assert_eq!(stderr, b"err");
    let failed = run(
        &command,
        "",
        &[
            "-c",
            "printf 'address already in use at 127.0.0.1:41000\nDATABASE_PASSWORD=private fixture value\n' >&2; exit 7",
            "compose",
            "build",
        ],
        Duration::from_secs(2),
        &|| false,
    )
    .unwrap_err();
    assert_eq!(failed.code, "compose_failed");
    assert!(failed.message.contains("Docker compose build failed"));
    assert!(failed.message.contains("exit_code=Some(7)"));
    assert!(failed.message.contains("signal=None"));
    assert!(failed.message.contains("already in use"));
    assert!(!failed.message.contains("127.0.0.1:41000"));
    assert!(!failed.message.contains("private fixture value"));
    assert_eq!(
        run(
            &command,
            "",
            &["-c", "yes x | head -c 4194305"],
            Duration::from_secs(5),
            &|| false
        )
        .unwrap_err()
        .code,
        "compose_output_limit"
    );
    command.executable.inode += 1;
    assert_eq!(
        run(&command, "", &[], Duration::from_secs(2), &|| false)
            .unwrap_err()
            .code,
        "compose_executable_changed"
    );
}

#[test]
fn cancellation_and_timeout_finish_owned_subprocess_groups() {
    let root = TempDir::new().unwrap();
    let command = command(root.path());
    let timed_out = run(
        &command,
        "",
        &["-c", "sleep 30"],
        Duration::from_millis(100),
        &|| false,
    )
    .unwrap_err();
    assert_eq!(timed_out.code, "compose_timeout");
    assert!(timed_out.message.contains("deadline_ms=100"));
    assert!(timed_out.message.contains("elapsed_ms="));
    assert!(timed_out.message.contains("signal=Some(9)"));
    assert_eq!(
        run(
            &command,
            "",
            &["-c", "sleep 30"],
            Duration::from_secs(30),
            &|| true
        )
        .unwrap_err()
        .code,
        "compose_cancelled"
    );
}

#[test]
fn a_call_without_a_deadline_ends_on_exit_or_cancellation() {
    let root = TempDir::new().unwrap();
    let command = command(root.path());
    let failed = run(&command, "", &["-c", "exit 7"], NO_DEADLINE, &|| false).unwrap_err();
    assert_eq!(failed.code, "compose_failed");
    assert!(failed.message.contains("deadline_ms=none"), "{failed:?}");
    // Cancel only once the command runs, so the call is interrupted, not refused.
    let checks = std::sync::atomic::AtomicUsize::new(0);
    let cancel = || checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst) > 0;
    let cancelled = run(&command, "", &["-c", "sleep 30"], NO_DEADLINE, &cancel).unwrap_err();
    assert_eq!(cancelled.code, "compose_cancelled");
    assert!(
        cancelled.message.contains("deadline_ms=none"),
        "{cancelled:?}"
    );
}

#[test]
fn public_diagnostics_classify_errors_after_long_compose_progress() {
    let mut stderr = "pulling image\n".repeat(1024);
    stderr.push_str("error getting credentials: docker-credential-desktop not found\n");
    assert_eq!(
        diagnostic(stderr.as_bytes()).as_deref(),
        Some("Docker could not retrieve registry credentials")
    );
}

#[test]
fn a_missing_compose_variable_is_named_without_its_private_message() {
    let named = diagnostic(
        b"error while interpolating services.db.environment.TOKEN: required variable API_TOKEN is missing a value: ask ops@example.com\n",
    )
    .unwrap();
    assert!(named.contains("API_TOKEN"), "{named}");
    assert!(!named.contains("ops@example.com"), "{named}");
    let lowercase = diagnostic(b"required variable _db_password is missing a value\n").unwrap();
    assert!(lowercase.contains("_db_password"), "{lowercase}");
    // Text that is not a plain variable name is never repeated.
    let unnamed =
        diagnostic(b"required variable private text here is missing a value: x\n").unwrap();
    assert_eq!(
        unnamed,
        "Compose reports a required interpolation variable is unset"
    );
}

#[test]
fn failures_name_the_docker_operation_without_the_container_command() {
    assert_eq!(
        operation(&["container", "exec", "id", "yarn", "build"]),
        "container exec"
    );
    assert_eq!(
        operation(&["container", "restart", "id"]),
        "container restart"
    );
}

#[test]
fn admission_returns_unredacted_output_only_to_an_explicit_private_caller() {
    let root = TempDir::new().unwrap();
    let command = command(root.path());
    let args = [
        "-c",
        "printf 'retrying image'; printf 'opaque-test-value' >&2; exit 7",
    ];
    for private in [false, true] {
        let error = run_for_admission(
            &command,
            "",
            &args,
            Duration::from_secs(2),
            &|| false,
            private,
        )
        .unwrap_err();
        assert!(!error.message.contains("opaque-test-value"));
        assert_eq!(
            serde_json::to_string(&error)
                .unwrap()
                .contains("opaque-test-value"),
            private
        );
        let output = error.context.get("private_output");
        assert_eq!(output.is_some(), private);
        if let Some(output) = output {
            assert_eq!(output["stdout"]["text"], "retrying image");
            assert_eq!(output["stderr"]["text"], "opaque-test-value");
        }
    }
}

#[test]
fn diagnostic_snapshots_preserve_output_and_bound_the_retained_stream() {
    let root = TempDir::new().unwrap();
    let path = root.join("stdout.log");
    super::super::storage::atomic(&path, b"build failed\n").unwrap();
    append_snapshot(&path, "app", b"compile error\n").unwrap();
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "build failed\n\n--- app ---\ncompile error\n"
    );
    assert!(append_snapshot(&path, "large", &vec![b'x'; 4 * 1024 * 1024]).unwrap());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4 * 1024 * 1024);
    assert!(append_snapshot(&path, "later", b"more").unwrap());
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 4 * 1024 * 1024);
    let redirected = root.join("redirected.log");
    let outside = root.join("must-not-create");
    std::os::unix::fs::symlink(&outside, &redirected).unwrap();
    assert_eq!(
        append_snapshot(&redirected, "app", b"private")
            .unwrap_err()
            .code,
        "state_file"
    );
    assert!(!outside.exists());
}

#[test]
fn diagnostic_snapshots_truncate_exactly_across_header_and_body_boundaries() {
    let root = TempDir::new().unwrap();
    let path = root.join("stdout.log");
    let header = b"\n--- app ---\n";
    let snapshot = b"\n--- app ---\ncompile error\n";
    for remaining in [0, 1, header.len(), header.len() + 1, snapshot.len()] {
        let prefix = vec![b'x'; 4 * 1024 * 1024 - remaining];
        super::super::storage::atomic(&path, &prefix).unwrap();
        assert_eq!(
            append_snapshot(&path, "app", b"compile error\n").unwrap(),
            remaining < snapshot.len()
        );
        let actual = std::fs::read(&path).unwrap();
        assert_eq!(&actual[..prefix.len()], prefix);
        assert_eq!(&actual[prefix.len()..], &snapshot[..remaining]);
    }
}
