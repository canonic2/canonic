//! Lost anchors cannot erase saved live births or escape evidence, and ready
//! listeners are inspected less often while they stay unchanged.
#![cfg(test)]

use super::*;
use std::os::unix::process::CommandExt;

#[test]
fn guard_startup_diagnostic_names_the_target_and_keeps_its_own_detail() {
    let guard = native::identity(std::process::id()).unwrap().unwrap();
    let timed_out = |name: &str, detail: &str| Observation {
        report: Some(
            serde_json::from_value(json!({
                "generation_id":"fixture", "service":name, "guard":guard,
                "phase":"failed", "application":null, "members":[],
                "exit_code":null, "signal":null, "healthy":null, "cleaned":true,
                "issues":["process_handshake", format!("process_handshake: {detail}")]
            }))
            .unwrap(),
        ),
        ..Observation::default()
    };
    let mut services = BTreeMap::from([("api".into(), timed_out("api", "API timed out"))]);
    assert_eq!(
        launch_message("process_handshake", &services).as_deref(),
        Some("api: API timed out")
    );

    services.insert("worker".into(), timed_out("worker", "Worker timed out"));
    assert_eq!(
        launch_message("worker: process_handshake", &services).as_deref(),
        Some("worker: Worker timed out")
    );
    assert_eq!(launch_message("process_handshake", &services), None);
}

#[test]
fn compose_target_failure_keeps_the_selected_issue_and_its_detail() {
    let code = "compose_engine_unavailable";
    let detail = "compose_engine_unavailable: Compose startup: docker info failed (first: timeout; retry: exit 7)";
    let issues = ["probe_timeout".into(), code.into(), detail.into()];
    assert_eq!(
        guard_failure("infra", fatal_guard_issue(&issues, true), None, true),
        format!("infra: {detail}")
    );
    assert_eq!(
        guard_failure("infra", fatal_guard_issue(&issues[1..], false), None, true),
        format!("infra: {detail}")
    );
    let issues = [code.into(), "compose_failed: different failure".into()];
    assert_eq!(
        guard_failure("infra", fatal_guard_issue(&issues, false), None, true),
        format!("infra: {code}")
    );
    let inventory = "compose_failed: Compose startup: Docker container ls failed";
    let issues = ["compose_failed".into(), inventory.into()];
    assert_eq!(
        guard_failure("infra", fatal_guard_issue(&issues, false), None, true),
        format!("infra: {inventory}")
    );
    // A member command's failure keeps its Docker operation and diagnosis, and
    // the cleanup failure that follows does not replace them.
    let exec = "compose_failed: Docker container exec failed; exit_code=Some(1)";
    let cleanup = "compose_exec_cleanup: remote command completion is unknown";
    let issues = ["compose_failed".into(), exec.into(), cleanup.into()];
    assert_eq!(
        guard_failure("command", fatal_guard_issue(&issues, false), None, true),
        format!("command: {exec}")
    );
}

#[test]
fn a_direct_exec_fallback_does_not_fail_the_command() {
    let mut issues = vec![compose::DIRECT_EXEC_FALLBACK.into()];
    assert_eq!(fatal_guard_issue(&issues, false), None);
    issues.push("job_timeout".into());
    assert_eq!(
        fatal_guard_issue(&issues, false),
        Some(("job_timeout", "job_timeout"))
    );
}

#[test]
fn compose_target_failure_keeps_daemon_and_preflight_directory_details() {
    for (code, message) in [
        (
            "compose_engine_changed",
            "`docker info` did not return the recorded engine ID",
        ),
        (
            "compose_in_use_elsewhere",
            "another copy of this project runs these Compose services from /work/original/acme",
        ),
    ] {
        let detail = format!("{code}: Compose startup: {message}");
        let issues = [code.into(), detail.clone()];
        assert_eq!(
            guard_failure("infra", fatal_guard_issue(&issues, false), None, true),
            format!("infra: {detail}")
        );
    }
}

#[test]
fn compose_readiness_expiration_names_the_engine_check_at_a_short_deadline() {
    let check = |phase, elapsed| {
        startup_readiness_failure(
            "infra",
            phase,
            Duration::from_millis(elapsed),
            5_000,
            Some("Compose readiness pending: db: health=starting".into()),
        )
    };
    assert_eq!(check(compose::STARTUP_ENGINE_PROBE_PHASE, 4_999), None);
    assert_eq!(
        check(compose::STARTUP_ENGINE_PROBE_PHASE, 5_001).as_deref(),
        Some(
            "infra: readiness_failed (`docker info` verification was still in progress at the 5000 ms readiness deadline)"
        )
    );
    assert_eq!(
        check("running", 5_001).as_deref(),
        Some("infra: readiness_failed (Compose readiness pending: db: health=starting)")
    );
}

#[test]
fn readiness_loss_allows_rebuilds_resets_after_recovery_and_expires_into_unhealthy() {
    let start = Instant::now();
    let timeout = Duration::from_mins(1);
    let mut loss = ReadinessLoss::default();
    assert!(!loss.expired(start, Some(false), timeout));
    assert!(!loss.expired(start + Duration::from_secs(59), Some(false), timeout));
    assert!(!loss.expired(start + timeout, Some(true), timeout));
    // A later rebuild receives a fresh window, not time from the first failure.
    assert!(!loss.expired(start + Duration::from_mins(2), Some(false), timeout));
    assert!(!loss.expired(start + Duration::from_secs(179), Some(false), timeout));
    assert!(loss.expired(start + Duration::from_mins(3), Some(false), timeout));
    assert!(!loss.expired(start + Duration::from_secs(181), Some(true), timeout));
    assert!(!loss.expired(start + Duration::from_mins(4), Some(false), timeout));
    assert!(!loss.expired(start + Duration::from_mins(5), None, timeout));
    assert!(!loss.expired(start + Duration::from_mins(6), Some(false), timeout));
    assert!(!loss.expired(start + Duration::from_secs(419), Some(false), timeout));
    assert!(loss.expired(start + Duration::from_mins(7), Some(false), timeout));
}

#[test]
fn unchanged_ready_listeners_back_off_to_a_cap_and_any_change_resets() {
    let start = Instant::now();
    let mut listeners = Listeners::default();
    assert!(!listeners.waiting(start), "startup inspects every loop");
    let mut now = start;
    let mut waits = Vec::new();
    for _ in 0..6 {
        listeners.inspected(now, true);
        let due = listeners.due.expect("scheduled");
        assert!(listeners.waiting(now));
        waits.push(due - now);
        now = due;
        assert!(!listeners.waiting(now), "the wait ends at its due time");
    }
    assert_eq!(
        waits,
        [500, 1000, 2000, 4000, 5000, 5000].map(Duration::from_millis)
    );
    // A change, an unobserved inspection or a new phase inspects every loop.
    listeners.inspected(now, false);
    assert!(!listeners.waiting(now));
    listeners.inspected(now, true);
    assert_eq!(listeners.due, Some(now + LISTENER_BACKOFF_START));
}

#[test]
fn ready_http_and_tcp_checks_wait_until_due_then_observe_endpoint_loss() {
    let guard = native::identity(std::process::id()).unwrap().unwrap();
    for probe in [
        Probe::Http {
            port: 0,
            path: "/health".into(),
        },
        Probe::Tcp { port: 0 },
    ] {
        // Native services, then Compose services that Docker reports healthy.
        for compose in [None, Some(true)] {
            let check = |reuse| {
                readiness(Some(&probe), Some(true), reuse, &guard, compose).unwrap_or(Some(false))
            };
            let mut schedule = Listeners::default();
            let now = Instant::now();
            // Port zero cannot be a remote listener: startup detects the missing
            // endpoint instead of trusting a previous success.
            assert_eq!(check(schedule.waiting(now)), Some(false));
            schedule.inspected(now, true);
            let due = schedule.due.unwrap();
            // A successful check from the previous pass remains authoritative
            // between due times, without connecting to the now-closed endpoint.
            for tick in 0..10 {
                let tick = now + Duration::from_millis(tick * 50);
                assert_eq!(check(schedule.waiting(tick)), Some(true));
            }
            assert_eq!(check(schedule.waiting(due)), Some(false));
            schedule.inspected(due, false);
            assert!(!schedule.waiting(due), "failure restores immediate checks");
            assert_eq!(check(schedule.waiting(due)), Some(false));
        }
        // Pending Docker verification is reported even between due checks.
        assert!(
            readiness(Some(&probe), Some(true), true, &guard, Some(false))
                .unwrap_err()
                .message
                .contains("verification pending")
        );
    }
}

#[test]
fn compose_http_readiness_uses_verified_resources_and_accepts_status_without_body_completion() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };
    let mut guard = native::identity(std::process::id()).unwrap().unwrap();
    guard.birth_micros = guard.birth_micros.wrapping_add(1);
    // The guard cannot prove native ownership, as with Docker's publisher.
    for (head, body, accepted) in [
        (
            "HTTP/1.0 200 OK\r\nContent-Length: 15\r\n\r\n",
            "{\"status\":\"ok\"}",
            true,
        ),
        (
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Encoding: gzip\r\n\r\n",
            "",
            true,
        ),
        (
            "HTTP/1.1 200 OK\r\nContent-Length: 394916\r\n\r\n",
            "OpenAPI",
            true,
        ),
        ("HTTP/1.1 204 No Content\r\n\r\n", "", true),
        ("HTTP/1.1 503 Unavailable\r\n\r\n", "", false),
        ("HTTP/1.1 302 Found\r\nLocation: /other\r\n\r\n", "", false),
        ("garbage 200 OK\r\n\r\n", "", false),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, held) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 1024];
            assert!(socket.read(&mut request).unwrap() > 0);
            socket
                .write_all(format!("{head}{body}").as_bytes())
                .unwrap();
            // No EOF and, for two forms, no complete body: acceptance uses status.
            let _ = held.recv_timeout(Duration::from_secs(2));
        });
        let probe = Probe::Http {
            port,
            path: "/ready".into(),
        };
        let result = readiness(Some(&probe), Some(true), false, &guard, Some(true));
        release.send(()).unwrap();
        server.join().unwrap();
        assert_eq!(result.is_ok(), accepted, "{head}: {result:?}");
        if accepted {
            assert_eq!(result.unwrap(), Some(true));
        } else {
            assert!(result.unwrap_err().message.contains("HTTP"));
        }
    }
    let probe = Probe::Tcp { port: 0 };
    assert!(
        readiness(Some(&probe), Some(true), false, &guard, Some(false))
            .unwrap_err()
            .message
            .contains("verification pending")
    );
    assert!(
        readiness(Some(&probe), Some(true), false, &guard, Some(true))
            .unwrap_err()
            .message
            .contains("connect")
    );
}

#[test]
fn dead_anchor_recovery_checks_application_birth_outside_original_group() {
    let mut anchor = Command::new("/usr/bin/true")
        .process_group(0)
        .spawn()
        .unwrap();
    // Obtain a real, departed group identity without inventing a PID that could
    // belong to an unrelated process on the host.
    let guard = crate::execution::process::model::Native {
        pid: anchor.id(),
        birth_seconds: 0,
        birth_micros: 0,
    };
    anchor.wait().unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let application = native::identity(child.id()).unwrap().unwrap();
    let mut report = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "worker".into(),
        guard: guard.clone(),
        phase: "running".into(),
        application: Some(application),
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: None,
    };
    let mut observation = Observation {
        phase: "running".into(),
        guard: Some(guard),
        report: None,
    };
    let mut errors = Vec::new();
    let diagnostics = recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, ["process_cleanup_pending"]);
    assert_eq!(diagnostics[0]["identity"], json!(report.application));
    assert_eq!(diagnostics[0]["status"], "termination_requested");
    assert!(
        diagnostics[0]["next_action"]
            .as_str()
            .unwrap()
            .contains("Hub retries")
    );
    assert!(!report.cleaned);
    child.wait().unwrap();
    errors.clear();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, [] as [String; 0]);
    assert!(report.cleaned);
    assert_eq!(observation.phase, "stopped");
    assert_eq!(report.exit_code, None);
    observation.report = Some(Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        issues: vec!["process_escaped".into()],
        ..report.clone()
    });
    report.cleaned = false;
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, ["process_escape_unresolved"]);
    assert!(!report.cleaned);
    assert_eq!(report.issues, ["process_escaped"]);
}

/// A dead-guard report whose application is `pid`, as recovery reads it.
fn orphaned(pid: u32) -> (Observation, Report) {
    let mut anchor = Command::new("/usr/bin/true")
        .process_group(0)
        .spawn()
        .unwrap();
    let guard = crate::execution::process::model::Native {
        pid: anchor.id(),
        birth_seconds: 0,
        birth_micros: 0,
    };
    anchor.wait().unwrap();
    let report = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "shell".into(),
        guard: guard.clone(),
        phase: "running".into(),
        application: native::identity(pid).unwrap(),
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: Vec::new(),
        escaped: None,
        escaped_members: Vec::new(),
        sandbox: None,
    };
    let observation = Observation {
        phase: "running".into(),
        guard: Some(guard),
        report: None,
    };
    (observation, report)
}

/// Starts `program` and returns it with the PID from its first `ready <pid>`
/// line, printed once its traps are set.
fn ready(program: &[&str]) -> (std::process::Child, u32) {
    use std::io::BufRead;
    let mut child = Command::new(program[0])
        .args(&program[1..])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = std::io::BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("ready ") {
        line.clear();
        assert_ne!(reader.read_line(&mut line).unwrap(), 0, "no ready line");
    }
    let pid = line[line.find("ready ").unwrap() + 6..]
        .trim()
        .parse()
        .unwrap();
    // Keep the pipe drained so the program never blocks writing to it.
    std::thread::spawn(move || std::io::copy(&mut reader, &mut std::io::sink()));
    (child, pid)
}

fn gone_within(pid: u32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if native::identity(pid).unwrap().is_none() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

fn exited_within(
    child: &mut std::process::Child,
    limit: Duration,
) -> Option<std::process::ExitStatus> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[test]
fn recovery_forces_a_process_that_ignored_its_termination_request() {
    use std::os::unix::process::ExitStatusExt;
    let (mut child, pid) = ready(&[
        "/bin/sh",
        "-c",
        "trap '' TERM; echo ready $$; exec sleep 30",
    ]);
    let (mut observation, mut report) = orphaned(pid);
    let mut errors = Vec::new();
    let first = recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, ["process_cleanup_pending"]);
    assert_eq!(first[0]["status"], "termination_requested");
    // The diagnostic names the process as `ps` shows it, captured before the signal.
    assert_eq!(first[0]["process"]["pid"], pid);
    assert!(
        ["sh", "bash", "sleep"].contains(&first[0]["process"]["command"].as_str().unwrap()),
        "{first:?}"
    );
    assert!(exited_within(&mut child, Duration::from_millis(300)).is_none());
    // The saved report carries the request into the next explicit recovery.
    observation.report = Some(report.clone());
    errors.clear();
    let second = recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(second[0]["status"], "termination_forced");
    let status = exited_within(&mut child, Duration::from_secs(5)).expect("forced exit");
    assert_eq!(status.signal(), Some(9));
    errors.clear();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, [] as [String; 0]);
    assert!(report.cleaned);
}

#[test]
fn recovery_hangs_up_a_terminal_shell_that_ignores_termination() {
    // `script` starts the shell as a session leader on its own PTY, as Hub's
    // terminal helper does. Like an interactive shell, it ignores SIGTERM and
    // ends on a hangup.
    let (mut script, shell) = ready(&[
        "/usr/bin/script",
        "-q",
        "/dev/null",
        "/bin/sh",
        "-c",
        "trap '' TERM; trap 'exit 0' HUP; echo ready $$; while :; do sleep 1; done",
    ]);
    let (mut observation, mut report) = orphaned(shell);
    assert!(native::leads_terminal_session(report.application.as_ref().unwrap()).unwrap());
    let mut errors = Vec::new();
    let first = recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    // The hangup may end the shell before its saved birth is rechecked.
    assert!(
        first.iter().all(|d| d["status"] == "termination_requested"),
        "{first:?}"
    );
    assert!(
        gone_within(shell, Duration::from_secs(5)),
        "the shell was not hung up"
    );
    script.wait().unwrap();
    errors.clear();
    observation.report = Some(report.clone());
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert_eq!(errors, [] as [String; 0]);
    assert!(report.cleaned);
}

#[test]
fn an_unreadable_escaped_birth_stays_unresolved_until_it_exits() {
    let mut anchor = Command::new("/usr/bin/true")
        .process_group(0)
        .spawn()
        .unwrap();
    let guard = crate::execution::process::model::Native {
        pid: anchor.id(),
        birth_seconds: 0,
        birth_micros: 0,
    };
    anchor.wait().unwrap();
    // A watched process that outlived cleanup after starting a setuid program.
    let fixture = native::fixtures::SetuidMember::start();
    let watched = fixture.identity.clone();
    let mut report = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "worker".into(),
        guard: guard.clone(),
        phase: "recovery_required".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: vec!["process_escaped".into()],
        escaped: Some(native::describe(watched.pid)),
        escaped_members: vec![watched.clone()],
        sandbox: None,
    };
    let mut observation = Observation {
        phase: "recovery_required".into(),
        guard: Some(guard),
        report: None,
    };
    let mut errors = Vec::new();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(!report.cleaned);
    assert!(
        errors
            .iter()
            .any(|error| error.contains(&format!("pid {}", watched.pid))),
        "{errors:?}"
    );
    drop(fixture);
    errors.clear();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(report.cleaned);
    assert_eq!(report.escaped_members, Vec::new());
}

#[test]
fn escaped_births_must_all_be_absent_and_reused_pids_never_authorize_signals() {
    let mut anchor = Command::new("/usr/bin/true")
        .process_group(0)
        .spawn()
        .unwrap();
    let guard = crate::execution::process::model::Native {
        pid: anchor.id(),
        birth_seconds: 0,
        birth_micros: 0,
    };
    anchor.wait().unwrap();
    let mut child = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let member = native::identity(child.id()).unwrap().unwrap();
    let mut reused = member.clone();
    reused.birth_seconds += 1;
    let mut report = Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        compose: None,
        generation_id: "fixture".into(),
        service: "worker".into(),
        guard: guard.clone(),
        phase: "recovery_required".into(),
        application: None,
        members: Vec::new(),
        exit_code: None,
        signal: None,
        healthy: None,
        cleaned: false,
        issues: vec!["process_escaped".into()],
        escaped: Some(native::describe(member.pid)),
        escaped_members: vec![reused.clone()],
        sandbox: None,
    };
    let mut observation = Observation {
        phase: "recovery_required".into(),
        guard: Some(guard),
        report: None,
    };
    let mut errors = Vec::new();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(report.cleaned);
    assert!(native::running(&member).unwrap());
    // The newer registry evidence includes another retained birth. An older
    // private file cannot discard it just because its live list is empty.
    observation.report = Some(Report {
        #[cfg(target_os = "macos")]
        transferred: Vec::new(),
        issues: vec!["process_escaped".into()],
        escaped_members: vec![reused, member.clone()],
        ..report.clone()
    });
    report.cleaned = false;
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(!report.cleaned);
    assert!(
        errors
            .iter()
            .any(|error| error.contains(&format!("pid {}", member.pid))),
        "{errors:?}"
    );
    assert!(native::running(&member).unwrap());
    child.kill().unwrap();
    child.wait().unwrap();
    errors.clear();
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(report.cleaned);
    assert!(!report.issues.contains(&"process_escaped".into()));
    assert_eq!(report.escaped_members, Vec::new());
    assert!(report.escaped.is_none());
    assert_eq!(observation.phase, "stopped");
    report.issues.push("unowned_output_holder".into());
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(!report.cleaned);
    assert_eq!(errors, ["process_escape_unresolved"]);
    // Overflow means another escaped birth was never recorded. Even after all
    // retained births disappear, that missing evidence must keep recovery open.
    errors.clear();
    report.issues = vec![
        "process_escaped".into(),
        "process_escape_capacity".into(),
        "process_escape_capacity: escaped birth receipt capacity reached".into(),
    ];
    report.escaped_members = vec![member];
    recover_guard(&mut observation, &mut report, &mut errors).unwrap();
    assert!(!report.cleaned);
    assert_eq!(errors, ["process_escape_unresolved"]);
    assert!(report.issues.contains(&"process_escape_capacity".into()));
}

#[test]
#[cfg(target_os = "macos")]
fn recovery_preserves_an_accepted_transfer_despite_an_older_owned_member_receipt() {
    let mut anchor = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let guard = native::identity(anchor.id()).unwrap().unwrap();
    anchor.kill().unwrap();
    anchor.wait().unwrap();
    let mut shared = Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let member = native::identity(shared.id()).unwrap().unwrap();
    let mut report: Report = serde_json::from_value(json!({
        "generation_id":"fixture", "service":"command", "guard":guard, "phase":"running",
        "application":null, "members":[], "exit_code":null,"signal":null,"healthy":null,"cleaned":false,"issues":[],
        "transferred":[{"process":member,"owner":"project_manager","endpoint":"/tmp/acme-owner"}]
    })).unwrap();
    let mut previous = report.clone();
    previous.transferred.clear();
    previous.members.push(member.clone());
    previous.escaped_members.push(member.clone());
    previous.issues.push("process_escaped".into());
    let mut observation = Observation {
        report: Some(previous),
        ..Observation::default()
    };
    let mut errors = Vec::new();
    let result = recover_guard(&mut observation, &mut report, &mut errors);
    let preserved = native::running(&member).unwrap();
    shared.kill().unwrap();
    shared.wait().unwrap();
    result.unwrap();
    assert!(preserved);
    assert!(errors.is_empty(), "{errors:?}");
    assert!(report.cleaned);
}

#[test]
fn recovery_preserves_completed_outcomes_and_resolves_pending_operations() {
    for phase in [Phase::Succeeded, Phase::Failed, Phase::Cancelled] {
        assert_eq!(recovered_phase(RuntimeState::Stopped, phase, false), phase);
        assert_eq!(
            recovered_phase(RuntimeState::RecoveryRequired, phase, true),
            phase
        );
    }
    assert_eq!(
        recovered_phase(RuntimeState::Stopped, Phase::RecoveryRequired, true),
        Phase::Succeeded
    );
    assert_eq!(
        recovered_phase(RuntimeState::Stopped, Phase::RecoveryRequired, false),
        Phase::Failed
    );
    assert_eq!(
        recovered_phase(RuntimeState::Stopped, Phase::Accepted, false),
        Phase::Cancelled
    );
    assert_eq!(
        recovered_phase(RuntimeState::RecoveryRequired, Phase::Accepted, false),
        Phase::RecoveryRequired
    );
}
