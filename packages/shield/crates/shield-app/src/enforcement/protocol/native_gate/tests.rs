//! Native coverage and protected paths use the same fresh dialect analysis.
use super::*;

#[cfg(unix)]
#[test]
fn hub_allowing_presets_are_operator_routes_even_in_terminal_wrappers() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let snapshot = crate::configuration::Candidate::from_yaml("schema_version: 1\npacks: []\n")
        .unwrap()
        .capture(&[], None)
        .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    let guard = paths::Guard {
        cache: None,
        allow: path_access::PathAccess::default(),
        working_files: None,
        project_reads: None,
    };
    for (source, refused) in [
        (
            "hub --project Acme agent start claude --shield-mode allow-asks",
            true,
        ),
        ("hub agent start claude --shield-mode=allow-all", true),
        (
            "hub agent --json start claude --shield-mode allow-all",
            true,
        ),
        (
            "hub agent --project . --config=hub.yml --agent-config acme.yml start claude --shield-mode allow-all",
            true,
        ),
        (
            "hub -w acme -- hub agent start claude --shield-mode allow-all",
            true,
        ),
        (
            "hub shell -- hub agent start claude --shield-mode allow-asks",
            true,
        ),
        (
            "hub -- script -q /dev/null hub agent start claude --shield-mode allow-all",
            true,
        ),
        (
            "hub --config hub.yml --agent-config acme.yml agent start claude --shield-mode allow-all",
            true,
        ),
        ("env hub agent start claude --shield-mode allow-all", true),
        (
            "script -q /dev/null hub agent start claude --shield-mode allow-all",
            true,
        ),
        (
            "script -q -c 'hub agent start claude --shield-mode allow-asks' /dev/null",
            true,
        ),
        (
            "unbuffer hub agent start claude --shield-mode allow-all",
            true,
        ),
        ("hub agent start claude --shield-mode deny-asks", false),
        ("hub agent start claude --shield-mode default", false),
        ("hub agent list", false),
        ("echo hub agent start claude --shield-mode allow-all", false),
    ] {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(
            paths::operator_route(&analysis, &root),
            refused.then_some("hub-shield-confirmation"),
            "{source}: {analysis}"
        );
        assert_eq!(
            floor(&json!({"_shell_analysis":analysis}), &root, &root, guard),
            if refused {
                Err("hub-shield-confirmation")
            } else {
                Ok(())
            },
            "{source}"
        );
    }
}

#[test]
fn a_refusal_names_an_approved_write_root_and_whether_running_there_can_help() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let write = parent.join("acme-registry");
    let read = parent.join("reference");
    for folder in [&project, &write.join("scripts"), &read] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let paths = serde_json::from_value(json!({"read": [read], "write": [write]})).unwrap();
    let refused = |arguments: Value, cwd: &Path| {
        json!({"_observation":{"request":{"arguments":arguments}},
            "_shell_analysis":{"operations":[{"cwd":cwd,"request":{"arguments":arguments}}]}})
    };
    let named = |value: &Value, cwd: &Path| named_write_root(value, &project, cwd, None, &paths);
    let expected = Some(write.to_str().unwrap().to_owned());
    for words in [
        json!(["-C", write, "status"]),
        json!([format!("--prefix={}", write.display()), "test"]),
        json!([write.join("scripts/build.mjs")]),
    ] {
        assert_eq!(
            named(&refused(words.clone(), &project), &project),
            expected,
            "{words}"
        );
    }
    // Working there already, naming a read root or naming the project names nothing.
    assert_eq!(named(&refused(json!([write]), &write), &write), None);
    assert_eq!(named(&refused(json!([read]), &project), &project), None);
    assert_eq!(named(&refused(json!(["status"]), &project), &project), None);

    let decided =
        |matches: Value| json!({"_observation":{"evaluation":{"explanation":{"matches":matches}}}});
    assert!(fallback_only(&decided(json!([
        {"decision":"deny","applied":true,"fallback":true,"rule_id":"unclassified-argv"}
    ]))));
    assert!(!fallback_only(&decided(json!([
        {"decision":"deny","applied":true,"fallback":true},
        {"decision":"deny","applied":true,"rule_id":"deny-force-push"}
    ]))));
    assert!(!fallback_only(&decided(json!([]))));
}

#[test]
fn unavailable_path_evidence_does_not_offer_another_folder_grant() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("project");
    let outside_file = root.join("registry/schema.mjs");
    std::fs::create_dir(&project).unwrap();
    std::fs::create_dir(outside_file.parent().unwrap()).unwrap();
    std::fs::write(&outside_file, "Acme").unwrap();
    let mut value = json!({
        "_observation":{"evaluation":{"explanation":{
            "guidance":[{"operation_ref":"shell:0:0-9"}],
            "requirement_checks":[]
        }}},
        "_shell_analysis":{"operations":[{
            "source_unit":0,"span":{"start":0,"end":9},
            "request":{"executable":"cat","arguments":[outside_file]}
        }]}
    });
    // Establish that the same modeled outside read normally offers access.
    let grants = crate::configuration::AccessPaths::default();
    let proposal = |value: &Value| unapproved_outside(value, &project, &project, None, &grants);
    assert!(proposal(&value).is_some());
    value["_observation"]["evaluation"]["explanation"]["requirement_checks"] = json!([
        {"code":"evidence_unavailable","operation_ref":"shell:0:0-9","status":"unknown"},
        {"code":"location_outside","operation_ref":"shell:0:0-9","status":"failed"}
    ]);
    assert!(proposal(&value).is_none());
    value["_observation"]["evaluation"]["explanation"]["requirement_checks"] = json!([{
        "code":"location_outside","operation_ref":"shell:0:0-9","status":"failed",
        "evidence":{"location":{"path":null,"root":"project","folder_access":null}}
    }]);
    assert!(proposal(&value).is_none());
    // The display filter and rule-specific offer never remove the existing
    // boundary used to decide eligibility for a reusable session grant.
    assert_eq!(
        outside(&value, &project, &project, &|_, _| true)
            .unwrap()
            .path,
        outside_file
    );
    value["_observation"]["evaluation"]["explanation"]["requirement_checks"] = json!([{
        "code":"location_outside","operation_ref":"shell:0:0-9","status":"failed",
        "evidence":{"location":{"path":outside_file,"folder_access":"read"}}
    }]);
    assert!(proposal(&value).is_some());
    let scope = crate::location::WorkingFiles {
        protected: vec![outside_file.parent().unwrap().to_path_buf()],
        ..Default::default()
    };
    assert!(unapproved_outside(&value, &project, &project, Some(&scope), &grants).is_none());
}

#[test]
#[cfg(unix)]
fn base64_option_paths_preserve_native_protection() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join(".shield/state")).unwrap();
    std::fs::write(root.join(".shield/state/state.json"), "private").unwrap();
    let snapshot = crate::configuration::Candidate::from_yaml("schema_version: 1\npacks: []\n")
        .unwrap()
        .capture(&[], None)
        .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    for (source, blocked) in [
        ("base64 -d", false),
        ("base64 --input=ordinary --output=result", false),
        ("base64 --input=.shield/state/state.json", true),
        ("base64 -o.shield/state/state.json", true),
        ("base64 --output=.shield/state/state.json", true),
    ] {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .unwrap();
        let finding = paths::protection(
            &analysis,
            &root,
            &root,
            paths::Guard {
                cache: None,
                allow: crate::review::path_access::PathAccess::default(),
                working_files: None,
                project_reads: None,
            },
            paths::Access::Write,
        );
        assert_eq!(
            finding.0 != paths::Protection::None,
            blocked,
            "{source}: {finding:?}"
        );
    }
}

#[test]
fn grep_searches_and_auxiliary_reads_preserve_native_protection() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for directory in [".shield/state", ".shield/cache", "src"] {
        std::fs::create_dir_all(root.join(directory)).unwrap();
    }
    for file in [
        ".shield/state/state.json",
        ".shield/cache/plan",
        "src/main.rs",
        "patterns",
    ] {
        std::fs::write(root.join(file), "Acme").unwrap();
    }
    let rules = crate::policy::rules::document(&[
        json!({"id":"grep","decision":"allow","conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny"}}),
    ]).unwrap().to_string();
    let snapshot = crate::configuration::Candidate::from_yaml(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap()
    .capture(&[], Some(&rules))
    .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    for (source, blocked) in [
        ("grep --rec Acme", false),
        ("grep --recur Acme", false),
        ("grep --dir=recurse Acme", false),
        ("grep -d rec Acme", false),
        ("grep --directories=recu Acme", false),
        ("grep -d RECURSE Acme", false),
        ("grep -f.shield/state/state.json src/main.rs", true),
        ("grep -f.shield/cache/plan", true),
        (
            "grep --exclude-f=.shield/state/state.json Acme src/main.rs",
            true,
        ),
        ("grep --rec Acme src", false),
        ("grep -fpatterns src/main.rs", false),
        ("grep Acme", false),
    ] {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .unwrap();
        let finding = paths::protection(
            &analysis,
            &root,
            &root,
            paths::Guard {
                cache: None,
                allow: crate::review::path_access::PathAccess::default(),
                working_files: None,
                project_reads: None,
            },
            paths::Access::Write,
        );
        assert_eq!(
            finding.0 != paths::Protection::None,
            blocked,
            "{source}: {finding:?} {analysis}"
        );
    }
}

#[test]
fn shell_diff_checks_excluded_descendants_of_directory_operands() {
    let dir = assert_fs::TempDir::new().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for directory in ["left", "right", "clear"] {
        std::fs::create_dir(root.join(directory)).unwrap();
        std::fs::write(root.join(directory).join("note"), "Acme").unwrap();
    }
    let rules = crate::policy::rules::document(&[
        json!({"id":"diff","decision":"allow","conditions":{"domain":"argv","executable":"diff","arguments":{"kind":"any"}}}),
    ]).unwrap().to_string();
    let snapshot = crate::configuration::Candidate::from_yaml(
        "schema_version: 1\npacks: []\nrules: rules.yml\naccess_paths:\n  deny_read: [left/note]\n",
    )
    .unwrap()
    .capture(&[], Some(&rules))
    .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    let excluded = [String::from("left/note")];
    let reads = paths::ProjectReads::new(&root, &excluded);
    for (source, decision, protection) in [
        ("diff right clear", "allow", paths::Protection::None),
        (
            "diff right/note clear/note",
            "allow",
            paths::Protection::None,
        ),
        (
            "diff left/note right/note",
            "deny",
            paths::Protection::DeniedRead,
        ),
        ("diff left right", "deny", paths::Protection::DeniedRead),
    ] {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .unwrap();
        assert_eq!(analysis["decision"], decision, "{source}: {analysis}");
        if decision == "deny" {
            let evaluation = &analysis["evaluation"]["evaluation"];
            assert_eq!(evaluation["reason"], "project-read-denied", "{evaluation}");
            assert_eq!(
                evaluation["requirement_checks"][0]["evidence"]["entry"], "left/note",
                "{evaluation}"
            );
        }
        let finding = paths::protection(
            &analysis,
            &root,
            &root,
            paths::Guard {
                cache: None,
                allow: crate::review::path_access::PathAccess::default(),
                working_files: None,
                project_reads: Some(&reads),
            },
            paths::Access::Write,
        );
        assert_eq!(finding.0, protection, "{source}: {finding:?}");
    }
}

#[test]
fn project_reads_keep_the_disabled_and_source_less_native_write_floor() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = crate::review::mcp::initialize_fixture(fixture.path(), &bundle);
    let root = Path::new(&context.project_root);
    let cache = root.join(".shield/cache");
    let disabled_state = crate::review::mode::Disabled {
        root: root.to_owned(),
        cache: Some(cache),
        access: path_access::PathAccess::default(),
    };
    for (path, action, blocked) in [
        (".shield/state/example.txt", "read", false),
        (".shield/cache/example.txt", "read", false),
        (".mcp.json", "read", false),
        (".shield/state/example.txt", "write", true),
        (".shield/cache/example.txt", "remove", true),
        (".shield/config.yml", "write", true),
        (".mcp.json", "write", true),
    ] {
        let operation = json!({"kind":"file","action":action,"path":path});
        assert_eq!(
            disabled(root, &operation, &disabled_state, None).is_err(),
            blocked,
            "{operation}"
        );
        let mut value = json!({
            "identity":{"project_root":root,"project_id":context.project_id},
            "_observation":{"request":{"cwd":root}},
            "decision":"allow","code":"policy-allow",
            "_file_targets":[path],"_file_access":action,
        });
        resolve(
            root,
            NativeContext {
                integration: "claude",
                event: crate::agents::Event::Before,
                approval: NativeApproval::Prompt,
                session_mode: Mode::AllowAll,
                context_complete: true,
                working_files: None,
            },
            None,
            None,
            &mut value,
        )
        .unwrap();
        assert_eq!(
            value["disposition"],
            if blocked { "blocked" } else { "allowed" },
            "{path} {action}: {value}"
        );
    }
    for (source, blocked) in [
        ("cat .shield/state/example.txt", false),
        (
            "cat .shield/state/example.txt > .shield/cache/example.txt",
            true,
        ),
        ("shield disable", true),
    ] {
        assert_eq!(
            disabled(
                root,
                &json!({"kind":"shell","source":source,"dialect":"posix"}),
                &disabled_state,
                None
            )
            .is_err(),
            blocked,
            "{source}"
        );
    }
}

#[test]
fn a_busy_protection_check_reports_contention_instead_of_invalid_authorization() {
    let root = assert_fs::TempDir::new().unwrap();
    let bundle =
        crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    let context = crate::review::mcp::initialize_fixture(root.path(), &bundle);
    let root = Path::new(&context.project_root);
    let marker = root.join(".shield/state/state.lock");
    std::fs::write(&marker, "fixture writer").unwrap();
    for (identity, result) in [
        (json!({"project_root":root}), Err("handoff-failed")),
        (
            json!({"project_root":root,"project_id":context.project_id}),
            Err("runtime-busy"),
        ),
    ] {
        let mut receipt = json!({"identity":identity,"_observation":{"request":{"cwd":root}}});
        assert_eq!(
            resolve(
                root,
                NativeContext {
                    integration: "codex",
                    event: crate::agents::Event::Before,
                    approval: NativeApproval::Fallback,
                    session_mode: crate::review::session_modes::Mode::Default,
                    context_complete: true,
                    working_files: None,
                },
                None,
                None,
                &mut receipt
            )
            .map_err(|refusal| refusal.code),
            result
        );
    }
    std::fs::remove_file(marker).unwrap();
}

#[test]
fn native_dialect_sequences_preserve_protected_access_and_opaque_refusals() {
    let root = assert_fs::TempDir::new().unwrap();
    // The current state directory and its earlier name are both protected.
    for directory in [".shield/state", ".shield/review"] {
        std::fs::create_dir_all(root.path().join(directory)).unwrap();
        std::fs::write(
            root.path().join(directory).join("state.json"),
            "Acme private state",
        )
        .unwrap();
    }
    let rules = crate::policy::rules::document(&[
        json!({"id":"native","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["git","rg","node"]},"arguments":{"kind":"any"}}}),
    ]).unwrap().to_string();
    let snapshot = crate::configuration::Candidate::from_yaml(
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap()
    .capture(&[], Some(&rules))
    .unwrap();
    let evaluator =
        crate::configuration::Evaluator::new(vec![(crate::policy::Scope::Project, snapshot)])
            .unwrap();
    let path = root.path().canonicalize().unwrap();
    for (dialect, source) in [
        (
            crate::shell::Dialect::Powershell,
            "git status; rg Acme .shield/state/state.json",
        ),
        (
            crate::shell::Dialect::Cmd,
            "git status & rg Acme .shield/state/state.json",
        ),
        (
            crate::shell::Dialect::Powershell,
            "git status; rg Acme .shield/review/state.json",
        ),
        (
            crate::shell::Dialect::Cmd,
            "git status & rg Acme .shield/review/state.json",
        ),
    ] {
        let analysis = crate::shell::analyze(
            source,
            dialect,
            path.to_str().unwrap(),
            path.to_str().unwrap(),
            &evaluator,
        )
        .unwrap();
        assert!(
            !opaque_shell(&json!({"_shell_analysis":analysis})),
            "{analysis}"
        );
        let finding = paths::protection(
            &analysis,
            &path,
            &path,
            paths::Guard {
                cache: None,
                allow: crate::review::path_access::PathAccess::default(),
                working_files: None,
                project_reads: None,
            },
            paths::Access::Write,
        );
        assert_eq!(finding.0, paths::Protection::Blocked, "{analysis}");
    }
    let analysis = crate::shell::analyze(
        "node -e dangerous",
        crate::shell::Dialect::Cmd,
        path.to_str().unwrap(),
        path.to_str().unwrap(),
        &evaluator,
    )
    .unwrap();
    assert!(opaque_shell(&json!({"_shell_analysis":analysis})));
}
