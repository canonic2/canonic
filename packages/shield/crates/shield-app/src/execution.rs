//! Bounded native leaf-command orchestration; unknown identity/effects never launch.
use crate::cli;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use crate::{enforcement, policy, review, runtime::Project};
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use serde_json::{Value, json};
use std::process::ExitCode;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::{path::Path, time::Instant};

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use shield_native::{Binding, EffectiveLaunch, Error, Outcome, OwnedChild, Signals};

mod approval;
#[cfg(all(test, any(target_os = "macos", target_os = "linux", windows)))]
pub(crate) use approval::capture as approval_fixture;
pub(crate) use approval::{
    evaluate_approval, valid_approval_binding, valid_evaluated_approval_binding,
    verify_approval_binding,
};
#[cfg(not(windows))]
pub(crate) use shield_native::{GIT_EXECUTABLE, GIT_SETTINGS};

pub(crate) fn run(input: &cli::Run) -> ExitCode {
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    {
        match execute(input) {
            Ok(code) => ExitCode::from(code),
            Err(error) => {
                eprintln!("Shield refused execution: {error}");
                let code = match error.downcast_ref::<enforcement::Error>() {
                    Some(enforcement::Error::ApprovalRequired) => 3,
                    Some(enforcement::Error::Denied) => 4,
                    _ => match error.downcast_ref::<Error>() {
                        Some(Error::Interrupted(code)) => *code,
                        _ => 2,
                    },
                };
                ExitCode::from(code)
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = input;
        eprintln!("Shield refused execution: no verified native binding for this platform");
        ExitCode::from(2)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn execute(input: &cli::Run) -> Result<u8, Box<dyn std::error::Error>> {
    let started = Instant::now();
    let signals = Signals::new()?;
    let PreparedRun {
        context,
        request,
        operation,
        evidence,
        binding,
        launch,
        resource,
    } = prepare(input)?;
    let mut details = json!({"operation":operation,"request":request,"evaluation":evidence.evaluation(),"identity":evidence.identity(),"binding":binding.metadata(),"timeout_ms":input.timeout_ms,"execution":"unobserved"});
    let mut child = None;
    let mut prelaunch_error = None;
    let handoff = review::run_approval::gate(
        &context,
        &evidence,
        &resource,
        input.approval_request.as_deref(),
        || {
            if signals.interrupted()
                || started.elapsed().as_millis() >= u128::from(input.timeout_ms)
            {
                prelaunch_error = Some(Error::Interrupted(signals.exit_code().unwrap_or(124)));
                return false;
            }
            match binding.verify() {
                Ok(()) => true,
                Err(error) => {
                    prelaunch_error = Some(error);
                    false
                }
            }
        },
        |decision| {
            details["approval"] = decision["approval"].clone();
            details["code"] = decision["code"].clone();
            if signals.interrupted()
                || started.elapsed().as_millis() >= u128::from(input.timeout_ms)
            {
                return Err(Error::Interrupted(signals.exit_code().unwrap_or(124)));
            }
            binding.verify()?;
            child = Some(OwnedChild::spawn(&launch)?);
            Ok(())
        },
    );
    // A release failure may follow successful spawn. Keep child ownership outside
    // the callback so every error path still terminates/reaps it.
    let disposition = if child.is_some() { "allow" } else { "deny" };
    details["execution"] = json!(if child.is_some() {
        "spawned"
    } else {
        "not-launched"
    });
    details["child_pid"] = json!(child.as_ref().map(OwnedChild::id));
    if let Ok((decision, _)) = &handoff {
        details["approval"] = decision["approval"].clone();
        details["code"] = decision["code"].clone();
    }
    // Stop a child spawned before a failed handoff before recording, which can
    // wait for the history lock.
    let aborted = match &handoff {
        Err(_) => child.take().map(|mut child| child.abort()),
        Ok(_) => None,
    };
    match handoff {
        Ok((decision, result)) => {
            if let Some(Err(error)) = result {
                observe(&context, details, disposition);
                return Err(error.into());
            }
            if decision["allowed"] != true {
                observe(&context, details, disposition);
                return Err(refusal(&context, &decision));
            }
        }
        Err(error) => {
            let receipt = observe(&context, details, disposition);
            match aborted {
                Some(Ok(outcome)) => record_completion(&context, &receipt, &operation, &outcome),
                Some(Err(cleanup)) => eprintln!("Shield cleanup after handoff failure: {cleanup}"),
                None => {}
            }
            return Err(prelaunch_error.map_or_else(|| error.into(), Into::into));
        }
    }
    let Some(child) = child else {
        observe(&context, details, disposition);
        return Err(Error::Changed.into());
    };
    supervise(
        &context,
        child,
        &signals,
        started,
        input.timeout_ms,
        details,
        &operation,
    )
}

/// Supervises a spawned child while recording its settled decision concurrently
/// so bounded history-lock waits never delay interrupts, timeouts or cleanup,
/// while guaranteeing the decision is published before completion.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn supervise(
    context: &review::Context,
    child: OwnedChild,
    signals: &Signals,
    started: Instant,
    timeout_ms: u64,
    details: Value,
    operation: &Value,
) -> Result<u8, Box<dyn std::error::Error>> {
    let trace = crate::diagnostics::trace::current();
    let (waited, receipt) = std::thread::scope(|scope| {
        let recorded = std::thread::Builder::new().spawn_scoped(scope, move || {
            let _trace = trace
                .as_ref()
                .map(crate::diagnostics::trace::Request::enter);
            observe(context, details, "allow")
        });
        let mut child = child;
        let waited = match child.wait(signals, started, timeout_ms) {
            Ok(outcome) => Ok(outcome),
            Err(error) => Err((error, child.abort())),
        };
        // Drop the child before joining observation so any fallback cleanup in
        // OwnedChild::drop never waits behind the history lock.
        drop(child);
        let receipt = if let Ok(handle) = recorded {
            handle
                .join()
                .unwrap_or_else(|_| json!({"status":"failed","request_id":null,"event_id":null}))
        } else {
            eprintln!("Shield history unavailable; execution disposition is unchanged.");
            json!({"status":"failed","request_id":null,"event_id":null})
        };
        (waited, receipt)
    });
    match waited {
        Ok(outcome) => {
            record_completion(context, &receipt, operation, &outcome);
            Ok(outcome.code)
        }
        Err((error, aborted)) => {
            match aborted {
                Ok(outcome) => record_completion(context, &receipt, operation, &outcome),
                Err(cleanup) => eprintln!("Shield cleanup after wait failure: {cleanup}"),
            }
            Err(error.into())
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn launch_resource(
    launch: &EffectiveLaunch,
    submitted: &policy::Request,
) -> review::runtime::consumer::ResourceRequest {
    review::runtime::consumer::ResourceRequest {
        mcp: None,
        input: policy::resolution::normalized::Input::Argv {
            executable: launch.request().executable.clone(),
            arguments: launch.request().arguments.clone(),
            original_input: json!(submitted),
        },
        context: policy::resolution::normalized::Context {
            cwd: launch.request().cwd.clone(),
            environment: Some(launch.environment().clone()),
            working_files: None,
        },
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
struct PreparedRun {
    context: review::Context,
    request: policy::Request,
    operation: Value,
    evidence: crate::runtime::EvaluatedRequest,
    binding: Binding,
    launch: EffectiveLaunch,
    resource: Value,
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn refusal(context: &review::Context, decision: &Value) -> Box<dyn std::error::Error> {
    let in_session = context.agent.is_some();
    if let Some(id) = decision["approval"]["request_id"].as_str() {
        eprintln!("{}", request_line(id, decision, in_session));
        if decision["code"] == "approval-required" {
            if in_session {
                eprintln!(
                    "Call request_approve with {{\"request_id\":\"{id}\"}} for human confirmation, then retry with --approval-request {id} and the same attribution."
                );
            } else {
                eprintln!(
                    "Approve with shield request approve {id} and retry with --approval-request {id}."
                );
            }
        } else {
            eprintln!(
                "This grant cannot launch; a fresh request and operator review are required."
            );
        }
    }
    if decision["code"] == "policy-deny" {
        enforcement::Error::Denied
    } else {
        enforcement::Error::ApprovalRequired
    }
    .into()
}

/// The refused native request's identity, decision code and inspection route.
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn request_line(id: &str, decision: &serde_json::Value, in_session: bool) -> String {
    format!(
        "Shield native request {id}: {}. Inspect with {}.",
        decision["code"].as_str().unwrap_or("unknown"),
        if in_session {
            format!("request_show using request_id {id}")
        } else {
            format!("shield request show {id}")
        }
    )
}

/// A runtime failure, naming the registered project in the cache repair route.
#[cfg(any(target_os = "macos", target_os = "linux", windows, test))]
fn runtime_failure(error: crate::runtime::Error, project_root: &str) -> Box<dyn std::error::Error> {
    if matches!(error, crate::runtime::Error::CacheUnavailable) {
        let route = crate::agent_message::cache_repair(project_root)
            .unwrap_or_else(|| "shield doctor".into());
        format!("compiled policy folder unusable; run {route} to find the cause").into()
    } else {
        error.into()
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn prepare(input: &cli::Run) -> Result<PreparedRun, Box<dyn std::error::Error>> {
    let mut context = review::cli_context(&input.context)?;
    context.surface = "run".into();
    let cwd = input
        .cwd
        .as_deref()
        .unwrap_or(Path::new(&context.project_root))
        .canonicalize()?;
    if !cwd.is_dir()
        || !cwd.starts_with(&context.project_root)
        || protected_cwd(&cwd, Path::new(&context.project_root))
    {
        return Err(Error::Unsupported.into());
    }
    context.cwd = Some(cwd.to_str().ok_or(Error::Unsupported)?.into());
    let request = policy::Request {
        executable: input.argv[0].clone(),
        arguments: input.argv[1..].to_vec(),
        cwd: context.cwd.clone().ok_or(Error::Unsupported)?,
        project: context.project_root.clone(),
    };
    request.validate()?;
    let submitted = request;
    let launch = EffectiveLaunch::prepare(&submitted)?;
    let request = launch.request().clone();
    let operation = json!({"kind":"native-effective-launch","request":request,"environment":launch.environment(),"original_input":submitted});
    let evidence = Project::open(Path::new(&context.project_root))
        .and_then(|project| project.snapshot())
        .and_then(|snapshot| {
            snapshot.evaluate_resource(request.clone(), launch_resource(&launch, &submitted))
        })
        .map_err(|error| runtime_failure(error, &context.project_root))?;
    let binding = match Binding::open(&submitted) {
        Ok(binding) => binding,
        Err(error) => {
            observe(
                &context,
                json!({"operation":operation,"request":request,"evaluation":evidence.evaluation(),"identity":evidence.identity(),"code":"unverified-operation","execution":"not-launched"}),
                "deny",
            );
            return Err(error.into());
        }
    };
    let resource = approval::resource(&submitted, &launch, input.timeout_ms, &binding.metadata());
    Ok(PreparedRun {
        context,
        request,
        operation,
        evidence,
        binding,
        launch,
        resource,
    })
}

fn protected_cwd(cwd: &std::path::Path, project: &std::path::Path) -> bool {
    crate::layout::in_shield_files(project, cwd)
}

/// Records a settled checked-run decision while holding no authority.
/// Waiting boundedly for the history lock keeps the record when another process
/// reads history without affecting whether the command runs or its exit status.
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn observe(context: &review::Context, mut details: Value, disposition: &str) -> Value {
    details["host_decision"] = json!(disposition);
    details["decision"] = details["evaluation"]["decision"].clone();
    let receipt = review::observations::settled_decision(context, details)
        .unwrap_or_else(|_| json!({"status":"failed","request_id":null,"event_id":null}));
    if receipt["status"] == "failed" {
        eprintln!("Shield history unavailable; execution disposition is unchanged.");
    }
    receipt
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
fn record_completion(
    context: &review::Context,
    receipt: &Value,
    operation: &Value,
    outcome: &Outcome,
) {
    if let Err(error) = review::observations::execution_completion(
        context,
        receipt["request_id"].as_str(),
        operation,
        outcome.status,
        outcome.exit_code,
        outcome.signal,
    ) {
        eprintln!("Shield completion history unavailable: {error}");
    }
}

#[cfg(test)]
mod tests {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    use super::{EffectiveLaunch, GIT_EXECUTABLE, execute, launch_resource, policy};
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    use super::{observe, review};
    use super::{request_line, runtime_failure};
    use crate::runtime::Error;

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn history_log(directory: &std::path::Path) -> std::sync::Arc<crate::diagnostics::Log> {
        use clap::Parser as _;
        let cli = crate::cli::Cli::parse_from([
            "shield",
            "--debug-log-dir",
            directory.to_str().unwrap(),
            "status",
        ]);
        std::sync::Arc::new(crate::diagnostics::Log::open(&cli))
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn while_history_locked<T: Send>(
        root: &std::path::Path,
        action: impl FnOnce() -> T + Send,
    ) -> T {
        let logs = assert_fs::TempDir::new().unwrap();
        let log = history_log(logs.path());
        let guard = review::observations::lock_history(root);
        let request = log.request("run", "decision", None, None).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _scope = request.enter();
                action()
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while request.recorded_count("history.lock_waits") == 0 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "checked run never waited on the history lock"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            drop(guard);
            worker.join().unwrap()
        })
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn observe_waits_for_a_short_history_read_and_keeps_the_record() {
        let root = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        let mut context = review::mcp::initialize_fixture(root.path(), &bundle);
        context.surface = "run".into();

        let receipt = while_history_locked(root.path(), || {
            observe(
                &context,
                serde_json::json!({
                    "operation": {"kind": "native-effective-launch"},
                    "evaluation": {"decision": "allow"},
                    "execution": "spawned"
                }),
                "allow",
            )
        });

        assert_eq!(receipt["status"], "recorded", "{receipt}");
        let history = review::history_events(root.path()).unwrap();
        assert_eq!(history["available"], true, "{history}");
        assert!(
            history["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["event_id"] == receipt["event_id"]),
            "{history}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn checked_run_waits_for_short_history_read_and_bounds_an_unreleased_lock() {
        let root = assert_fs::TempDir::new().unwrap();
        let rules = policy::rules::document(
            &[
                ("allow-true", "/usr/bin/true"),
                ("allow-false", "/usr/bin/false"),
            ]
            .map(|(id, executable)| {
                serde_json::json!({
                    "id": id,
                    "decision": "allow",
                    "conditions": {
                        "domain": "argv",
                        "executable": executable,
                        "arguments": {"kind": "any"}
                    }
                })
            }),
        )
        .unwrap()
        .to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        review::mcp::initialize_fixture(root.path(), &bundle);

        let run_input = |argv: &[&str], timeout_ms: u64| crate::cli::Run {
            context: crate::cli::ReviewContext {
                project: root.path().to_path_buf(),
                agent: None,
                session_id: None,
                tool_use_id: None,
            },
            cwd: None,
            timeout_ms,
            approval_request: None,
            argv: argv.iter().map(|arg| (*arg).into()).collect(),
        };

        // Short history-lock contention: checked run waits, keeps its decision
        // and completion records, and leaves history available.
        let true_input = run_input(&["/usr/bin/true"], 5000);
        let code = while_history_locked(root.path(), || execute(&true_input).unwrap());
        assert_eq!(code, 0);
        let history = review::history_events(root.path()).unwrap();
        assert_eq!(history["available"], true, "{history}");
        let events = history["events"].as_array().unwrap();
        assert!(
            events.iter().any(|event| {
                event["kind"] == "decision"
                    && event["details"]["request"]["executable"] == "/usr/bin/true"
            }),
            "{history}"
        );
        assert!(
            events.iter().any(|event| event["kind"] == "completion"),
            "{history}"
        );

        // Unreleased history lock: the wait stays bounded and never changes
        // whether the program runs or its exit status.
        let _unreleased = review::observations::lock_history(root.path());
        assert_eq!(execute(&run_input(&["/usr/bin/false"], 5000)).unwrap(), 1);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn checked_run_supervises_child_while_history_lock_is_held() {
        let root = assert_fs::TempDir::new().unwrap();
        let rules = policy::rules::document(&[serde_json::json!({
            "id": "allow-true",
            "decision": "allow",
            "conditions": {
                "domain": "argv",
                "executable": "/usr/bin/true",
                "arguments": {"kind": "any"}
            }
        })])
        .unwrap()
        .to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        review::mcp::initialize_fixture(root.path(), &bundle);

        let logs = assert_fs::TempDir::new().unwrap();
        let log = history_log(logs.path());
        let guard = review::observations::lock_history(root.path());
        let request = log.request("run", "supervise", None, None).unwrap();
        let input = crate::cli::Run {
            context: crate::cli::ReviewContext {
                project: root.path().to_path_buf(),
                agent: None,
                session_id: None,
                tool_use_id: None,
            },
            cwd: None,
            timeout_ms: 5000,
            approval_request: None,
            argv: vec!["/usr/bin/true".into()],
        };

        let code = std::thread::scope(|scope| {
            let worker = scope.spawn(|| {
                let _scope = request.enter();
                execute(&input).unwrap()
            });
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !log.records().iter().any(|record| {
                record["event"] == "request_span" && record["fields"]["stage"] == "child.wait"
            }) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "child supervision did not run while history lock was held"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            assert!(
                request.recorded_count("history.lock_waits") < 500,
                "child supervision waited for history lock retries to exhaust"
            );
            drop(guard);
            worker.join().unwrap()
        });
        assert_eq!(code, 0);
        let history = review::history_events(root.path()).unwrap();
        assert_eq!(history["available"], true, "{history}");
        let events = history["events"].as_array().unwrap();
        assert!(
            events.iter().any(|event| event["kind"] == "decision"),
            "{history}"
        );
        assert!(
            events.iter().any(|event| event["kind"] == "completion"),
            "{history}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn checked_run_records_decision_while_child_is_running() {
        use nix::sys::signal::{Signal, kill};
        use nix::unistd::Pid;

        let root = assert_fs::TempDir::new().unwrap();
        let rules = policy::rules::document(&[serde_json::json!({
            "id": "allow-sleep",
            "decision": "allow",
            "conditions": {
                "domain": "argv",
                "executable": "/bin/sleep",
                "arguments": {"kind": "any"}
            }
        })])
        .unwrap()
        .to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        review::mcp::initialize_fixture(root.path(), &bundle);

        let input = crate::cli::Run {
            context: crate::cli::ReviewContext {
                project: root.path().to_path_buf(),
                agent: None,
                session_id: None,
                tool_use_id: None,
            },
            cwd: None,
            timeout_ms: 5000,
            approval_request: None,
            argv: vec!["/bin/sleep".into(), "60".into()],
        };
        let exit = std::thread::scope(|scope| {
            let worker = scope.spawn(|| execute(&input).unwrap());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
            let pid = loop {
                if let Ok(history) = review::history_events(root.path())
                    && let Some(events) = history["events"].as_array()
                    && let Some(pid) = events.iter().find_map(|event| {
                        (event["kind"] == "decision")
                            .then(|| event["details"]["child_pid"].as_i64())
                            .flatten()
                    })
                {
                    assert!(
                        !events.iter().any(|event| event["kind"] == "completion"),
                        "completion recorded before child exited: {history}"
                    );
                    break i32::try_from(pid).expect("child PID");
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "decision was not recorded while child was running"
                );
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            kill(Pid::from_raw(pid), Signal::SIGTERM).unwrap();
            worker.join().unwrap()
        });
        assert_eq!(exit, 143);
        let history = review::history_events(root.path()).unwrap();
        assert_eq!(history["available"], true, "{history}");
        assert!(
            history["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == "completion" && event["details"]["signal"] == 15),
            "{history}"
        );
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn git_policy_sees_exact_effective_arguments_and_cleared_environment() {
        let root = assert_fs::TempDir::new().unwrap();
        let project = root
            .path()
            .canonicalize()
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let submitted = policy::Request {
            executable: GIT_EXECUTABLE.into(),
            arguments: vec!["status".into()],
            cwd: project.clone(),
            project,
        };
        let launch = EffectiveLaunch::prepare(&submitted).unwrap();
        assert_eq!(launch.request().arguments[0], "--no-pager");
        assert_eq!(
            launch.request().arguments.last().unwrap(),
            "--ignore-submodules=all"
        );
        assert!(!launch.environment().contains_key("PATH"));
        let rules=serde_json::json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"effective","decision":"allow","conditions":{"domain":"argv","executable":submitted.executable,"arguments":{"kind":"exact","values":launch.request().arguments},"environment":{"exact":launch.environment()}}}]}).to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        crate::review::mcp::initialize_fixture(root.path(), &bundle);
        let snapshot = crate::runtime::Project::open(root.path())
            .unwrap()
            .snapshot()
            .unwrap();
        let evidence = snapshot
            .evaluate_resource(
                launch.request().clone(),
                launch_resource(&launch, &submitted),
            )
            .unwrap();
        assert_eq!(evidence.evaluation().decision, policy::Decision::Allow);
        assert_eq!(
            snapshot
                .evaluate(submitted.clone())
                .unwrap()
                .evaluation()
                .decision,
            policy::Decision::Ask
        );
        let resource = evidence.resource().unwrap();
        assert_eq!(
            serde_json::json!(resource.input)["original_input"],
            serde_json::json!(submitted)
        );
        assert_eq!(
            resource.context.environment.as_ref().unwrap(),
            launch.environment()
        );
    }

    #[test]
    fn refused_request_lines_print_the_bare_decision_code() {
        let decision = serde_json::json!({"code":"approval-required"});
        assert_eq!(
            request_line("run-acme", &decision, false),
            "Shield native request run-acme: approval-required. Inspect with shield request show run-acme."
        );
        assert!(request_line("run-acme", &serde_json::json!({}), false).contains(": unknown."));
        assert_eq!(
            request_line("run-acme", &decision, true),
            "Shield native request run-acme: approval-required. Inspect with request_show using request_id run-acme."
        );
    }

    #[test]
    fn cache_repair_names_the_registered_project() {
        let project = crate::test_support::absolute("/workspace/acme");
        let message = runtime_failure(Error::CacheUnavailable, &project).to_string();
        assert!(
            message.contains(&format!("shield doctor --project '{project}'")),
            "{message}"
        );
        assert_eq!(
            runtime_failure(Error::Locked, "/workspace/acme").to_string(),
            Error::Locked.to_string()
        );
    }
}
