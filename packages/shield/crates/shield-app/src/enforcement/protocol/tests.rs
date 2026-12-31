//! Real file bindings reject replacement and malformed normalized authority claims.
use super::*;
mod bootstrap;
mod deferred;
#[cfg(unix)]
use assert_fs::prelude::*;

#[test]
fn unavailable_copy_evidence_keeps_predicate_without_folder_advice() {
    let input: Input = serde_json::from_value(json!({
        "protocol_version":1,"request_id":"acme","cwd":"/acme",
        "operation":{"kind":"shell","dialect":"bash","source":"cp -R ios /tmp/run/ios"}
    }))
    .unwrap();
    let diagnostics = json!({
        "requirement_checks":[{"code":"evidence_unavailable","predicate_path":"requirements.files",
            "operation_ref":"shell:0","rule_ref":{"rule_id":"copy-cp"}}],
        "guidance":[{"alternatives":["access_path_add"]}]
    });
    let value = json!({"code":"policy-deny","disposition":"blocked","diagnostics":diagnostics});
    let observed = json!({"evaluation":{"decision":"deny","explanation":diagnostics}});
    let details = decision_details(&input, &value, &observed, None, false);
    assert_eq!(
        details["verification"]["predicate_path"],
        "requirements.files"
    );
    assert_eq!(details["host_decision"], "deny");
    assert!(!details.to_string().contains("access_path_add"));
}

#[test]
fn legacy_receipt_requires_retained_interceptor_evidence_not_a_caller_label() {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
    let path = root.path().join("acme.txt");
    fs::write(&path, "Acme text").unwrap();
    for (id, host, operation) in [
        ("register-1", Value::Null, json!({"kind":"register"})),
        (
            "read-1",
            json!({"agent":"claude-mod","session_id":"acme-session",
            "tool_use_id":"read-1","consumer_id":"acme-session","event":"PreToolUse"}),
            json!({"kind":"read-text","path":path,"offset":null,"limit":null}),
        ),
    ] {
        let (receipt, code) = evaluate(
            root.path(),
            &serde_json::to_vec(&json!({
                "protocol_version":1,"request_id":id,"expected_project_id":context.project_id,
                "cwd":root.path(),"operation":operation,"host":host,"approval_request_id":null,
            }))
            .unwrap(),
        );
        assert_eq!(code, 0, "{receipt}");
        assert_eq!(receipt.as_object().unwrap().len(), 9, "{receipt}");
        assert!(receipt.get("diagnostics").is_some());
    }
}

#[test]
#[cfg(unix)]
fn external_text_reads_and_approval_checks_bind_the_confirmed_root_identity() {
    let dir = assert_fs::TempDir::new().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let project = parent.join("project");
    let read = parent.join("read");
    let outside = parent.join("outside");
    for root in [&project, &read, &outside] {
        fs::create_dir(root).unwrap();
        fs::write(root.join("notes.txt"), "Acme").unwrap();
    }
    let alias = parent.join("alias");
    std::os::unix::fs::symlink(&read, &alias).unwrap();
    let paths = serde_json::from_value(serde_json::json!({"read": [alias]})).unwrap();
    let path = read.join("notes.txt");
    assert!(Binding::open(&project, &project, path.to_str().unwrap()).is_err());
    let binding = Binding::open_scoped(&project, &project, path.to_str().unwrap(), &paths).unwrap();
    binding.verify().unwrap();
    let request = policy::Request {
        executable: "shield:read-text".into(),
        arguments: vec![path.to_str().unwrap().into()],
        cwd: project.to_str().unwrap().into(),
        project: project.to_str().unwrap().into(),
    };
    crate::enforcement::read_text::verify_approval_read(&request, &binding.digest, &paths, false)
        .unwrap();
    assert!(
        Binding::open_scoped(
            &project,
            &project,
            outside.join("notes.txt").to_str().unwrap(),
            &paths
        )
        .is_err()
    );
    // Another checkout's Shield files in an approved read folder read like
    // any other file there; only deny_read closes them.
    fs::create_dir(read.join(".shield")).unwrap();
    fs::write(read.join(".shield/state.txt"), "Acme private state").unwrap();
    assert!(
        Binding::open_scoped(
            &project,
            &project,
            read.join(".shield/state.txt").to_str().unwrap(),
            &paths
        )
        .is_ok()
    );
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&outside, &alias).unwrap();
    assert!(binding.verify().is_err());
    assert!(
        crate::enforcement::read_text::verify_approval_read(
            &request,
            &binding.digest,
            &paths,
            false
        )
        .is_err()
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "Acme");
}

#[test]
#[cfg(any(unix, windows))]
fn text_binding_allows_a_missing_read_root_but_refuses_its_appearance() {
    let dir = assert_fs::TempDir::new().unwrap();
    let parent = dir.path().canonicalize().unwrap();
    let project = parent.join("project");
    fs::create_dir(&project).unwrap();
    let path = project.join("notes.txt");
    fs::write(&path, "Acme text").unwrap();
    let read = parent.join("reference");
    let paths = serde_json::from_value(serde_json::json!({"read": [read]})).unwrap();
    let binding = Binding::open_scoped(&project, &project, path.to_str().unwrap(), &paths).unwrap();
    binding.verify().unwrap();
    fs::create_dir(&read).unwrap();
    assert!(binding.verify().is_err());
    let refreshed =
        Binding::open_scoped(&project, &project, path.to_str().unwrap(), &paths).unwrap();
    refreshed.verify().unwrap();
}

#[test]
#[cfg(unix)]
fn binding_refuses_inode_replacement_changes_and_parent_symlinks() {
    let root = assert_fs::TempDir::new().unwrap();
    root.child("acme.txt").write_str("Acme text").unwrap();
    let canonical = root.path().canonicalize().unwrap();
    let path = canonical.join("acme.txt");
    let binding = Binding::open(&canonical, &canonical, path.to_str().unwrap()).unwrap();
    binding.verify().unwrap();
    let modified = fs::metadata(&path).unwrap().modified().unwrap();
    fs::write(&path, "Other txt").unwrap();
    fs::File::open(&path)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(modified))
        .unwrap();
    assert!(
        binding.verify().is_err(),
        "content changes with restored mtime must fail"
    );
    fs::rename(&path, canonical.join("old.txt")).unwrap();
    fs::write(&path, "Acme replacement").unwrap();
    assert!(binding.verify().is_err());
    let binding = Binding::open(&canonical, &canonical, path.to_str().unwrap()).unwrap();
    fs::write(&path, "Changed text").unwrap();
    assert!(binding.verify().is_err());
    #[cfg(unix)]
    {
        let directory = canonical.join("nested");
        fs::create_dir(&directory).unwrap();
        fs::write(directory.join("read.txt"), "Acme text").unwrap();
        let nested = directory.join("read.txt");
        let binding = Binding::open(&canonical, &directory, nested.to_str().unwrap()).unwrap();
        fs::rename(&directory, canonical.join("replacement")).unwrap();
        std::os::unix::fs::symlink(canonical.join("replacement"), &directory).unwrap();
        assert!(binding.verify().is_err());
        assert!(Binding::open(&canonical, &directory, nested.to_str().unwrap()).is_err());
    }
}

#[test]
fn approval_read_arguments_admit_only_canonical_windows() {
    let root = assert_fs::TempDir::new().unwrap();
    let project = root
        .path()
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let path = Path::new(&project)
        .join("a.txt")
        .to_str()
        .unwrap()
        .to_owned();
    let mut request = policy::Request {
        executable: "shield:read-text".into(),
        arguments: vec![path.clone()],
        cwd: project.clone(),
        project,
    };
    assert!(crate::enforcement::read_text::valid_request(&request));
    for tail in [vec!["--limit", "1"], vec!["--offset", "2", "--limit", "3"]] {
        request.arguments = std::iter::once(path.as_str())
            .chain(tail)
            .map(str::to_owned)
            .collect();
        assert!(crate::enforcement::read_text::valid_request(&request));
    }
    for tail in [
        vec!["--approved", "true"],
        vec!["--limit", "0"],
        vec!["--offset", "01"],
        vec!["--offset"],
        vec!["--limit", "1", "--offset", "2"],
    ] {
        request.arguments = std::iter::once(path.as_str())
            .chain(tail)
            .map(str::to_owned)
            .collect();
        assert!(!crate::enforcement::read_text::valid_request(&request));
    }
}

#[test]
fn shell_file_and_web_requests_without_native_context_fail_closed() {
    let root = assert_fs::TempDir::new().unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
        "rules":[{"id":"cat","decision":"allow","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}}}]})
    .to_string();
    let bundle = crate::configuration::Bundle::capture(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
        &[],
        Some(&rules),
    )
    .unwrap();
    let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
    let project = Path::new(&context.project_root);
    for operation in [
        json!({"kind":"shell","source":"cat .shield/state/state.json","dialect":"bash"}),
        json!({"kind":"file","action":"read","path":project.join(".shield/state/state.json"),"recursive":false}),
        json!({"kind":"web","action":"fetch","url":"https://example.com/","query":null}),
    ] {
        let input = json!({"protocol_version":1,"request_id":"acme","expected_project_id":context.project_id,
            "cwd":project,"operation":operation});
        let (value, code) = evaluate(project, &serde_json::to_vec(&input).unwrap());
        assert_eq!(code, 0, "{value}");
        assert_eq!(value["decision"], "deny", "{value}");
        assert_eq!(value["code"], "unsupported-operation", "{value}");
    }
}

#[test]
fn a_briefly_locked_runtime_has_its_own_retryable_code() {
    let busy = Refusal::from("runtime-busy");
    assert_eq!(
        runtime_failure(
            "runtime-unavailable",
            Stage::RuntimeLoad,
            &RuntimeError::Locked
        ),
        busy
    );
    assert_eq!(
        handoff_failure(&Error::Runtime(crate::runtime::Error::Locked)),
        busy
    );
    assert_eq!(
        review_failure(Stage::NativeSettings, &crate::review::Error::Locked),
        busy
    );
    let unavailable = runtime_failure(
        "runtime-unavailable",
        Stage::RuntimeLoad,
        &RuntimeError::Missing,
    );
    assert_eq!(unavailable.code, "runtime-unavailable");
    assert_eq!(
        unavailable.detail.as_deref(),
        Some(
            "Shield could not load its project state: project enrollment is missing. Run Shield doctor to find the cause, then retry."
        )
    );
    let failed = handoff_failure(&Error::Denied);
    assert_eq!(failed.code, "handoff-failed");
    assert!(failed.detail.unwrap().contains("hand off the request"));
}

#[test]
fn handoff_refusal_codes_keep_their_specific_recovery() {
    for (error, code, part) in [
        (
            RuntimeError::StaleSnapshot,
            "policy-changed",
            "Retry the identical request",
        ),
        (
            RuntimeError::CacheUnavailable,
            "compiled-cache-unavailable",
            "Run Shield doctor",
        ),
        (
            RuntimeError::Locked,
            "runtime-busy",
            "Retry after the writer finishes",
        ),
        (
            RuntimeError::Invalid("corrupt review state"),
            "handoff-failed",
            "corrupt review state",
        ),
        (
            RuntimeError::Policy(policy::Error::Limit),
            "handoff-failed",
            "exceeds a resource limit",
        ),
        (
            RuntimeError::PolicyFiles(".shield/rules.yml is invalid".into()),
            "policy-files-invalid",
            ".shield/rules.yml is invalid",
        ),
    ] {
        let refusal = handoff_failure(&Error::Runtime(error));
        let receipt = refusal.receipt(Some("acme"));
        assert_eq!(receipt["code"], code, "{receipt}");
        assert_eq!(receipt["decision"], "deny", "{receipt}");
        assert!(
            receipt["diagnostics"]["message"]
                .as_str()
                .unwrap()
                .contains(part),
            "{receipt}"
        );
    }
}

#[test]
fn sdk_handoff_refusal_retains_its_cause_without_writing_to_another_project() {
    let project = assert_fs::TempDir::new().unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = crate::review::mcp::initialize_fixture(project.path(), &bundle);
    for protocol_version in [1, 2] {
        for (project_id, status) in [
            (context.project_id.as_str(), "recorded"),
            ("another-project", "failed"),
        ] {
            let bytes = serde_json::to_vec(&json!({
                "protocol_version":protocol_version,"request_id":"acme","expected_project_id":project_id,
                "cwd":project.path(),"operation":{"kind":"read-text","path":"README.md","offset":null,"limit":null},
                "host":{"agent":"claude-sdk","session_id":"acme","tool_use_id":"one","event":"PreToolUse","consumer_id":null},
                "approval_request_id":null,
            })).unwrap();
            let outcome = evaluate_with_original(
                project.path(),
                &bytes,
                None,
                None,
                Some(Err(PreparationError::Refused(handoff_failure(
                    &Error::Runtime(RuntimeError::StaleSnapshot),
                )))),
                None,
                &|_| {},
            );
            let receipt = outcome.receipt;
            assert_eq!(outcome.code, 2, "{receipt}");
            assert_eq!(receipt["protocol_version"], protocol_version, "{receipt}");
            assert_eq!(receipt["decision"], "deny", "{receipt}");
            assert_eq!(receipt["code"], "handoff-failed", "{receipt}");
            assert_eq!(receipt["history"]["status"], status, "{receipt}");
            assert!(receipt["identity"].is_null(), "{receipt}");
            assert!(
                receipt["diagnostics"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("policy-changed"),
                "{receipt}"
            );
        }
    }
    let history = crate::review::history_events(project.path()).unwrap();
    let refusals: Vec<_> = history["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["kind"] == "decision")
        .collect();
    assert_eq!(refusals.len(), 2, "{history}");
    assert!(
        refusals
            .iter()
            .all(|entry| entry["details"]["code"] == "policy-changed"
                && entry["details"]["disposition"] == "blocked"
                && entry["details"]["refusal"]["message"]
                    .as_str()
                    .is_some_and(|message| message.contains("Retry the identical request"))),
        "{history}"
    );
}

#[test]
fn a_failure_after_policy_evaluation_keeps_its_cause_over_policy_guidance() {
    let root = Path::new("/srv/acme");
    let guided = |mut receipt: Value| {
        receipt["_observation"] = json!({"evaluation":{"explanation":{
            "guidance":[{"message":"Use the approved Acme folders."}]}}});
        receipt
    };
    let failed = review_failure(Stage::ReadApproval, &crate::review::Error::Io(disk_full()));
    let (finished, _) = finish_response(
        root,
        None,
        None,
        None,
        guided(failed.receipt(Some("acme"))),
        2,
        &|_| {},
    );
    let message = finished["diagnostics"]["message"].as_str().unwrap();
    assert!(
        message.contains("check the read approval: the disk is full"),
        "{message}"
    );
    // A decided request still shows the policy's own guidance.
    let decided = json!({"protocol_version":1,"request_id":"acme","decision":"deny",
        "code":"policy-deny","identity":null,"operation":null});
    let (finished, _) = finish_response(root, None, None, None, guided(decided), 0, &|_| {});
    assert!(
        finished["diagnostics"]["message"]
            .as_str()
            .is_some_and(|message| message.starts_with("Use the approved Acme folders.")),
        "{finished}"
    );
}

#[test]
fn an_invalid_policy_refusal_adds_the_cause_only_within_the_message_bound() {
    let cause = review_failure(
        Stage::NativeSettings,
        &crate::review::Error::Io(disk_full()),
    );
    let short = invalid_policy_failure(Some("acme"), "rules.yml is invalid", &cause);
    let message = short["diagnostics"]["message"].as_str().unwrap();
    assert!(
        message.starts_with("rules.yml is invalid; Shield could not"),
        "{message}"
    );
    let long = "x".repeat(crate::agent_message::MAX_MESSAGE - 20);
    let bounded = invalid_policy_failure(Some("acme"), &long, &cause);
    assert_eq!(bounded["diagnostics"]["message"], long.as_str());
}

/// ENOSPC from the OS, carrying a path in its message as real errors can.
fn disk_full() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::StorageFull,
        "/srv/acme/.shield/state/state.json: No space left on device",
    )
}

#[test]
fn a_full_disk_refusal_names_the_stage_and_the_disk_and_still_fails_closed() {
    let cases = [
        (
            runtime_failure(
                "runtime-unavailable",
                Stage::RuntimeLoad,
                &RuntimeError::Io(disk_full()),
            ),
            "runtime-unavailable",
            "load its project state",
        ),
        (
            handoff_failure(&Error::Runtime(crate::runtime::Error::Io(disk_full()))),
            "handoff-failed",
            "hand off the request",
        ),
        (
            review_failure(Stage::ReadApproval, &crate::review::Error::Io(disk_full())),
            "handoff-failed",
            "check the read approval",
        ),
        (
            review_failure(Stage::SessionGrant, &crate::review::Error::Io(disk_full())),
            "handoff-failed",
            "check this session's grants",
        ),
        (
            native_authority_failure(crate::review::Error::Io(disk_full())),
            "runtime-unavailable",
            "confirm the current policy",
        ),
    ];
    for (refusal, code, stage) in cases {
        assert_eq!(refusal.code, code);
        let receipt = refusal.receipt(Some("acme"));
        assert_eq!(receipt["decision"], "deny", "{receipt}");
        assert_eq!(receipt["code"], code, "{receipt}");
        let message = receipt["diagnostics"]["message"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(message.contains(stage), "{message}");
        assert!(message.contains("the disk is full"), "{message}");
        assert!(message.contains("Free disk space"), "{message}");
        assert!(!message.contains("/srv/acme"), "{message}");
        // The published receipt keeps the cause in its usual diagnostics shape.
        let root = Path::new("/srv/acme");
        let (finished, _) = finish_response(root, None, None, None, receipt, 2, &|_| {});
        assert_eq!(finished["diagnostics"]["message"], message, "{finished}");
        assert_eq!(
            finished["diagnostics"]
                .as_object()
                .map(serde_json::Map::len),
            Some(5),
            "{finished}"
        );
    }
}

#[test]
fn duplicate_keys_unknown_fields_and_oversized_input_fail_without_enrollment() {
    let root = assert_fs::TempDir::new().unwrap();
    for bytes in [
        br#"{"protocol_version":1,"protocol_version":1,"request_id":"acme","cwd":"/","operation":{"kind":"register"}}"#.as_slice(),
        br#"{"protocol_version":1,"request_id":"acme","cwd":"/","approved":true,"operation":{"kind":"register"}}"#,
        br#"{"protocol_version":1,"request_id":"acme","cwd":"/","operation":{"kind":"read-text","path":"/a.txt","path":"/b.txt"}}"#,
    ] {
        let (value, code) = evaluate(root.path(), bytes);
        assert_eq!(code, 2);
        assert_eq!(value["decision"], "deny");
        assert_eq!(value["code"], "invalid-input");
    }
    let (value, code) = evaluate(root.path(), &vec![b' '; MAX_INPUT + 1]);
    assert_eq!(code, 2);
    assert_eq!(value["code"], "invalid-input");
    assert!(!root.path().join(".shield").exists());
}
