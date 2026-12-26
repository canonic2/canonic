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
        working_files: None,
        project_reads: None,
        wildcards_expanded: false,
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
            paths::operator_route(&analysis, &root, guard),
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

#[cfg(unix)]
#[test]
fn unquoted_shell_heredocs_with_unknown_expansions_retain_fixed_protections() {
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
        working_files: None,
        project_reads: None,
        wildcards_expanded: false,
    };
    for (source, expected) in [
        (
            "sh <<EOF\nshield policy apply\necho $USER\nEOF\n",
            "operator-cli",
        ),
        (
            "sh <<EOF\nshield policy apply\nx=\\$(date)\necho $USER\nEOF\n",
            "operator-cli",
        ),
        (
            "sh <<EOF\necho x > .shield/rules.yml\necho $USER\nEOF\n",
            "protected-access",
        ),
        (
            "p=.shield/rules.yml; sh <<EOF\necho x > '$p'\nEOF\n",
            "protected-access",
        ),
    ] {
        let analysis = crate::shell::analyze(
            source,
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .unwrap_or_else(|error| panic!("{source}: {error}"));
        let value = json!({"_shell_analysis": analysis});
        assert!(
            fixed(&value, &root, &root, guard, Mode::AllowAll),
            "{source}: {value}"
        );
        let (protection, _) = footprint(&value, &root, &root, guard).finding;
        let refused = blocked(&value, &root, &root, guard, protection);
        assert_eq!(
            refused.as_ref().map(|item| item.code),
            Some(expected),
            "{source}: {value}"
        );
    }
    assert!(
        crate::shell::analyze(
            "sh <<EOF\nsh -c 'if'\nshield rule add --help\necho $USER\nEOF\n",
            crate::shell::Dialect::Bash,
            root.to_str().unwrap(),
            root.to_str().unwrap(),
            &evaluator,
        )
        .is_err()
    );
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
                working_files: None,
                project_reads: None,
                wildcards_expanded: false,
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
                working_files: None,
                project_reads: None,
                wildcards_expanded: false,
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
                working_files: None,
                project_reads: Some(&reads),
                wildcards_expanded: false,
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
    };
    for (path, action, blocked) in [
        (".shield/state/example.txt", "read", false),
        (".shield/cache/example.txt", "read", false),
        (".mcp.json", "read", false),
        (".shield/state/example.txt", "write", true),
        (".shield/cache/example.txt", "remove", true),
        (".shield/config.yml", "write", true),
        // Agent settings in the project follow access_paths like other files.
        (".mcp.json", "write", false),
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

/// A project without rules that decides native shell requests.
struct NativeProject {
    _folder: assert_fs::TempDir,
    root: std::path::PathBuf,
    project_id: String,
}

impl NativeProject {
    fn new() -> Self {
        let folder = assert_fs::TempDir::new().unwrap();
        let bundle =
            crate::configuration::Bundle::capture("schema_version: 1\npacks: []\n", &[], None)
                .unwrap();
        let context = crate::review::mcp::initialize_fixture(folder.path(), &bundle);
        Self {
            _folder: folder,
            root: context.project_root.into(),
            project_id: context.project_id,
        }
    }

    fn evaluate(&self, session_mode: Mode, operation: &Value) -> Value {
        let input = json!({"protocol_version":1,"request_id":"acme-native","expected_project_id":self.project_id,
            "cwd":self.root,"operation":operation,"host":null,"approval_request_id":null});
        super::super::evaluate_native(
            &self.root,
            &serde_json::to_vec(&input).unwrap(),
            &json!({}),
            NativeContext {
                integration: "claude",
                event: crate::agents::Event::Before,
                approval: NativeApproval::Prompt,
                session_mode,
                context_complete: true,
                working_files: None,
            },
            None,
            &|_| {},
        )
        .0
    }

    fn disabled(&self, operation: &Value) -> Result<(), &'static str> {
        let state = crate::review::mode::Disabled {
            root: self.root.clone(),
            cache: None,
        };
        disabled(&self.root, operation, &state, None)
    }
}

fn shell(dialect: &str, source: &str) -> Value {
    json!({"kind":"shell","source":source,"dialect":dialect})
}

#[test]
fn readable_native_scripts_run_only_at_the_protection_floor() {
    let project = NativeProject::new();
    // Without a rule, no analysis vouches for a script. The floor decides
    // these exactly as it decides the same commands in a POSIX shell.
    for (source, refusal) in [
        ("node report.mjs", None),
        ("node -e \"dangerous()\"", None),
        ("node report.mjs ; git status", None),
        ("node report.mjs ; rg Acme .shield/state/state.json", None),
        ("node report.mjs ; shield enable", Some("operator-cli")),
        (
            "node report.mjs ; git diff --output=.shield/config.yml",
            Some("protected-access"),
        ),
        // Agent settings in the project follow ordinary policy.
        ("node report.mjs ; git diff --output=.mcp.json", None),
        ("node .shield/state/report.mjs", Some("protected-access")),
        // Git runs these as nested commands, which also leaves coverage partial.
        ("git submodule foreach \"node report.mjs\"", None),
        (
            "git submodule foreach \"shield enable\"",
            Some("operator-cli"),
        ),
        ("git bisect run shield enable", Some("operator-cli")),
    ] {
        let posix = project.evaluate(Mode::AllowAll, &shell("posix", source));
        for (dialect, separator) in [("powershell", ";"), ("cmd", "&")] {
            let operation = shell(dialect, &source.replace(';', separator));
            assert_eq!(project.disabled(&operation).err(), refusal, "{operation}");
            let receipt = project.evaluate(Mode::AllowAll, &operation);
            let disposition = if refusal.is_some() {
                "blocked"
            } else {
                "allowed"
            };
            assert_eq!(receipt["disposition"], disposition, "{receipt}");
            for field in ["disposition", "code", "fixed_protection"] {
                assert_eq!(receipt[field], posix[field], "{field}: {receipt}");
            }
            for mode in [Mode::Default, Mode::DenyAsks, Mode::AllowAsks] {
                let receipt = project.evaluate(mode, &operation);
                assert_eq!(receipt["disposition"], "blocked", "{receipt}");
                assert_eq!(receipt["code"], "unsupported-shell", "{receipt}");
            }
        }
    }
}

#[test]
fn unreadable_native_source_stays_refused_at_the_protection_floor() {
    let project = NativeProject::new();
    for (dialect, source) in [
        ("powershell", "node report.mjs > out.txt"),
        ("powershell", "node report.mjs && git status"),
        ("powershell", "node report.mjs; Get-Content notes.txt"),
        ("powershell", "node $SCRIPT"),
        ("cmd", "node report.mjs > out.txt"),
        ("cmd", "node report.mjs | node -"),
        ("cmd", "node report.mjs & type notes.txt"),
        ("cmd", "node %SCRIPT%"),
        ("unsupported", "node report.mjs"),
    ] {
        let operation = shell(dialect, source);
        assert_eq!(
            project.disabled(&operation),
            Err("unsupported-shell"),
            "{operation}"
        );
        let receipt = project.evaluate(Mode::AllowAll, &operation);
        assert_eq!(receipt["disposition"], "blocked", "{receipt}");
        assert_eq!(receipt["code"], "unsupported-shell", "{receipt}");
    }
}

#[test]
fn disabled_floor_admits_folders_approved_while_disabled_and_names_causes() {
    let project = NativeProject::new();
    let outside = assert_fs::TempDir::new().unwrap();
    let sibling = outside.path().canonicalize().unwrap();
    let state = crate::review::mode::Disabled {
        root: project.root.clone(),
        cache: None,
    };
    let script = shell("posix", "node report.mjs");
    // Ordinary commands in the project pass the floor.
    assert_eq!(project.disabled(&script), Ok(()));
    // A folder outside the project needs its approval, as with enforcement on.
    assert_eq!(
        disabled(&sibling, &script, &state, None),
        Err("invalid-context")
    );
    std::fs::write(
        project.root.join(".shield/config.local.yml"),
        json!({"schema_version":1,"access_paths":{"write":[sibling]}}).to_string(),
    )
    .unwrap();
    // Confirmed while disabled, the approval applies to the next request.
    assert_eq!(disabled(&sibling, &script, &state, None), Ok(()));
    // The floor still holds there, unchanged by the approval.
    assert_eq!(
        disabled(&sibling, &shell("posix", "shield enable"), &state, None),
        Err("operator-cli")
    );
    let protected = project.root.join(".shield/config.yml");
    let write = json!({"kind":"file","action":"write","path":protected});
    assert_eq!(
        disabled(&sibling, &write, &state, None),
        Err("protected-access")
    );
    // A batch from the folder is admitted once and checked part by part.
    let batch = json!({"kind":"batch","operations":[script.clone(), write.clone()]});
    assert_eq!(
        disabled(&sibling, &batch, &state, None),
        Err("protected-access")
    );
    // A read approval admits file reads, not shell commands.
    std::fs::write(
        project.root.join(".shield/config.local.yml"),
        json!({"schema_version":1,"access_paths":{"read":[sibling]}}).to_string(),
    )
    .unwrap();
    let read = json!({"kind":"file","action":"read","path":sibling.join("notes.txt")});
    assert_eq!(disabled(&sibling, &read, &state, None), Ok(()));
    assert_eq!(
        disabled(&sibling, &script, &state, None),
        Err("invalid-context")
    );
    // Approvals that can't be read are not reported as missing ones.
    std::fs::write(project.root.join(".shield/config.local.yml"), "{").unwrap();
    assert_eq!(
        disabled(&sibling, &read, &state, None),
        Err("protection-failure")
    );
    // Inside the project, the floor needs no policy at all.
    assert_eq!(project.disabled(&script), Ok(()));
    // A request the host described wrongly is not called an unsupported shell.
    assert_eq!(
        project.disabled(&shell("acme-shell", "node report.mjs")),
        Err("invalid-host-input")
    );
}

#[test]
fn allow_all_native_scripts_keep_read_exclusions_and_policy_recovery() {
    let project = NativeProject::new();
    let local = project.root.join(".shield/config.local.yml");
    std::fs::write(
        &local,
        r#"{"schema_version":1,"access_paths":{"deny_read":[".shield/state"]}}"#,
    )
    .unwrap();
    for (dialect, separator) in [("powershell", ";"), ("cmd", "&")] {
        let source = format!("node report.mjs {separator} rg Acme .shield/state/state.json");
        let receipt = project.evaluate(Mode::AllowAll, &shell(dialect, &source));
        assert_eq!(receipt["disposition"], "blocked", "{receipt}");
        assert_eq!(receipt["code"], "project-read-denied", "{receipt}");
    }
    // One-time approval under invalid policy still needs complete coverage.
    std::fs::write(&local, "schema_version: [").unwrap();
    for dialect in ["powershell", "cmd"] {
        for (source, reviewable) in [("git status", true), ("node report.mjs", false)] {
            let receipt = project.evaluate(Mode::AllowAll, &shell(dialect, source));
            assert_eq!(receipt["code"], "policy-files-invalid", "{receipt}");
            assert_eq!(receipt["decision"], "deny", "{receipt}");
            assert_eq!(
                !receipt["diagnostics"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("cannot get an exact review"),
                reviewable,
                "{receipt}"
            );
        }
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
        assert!(!crate::shell::unsupported_native(&analysis), "{analysis}");
        let finding = paths::protection(
            &analysis,
            &path,
            &path,
            paths::Guard {
                cache: None,
                working_files: None,
                project_reads: None,
                wildcards_expanded: false,
            },
            paths::Access::Write,
        );
        assert_eq!(finding.0, paths::Protection::Blocked, "{analysis}");
    }
    let analysis = crate::shell::analyze(
        "git status & type .shield\\state\\state.json",
        crate::shell::Dialect::Cmd,
        path.to_str().unwrap(),
        path.to_str().unwrap(),
        &evaluator,
    )
    .unwrap();
    assert!(crate::shell::opaque_native(&analysis));
}
