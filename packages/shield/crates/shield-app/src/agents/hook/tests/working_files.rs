//! Adapter and runtime coverage for temporary and session resource observations.
use super::*;
use crate::enforcement::protocol::{self, NativeApproval, NativeContext};
use crate::location::WorkingFiles;
use std::path::PathBuf;

#[cfg(unix)]
fn native_shell_at(context: &review::Context, cwd: &Path, agent: &str, command: &str) -> Value {
    let input = json!({"protocol_version":1,"request_id":"external-workdir-acme",
        "expected_project_id":context.project_id,"cwd":cwd,
        "operation":{"kind":"shell","source":command,"dialect":"posix"},
        "host":null,"approval_request_id":null});
    protocol::evaluate_native(
        Path::new(&context.project_root),
        &serde_json::to_vec(&input).unwrap(),
        &json!({}),
        NativeContext {
            integration: agent,
            event: Event::Before,
            approval: NativeApproval::Prompt,
            session_mode: crate::review::session_modes::Mode::Default,
            context_complete: true,
            working_files: None,
        },
        None,
        &|_| {},
    )
    .0
}

#[cfg(unix)]
#[test]
fn monorepo_cd_uses_normal_lookup_and_preserves_native_boundaries() {
    let (_fixture, context) = fixture();
    let root = Path::new(&context.project_root);
    fs::create_dir_all(root.join("packages/ui")).unwrap();
    fs::write(root.join("packages/ui/note.txt"), "Acme project note").unwrap();
    for adapter in crate::agents::ADAPTERS {
        let agent = adapter.spec().id;
        for source in [
            "cd packages/ui && cat note.txt",
            "cd ./packages/ui && cat note.txt",
        ] {
            let reply = shell_tool(root, agent, source);
            let decision = denial_decision(&reply);
            assert_ne!(decision, "deny", "{agent}: {source}: {reply}");
            assert_ne!(decision, "ask", "{agent}: {source}: {reply}");
        }
        // Directory handling must preserve explicit denies and source uncertainty.
        for source in [
            "cd packages/ui && git reset --hard",
            "CDPATH=/unverified/search-root; cd packages/ui && cat note.txt",
            "cd packages/ui && cat ../../../outside.txt",
        ] {
            let reply = shell_tool(root, agent, source);
            assert_eq!(
                denial_decision(&reply),
                "deny",
                "{agent}: {source}: {reply}"
            );
        }
    }
}

pub(super) fn scoped_project(root: &Path) -> review::Context {
    scoped_project_with_config(root, "schema_version: 1\npacks: []\nrules: rules.yml\n")
}

fn scoped_project_with_config(root: &Path, config: &str) -> review::Context {
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["structured-rules-v1","argument-rules-v1","location-v1","access-paths-v1","requirements-v1"],
        "rules":[
            {"id":"read","decision":"allow","conditions":{"domain":"file","action":"read"},"requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}},
            {"id":"write","decision":"allow","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"write"}}},"on_unmet":{"decision":"deny"}},
            {"id":"remove","decision":"allow","conditions":{"domain":"file","action":"remove"},"requirements":{"targets":{"action":"remove","all":{"within":{"root":"write"}}}},"on_unmet":{"decision":"deny"}},
            {"id":"cat","decision":"allow","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}},
            {"id":"rg","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},"requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}},
            {"id":"printf","decision":"allow","conditions":{"domain":"argv","executable":"printf","arguments":{"kind":"any"}}},
            {"id":"mkdir","decision":"allow","conditions":{"domain":"argv","executable":"mkdir","arguments":{"kind":"any"}}},
            {"id":"project-cwd","decision":"allow","conditions":{"domain":"argv","executable":"acme-project-only","arguments":{"kind":"any"}},"requirements":{"cwd":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny"}},
            {"id":"git-output","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":[{"one_of":["diff","show"]}]}},"requirements":{"targets":{"action":"write","all":{"within":{"root":"write"}}}},"on_unmet":{"decision":"ask"}},
            {"id":"explicit-deny","decision":"deny","conditions":{"domain":"argv","executable":"acme-denied","arguments":{"kind":"any"}}}
        ]}).to_string();
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(root, &bundle)
}

#[cfg(unix)]
#[test]
fn explicit_session_policy_replacement_keeps_reviewed_reads_and_adds_web_requests() {
    // Keep the fixture outside the host adapter's approved temporary roots.
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::explicit_session_policy_replacement_keeps_reviewed_reads_and_adds_web_requests"
    )) {
        return;
    }
    let (_root, context, reference) = review::session_grants::native_fixture_for_agent("claude");
    let root = Path::new(&context.project_root);
    let external = assert_fs::TempDir::new().unwrap();
    let path = external.path().canonicalize().unwrap();
    let read_root = path.join("ui");
    let sibling = path.join("ui-sibling");
    for dir in [&read_root, &sibling] {
        fs::create_dir(dir).unwrap();
        fs::write(dir.join("button.txt"), "Acme button").unwrap();
    }
    let config = crate::layout::config_file(root);
    let rules = crate::layout::bundle(root).join("rules.yml");
    let config_text = "schema_version: 2\npacks: []\nrules: rules.yml\n";
    let rules_text = crate::policy::rules::document(&[
        json!({"id":"base-web","decision":"allow","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["https"],"hosts":["base.example.com"]}}}),
        json!({"id":"outside-web","decision":"deny","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["https"],"hosts":["elsewhere.example.com"]}}}),
        json!({"id":"verify-read-root","decision":"allow","conditions":{"domain":"file","action":"read"},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"verify-write-root","decision":"allow","conditions":{"domain":"file","action":"write"},
            "requirements":{"destination":{"within":{"root":"write"}}},"on_unmet":{"decision":"deny"}}),
        json!({"id":"verify-search-root","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}}),
    ]).unwrap().to_string();
    fs::write(&config, config_text).unwrap();
    fs::write(&rules, &rules_text).unwrap();
    let read = |folder: &Path| {
        tool(
            root,
            "claude",
            "Read",
            &json!({"file_path":folder.join("button.txt")}),
        )
    };
    let fetch = |url: &str| {
        tool(
            root,
            "claude",
            "WebFetch",
            &json!({"url":url,"prompt":"Inspect the button docs"}),
        )
    };
    let updated = approve_and_replace_read_grant(&context, &reference, &read_root, &read);
    assert_replacement_decisions(&context, &read_root, &sibling, &updated, &read, &fetch);
    assert!(
        review::session_grants::revoke(&context, &json!({"grant_id":updated["grant_id"]}), false)
            .is_err()
    );
    review::session_grants::revoke(&context, &json!({"grant_id":updated["grant_id"]}), true)
        .unwrap();
    assert_eq!(denial_decision(&read(&read_root)), "deny");
    assert_eq!(fs::read_to_string(config).unwrap(), config_text);
    assert_eq!(fs::read_to_string(rules).unwrap(), rules_text);
}

#[cfg(unix)]
#[test]
fn explicit_session_policy_pins_local_build_and_command_environment() {
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::explicit_session_policy_pins_local_build_and_command_environment"
    )) {
        return;
    }
    let (_root, context, _reference) = review::session_grants::native_fixture_for_agent("claude");
    let root = Path::new(&context.project_root);
    let binary = root.join("target/debug/acme");
    fs::create_dir_all(binary.parent().unwrap()).unwrap();
    fs::write(&binary, b"approved-explicit-build").unwrap();
    let digest = blake3::hash(b"approved-explicit-build")
        .to_hex()
        .to_string();
    let binary_str = binary.to_str().unwrap().to_owned();
    fs::write(
        crate::layout::config_file(root),
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    let base_rules = crate::policy::rules::document(&[json!({
        "id": "ask-build-output", "decision": "ask", "reason": "Review running a verified Cargo build output.",
        "conditions": {"domain": "argv", "executable": {"glob": "**/target/debug/*"}, "arguments": {"kind": "any"}}
    })])
    .unwrap()
    .to_string();
    fs::write(crate::layout::bundle(root).join("rules.yml"), base_rules).unwrap();

    let run = |command: &str| {
        let mut host = native_host(
            root,
            "claude",
            "PreToolUse",
            "Bash",
            &json!({"command": command}),
        );
        host["session_id"] = json!("acme-session");
        translate(root, "claude", &serde_json::to_vec(&host).unwrap())
    };
    let suite_env = format!(
        "env ACME_DATA_ROOT=/tmp/acme-qa {binary_str} --json suite run --root /tmp/acme-project"
    );
    let suite_prefix = format!(
        "ACME_DATA_ROOT=/tmp/acme-qa {binary_str} --json suite run --root /tmp/acme-project"
    );
    let stop_env = format!("env ACME_DATA_ROOT=/tmp/acme-qa {binary_str} --json manager stop");
    for cmd in [&suite_env, &stop_env] {
        assert_eq!(denial_decision(&run(cmd)), "ask", "{cmd}");
    }
    let rule_change = |id: &str, values: &[&str]| {
        json!({
            "kind": "rule_add",
            "rule": {
                "id": id, "decision": "allow", "reason": "Run pinned local build in QA.",
                "conditions": {"domain": "argv", "executable": binary_str, "arguments": {"kind": "exact", "values": values}, "cwd": {"exact": {"root": "project"}}},
                "requirements": {"executable_blake3": digest, "command_environment": {"ACME_DATA_ROOT": {"exact": "/tmp/acme-qa"}}},
                "on_unmet": {"decision": "ask"}
            }
        })
    };
    let proposed = review::session_grants::propose(
        &context,
        &json!({
            "changes": [
                rule_change("qa-suite", &["--json", "suite", "run", "--root", "/tmp/acme-project"]),
                rule_change("qa-stop", &["--json", "manager", "stop"])
            ]
        }),
    )
    .unwrap();
    let form = review::session_grants::confirmation(&context, &proposed["apply_arguments"])
        .unwrap()
        .unwrap();
    assert!(form.contains(&digest), "{form}");
    assert!(
        form.contains("ACME_DATA_ROOT") && form.contains("/tmp/acme-qa"),
        "{form}"
    );
    let granted =
        review::session_grants::apply(&context, &proposed["apply_arguments"], true).unwrap();
    assert_eq!(granted["grant_status"], "active");

    for cmd in [&suite_env, &suite_prefix, &stop_env] {
        assert_eq!(run(cmd), json!({}), "{cmd}");
    }
    // Different value, extra assignment, or changed argument still asks.
    for cmd in [
        format!("env ACME_DATA_ROOT=/tmp/other {binary_str} --json manager stop"),
        format!("env ACME_DATA_ROOT=/tmp/acme-qa EXTRA=1 {binary_str} --json manager stop"),
        format!("env ACME_DATA_ROOT=/tmp/acme-qa {binary_str} --json manager start"),
    ] {
        assert_eq!(denial_decision(&run(&cmd)), "ask", "{cmd}");
    }
    // Replacing the binary makes both covered commands ask again.
    fs::write(&binary, b"rebuilt-explicit-build").unwrap();
    for cmd in [&suite_env, &stop_env] {
        assert_eq!(denial_decision(&run(cmd)), "ask", "{cmd}");
    }
}

#[cfg(unix)]
#[test]
fn temporary_shield_bundle_lifecycle_is_allowed_outside_enrolled_project() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let scratch = parent.join("temporary");
    let temp_project = scratch.join("qa-project");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&temp_project).unwrap();
    let context = scoped_project(&project);
    let scope = WorkingFiles {
        write: vec![scratch.clone()],
        ..WorkingFiles::default()
    };
    let eval = |source: &str| {
        protocol::evaluate_native(
            &project,
            &serde_json::to_vec(&json!({
                "protocol_version": 1,
                "request_id": "temp-shield-bundle-acme",
                "expected_project_id": context.project_id,
                "cwd": project,
                "operation": {"kind": "shell", "source": source, "dialect": "bash"},
                "host": null,
                "approval_request_id": null
            }))
            .unwrap(),
            &json!({}),
            NativeContext {
                integration: "claude",
                event: Event::Before,
                approval: NativeApproval::Prompt,
                session_mode: crate::review::session_modes::Mode::Default,
                context_complete: true,
                working_files: Some(&scope),
            },
            None,
            &|_| {},
        )
        .0
    };
    let temp_shield = temp_project.join(".shield");
    for source in [
        format!("mkdir -p '{}'", temp_shield.display()),
        format!(
            "printf 'schema_version: 2\\n' > '{}'",
            temp_shield.join("config.yml").display()
        ),
        format!("cat '{}'", temp_shield.join("config.yml").display()),
    ] {
        let reply = eval(&source);
        assert_ne!(reply["code"], "protected-access", "{source}: {reply}");
        assert_eq!(reply["decision"], "allow", "{source}: {reply}");
    }
    let enrolled_blocked = eval(&format!(
        "printf x > '{}'",
        project.join(".shield/state/state.json").display()
    ));
    assert_eq!(enrolled_blocked["decision"], "deny", "{enrolled_blocked}");
    assert_eq!(
        enrolled_blocked["code"], "protected-access",
        "{enrolled_blocked}"
    );
}

#[cfg(unix)]
#[test]
fn approved_session_folders_admit_shell_working_directories() {
    // Keep the fixture outside the host adapter's approved temporary roots.
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::approved_session_folders_admit_shell_working_directories"
    )) {
        return;
    }
    for agent in ["codex", "claude"] {
        let (_root, context, _) = review::session_grants::native_fixture_for_agent(agent);
        let root = Path::new(&context.project_root);
        fs::write(
            crate::layout::config_file(root),
            "schema_version: 2\npacks: []\nrules: rules.yml\n",
        )
        .unwrap();
        let rules = crate::policy::rules::document(&[
            json!({"id":"cat","decision":"allow","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}},
                "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},"on_unmet":{"decision":"deny"}}),
        ])
        .unwrap()
        .to_string();
        fs::write(crate::layout::bundle(root).join("rules.yml"), rules).unwrap();
        let external = assert_fs::TempDir::new().unwrap();
        let parent = external.path().canonicalize().unwrap();
        let folder = |name: &str| {
            let path = parent.join(name);
            fs::create_dir(&path).unwrap();
            fs::write(path.join("note.txt"), "Acme note").unwrap();
            path
        };
        let [granted, read_only, sibling] = ["checkout", "reference", "checkout-other"].map(folder);
        let decide = |cwd: &Path, session: &str| {
            let mut host = native_host(
                root,
                agent,
                "PreToolUse",
                "Bash",
                &json!({"command":"cat note.txt"}),
            );
            if agent == "codex" {
                host["tool_input"]["workdir"] = json!(cwd);
            } else {
                host["cwd"] = json!(cwd);
            }
            host["session_id"] = json!(session);
            translate(root, agent, &serde_json::to_vec(&host).unwrap())
        };
        let refused = |cwd: &Path, session: &str| {
            let reply = decide(cwd, session);
            assert_eq!(denial_decision(&reply), "deny", "{agent} {cwd:?}: {reply}");
            assert!(reason(&reply).contains("working directory"), "{reply}");
        };
        refused(&granted, "acme-session");
        let change = |access: &str, path: &Path| json!({"kind":"access_path_add","access":access,"path":path});
        let proposed = review::session_grants::propose(
            &context,
            &json!({"changes":[change("read", &granted),change("write", &granted),change("read", &read_only)]}),
        )
        .unwrap();
        let grant =
            review::session_grants::apply(&context, &proposed["apply_arguments"], true).unwrap();
        assert_eq!(grant["grant_status"], "active");
        assert_eq!(decide(&granted, "acme-session"), json!({}), "{agent}");
        // A shell can write to its folder without naming a file there.
        refused(&read_only, "acme-session");
        refused(&sibling, "acme-session");
        refused(&granted, "another-conversation");
        review::session_grants::revoke(&context, &json!({"grant_id":grant["grant_id"]}), true)
            .unwrap();
        refused(&granted, "acme-session");
    }
}

#[cfg(unix)]
fn approve_and_replace_read_grant(
    context: &review::Context,
    reference: &str,
    read_root: &Path,
    read: &impl Fn(&Path) -> Value,
) -> Value {
    assert_eq!(denial_decision(&read(read_root)), "deny");
    let read_change = json!({"kind":"access_path_add","access":"read","path":read_root});
    let web_change = json!({"kind":"rule_add","rule":{"id":"fetch-docs","decision":"allow",
        "conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["docs.example.com"]}}}});
    let proposed =
        review::session_grants::propose(context, &json!({"change":read_change})).unwrap();
    assert_eq!(proposed["session_ref"], reference);
    let args = &proposed["apply_arguments"];
    let review = review::session_grants::confirmation(context, args)
        .unwrap()
        .unwrap();
    assert!(review.contains(read_root.to_str().unwrap()));
    assert!(review::session_grants::apply(context, args, false).is_err());
    assert_eq!(denial_decision(&read(read_root)), "deny");
    let issued = review::session_grants::apply(context, args, true).unwrap();
    assert_eq!(issued["grant_status"], "active");
    assert_eq!(read(read_root), json!({}));
    assert!(review::session_grants::propose(context, &json!({"change":web_change})).is_err());
    let replacement_args = json!({"replaces_grant_id":issued["grant_id"],
        "changes":[read_change,web_change]});
    let replacement = review::session_grants::propose(context, &replacement_args).unwrap();
    let args = &replacement["apply_arguments"];
    let review = review::session_grants::confirmation(context, args)
        .unwrap()
        .unwrap();
    assert!(review.contains(issued["grant_id"].as_str().unwrap()));
    assert!(review.contains("docs.example.com") && review.contains(read_root.to_str().unwrap()));
    assert!(review::session_grants::apply(context, args, false).is_err());
    assert_eq!(read(read_root), json!({}));
    let competitor = review::session_grants::propose(
        context,
        &json!({
            "replaces_grant_id":issued["grant_id"],"change":web_change,"duration_seconds":900
        }),
    )
    .unwrap();
    let competing = &competitor["apply_arguments"];
    assert!(
        review::session_grants::confirmation(context, competing)
            .unwrap()
            .is_some()
    );
    let updated = review::session_grants::apply(context, args, true).unwrap();
    assert_eq!(updated["grant_status"], "active");
    assert_eq!(
        updated,
        review::session_grants::apply(context, args, true).unwrap()
    );
    assert!(review::session_grants::apply(context, competing, true).is_err());
    updated
}

#[cfg(unix)]
fn assert_replacement_decisions(
    context: &review::Context,
    read_root: &Path,
    sibling: &Path,
    updated: &Value,
    read: &impl Fn(&Path) -> Value,
    fetch: &impl Fn(&str) -> Value,
) {
    let root = Path::new(&context.project_root);
    assert_eq!(read(read_root), json!({}));
    assert_eq!(
        tool(
            root,
            "claude",
            "Grep",
            &json!({"pattern":"Acme","path":read_root})
        ),
        json!({})
    );
    assert_eq!(
        shell_tool(
            root,
            "claude",
            &format!("rg Acme '{}'", read_root.display())
        ),
        json!({})
    );
    assert_eq!(fetch("https://docs.example.com/buttons"), json!({}));
    assert_eq!(fetch("https://base.example.com/buttons"), json!({}));
    assert_grant_history(context, &updated["grant_id"]);
    assert_eq!(
        denial_decision(&fetch("https://elsewhere.example.com/buttons")),
        "deny"
    );
    assert_eq!(denial_decision(&read(sibling)), "deny");
    assert_eq!(
        denial_decision(&tool(
            root,
            "claude",
            "Write",
            &json!({"file_path":read_root.join("button.txt"),"content":"changed"})
        )),
        "deny"
    );
    assert_eq!(
        denial_decision(&shell_tool(
            root,
            "claude",
            "shield session mode set allow-asks"
        )),
        "deny"
    );
    let entries = history(context);
    for (url, disposition) in [
        ("https://base.example.com/buttons", "allowed"),
        ("https://elsewhere.example.com/buttons", "blocked"),
    ] {
        let entry = entries
            .iter()
            .find(|entry| entry["command"]["url"] == url)
            .unwrap_or_else(|| panic!("missing history for {url}"));
        assert_eq!(entry["disposition"], disposition);
        assert!(entry["authorization"].is_null(), "{entry}");
    }
    let protected = entries
        .iter()
        .find(|entry| entry["code"] == "operator-cli")
        .expect("operator route refused");
    assert!(protected["authorization"].is_null(), "{protected}");
    let mut other = native_host(
        root,
        "claude",
        "PreToolUse",
        "Read",
        &json!({"file_path":read_root.join("button.txt")}),
    );
    other["session_id"] = json!("another-conversation");
    assert_eq!(
        denial_decision(&translate(
            root,
            "claude",
            &serde_json::to_vec(&other).unwrap()
        )),
        "deny"
    );
}

#[cfg(unix)]
fn assert_grant_history(context: &review::Context, grant_id: &Value) {
    let entries = review::mcp::shown_history(context, json!({"grant_id":grant_id}));
    let allowed: Vec<_> = entries
        .iter()
        .filter(|entry| entry["disposition"] == "allowed")
        .map(|entry| {
            (
                &entry["command"]["kind"],
                &entry["command"]["recursive"],
                &entry["evaluation"]["decision"],
                &entry["authorization"]["grants"][0]["grant_id"],
            )
        })
        .collect();
    for (kind, recursive) in [
        ("file", json!(false)),
        ("file", json!(true)),
        ("shell", Value::Null),
        ("web", Value::Null),
    ] {
        assert!(
            allowed.iter().any(|(k, r, decision, grant)| **k == kind
                && **r == recursive
                && **decision == "allow"
                && *grant == grant_id),
            "missing {kind} {recursive}: {allowed:?}"
        );
    }
}

#[test]
fn explicit_session_policy_keeps_codex_prefixes_at_project_authority() {
    let (_fixture, context, _) = review::session_grants::native_fixture_for_agent("codex");
    let root = Path::new(&context.project_root);
    let rules = crate::policy::rules::document(&[json!({"id":"logs","decision":"allow",
        "agents":{"codex":{"prefixes":[["git","log"]]}},
        "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["log"]}}})])
        .unwrap().to_string();
    fs::write(crate::layout::bundle(root).join("rules.yml"), rules).unwrap();
    fs::write(
        crate::layout::config_file(root),
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    let snapshot = crate::runtime::Project::open(root)
        .unwrap()
        .snapshot()
        .unwrap();
    let prefixes = find("codex")
        .unwrap()
        .prefix_rules(snapshot.codex_prefixes())
        .unwrap();
    let prefix_file = root.join(".codex/rules/shield.rules");
    fs::create_dir_all(prefix_file.parent().unwrap()).unwrap();
    fs::write(prefix_file, prefixes).unwrap();

    let log = |source| shell_tool(root, "codex", source);
    assert_eq!(log("git log"), json!({}));
    assert_eq!(denial_decision(&log("git log --oneline")), "deny");
    let grant = review::session_grants::propose(
        &context,
        &json!({"change":{"kind":"rule_add","rule":{
        "id":"logs-oneline","decision":"allow","conditions":{"domain":"argv","executable":"git",
        "arguments":{"kind":"exact","values":["log","--oneline"]}}}}}),
    )
    .unwrap();
    review::session_grants::apply(&context, &grant["apply_arguments"], true).unwrap();

    assert_eq!(log("git log"), json!({}));
    let blocked = log("git log --oneline");
    assert_eq!(denial_decision(&blocked), "deny");
    let text = blocked.to_string();
    assert!(
        text.contains("A session rule allows this command, but the project policy does not"),
        "{blocked}"
    );
    assert!(text.contains("one-time approval"), "{blocked}");
}

#[test]
fn explicit_session_modes_loosen_only_after_review_and_keep_native_protections() {
    use crate::review::session_modes;
    let (_root, context, reference) = review::session_grants::native_fixture_for_agent("claude");
    let root = Path::new(&context.project_root);
    let rules = crate::policy::rules::document(&[
        json!({"id":"ask-inspect","decision":"ask","conditions":{"domain":"argv","executable":"acme-inspect","arguments":{"kind":"any"}}}),
        json!({"id":"deny-change","decision":"deny","conditions":{"domain":"argv","executable":"acme-change","arguments":{"kind":"any"}}}),
        json!({"id":"deny-cat","decision":"deny","conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}}}),
    ]).unwrap().to_string();
    fs::write(crate::layout::bundle(root).join("rules.yml"), rules).unwrap();
    fs::write(
        crate::layout::config_file(root),
        "schema_version: 2\npacks: []\nrules: rules.yml\naccess_paths: {deny_read: [private.txt]}\n",
    )
    .unwrap();
    fs::write(root.join("private.txt"), "Acme private fixture").unwrap();
    let ask = || shell_tool(root, "claude", "acme-inspect");
    let denied = || shell_tool(root, "claude", "acme-change");
    let unclassified = || shell_tool(root, "claude", "eval \"$ACME_UNVERIFIED_COMMAND\"");
    assert_eq!(decision(&ask()), "ask");
    assert_eq!(unclassified(), json!({}));
    let args = json!({"mode":"allow-asks"});
    assert!(session_modes::set(&context, &args, false).is_err());
    let confirmation = session_modes::confirmation(&context, &args)
        .unwrap()
        .unwrap();
    assert!(confirmation.message.contains(&reference));
    session_modes::set(&context, &confirmation.arguments.unwrap(), true).unwrap();
    assert_eq!(ask(), json!({}));
    assert_eq!(denial_decision(&denied()), "deny");
    assert!(
        history(&context)
            .iter()
            .any(|entry| entry["mode"] == "allow-asks" && entry["disposition"] == "allowed")
    );
    let all = json!({"mode":"allow-all"});
    assert!(session_modes::set(&context, &all, false).is_err());
    assert_eq!(denial_decision(&denied()), "deny");
    let confirmation = session_modes::confirmation(&context, &all)
        .unwrap()
        .unwrap();
    assert!(confirmation.message.contains(&reference) && confirmation.message.contains("Denies"));
    session_modes::set(&context, &confirmation.arguments.unwrap(), true).unwrap();
    // An empty reply defers actual execution to the host sandbox.
    assert_eq!(ask(), json!({}));
    assert_eq!(denied(), json!({}));
    assert_eq!(unclassified(), json!({}));
    let history = history(&context);
    assert!(history.iter().any(|entry| entry["mode"] == "allow-all"
        && entry["mode_reason"] == "session-allow-all"
        && entry["evaluation"]["decision"] == "deny"
        && entry["disposition"] == "allowed"));
    assert!(history.iter().any(|entry| entry["mode"] == "allow-all"
        && entry["code"] == "host-policy"
        && entry["mode_reason"].is_null()));
    for source in [
        "cat private.txt",
        "shield session mode set allow-all",
        "echo change > .shield/state/state.json",
    ] {
        assert_eq!(
            denial_decision(&shell_tool(root, "claude", source)),
            "deny",
            "{source}"
        );
    }
    assert_eq!(
        denial_decision(&claude_session_call(
            root,
            "acme-change",
            "other-explicit-mode",
            None
        )),
        "deny"
    );
    session_modes::set(&context, &json!({"mode":"deny-asks"}), false).unwrap();
    assert_eq!(denial_decision(&ask()), "deny");
    assert_eq!(denial_decision(&denied()), "deny");
    let confirm = session_modes::confirmation(&context, &all)
        .unwrap()
        .unwrap();
    let ended = json!({"hook_event_name":"SessionEnd","session_id":"acme-session","cwd":root});
    translate_for(
        root,
        "claude",
        Event::Ended,
        &serde_json::to_vec(&ended).unwrap(),
    );
    assert!(session_modes::set(&context, &confirm.arguments.unwrap(), true).is_err());
    assert_eq!(
        session_modes::show(&context, &json!({})).unwrap()["mode"],
        "default"
    );
}

#[test]
fn folder_recovery_skips_existing_grants_and_names_the_unapproved_operand() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let approved = parent.join("approved");
    let outside = parent.join("outside");
    let permitted = project.join("docs");
    for folder in [&permitted, &approved, &outside] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("note.txt"), "Acme note").unwrap();
    }
    let rule = crate::policy::rules::document(&[
        json!({"id":"docs-grep","decision":"allow",
            "conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project","path":"docs"}}}},
            "on_unmet":{"decision":"deny","message":"Use approved paths.",
                "alternatives":["Propose folder access with access_path_add."]}}),
        json!({"id":"docs-read","decision":"allow",
            "conditions":{"domain":"file","action":"read"},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project","path":"docs"}}}},
            "on_unmet":{"decision":"deny"}}),
        json!({"id":"approved-head","decision":"allow",
            "conditions":{"domain":"argv","executable":"head","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},
            "on_unmet":{"decision":"deny"}}),
        json!({"id":"docs-tail","decision":"allow",
            "conditions":{"domain":"argv","executable":"tail","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"},
                "match":{"glob":"docs/**"}}}},
            "on_unmet":{"decision":"deny","message":"Read files under docs/.",
                "alternatives":["Propose folder access with access_path_add."]}}),
    ])
    .unwrap()
    .to_string();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"write":[approved]}})
    .to_string();
    let bundle = Bundle::capture(&config, &[], Some(&rule)).unwrap();
    let context = review::mcp::initialize_fixture(&project, &bundle);
    let approve_path = approved.join("note.txt");
    let outside_path = outside.join("note.txt");
    let shell = |path: &Path| format!("grep '{}' '{}'", outside_path.display(), path.display());
    let read = |path: &Path| tool(&project, "claude", "Read", &json!({"file_path":path}));
    assert_permitted(&read(&permitted.join("note.txt")), "claude");
    assert_permitted(
        &call(&project, "claude", &shell(&permitted.join("note.txt"))),
        "claude",
    );
    for value in [
        read(&approve_path),
        call(&project, "claude", &shell(&approve_path)),
    ] {
        assert_eq!(denial_decision(&value), "deny", "{value}");
        for field in ["permissionDecisionReason", "additionalContext"] {
            let message = value["hookSpecificOutput"][field].as_str().unwrap();
            assert!(
                message.contains(approve_path.to_str().unwrap()),
                "{message}"
            );
            assert!(message.contains(permitted.to_str().unwrap()), "{message}");
            assert!(
                !message.contains(outside_path.to_str().unwrap()),
                "{message}"
            );
            assert!(!message.contains("access_path_add"), "{message}");
        }
    }

    let both = format!(
        "head '{}' '{}'",
        approve_path.display(),
        outside_path.display()
    );
    let value = unscoped_shell(&project, "codex", &both);
    assert_eq!(denial_decision(&value), "deny", "{value}");
    let arguments = propose_offered(&context, reason(&value));
    assert_eq!(arguments["change"]["path"], json!(outside), "{arguments}");
    assert_eq!(arguments["change"]["access"], "read", "{arguments}");

    let command = format!("tail -20 '{}'", outside_path.display());
    let value = unscoped_shell(&project, "claude", &command);
    assert_eq!(denial_decision(&value), "deny", "{value}");
    let message = reason(&value);
    assert!(
        message.contains(outside_path.to_str().unwrap()),
        "{message}"
    );
    assert!(!message.contains("access_path_add"), "{message}");
}

#[test]
fn routine_patches_work_with_mixed_folder_and_file_grants() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let root = parent.join("project");
    let checkout = parent.join("checkout");
    for folder in [&root, &checkout] {
        fs::create_dir(folder).unwrap();
    }
    let metadata = parent.join("release.json");
    fs::write(&metadata, "{}\n").unwrap();
    fs::write(root.join("ROADMAP.md"), "Acme roadmap\n").unwrap();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"write":[checkout,metadata]}})
    .to_string();
    let rule = crate::policy::rules::document(&[json!({"id":"file-write","decision":"allow",
        "conditions":{"domain":"file","action":"write"},
        "requirements":{"targets":{"action":"write","all":{"within":{"root":"write"},
            "exclude":[{"root":"write","path":".git"},{"root":"write","path":".shield/cache"}],
            "match":{"regex":".+"}}}},"on_unmet":{"decision":"deny"}})])
    .unwrap()
    .to_string();
    let bundle = Bundle::capture(&config, &[], Some(&rule)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    let evaluate = |body: &str| {
        tool(
            &root,
            "codex",
            "apply_patch",
            &json!({
                "command": format!("*** Begin Patch\n{body}\n*** End Patch\n")
            }),
        )
    };
    let create = format!(
        "*** Add File: {}\n+Acme fixture",
        checkout.join("scripts/pack.mjs").display()
    );
    let update = format!(
        "*** Update File: {}\n@@\n-{{}}\n+{{\"acme\":true}}",
        metadata.display()
    );
    assert_permitted(&evaluate(&format!("{create}\n{update}")), "codex");
    assert_permitted(
        &evaluate(&format!("*** Add File: large.txt\n+{}", "x".repeat(13_000))),
        "codex",
    );
    assert_permitted(
        &evaluate("*** Update File: ROADMAP.md\n@@\n-Acme roadmap\n+Acme complete"),
        "codex",
    );
    for path in [
        checkout.join(".git/config"),
        root.join(".shield/config.yml"),
    ] {
        let value = evaluate(&format!(
            "{create}\n*** Add File: {}\n+Acme blocked",
            path.display()
        ));
        assert_eq!(denial_decision(&value), "deny", "{path:?}: {value}");
    }
}

#[cfg(unix)]
#[test]
fn patch_refusals_name_the_blocking_target_and_failed_verification() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(project.join("file"), "Acme ordinary file").unwrap();
    // A dangling grant fails root verification, even for a valid project path.
    let grant = root.join("grant");
    std::os::unix::fs::symlink(root.join("absent"), &grant).unwrap();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"write":[grant]}})
    .to_string();
    scoped_project_with_config(&project, &config);
    let patch = |body: &str| {
        tool(
            &project,
            "codex",
            "apply_patch",
            &json!({
                "command":format!("*** Begin Patch\n{body}\n*** End Patch")
            }),
        )
    };
    let target = patch("*** Add File: file/new.txt\n+Acme content");
    let grants = patch("*** Add File: new.txt\n+Acme content");
    for (value, path, cause) in [
        (target, "file/new.txt", "parent components are directories"),
        (grants, "new.txt", "configured access paths"),
    ] {
        assert_eq!(denial_decision(&value), "deny", "{value}");
        assert!(reason(&value).contains(&format!("`{path}`")), "{value}");
        assert!(reason(&value).contains(cause), "{value}");
        assert!(
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap()
                .contains(cause),
            "{value}"
        );
        assert!(!value.to_string().contains("Acme content"), "{value}");
    }
}

#[cfg(unix)]
#[test]
fn approved_external_workdirs_keep_launch_policy_and_path_permissions() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let root = parent.join("project");
    let read = parent.join("read");
    let write = parent.join("write");
    let foreign = parent.join("foreign");
    for path in [&root, &read, &write, &foreign] {
        fs::create_dir(path).unwrap();
        fs::write(path.join("note.txt"), "Acme note").unwrap();
    }
    let file = parent.join("single-file");
    fs::write(&file, "Acme file grant").unwrap();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"read":[read,file],"write":[write]}})
    .to_string();
    let context = scoped_project_with_config(&root, &config);
    // A command's workdir must not select this other enrollment's policy.
    let empty = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    review::mcp::initialize_fixture(&write, &empty);
    let escape = read.join("escape");
    std::os::unix::fs::symlink(&foreign, &escape).unwrap();
    let missing = write.join("missing");

    let decide = |agent: &str, cwd: &Path, command: &str| {
        let mut host = native_host(
            &root,
            agent,
            "PreToolUse",
            "Bash",
            &json!({"command":command}),
        );
        if agent == "codex" {
            host["tool_input"]["workdir"] = json!(cwd);
        } else {
            host["cwd"] = json!(cwd);
        }
        translate(&root, agent, &serde_json::to_vec(&host).unwrap())
    };
    for agent in ["codex", "claude"] {
        assert_permitted(&decide(agent, &write, "cat note.txt"), agent);
        for command in [
            "acme-denied",
            "cat ../foreign/note.txt",
            "printf x > .shield/config.yml",
        ] {
            let reply = native_shell_at(&context, &write, agent, command);
            assert_eq!(reply["decision"], "deny", "{agent} {command}: {reply}");
        }
        // A write root is the command's project location for project rules.
        assert_eq!(
            native_shell_at(&context, &write, agent, "acme-project-only")["decision"],
            "allow",
            "{agent}"
        );
        assert_eq!(
            native_shell_at(&context, &write, agent, "printf x > note.txt")["decision"],
            "allow"
        );
        // The command rule allows printf without a cwd or write predicate.
        assert_eq!(
            native_shell_at(&context, &read, agent, "printf x")["code"],
            "invalid-context"
        );
        assert_eq!(
            native_shell_at(&context, &write, agent, "printf x")["decision"],
            "allow"
        );
        for cwd in [&read, &foreign, &escape, &missing, &file] {
            let reply = decide(agent, cwd, "cat note.txt");
            assert_eq!(denial_decision(&reply), "deny", "{agent} {cwd:?}: {reply}");
            assert!(reason(&reply).contains("working directory"), "{reply}");
        }
    }
    let approval = |cwd: &Path| {
        let reply = permission(
            &root,
            "Bash",
            json!({"command":"cat note.txt","workdir":cwd}),
        );
        reply["hookSpecificOutput"]["decision"]["behavior"].clone()
    };
    assert_eq!(approval(&write), "allow");

    fs::write(
        root.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    for agent in ["codex", "claude"] {
        let reply = decide(agent, &write, "cat note.txt");
        assert_eq!(denial_decision(&reply), "deny", "{agent}: {reply}");
        assert!(reason(&reply).contains("working directory"), "{reply}");
    }
    assert_eq!(approval(&write), "deny");
}

#[cfg(unix)]
#[test]
fn a_deleted_working_folder_blocks_only_requests_that_depend_on_it() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let context = scoped_project(&root);
    fs::create_dir(root.join("app")).unwrap();
    fs::write(root.join("app/note.txt"), "Acme note").unwrap();
    let gone = root.join("worktree/deleted");
    let decide = |tool: &str, input: Value| {
        let mut host = native_host(&root, "claude", "PreToolUse", tool, &input);
        host["cwd"] = json!(gone);
        translate(&root, "claude", &serde_json::to_vec(&host).unwrap())
    };
    let shell = |command: String| decide("Bash", json!({"command":command}));
    let app = root.join("app");
    let app = app.to_str().unwrap();
    for command in [
        format!("cd '{app}' && cat note.txt"),
        format!("cd '{app}'; cat '{app}/note.txt'"),
        format!("cd '{app}'"),
    ] {
        assert_permitted(&shell(command), "claude");
    }
    let read = json!({"file_path":root.join("app/note.txt")});
    let send_read = |event_name: &str| {
        let event = find("claude").unwrap().event(event_name).unwrap();
        let mut host = native_host(&gone, "claude", event_name, "Read", &read);
        host["tool_use_id"] = json!("acme-deleted-read");
        translate_for(&root, "claude", event, &serde_json::to_vec(&host).unwrap())
    };
    assert_permitted(&send_read("PreToolUse"), "claude");
    send_read("PostToolUse");
    assert_joined(&context, "acme-deleted-read", "worktree/deleted");
    for command in [
        "cat note.txt".to_owned(),
        format!("cat '{app}/note.txt'"),
        "cd .. && cat note.txt".into(),
        format!("cd '{app}/missing' && cat note.txt"),
    ] {
        let reply = shell(command.clone());
        assert_eq!(denial_decision(&reply), "deny", "{command}: {reply}");
        let text = reply.to_string();
        assert!(text.contains("no longer exists"), "{command}: {reply}");
        assert!(text.contains(root.to_str().unwrap()), "{command}: {reply}");
        assert!(!text.contains("policy_propose"), "{command}: {reply}");
    }
    // A search without a path would run in the deleted folder.
    let search = |input: Value| decide("Grep", input);
    let reply = search(json!({"pattern":"Acme"}));
    assert!(reply.to_string().contains("no longer exists"), "{reply}");
    assert_permitted(&search(json!({"pattern":"Acme","path":app})), "claude");
    // The rest of the command keeps its own checks.
    let reply = shell(format!("cd '{app}' && acme-denied"));
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    assert!(!reply.to_string().contains("no longer exists"), "{reply}");
    let outside = json!({"file_path":"/acme-outside/note.txt","content":"x"});
    assert_eq!(denial_decision(&decide("Write", outside)), "deny");
}

#[cfg(unix)]
#[test]
fn deleted_folder_shell_completions_keep_joining_when_folders_change() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let context = scoped_project(&root);
    let app = root.join("app");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("note.txt"), "Acme note").unwrap();
    let send = |cwd: &Path, event_name: &str, tool_id: &str, command: &str| {
        let event = find("claude").unwrap().event(event_name).unwrap();
        let mut host = native_host(
            cwd,
            "claude",
            event_name,
            "Bash",
            &json!({"command": command}),
        );
        host["tool_use_id"] = json!(tool_id);
        translate_for(&root, "claude", event, &serde_json::to_vec(&host).unwrap())
    };

    // A command that deletes its own existing working folder still joins.
    let wt = root.join("wt");
    fs::create_dir(&wt).unwrap();
    let root_str = root.to_str().unwrap();
    let cmd = format!("cd '{root_str}' && cat app/note.txt");
    assert_permitted(
        &send(&wt, "PreToolUse", "acme-self-delete-shell", &cmd),
        "claude",
    );
    fs::remove_dir(&wt).unwrap();
    send(&wt, "PostToolUse", "acme-self-delete-shell", &cmd);
    assert_joined(&context, "acme-self-delete-shell", "wt");

    // From an already-deleted cwd, deleting the `cd` target before completion
    // still joins because history keeps the host-reported cwd.
    let gone = root.join("worktree/deleted");
    let ephemeral = root.join("ephemeral");
    fs::create_dir(&ephemeral).unwrap();
    let cmd = format!(
        "cd '{}' && cat '{}'",
        ephemeral.to_str().unwrap(),
        app.join("note.txt").to_str().unwrap()
    );
    assert_permitted(
        &send(&gone, "PreToolUse", "acme-deleted-target-shell", &cmd),
        "claude",
    );
    fs::remove_dir(&ephemeral).unwrap();
    send(&gone, "PostToolUse", "acme-deleted-target-shell", &cmd);
    assert_joined(&context, "acme-deleted-target-shell", "worktree/deleted");
}

#[cfg(unix)]
#[test]
fn working_folder_changes_keep_allowed_commands_allowed() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    scoped_project(&root);
    fs::create_dir_all(root.join("packages/app")).unwrap();
    fs::write(root.join("note.txt"), "Acme note").unwrap();
    fs::write(root.join("packages/app/item.txt"), "Acme item").unwrap();
    let decide = |cwd: &Path, command: &str| {
        let mut host = native_host(
            &root,
            "claude",
            "PreToolUse",
            "Bash",
            &json!({"command":command}),
        );
        host["cwd"] = json!(cwd);
        translate(&root, "claude", &serde_json::to_vec(&host).unwrap())
    };
    let app = root.join("packages/app");
    assert_permitted(&decide(&app, "cd ../.. && cat note.txt"), "claude");
    assert_permitted(
        &decide(
            &root,
            "printf x > new.txt && cd packages/app && cat item.txt",
        ),
        "claude",
    );
    // The host's spelling of a linked folder has another parent.
    std::os::unix::fs::symlink(&app, root.join("alias")).unwrap();
    let reply = decide(&root.join("alias"), "cd .. && cat note.txt");
    assert_ne!(denial_decision(&reply), "allow", "{reply}");
    // The folder is uncertain, not the file.
    let search = "cd packages/app && rg -n Acme item.txt";
    assert_permitted(
        &decide(&root, &format!("printf x > new.txt; {search}")),
        "claude",
    );
    let search = search.replace(" &&", ";");
    assert_permitted(
        &decide(&root, &format!("printf x > new.txt; {search}")),
        "claude",
    );
    // This path leaves the project only if the `cd` fails.
    assert_permitted(
        &decide(&root, "cd packages/app; cat ../../note.txt"),
        "claude",
    );
    let reply = decide(&root, "cd packages/app || cat ../../note.txt");
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    // A rule that requires a project folder also covers one that is missing.
    for (cwd, command) in [
        (&root, "cd packages/missing && acme-project-only run"),
        (&app, "cd packages/app && acme-project-only run"),
    ] {
        assert_permitted(&decide(cwd, command), "claude");
    }
    for command in [
        "cd packages/missing; acme-project-only run",
        "cd ../missing && acme-project-only run",
        "cd note.txt && acme-project-only run",
    ] {
        let reply = decide(&root, command);
        assert_ne!(denial_decision(&reply), "allow", "{command}: {reply}");
    }
    // An unresolved `cd` is described as a folder, not as a program.
    let reply = decide(&root, "cd \"-x\"");
    let text = reply.to_string();
    assert!(text.contains("folder Shield could not resolve"), "{reply}");
}

#[cfg(unix)]
#[test]
fn a_cd_to_a_missing_folder_names_the_folder_it_was_resolved_from() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    scoped_project(&root);
    let app = root.join("packages/app");
    fs::create_dir_all(&app).unwrap();
    fs::create_dir(root.join("docs")).unwrap();
    let decide = |command: &str| {
        let mut host = native_host(
            &root,
            "claude",
            "PreToolUse",
            "Bash",
            &json!({"command":command}),
        );
        host["cwd"] = json!(app);
        translate(&root, "claude", &serde_json::to_vec(&host).unwrap())
    };
    for (command, expected) in [
        ("cd packages/app; cat note.txt", "drop the `cd`".to_owned()),
        (
            "cd docs; cat note.txt",
            format!("Use `{}` instead", root.join("docs").display()),
        ),
        ("cd ../missing && cat note.txt", "does not exist".into()),
    ] {
        let reply = decide(command);
        assert_ne!(denial_decision(&reply), "allow", "{command}: {reply}");
        let text = reply.to_string();
        assert!(text.contains(&expected), "{command}: {reply}");
        assert!(text.contains(app.to_str().unwrap()), "{command}: {reply}");
    }
}

#[cfg(unix)]
#[test]
fn an_unresolved_cd_is_explained_beside_a_later_rules_own_guidance() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let rules = crate::policy::rules::document(&[json!({"id":"cat","decision":"allow",
        "conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}},
        "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},
        "on_unmet":{"decision":"ask","message":"Acme read guidance."}})])
    .unwrap()
    .to_string();
    let config = "schema_version: 1\npacks: []\nrules: rules.yml\n";
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    let text = shell_tool(&root, "claude", "cd ./missing; cat note.txt").to_string();
    assert!(text.contains("where that folder does not exist"), "{text}");
    assert!(text.contains(root.to_str().unwrap()), "{text}");
}

#[cfg(unix)]
#[test]
fn relative_cd_before_denied_read_allows_resolved_and_explains_unresolved() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let modules = root.join("packages/a/src/modules");
    let pages = root.join("packages/b/src/pages");
    fs::create_dir_all(&modules).unwrap();
    fs::create_dir_all(pages.join("two")).unwrap();
    for file in ["one.ts", "two/three.tsx", "two/four.tsx"] {
        fs::write(pages.join(file), "name(acme)\n").unwrap();
    }
    std::os::unix::fs::symlink(&modules, root.join("alias")).unwrap();
    let rules = crate::policy::rules::document(&[json!({
        "id":"read-grep","decision":"allow",
        "conditions":{"domain":"argv","executable":"grep","arguments":{"kind":"any"}},
        "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"}}}},
        "on_unmet":{"decision":"deny","message":"Search approved paths."}
    })])
    .unwrap()
    .to_string();
    let config = "schema_version: 1\npacks: []\nrules: rules.yml\n";
    let bundle = Bundle::capture(config, &[], Some(&rules)).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    let decide = |cwd: &Path, command: &str| {
        let mut host = native_host(
            &root,
            "claude",
            "PreToolUse",
            "Bash",
            &json!({"command": command}),
        );
        host["cwd"] = json!(cwd);
        translate(&root, "claude", &serde_json::to_vec(&host).unwrap())
    };
    let resolved = decide(
        &modules,
        "cd ../../../b/src/pages && grep -n \"name(\" -B4 -A14 one.ts two/three.tsx two/four.tsx",
    );
    assert_permitted(&resolved, "claude");

    // The agent is told which folder a missing target was resolved from.
    let resolved_from = format!(
        "resolved from `{}`, where that folder does not exist",
        modules.display()
    );
    let unresolved = "earlier `cd`";
    let search = "grep -n \"name(\"";
    let absolute = pages.join("one.ts").display().to_string();
    let alias = root.join("alias");
    for (cwd, folder, file, context) in [
        (&modules, "../../../missing", "one.ts", &*resolved_from),
        (&modules, "../../../missing", &absolute, &resolved_from),
        (&alias, "..", "one.ts", unresolved),
    ] {
        let command = format!("cd {folder} && {search} '{file}'");
        let reply = decide(cwd, &command);
        assert_eq!(denial_decision(&reply), "deny", "{command}: {reply}");
        let output = &reply["hookSpecificOutput"];
        let reason = output["permissionDecisionReason"]
            .as_str()
            .unwrap_or_default();
        for expected in ["`grep`", unresolved, "absolute paths"] {
            assert!(reason.contains(expected), "{command}: {reason}");
        }
        let text = output["additionalContext"].as_str().unwrap_or_default();
        assert!(text.contains(context), "{command}: {text}");
        for text in [reason, text] {
            assert!(!text.contains("verification failure"), "{command}: {text}");
        }
    }

    // A subshell `cd` does not affect the parent; an independent `env -C`
    // wrapper must not blame the subshell's `cd`.
    for command in [
        "env -C . grep -n \"name(\" one.ts",
        "(cd ./missing); env -C . grep -n \"name(\" one.ts",
    ] {
        let reply = decide(&pages, command);
        assert_eq!(denial_decision(&reply), "deny", "{command}: {reply}");
        let output = &reply["hookSpecificOutput"];
        for field in ["permissionDecisionReason", "additionalContext"] {
            let text = output[field].as_str().unwrap_or_default();
            assert!(
                text.contains("working directory is unknown"),
                "{command} {field}: {text}"
            );
            assert!(!text.contains("earlier `cd`"), "{command} {field}: {text}");
        }
    }

    // A foreign container command runs outside the host filesystem and must
    // not report a local unknown working directory.
    let foreign = decide(&pages, "docker exec acme grep -n \"name(\" /data/one.ts");
    assert_eq!(denial_decision(&foreign), "deny", "{foreign}");
    let output = &foreign["hookSpecificOutput"];
    for field in ["permissionDecisionReason", "additionalContext"] {
        let text = output[field].as_str().unwrap_or_default();
        assert!(
            !text.contains("working directory is unknown"),
            "{field}: {text}"
        );
        assert!(!text.contains("earlier `cd`"), "{field}: {text}");
    }
}

#[cfg(unix)]
#[test]
fn approved_nested_workdirs_keep_launch_policy_and_path_permissions() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let nested = root.join(".gate/worktrees/acme");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("note.txt"), "Acme note").unwrap();
    let context = scoped_project(&root);
    // A nested enrollment must neither supply policy nor defeat an explicit
    // write-root approval made under the launch enrollment.
    let empty = Bundle::capture("schema_version: 1\npacks: []\n", &[], None).unwrap();
    review::mcp::initialize_fixture(&nested, &empty);
    let decide = |command| native_shell_at(&context, &nested, "codex", command);
    assert_eq!(decide("cat note.txt")["code"], "invalid-context");
    let config = root.join(".shield/config.yml");
    for access in ["read", "write"] {
        fs::write(
            &config,
            json!({"schema_version":1,"packs":[],"rules":"rules.yml",
                "access_paths":{access:[nested]}})
            .to_string(),
        )
        .unwrap();
        if access == "read" {
            assert_eq!(decide("cat note.txt")["code"], "invalid-context");
            continue;
        }
        for command in ["cat note.txt", "printf x > note.txt", "acme-project-only"] {
            let reply = decide(command);
            assert_eq!(reply["decision"], "allow", "{command}: {reply}");
        }
        for command in ["acme-denied", "printf x > .shield/config.yml"] {
            let reply = decide(command);
            assert_eq!(reply["decision"], "deny", "{command}: {reply}");
        }
    }
    fs::write(config, "schema_version: 1\npacks: []\nrules: rules.yml\n").unwrap();
    assert_eq!(decide("cat note.txt")["code"], "invalid-context");
}

/// The nested folder exists inside the project, so its refusal says what the
/// folder is and which routes work, in the reply and in history.
#[cfg(unix)]
#[test]
fn a_nested_project_refusal_names_the_folder_and_its_recovery() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let root = fixture.path().canonicalize().unwrap();
    let nested = root.join(".gate/worktrees/acme");
    fs::create_dir_all(nested.join("src")).unwrap();
    let context = scoped_project(&root);
    fs::create_dir(nested.join(".shield")).unwrap();
    fs::write(
        nested.join(".shield/config.yml"),
        "schema_version: 1\npacks: []\n",
    )
    .unwrap();
    let mut host = native_host(
        &root,
        "codex",
        "PreToolUse",
        "Bash",
        &json!({"command":"cat note.txt"}),
    );
    host["tool_input"]["workdir"] = json!(nested.join("src"));
    let reply = translate(&root, "codex", &serde_json::to_vec(&host).unwrap());
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    let summary = "`.gate/worktrees/acme`, a separate Shield project inside this one";
    for part in [
        summary,
        "shield setup",
        "hub workspace create",
        "read access doesn't admit commands",
    ] {
        assert!(reason(&reply).contains(part), "{part}: {reply}");
    }
    assert!(!reply.to_string().contains("permitted context"), "{reply}");
    let entries = review::mcp::shown_history(&context, json!({"denied":true}));
    assert_eq!(entries[0]["code"], "invalid-context", "{entries:?}");
    let message = entries[0]["refusal"]["message"].as_str().unwrap();
    for part in [summary, "shield setup", "propose a write access path"] {
        assert!(message.contains(part), "{part}: {message}");
    }
}

#[cfg(unix)]
#[test]
fn commands_reaching_an_approved_write_root_name_the_working_recovery() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let root = parent.join("project");
    let write = parent.join("acme-registry");
    let read = parent.join("reference");
    for path in [&root, &write, &read] {
        fs::create_dir(path).unwrap();
    }
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.yml",
        "access_paths":{"read":[read],"write":[write]}})
    .to_string();
    let context = scoped_project_with_config(&root, &config);
    for adapter in crate::agents::ADAPTERS {
        let agent = adapter.spec().id;
        // Working in the write root decides the command like a project command;
        // a read root grants no command location.
        let enter = |folder: &Path| format!("cd '{}' && acme-project-only", folder.display());
        assert_eq!(
            native_shell_at(&context, &root, agent, &enter(&write))["decision"],
            "allow",
            "{agent}"
        );
        assert_eq!(
            native_shell_at(&context, &root, agent, &enter(&read))["decision"],
            "deny",
            "{agent}"
        );
        // A refusal naming the approved root offers no folder proposal, which
        // would fail as already present. An explicit Deny decides the command
        // the same way there, so it is not told to run from that folder.
        let named = shell_tool(&root, agent, &format!("acme-denied '{}'", write.display()));
        assert_eq!(denial_decision(&named), "deny", "{agent}: {named}");
        // Adapters place the denial text in different fields.
        let message = named.to_string();
        assert!(
            message.contains("already an approved write folder"),
            "{agent}: {named}"
        );
        assert!(!message.contains("cd '"), "{message}");
        assert!(!message.contains("outside-folder access"), "{message}");
        for command in [
            format!("acme-denied '{}'", read.display()),
            "acme-denied".to_owned(),
        ] {
            let reply = shell_tool(&root, agent, &command);
            assert_eq!(denial_decision(&reply), "deny", "{agent}: {reply}");
            let message = reply.to_string();
            assert!(!message.contains("approved write folder"), "{message}");
            assert!(message.contains("outside-folder access"), "{message}");
        }
    }
}

#[cfg(unix)]
#[test]
fn claude_approved_folder_fallback_denial_offers_recovery_without_persistent_cd() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let root = parent.join("project");
    let write = parent.join("acme-registry");
    for path in [&root, &write] {
        fs::create_dir(path).unwrap();
    }
    let pack = json!({
        "schema_version": 2,
        "kind": "pack",
        "id": "acme/fallback",
        "version": "1.0.0",
        "description": "Acme fallback fixture",
        "license": "MIT",
        "maintainers": ["Acme"],
        "engines": {"shield": env!("CARGO_PKG_VERSION")},
        "capabilities": ["argument-rules-v1", "fallback-rules-v1", "location-v1", "structured-rules-v1"],
        "rules": [
            {
                "id": "npm-test",
                "decision": "allow",
                "reason": "Run project npm test.",
                "conditions": {
                    "domain": "argv",
                    "executable": "npm",
                    "arguments": {"kind": "exact", "values": ["test"]},
                    "cwd": {"within": {"root": "project"}}
                }
            },
            {
                "id": "unclassified-argv",
                "decision": "deny",
                "fallback": true,
                "reason": "No rule classifies this form.",
                "conditions": {"domain": "argv", "executable": {"one_of": ["npm", "git"]}, "arguments": {"kind": "any"}}
            }
        ]
    })
    .to_string();
    let config = json!({
        "schema_version": 1,
        "packs": [{"id": "acme/fallback", "version": "1.0.0", "path": "fallback.yml"}],
        "access_paths": {"write": [write]}
    })
    .to_string();
    let bundle = Bundle::capture(&config, &[pack], None).unwrap();
    review::mcp::initialize_fixture(&root, &bundle);
    let reply = shell_tool(
        &root,
        "claude",
        &format!("npm --prefix '{}' test", write.display()),
    );
    assert_eq!(denial_decision(&reply), "deny", "{reply}");
    let context = reply["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap_or_default();
    assert!(
        context.contains("already an approved write folder"),
        "{context}"
    );
    assert!(
        context.contains(&format!("cd '{}' &&", write.display())),
        "{context}"
    );
    assert!(context.contains("/add-dir"), "{context}");
    assert!(context.contains("working directory"), "{context}");
    assert!(context.contains("declared directory option"), "{context}");
    assert!(!context.contains("after `cd"), "{context}");

    // Both offered recoveries actually pass under the same policy: same-call
    // `cd '<folder>' && npm test`, and running `npm test` with `cwd = <folder>`.
    assert_permitted(
        &shell_tool(
            &root,
            "claude",
            &format!("cd '{}' && npm test", write.display()),
        ),
        "claude",
    );
    let mut host = native_host(
        &root,
        "claude",
        "PreToolUse",
        "Bash",
        &json!({"command": "npm test"}),
    );
    host["cwd"] = json!(write);
    let in_approved = translate(&root, "claude", &serde_json::to_vec(&host).unwrap());
    assert_permitted(&in_approved, "claude");
}

#[test]
fn working_files_default_temporary_and_skill_access_reaches_all_native_adapters() {
    let environment = assert_fs::TempDir::new().unwrap();
    let root = environment.path().canonicalize().unwrap();
    // Each child owns fresh home/configuration state, including its symlinks.
    for overrides in [true, false] {
        let home = root.join(if overrides {
            "overridden-home"
        } else {
            "default-home"
        });
        let scratch = if cfg!(windows) {
            home.join("AppData/Local/Temp")
        } else {
            root.join("scratch")
        };
        let claude = home.join("claude-config");
        let codex = home.join("codex-config");
        for path in [
            &home,
            &scratch,
            &claude,
            &codex,
            &home.join(".codex"),
            &home.join(".claude"),
        ] {
            fs::create_dir_all(path).unwrap();
        }
        // Do not mutate process-wide environment while other Rust tests run.
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "agents::hook::tests::working_files::default_temporary_access_fixture",
                "--ignored",
                "--nocapture",
            ])
            .env_clear()
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env("TMPDIR", &scratch)
            .env("TMP", &scratch)
            .env("TEMP", &scratch);
        if overrides {
            command
                .env("CLAUDE_CONFIG_DIR", &claude)
                .env("CODEX_HOME", &codex)
                .env("GEMINI_CLI_HOME", scratch.join("gemini-home"));
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "overrides={overrides}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

#[test]
#[ignore = "run by the parent test with an isolated native environment"]
fn default_temporary_access_fixture() {
    temporary_release_preview_matches_the_hook();
    if cfg!(unix) {
        sensitive_read_preview_matches_the_hook();
    }
    let root = assert_fs::TempDir::new().unwrap();
    let context = scoped_project(root.path());
    let root = Path::new(&context.project_root);
    let temp = assert_fs::TempDir::new().unwrap();
    let file = temp.path().join("arbitrary-existing.output");
    let new_file = temp.path().join("new-unowned-name");
    fs::write(&file, "acme").unwrap();
    let state = fs::read(root.join(".shield/state/state.json")).unwrap();
    for agent in ["claude", "codex"] {
        let sources = [
            format!("cat '{}'", file.display()),
            format!(
                "printf acme > '{}'",
                temp.path().join("new-unowned-name").display()
            ),
        ];
        let input = |write: bool, path: &Path| {
            let (tool, input) = if write {
                (
                    "apply_patch",
                    json!({"command":format!("*** Begin Patch\n*** Add File: {}\n+Acme\n*** End Patch",path.display())}),
                )
            } else {
                ("view_image", json!({"path":path}))
            };
            let host = json!({"hook_event_name":"PreToolUse","tool_name":tool,"tool_use_id":"acme-native-file","tool_input":input,"cwd":root,"session_id":"acme-session"});
            translate_for(
                root,
                agent,
                Event::Before,
                &serde_json::to_vec(&host).unwrap(),
            )
        };
        for (write, source) in sources.iter().enumerate() {
            let value = if cfg!(windows) && agent == "codex" {
                input(write == 1, if write == 0 { &file } else { &new_file })
            } else {
                call(root, agent, source)
            };
            assert_ne!(
                value["hookSpecificOutput"]["permissionDecision"], "deny",
                "{agent}: {value}"
            );
            assert_ne!(
                value["hookSpecificOutput"]["permissionDecision"], "ask",
                "{agent}: {value}"
            );
        }
        assert_eq!(
            call(root, agent, "acme-denied /tmp/acme")["hookSpecificOutput"]["permissionDecision"],
            "deny"
        );
        check_temporary_and_protected_shield_writes(root, temp.path(), agent, &input);
    }
    // Refusals store requests for in-session approval; nothing else changes.
    let without_requests = |bytes: &[u8]| {
        let mut state: Value = serde_json::from_slice(bytes).unwrap();
        let fields = state.as_object_mut().unwrap();
        fields.remove("hook_requests");
        fields.remove("sequence");
        state
    };
    assert_eq!(
        without_requests(&fs::read(root.join(".shield/state/state.json")).unwrap()),
        without_requests(&state)
    );
    assert!(!temp.path().join("new-unowned-name").exists());
    if cfg!(unix) {
        check_home_shortcut(root);
    }
    check_skill_access(root);
    check_claude_memory_access(root);
    check_codex_plugin_and_memory_access(root);
    check_google_skill_access(root);
    check_google_session_access(root);
    check_antigravity_runtime_access(root);
}

fn check_temporary_and_protected_shield_writes(
    root: &Path,
    temp: &Path,
    agent: &str,
    input: &dyn Fn(bool, &Path) -> Value,
) {
    let write_to = |path: &Path| {
        if cfg!(windows) && agent == "codex" {
            input(true, path)
        } else {
            call(root, agent, &format!("printf acme > '{}'", path.display()))
        }
    };
    let home = PathBuf::from(
        std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .unwrap(),
    );
    for protected in [
        root.join(".shield/state/state.json"),
        root.join(".shield/review/state.json"),
        home.join(".shield/state/state.json"),
    ] {
        let value = write_to(&protected);
        assert_eq!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{protected:?}: {value}"
        );
    }
    // A throwaway `.shield` inside a verified temporary root outside the
    // enrolled project follows ordinary policy for that write root.
    for state in [".shield/state/state.json", ".shield/review/state.json"] {
        let temporary_state = temp.join(state);
        let value = write_to(&temporary_state);
        assert_ne!(
            value["hookSpecificOutput"]["permissionDecision"], "deny",
            "{temporary_state:?}: {value}"
        );
        assert_ne!(
            value["hookSpecificOutput"]["permissionDecision"], "ask",
            "{temporary_state:?}: {value}"
        );
    }
}

/// Hooks know the shell's home, so a shortcut to a folder outside the project
/// is refused for that folder and not as a command Shield cannot read.
fn check_home_shortcut(project: &Path) {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let folder = home.join("unapproved");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("file"), "acme").unwrap();
    for agent in ["claude", "codex"] {
        let absolute = call(project, agent, &format!("cat '{}/file'", folder.display()));
        let shortcut = call(project, agent, "cat ~/unapproved/file");
        let reason = |value: &Value| {
            value["hookSpecificOutput"]["permissionDecisionReason"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };
        assert_eq!(denial_decision(&shortcut), "deny", "{agent}: {shortcut}");
        assert_eq!(reason(&shortcut), reason(&absolute), "{agent}");
    }
}

fn temporary_release_preview_matches_the_hook() {
    let project = assert_fs::TempDir::new().unwrap();
    let grammar = json!({"kind":"options","prefix":["-B","tools/package.py","build"],"flags":[],
        "values":[{"name":"--output","repeat":"forbid"}],"require_all":["--output"],"operands":false});
    let rule = json!({"id":"package-acme","decision":"allow","trust_execution":true,
        "conditions":{"domain":"argv","executable":"python3","cwd":{"exact":{"root":"project"}},"arguments":grammar},
        "requirements":{"argument_paths":{"grammar":grammar,"options":{
            "--output":{"path":{"exact":{"root":"write","path":"acme-release-output"}}}}}},
        "on_unmet":{"decision":"ask"},"agents":{"codex":{"prefixes":[["python3","-B","tools/package.py","build"]]}}});
    let rules = crate::policy::rules::document(&[rule]).unwrap().to_string();
    let bundle = Bundle::capture(
        r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
        &[],
        Some(&rules),
    )
    .unwrap();
    let mut context = review::mcp::initialize_fixture(project.path(), &bundle);
    let root = PathBuf::from(&context.project_root);
    context.surface = "mcp".into();
    context.agent = Some("codex".into());
    let connection = review::mcp::Connection::new("temporary-release-acme".into());
    let source = |output: &Path| {
        format!(
            "python3 -B tools/package.py build --output '{}'",
            output.display()
        )
    };
    let valid = source(&std::env::temp_dir().join("acme-release-output"));
    let untrusted = std::env::home_dir().unwrap();
    let preview = |context: &review::Context, source: &str| {
        review::mcp::call(
            context,
            &connection,
            "policy_evaluate",
            &json!({
                "input":{"kind":"shell","dialect":"posix","source":source,"original_input":{}},
                "context":{"cwd":root,"environment":{"TMPDIR":untrusted}}
            }),
            &|| Ok(()),
        )
    };
    let response = preview(&context, &valid);
    assert_eq!(response["data"]["decision"], "allow", "{response}");
    assert_eq!(response["data"]["temporary_roots_observed"], true);
    assert!(response["data"]["approval_request_id"].is_null());

    // The hook classifies the invocation without launching the interpreter.
    let native = shell_tool(&root, "codex", &valid);
    if cfg!(windows) {
        assert_unsupported_shell(&native);
    } else {
        assert_ne!(denial_decision(&native), "deny", "{native}");
        assert_ne!(denial_decision(&native), "ask", "{native}");
    }
    let forged = preview(&context, &source(&untrusted.join("acme-release-output")));
    assert_eq!(forged["data"]["decision"], "ask", "{forged}");

    context.agent = None;
    context.client = Some("codex".into());
    let unenrolled = preview(&context, &valid);
    assert_eq!(unenrolled["data"]["decision"], "ask", "{unenrolled}");
    assert_eq!(unenrolled["data"]["temporary_roots_observed"], false);
}

/// A rule that allows every `cat` leaves the agent's own settings to a person,
/// and the preview says so instead of reporting the rule's Allow.
fn sensitive_read_preview_matches_the_hook() {
    let project = assert_fs::TempDir::new().unwrap();
    let rule = json!({"id":"read-anything","decision":"allow",
        "conditions":{"domain":"argv","executable":"cat","arguments":{"kind":"any"}}});
    let rules = crate::policy::rules::document(&[rule]).unwrap().to_string();
    let bundle = Bundle::capture(
        r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#,
        &[],
        Some(&rules),
    )
    .unwrap();
    let mut context = review::mcp::initialize_fixture(project.path(), &bundle);
    let root = PathBuf::from(&context.project_root);
    fs::write(root.join("notes.txt"), "acme").unwrap();
    let config =
        crate::agents::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude").unwrap();
    fs::create_dir_all(config.join("skills/acme")).unwrap();
    let settings = config.join("settings.json");
    let skill = config.join("skills/acme/SKILL.md");
    for path in [&settings, &skill] {
        fs::write(path, "{}").unwrap();
    }
    let connection = review::mcp::Connection::new("sensitive-read-acme".into());
    for (path, decision, code) in [
        (settings, "ask", json!("sensitive-read")),
        (skill, "allow", Value::Null),
        (root.join("notes.txt"), "allow", Value::Null),
    ] {
        let source = format!("cat '{}'", path.display());
        // The hook decides the same before the project records its agent.
        for (agent, declared) in [(Some("claude"), None), (None, Some("claude-code"))] {
            context.agent = agent.map(str::to_owned);
            context.declared_agent = declared.map(str::to_owned);
            let preview = review::mcp::call(
                &context,
                &connection,
                "policy_evaluate",
                &json!({"input":{"kind":"shell","dialect":"bash","source":source,"original_input":{}},
                    "context":{"cwd":root,"environment":{}}}),
                &|| Ok(()),
            );
            assert_eq!(preview["data"]["decision"], decision, "{source}: {preview}");
            assert_eq!(preview["data"]["protection"]["code"], code, "{preview}");
        }
        let hook = shell_tool(&root, "claude", &source);
        let hook = denial_decision(&hook)
            .as_str()
            .unwrap_or("allow")
            .to_owned();
        assert_eq!(hook, decision, "{source}");
    }
}

fn check_google_session_access(project: &Path) {
    let session = "12345678-acme";
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let gemini = crate::agents::working_files::configuration("GEMINI_CLI_HOME", "")
        .unwrap()
        .join(".gemini");
    let temporary = gemini.join("tmp/acme");
    let agy = home.join(".gemini/antigravity-cli/brain").join(session);
    let transcript = temporary.join("chats/session-2026-11-05T00-00-12345678.jsonl");
    let agy_transcript = agy.join(".system_generated/logs/transcript_full.jsonl");
    for path in [
        temporary.join(session),
        temporary.join("chats"),
        temporary.join("other-session"),
        agy.join(".system_generated/logs"),
        agy.parent().unwrap().join("other-session"),
    ] {
        fs::create_dir_all(path).unwrap();
    }
    fs::write(temporary.join(".project_root"), project.to_str().unwrap()).unwrap();
    for path in [&transcript, &agy_transcript] {
        fs::write(path, "Acme transcript").unwrap();
    }
    for (agent, own, sibling) in [
        (
            "gemini",
            temporary.join(session),
            temporary.join("other-session"),
        ),
        (
            "agy",
            agy.clone(),
            agy.parent().unwrap().join("other-session"),
        ),
    ] {
        let file = own.join("output.txt");
        let foreign = sibling.join("output.txt");
        fs::write(&file, "Acme output").unwrap();
        fs::write(&foreign, "Other output").unwrap();
        let read = |path: &Path, write: bool, spoof: bool| {
            let host = if agent == "gemini" {
                json!({"hook_event_name":"BeforeTool","session_id":if spoof {"87654321-other"} else {session},"cwd":project,"transcript_path":transcript,"tool_name":if write {"write_file"} else {"read_file"},"tool_input":{"file_path":path,"content":"Acme"}})
            } else {
                json!({"conversationId":if spoof {"87654321-other"} else {session},"workspacePaths":[project],"stepIdx":2,"artifactDirectoryPath":agy,"transcriptPath":agy_transcript,"toolCall":{"name":if write {"write_file"} else {"read_file"},"args":{"Path":path,"Content":"Acme"}}})
            };
            if !spoof {
                let scope = find(agent).unwrap().working_files(&host, project);
                assert!(
                    scope.read.contains(&own),
                    "{agent}: missing session scope: {scope:?}"
                );
            }
            translate_for(
                project,
                agent,
                Event::Before,
                &serde_json::to_vec(&host).unwrap(),
            )
        };
        let allowed = if agent == "agy" {
            "auto_approve"
        } else {
            "allow"
        };
        let value = read(&file, false, false);
        assert_eq!(value["decision"], allowed, "{agent}: {value}");
        assert_ne!(read(&foreign, false, false)["decision"], allowed, "{agent}");
        assert_eq!(read(&file, true, false)["decision"], "deny", "{agent}");
        assert_ne!(read(&file, false, true)["decision"], allowed, "{agent}");
        #[cfg(unix)]
        {
            let link = own.join("foreign-link");
            std::os::unix::fs::symlink(&foreign, &link).unwrap();
            assert_ne!(read(&link, false, false)["decision"], allowed, "{agent}");
        }
    }
}

/// Antigravity's agent keeps scratch files in its conversation folder and reads
/// the MCP tool schemas the host writes. Neither opens the files beside it.
fn check_antigravity_runtime_access(project: &Path) {
    let cli = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".gemini/antigravity-cli");
    let session = "acme-scratch-session";
    let own = cli.join("brain").join(session);
    let other = cli.join("brain/acme-other-session/scratch");
    let schemas = cli.join("mcp/acme");
    let transcript = own.join(".system_generated/logs/transcript_full.jsonl");
    for folder in [&own.join(".system_generated/logs"), &other] {
        fs::create_dir_all(folder).unwrap();
    }
    let host = |project: &Path, conversation: &str, tool: &str, args: Value| json!({"conversationId":conversation,"workspacePaths":[project],"stepIdx":2,"artifactDirectoryPath":own,"transcriptPath":transcript,"toolCall":{"name":tool,"args":args}});
    let decide_in = |project: &Path, conversation: &str, tool: &str, args: Value| {
        translate_for(
            project,
            "agy",
            Event::Before,
            &serde_json::to_vec(&host(project, conversation, tool, args)).unwrap(),
        )
    };
    let decide = |tool: &str, args: Value| decide_in(project, session, tool, args);
    let read = |path: &Path| decide("read_file", json!({"Path":path}));
    let write = |path: &Path| decide("write_file", json!({"Path":path,"Content":"Acme"}));
    let shell = |source: &str| decide("run_command", json!({"CommandLine":source}));
    let approved = |value: Value| assert_eq!(value["decision"], "auto_approve", "{value}");
    let denied = |value: Value| assert_eq!(value["decision"], "deny", "{value}");

    // Neither folder may exist before the first request.
    let scratch = own.join("scratch");
    let note = scratch.join("note.md");
    let schema = schemas.join("acme_search.json");
    approved(write(&note));
    denied(read(&schema));
    if !cfg!(windows) {
        approved(shell(&format!("mkdir -p '{}'", scratch.display())));
    }
    fs::create_dir(&scratch).unwrap();
    fs::create_dir_all(&schemas).unwrap();
    for file in [&note, &own.join("plan.md"), &other.join("note.md")] {
        fs::write(file, "Acme note").unwrap();
    }
    approved(read(&note));
    approved(write(&note));
    approved(write(&scratch.join("build/check.sh")));
    for path in [
        own.join("plan.md"),
        transcript.clone(),
        other.join("note.md"),
        cli.join("settings.json"),
    ] {
        denied(write(&path));
    }
    denied(read(&other.join("note.md")));
    // A conversation that doesn't match its artifact folder has no scratch.
    denied(decide_in(
        project,
        "acme-other-session",
        "write_file",
        json!({"Path":note,"Content":"Acme"}),
    ));

    let settings = cli.parent().unwrap().join("config/mcp_config.json");
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    for file in [&schema, &settings] {
        fs::write(file, "{}").unwrap();
    }
    approved(read(&schema));
    approved(decide("list_dir", json!({"DirectoryPath":schemas})));
    denied(write(&schema));
    denied(write(&schemas.join("acme_new.json")));
    denied(read(&settings));

    let skill = check_antigravity_builtin_skills(&cli, &decide);

    // Only Antigravity's adapter supplies these folders.
    let request = host(project, session, "read_file", json!({"Path":schema}));
    for agent in ["claude", "codex", "gemini"] {
        let scope = find(agent).unwrap().working_files(&request, project);
        assert!(
            !scope.roots(true).any(|root| [&note, &schema, &skill]
                .iter()
                .any(|path| path.starts_with(root))),
            "{agent}: {scope:?}"
        );
    }
    check_antigravity_folder_access(&[&schema, &skill], &note, &decide_in, session);
    check_antigravity_session_temp_predicate(&note, &other, &decide_in, session);

    if !cfg!(windows) {
        check_antigravity_shell_access(&schema, &note, &shell);
    }
    #[cfg(unix)]
    {
        // A link in place of either folder gives no access to its target.
        fs::remove_dir_all(&scratch).unwrap();
        std::os::unix::fs::symlink(&other, &scratch).unwrap();
        denied(write(&note));
        denied(shell(&format!("mkdir -p '{}'", scratch.display())));
        let moved = cli.join("moved-mcp");
        fs::rename(cli.join("mcp"), &moved).unwrap();
        std::os::unix::fs::symlink(&moved, cli.join("mcp")).unwrap();
        denied(read(&schema));
    }
}

/// The CLI ships skills that the agent reads and never changes.
fn check_antigravity_builtin_skills(cli: &Path, decide: &dyn Fn(&str, Value) -> Value) -> PathBuf {
    let builtin = cli.join("builtin/skills");
    let skill = builtin.join("acme-guide/SKILL.md");
    let beside = cli.join("builtin/state.json");
    let check = |tool: &str, args: Value, decision: &str| {
        let value = decide(tool, args);
        assert_eq!(value["decision"], decision, "{tool}: {value}");
    };
    let read = |path: &Path, decision| check("read_file", json!({"Path":path}), decision);
    read(&skill, "deny");
    fs::create_dir_all(skill.parent().unwrap()).unwrap();
    for file in [&skill, &beside] {
        fs::write(file, "Acme guide").unwrap();
    }
    read(&skill, "auto_approve");
    read(&beside, "deny");
    check("list_dir", json!({"DirectoryPath":builtin}), "auto_approve");
    if !cfg!(windows) {
        let source = format!("cat '{}'", skill.display());
        check("run_command", json!({"CommandLine":source}), "auto_approve");
    }
    for path in [&skill, &builtin.join("acme-new/SKILL.md")] {
        check("write_file", json!({"Path":path,"Content":"Acme"}), "deny");
    }
    #[cfg(unix)]
    {
        // A link in place of the folder gives no access to its target.
        let moved = cli.join("moved-skills");
        fs::rename(&builtin, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &builtin).unwrap();
        read(&skill, "deny");
        fs::remove_file(&builtin).unwrap();
        fs::rename(&moved, &builtin).unwrap();
    }
    skill
}

/// Shell commands reach the same folders as the file tools.
fn check_antigravity_shell_access(schema: &Path, note: &Path, shell: &dyn Fn(&str) -> Value) {
    let scratch = note.parent().unwrap();
    let conversation = scratch.parent().unwrap();
    let output = scratch.join("out.txt");
    for (source, decision) in [
        (format!("cat '{}'", schema.display()), "auto_approve"),
        (
            format!("printf Acme > '{}'", output.display()),
            "auto_approve",
        ),
        // The fixture has no `rm` rule, so removing a scratch file asks. The
        // folder itself and the conversation around it are refused.
        (format!("rm '{}'", note.display()), "force_ask"),
        (format!("rm -r '{}'", scratch.display()), "deny"),
        (format!("rm -r '{}'", conversation.display()), "deny"),
        // Creating the folder again changes nothing. A mode would change it,
        // and the folders beside it belong to the host.
        (format!("mkdir -p '{}'", scratch.display()), "auto_approve"),
        (
            format!("mkdir -p '{}'", scratch.join("build/out").display()),
            "auto_approve",
        ),
        (format!("mkdir -m 777 '{}'", scratch.display()), "deny"),
        (
            format!("mkdir '{}'", conversation.join("acme").display()),
            "deny",
        ),
    ] {
        let value = shell(&source);
        assert_eq!(value["decision"], decision, "{source}: {value}");
    }
    // Changing the folder itself says to use the files inside it.
    let root = shell(&format!("touch '{}'", scratch.display()));
    assert_eq!(root["decision"], "deny", "{root}");
    assert!(
        root["reason"]
            .as_str()
            .unwrap()
            .contains("Use files and subdirectories inside it"),
        "{root}"
    );
}

/// With access lists deciding, changes inside scratch need no rule, and a
/// policy preview reads the same host-maintained files as the hook.
fn check_antigravity_folder_access(
    host_files: &[&Path],
    note: &Path,
    decide_in: &dyn Fn(&Path, &str, &str, Value) -> Value,
    session: &str,
) {
    let project = assert_fs::TempDir::new().unwrap();
    let mut context = scoped_project_with_config(
        project.path(),
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
    );
    context.surface = "mcp".into();
    context.agent = Some("agy".into());
    let root = PathBuf::from(&context.project_root);
    let mut requests = vec![("write_file", json!({"Path":note,"Content":"Acme"}))];
    for path in host_files {
        requests.push(("read_file", json!({"Path":path})));
    }
    if !cfg!(windows) {
        for source in [
            format!("rm '{}'", note.display()),
            format!("mkdir -p '{}'", note.parent().unwrap().display()),
        ] {
            requests.push(("run_command", json!({"CommandLine":source})));
        }
    }
    for (tool, args) in requests {
        let value = decide_in(&root, session, tool, args);
        assert_eq!(value["decision"], "auto_approve", "{tool}: {value}");
    }

    let connection = review::mcp::Connection::new("antigravity-schema-acme".into());
    // A preview knows no conversation, so it has no scratch folder.
    let readable = host_files.iter().map(|path| (*path, "allow"));
    for (path, decision) in readable.chain([(note, "deny")]) {
        let preview = review::mcp::call(
            &context,
            &connection,
            "policy_evaluate",
            &json!({"input":{"kind":"file","action":"read","sources":[path],"recursive":false,
                    "destination":null,"original_input":{}},
                "context":{"cwd":root,"environment":{}}}),
            &|| Ok(()),
        );
        assert_eq!(preview["data"]["decision"], decision, "{path:?}: {preview}");
    }
}

/// Antigravity's verified scratch folder satisfies `accept: verified_session_temp`,
/// while shared temp, sibling sessions, and offline previews do not.
fn check_antigravity_session_temp_predicate(
    note: &Path,
    other_scratch: &Path,
    decide_in: &dyn Fn(&Path, &str, &str, Value) -> Value,
    session: &str,
) {
    let project = assert_fs::TempDir::new().unwrap();
    let shared_dir = assert_fs::TempDir::new().unwrap();
    let scratch = note.parent().unwrap();
    let project_cfg = project.path().join("vitest.config.mjs");
    let session_cfg = scratch.join("vitest.config.mjs");
    let sibling_cfg = other_scratch.join("vitest.config.mjs");
    let shared_tmp = shared_dir.path().join("vitest.config.mjs");
    for file in [&project_cfg, &session_cfg, &sibling_cfg, &shared_tmp] {
        fs::write(file, "export default {};\n").unwrap();
    }
    let grammar = json!({
        "kind": "options",
        "prefix": ["test"],
        "flags": [],
        "values": ["--config"],
        "operands": true
    });
    let rule = json!({
        "id": "yarn-test-config",
        "decision": "allow",
        "conditions": {
            "domain": "argv",
            "executable": "yarn",
            "arguments": grammar
        },
        "requirements": {
            "argument_paths": {
                "grammar": grammar,
                "options": {
                    "--config": {
                        "path": {"within": {"root": "project"}},
                        "kind": "file",
                        "accept": "verified_session_temp"
                    }
                }
            }
        },
        "on_unmet": {"decision": "ask"}
    });
    let mut context = scoped_project_with_config(
        project.path(),
        "schema_version: 2\npacks: []\nrules: rules.yml\n",
    );
    fs::write(
        project.path().join(".shield/rules.yml"),
        crate::policy::rules::document(&[rule]).unwrap().to_string(),
    )
    .unwrap();
    context.surface = "mcp".into();
    context.agent = Some("agy".into());
    let root = PathBuf::from(&context.project_root);

    if !cfg!(windows) {
        let run = |cfg: &Path| {
            decide_in(
                &root,
                session,
                "run_command",
                json!({"CommandLine": format!("yarn test --config '{}'", cfg.display())}),
            )
        };
        assert_eq!(run(&project_cfg)["decision"], "auto_approve");
        assert_eq!(run(&session_cfg)["decision"], "auto_approve");
        assert_eq!(run(&shared_tmp)["decision"], "force_ask");
        // Another session's scratch lies inside protected `~/.gemini`.
        assert_eq!(run(&sibling_cfg)["decision"], "deny");
    }

    // Offline preview has no verified session-temp root: project config allows,
    // session scratch and shared temp ask.
    let connection = review::mcp::Connection::new("antigravity-session-temp-acme".into());
    for (cfg, expected) in [
        (&project_cfg, "allow"),
        (&session_cfg, "ask"),
        (&shared_tmp, "ask"),
    ] {
        let preview = review::mcp::call(
            &context,
            &connection,
            "policy_evaluate",
            &json!({
                "input": {
                    "kind": "argv",
                    "executable": "yarn",
                    "arguments": ["test", "--config", cfg],
                    "original_input": {}
                },
                "context": {"cwd": root, "environment": {}}
            }),
            &|| Ok(()),
        );
        assert_eq!(preview["data"]["decision"], expected, "{cfg:?}: {preview}");
    }
}

fn check_google_skill_access(project: &Path) {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let gemini_home = crate::agents::working_files::configuration("GEMINI_CLI_HOME", "").unwrap();
    let gemini = gemini_home.join(".gemini");
    let agy = home.join(".gemini");
    for config in [&gemini, &agy] {
        fs::create_dir_all(config).unwrap();
        fs::write(config.join("credentials.json"), "Acme fixture").unwrap();
    }
    let candidates = [
        ("gemini", gemini.join("skills")),
        ("gemini", gemini_home.join(".agents/skills")),
        ("gemini", project.join(".gemini/skills")),
        ("agy", agy.join("config/skills")),
        ("agy", agy.join("antigravity-cli/skills")),
        ("agy", agy.join("skills")),
        ("agy", project.join(".agents/skills")),
    ];
    for (agent, library) in candidates {
        let allowed = if agent == "agy" {
            "auto_approve"
        } else {
            "allow"
        };
        fs::create_dir_all(library.join("acme")).unwrap();
        let skill = library.join("acme/SKILL.md");
        fs::write(&skill, "Acme skill fixture").unwrap();
        let native = |path: &Path, write: bool| {
            let host = if agent == "gemini" {
                json!({"hook_event_name":"BeforeTool","session_id":"acme-session","cwd":project,
                    "tool_name":if write {"write_file"} else {"read_file"},"tool_input":{"file_path":path,"content":"Acme"}})
            } else {
                json!({"conversationId":"acme-session","workspacePaths":[project],"stepIdx":2,
                    "toolCall":{"name":if write {"write_to_file"} else {"read_file"},"args":if write {json!({"TargetFile":path,"CodeContent":"Acme"})} else {json!({"Path":path})}}})
            };
            translate_for(
                project,
                agent,
                Event::Before,
                &serde_json::to_vec(&host).unwrap(),
            )
        };
        let read = native(&skill, false);
        assert_eq!(read["decision"], allowed, "{agent} {library:?}: {read}");
        if !cfg!(windows) {
            for source in [
                format!("cat '{}'", skill.display()),
                format!("rg --files '{}'", library.display()),
            ] {
                let host = if agent == "gemini" {
                    json!({"hook_event_name":"BeforeTool","session_id":"acme-session","cwd":project,"tool_name":"run_shell_command","tool_input":{"command":source,"dir_path":project}})
                } else {
                    json!({"conversationId":"acme-session","workspacePaths":[project],"stepIdx":2,"toolCall":{"name":"run_command","args":{"CommandLine":source}}})
                };
                let value = translate_for(
                    project,
                    agent,
                    Event::Before,
                    &serde_json::to_vec(&host).unwrap(),
                );
                assert_eq!(value["decision"], allowed, "{agent} {library:?}: {value}");
            }
        }
        let write = native(&skill, true);
        assert_eq!(write["decision"], allowed, "{agent} {library:?}: {write}");
        let config = if agent == "gemini" { &gemini } else { &agy };
        assert_eq!(
            native(&config.join("credentials.json"), false)["decision"],
            if config.starts_with(std::env::temp_dir()) {
                "ask"
            } else {
                "deny"
            }
        );
        let foreign = crate::agents::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude")
            .unwrap()
            .join("skills/acme/SKILL.md");
        assert_eq!(native(&foreign, false)["decision"], "deny");
    }
}

/// Runs only in the child with isolated HOME and agent configuration overrides.
fn check_skill_access(project: &Path) {
    let codex = crate::agents::working_files::configuration("CODEX_HOME", ".codex").unwrap();
    let claude =
        crate::agents::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude").unwrap();
    let shared = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".agents/skills");
    for config in [&codex, &claude] {
        fs::write(config.join("credentials.json"), "Acme fixture").unwrap();
    }
    for (agent, config) in [("codex", &codex), ("claude", &claude)] {
        let path = config.join("skills/new/SKILL.md");
        let value = if agent == "codex" {
            tool(
                project,
                agent,
                "apply_patch",
                &json!({"command":format!("*** Begin Patch\n*** Add File: {}\n+Acme workflow\n*** End Patch",path.display())}),
            )
        } else {
            tool(
                project,
                agent,
                "Write",
                &json!({"file_path":path,"content":"Acme workflow"}),
            )
        };
        assert_permitted(&value, agent);
    }
    let roots = [
        codex.join("skills"),
        claude.join("skills"),
        shared.clone(),
        project.join(".codex/skills"),
        project.join(".claude/skills"),
        project.join(".agents/skills"),
    ];
    for (agent, config) in [("codex", &codex), ("claude", &claude)] {
        let scope = find(agent).unwrap().working_files(&Value::Null, project);
        assert!(!scope.read.contains(&config.join("skills")));
    }
    for root in &roots {
        fs::create_dir_all(root.join("acme")).unwrap();
        fs::write(root.join("acme/SKILL.md"), "Acme workflow").unwrap();
    }
    for (agent, own, foreign, local) in [
        ("codex", &codex, &claude, ".codex/skills"),
        ("claude", &claude, &codex, ".claude/skills"),
    ] {
        check_agent_skills(project, agent, own, foreign, local, &shared);
    }
}

/// Claude keeps this project's memory beside its sessions; it may be created
/// on first use, while other projects' memory and the configuration stay shut.
fn check_claude_memory_access(project: &Path) {
    let claude =
        crate::agents::working_files::configuration("CLAUDE_CONFIG_DIR", ".claude").unwrap();
    let key: String = project
        .canonicalize()
        .unwrap()
        .to_str()
        .unwrap()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let memory = claude.join("projects").join(&key).join("memory");
    let other = claude.join("projects/-acme-other-project/memory");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("MEMORY.md"), "Other memory").unwrap();
    let write = |file: &Path| {
        tool(
            project,
            "claude",
            "Write",
            &json!({"file_path":file,"content":"Acme memory"}),
        )
    };
    let read = |file: &Path| tool(project, "claude", "Read", &json!({"file_path":file}));
    assert!(
        find("claude")
            .unwrap()
            .working_file_categories()
            .contains(&"memory")
    );
    // Neither the project folder nor the memory folder exists yet.
    assert!(!memory.parent().unwrap().exists());
    assert_permitted(&write(&memory.join("acme-note.md")), "claude");
    fs::create_dir_all(&memory).unwrap();
    fs::write(memory.join("MEMORY.md"), "Acme memory").unwrap();
    assert_permitted(&read(&memory.join("MEMORY.md")), "claude");
    assert_permitted(&write(&memory.join("MEMORY.md")), "claude");
    if !cfg!(windows) {
        let value = call(
            project,
            "claude",
            &format!("cat '{}'", memory.join("MEMORY.md").display()),
        );
        assert_permitted(&value, "claude");
    }
    for path in [
        other.join("MEMORY.md"),
        claude
            .join("projects")
            .join(&key)
            .join("acme-session.jsonl"),
        claude.join("credentials.json"),
    ] {
        let value = write(&path);
        assert!(!reason(&value).is_empty(), "{path:?}: {value}");
    }
    let value = read(&other.join("MEMORY.md"));
    assert!(!reason(&value).is_empty(), "{value}");
    #[cfg(unix)]
    {
        // A memory link cannot redirect the scope to another project's notes.
        fs::remove_dir_all(&memory).unwrap();
        std::os::unix::fs::symlink(&other, &memory).unwrap();
        let value = write(&memory.join("MEMORY.md"));
        assert!(!reason(&value).is_empty(), "{value}");
        fs::remove_file(&memory).unwrap();
    }
}

/// Codex reads its installed plugins' skills without changing them; the plugin
/// staging folder and its machine-wide memory store, shared by every project
/// and written by Codex itself, stay shut.
fn check_codex_plugin_and_memory_access(project: &Path) {
    let codex = crate::agents::working_files::configuration("CODEX_HOME", ".codex").unwrap();
    let categories = find("codex").unwrap().working_file_categories();
    assert!(categories.contains(&"runtime_assets") && !categories.contains(&"memory"));
    let plugin = codex.join("plugins/cache/acme-market/acme/1.0.0/skills/acme");
    let staging = codex.join("plugins/.remote-plugin-install-staging/acme");
    for folder in [&plugin, &staging] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("SKILL.md"), "Acme plugin skill").unwrap();
    }
    let skill = plugin.join("SKILL.md");
    assert_permitted(&read_skill(project, "codex", &skill), "codex");
    if !cfg!(windows) {
        let value = call(project, "codex", &format!("cat '{}'", skill.display()));
        assert_permitted(&value, "codex");
    }
    for path in [skill.clone(), plugin.join("new.md")] {
        let value = write_skill(project, "codex", &path);
        assert!(!reason(&value).is_empty(), "{path:?}: {value}");
    }
    let value = read_skill(project, "codex", &staging.join("SKILL.md"));
    assert!(!reason(&value).is_empty(), "{value}");
    for store in ["memories", "memories_v2"] {
        let note = codex.join(store).join("MEMORY.md");
        fs::create_dir_all(note.parent().unwrap()).unwrap();
        fs::write(&note, "Other project's memory").unwrap();
        for value in [
            read_skill(project, "codex", &note),
            write_skill(project, "codex", &note),
        ] {
            assert!(!reason(&value).is_empty(), "{store}: {value}");
        }
    }
    // Claude gets neither Codex scope.
    let value = read_skill(project, "claude", &skill);
    assert!(!reason(&value).is_empty(), "{value}");
}

fn read_skill(project: &Path, agent: &str, file: &Path) -> Value {
    let (name, arguments) = if agent == "codex" {
        ("view_image", json!({"path":file}))
    } else {
        ("Read", json!({"file_path":file}))
    };
    tool(project, agent, name, &arguments)
}

fn write_skill(project: &Path, agent: &str, file: &Path) -> Value {
    if agent == "codex" {
        tool(
            project,
            agent,
            "apply_patch",
            &json!({"command":format!("*** Begin Patch\n*** Add File: {}\n+Acme workflow\n*** End Patch",file.display())}),
        )
    } else {
        tool(
            project,
            agent,
            "Write",
            &json!({"file_path":file,"content":"Acme workflow"}),
        )
    }
}

fn check_agent_skills(
    project: &Path,
    agent: &str,
    own: &Path,
    foreign: &Path,
    local: &str,
    shared: &Path,
) {
    assert!(
        find(agent)
            .unwrap()
            .working_file_categories()
            .contains(&"skills")
    );
    let read = |file: &Path| read_skill(project, agent, file);
    let write = |file: &Path| write_skill(project, agent, file);
    for folder in [own.join("skills"), project.join(local)] {
        let file = folder.join("acme/SKILL.md");
        assert_permitted(&read(&file), agent);
        assert_permitted(&write(&file), agent);
        assert_permitted(&write(&folder.join("new-skill/SKILL.md")), agent);
        for source in [
            format!("cat '{}'", file.display()),
            format!("rg --files --hidden '{}'", folder.display()),
            format!("rg -n Acme '{}'", folder.display()),
        ] {
            let value = call(project, agent, &source);
            // PowerShell aliases `cat`; `rg` is the same native command there.
            if cfg!(windows) && agent == "codex" && source.starts_with("cat ") {
                assert_unsupported_shell(&value);
            } else {
                assert_permitted(&value, agent);
            }
        }
    }
    // Each adapter adds only its own external roots. Existing project and
    // explicit operator permissions continue to apply independently.
    for path in [
        foreign.join("skills/acme/SKILL.md"),
        own.join("credentials.json"),
    ] {
        let value = read(&path);
        assert!(!reason(&value).is_empty(), "{agent}: {value}");
    }
    let value = read(&shared.join("acme/SKILL.md"));
    if agent == "codex" {
        assert_permitted(&value, agent);
    } else {
        assert!(!reason(&value).is_empty(), "{value}");
    }
    for source in [
        format!("cat '{}'", shared.join("acme/SKILL.md").display()),
        format!("rg --files '{}'", shared.display()),
    ] {
        let value = call(project, agent, &source);
        if cfg!(windows) && agent == "codex" && source.starts_with("cat ") {
            assert_unsupported_shell(&value);
        } else if agent == "codex" {
            assert_permitted(&value, agent);
        } else {
            assert!(!reason(&value).is_empty(), "{value}");
        }
    }
    if !cfg!(windows) {
        let source = format!(
            "printf Acme > '{}'",
            own.join("skills/acme/SKILL.md").display()
        );
        assert_permitted(&call(project, agent, &source), agent);
    }
    if agent == "codex" {
        assert_permitted(&write(&shared.join("acme/SKILL.md")), agent);
    } else {
        assert_ne!(reason(&write(&shared.join("acme/SKILL.md"))), "");
    }
    assert!(
        !reason(&write(&own.join("credentials.json"))).is_empty(),
        "skill write access must not open configuration siblings"
    );
    for source in [
        format!(
            "rg --files '{}' '{}'",
            own.join("skills").display(),
            foreign.join("skills").display()
        ),
        format!("rg --files '{}'", own.display()),
    ] {
        assert!(
            !reason(&call(project, agent, &source)).is_empty(),
            "{agent}: {source}"
        );
    }
    #[cfg(unix)]
    {
        let escape = own.join("skills/acme/escape.md");
        std::os::unix::fs::symlink(own.join("credentials.json"), &escape).unwrap();
        assert_ne!(
            reason(&call(
                project,
                agent,
                &format!("cat '{}'", escape.display())
            )),
            ""
        );
        assert!(
            !reason(&write(&escape)).is_empty(),
            "skill symlink must not open credentials"
        );
    }
}

struct ScopedWorkingFiles {
    _directory: assert_fs::TempDir,
    project: PathBuf,
    scratch: PathBuf,
    output: PathBuf,
    foreign: PathBuf,
    project_id: String,
    scope: WorkingFiles,
}

impl ScopedWorkingFiles {
    fn new() -> Self {
        let directory = assert_fs::TempDir::new().unwrap();
        let parent = directory.path().canonicalize().unwrap();
        let project = parent.join("project");
        let scratch = parent.join("scratch");
        let output = parent.join("session-output");
        let foreign = parent.join("foreign");
        for path in [&project, &scratch, &output, &foreign] {
            fs::create_dir(path).unwrap();
            fs::write(path.join("file"), "acme").unwrap();
        }
        let project_id = scoped_project(&project).project_id;
        let scope = WorkingFiles {
            read: vec![output.clone()],
            write: vec![scratch.clone()],
            ..WorkingFiles::default()
        };
        Self {
            _directory: directory,
            project,
            scratch,
            output,
            foreign,
            project_id,
            scope,
        }
    }

    fn evaluate(&self, operation: &Value, scoped: bool) -> Value {
        let request = json!({
            "protocol_version": 1,
            "request_id": "working-files-acme",
            "expected_project_id": self.project_id,
            "cwd": self.project,
            "operation": operation,
            "host": null,
            "approval_request_id": null,
        });
        protocol::evaluate_native(
            &self.project,
            &serde_json::to_vec(&request).unwrap(),
            &json!({}),
            NativeContext {
                integration: "claude",
                event: Event::Before,
                approval: NativeApproval::Prompt,
                session_mode: crate::review::session_modes::Mode::Default,
                context_complete: true,
                working_files: scoped.then_some(&self.scope),
            },
            None,
            &|_| {},
        )
        .0
    }
}

#[test]
fn working_files_resource_scope_covers_writes_but_not_read_only_or_foreign_paths() {
    let fixture = ScopedWorkingFiles::new();
    let ScopedWorkingFiles {
        scratch,
        output,
        foreign,
        ..
    } = &fixture;
    let file = |action: &str, path: &Path| json!({"kind":"file","action":action,"path":path,"recursive":false});
    for action in ["read", "write", "remove"] {
        assert_eq!(
            fixture.evaluate(&file(action, &scratch.join("file")), true)["decision"],
            "allow"
        );
        assert_eq!(
            fixture.evaluate(&file(action, &scratch.join("file")), false)["decision"],
            "deny"
        );
        assert_eq!(
            fixture.evaluate(&file(action, &foreign.join("file")), true)["decision"],
            "deny"
        );
    }
    assert_eq!(
        fixture.evaluate(&file("write", &scratch.join("new/created.txt")), true)["decision"],
        "allow"
    );
    assert_eq!(
        fixture.evaluate(&file("read", &output.join("file")), true)["decision"],
        "allow"
    );
    assert_eq!(
        fixture.evaluate(&file("write", &output.join("file")), true)["decision"],
        "deny"
    );
    assert_eq!(
        fixture.evaluate(&file("remove", scratch), true)["decision"],
        "deny"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(foreign, scratch.join("escape")).unwrap();
        assert_eq!(
            fixture.evaluate(&file("read", &scratch.join("escape/file")), true)["decision"],
            "deny"
        );
        assert_eq!(
            fixture.evaluate(&file("write", &scratch.join("escape/new.txt")), true)["decision"],
            "deny"
        );
    }
}

#[cfg(unix)]
#[test]
fn home_shortcuts_decide_like_the_paths_they_name() {
    let mut fixture = ScopedWorkingFiles::new();
    let home = fixture.project.parent().unwrap().to_path_buf();
    fixture.scope.shell_home = Some(home.to_str().unwrap().into());
    let decide = |source: &str| {
        fixture.evaluate(
            &json!({"kind":"shell","dialect":"bash","source":source}),
            true,
        )["decision"]
            .clone()
    };
    for (command, path, expected) in [
        ("cat", "scratch/file", "allow"),
        ("cat", "session-output/file", "allow"),
        ("cat", "foreign/file", "deny"),
        ("rm", "foreign/file", "ask"),
        ("rm", "project/.shield/config.yml", "deny"),
    ] {
        let absolute = decide(&format!("{command} '{}'", home.join(path).display()));
        assert_eq!(absolute, expected, "{command} {path}");
        for shortcut in ["~/", "\"$HOME\"/"] {
            let source = format!("{command} {shortcut}{path}");
            assert_eq!(decide(&source), absolute, "{source}");
        }
    }
    assert_ne!(decide("cat ~other/scratch/file"), "allow");
}

#[cfg(unix)]
#[test]
fn wildcards_in_working_files_decide_like_their_literal_paths() {
    let mut fixture = ScopedWorkingFiles::new();
    let config = fixture.scratch.join("agent-config");
    let runs = fixture.scratch.join("acme-run");
    for folder in [&config, &runs] {
        fs::create_dir(folder).unwrap();
        fs::write(folder.join("one.txt"), "acme").unwrap();
        fs::write(folder.join("two.txt"), "acme").unwrap();
    }
    std::os::unix::fs::symlink(&fixture.foreign, fixture.scratch.join("linked")).unwrap();
    fixture.scope.protected.push(config.clone());
    let cat = |operands: &str, scoped: bool| {
        fixture.evaluate(
            &json!({"kind":"shell","dialect":"bash","source":format!("cat {operands}")}),
            scoped,
        )
    };
    let scratch = fixture.scratch.display();

    // Temporary folders and session outputs read by wildcard as by name.
    for pattern in [
        format!("{scratch}/acme-run/*.txt"),
        format!("{scratch}/acme-*/one.txt"),
        format!("{}/f*", fixture.output.display()),
    ] {
        let value = cat(&pattern, true);
        assert_eq!(value["decision"], "allow", "{pattern}: {value}");
        assert_ne!(cat(&pattern, false)["decision"], "allow", "{pattern}");
    }
    // Other folders stay closed, also when reached through a temporary one.
    for pattern in [
        format!("{}/*", fixture.foreign.display()),
        format!("{scratch}/linked/*"),
        format!("{scratch}/*/file"),
        format!("{}/*.txt", config.display()),
    ] {
        let value = cat(&pattern, true);
        assert_ne!(value["decision"], "allow", "{pattern}: {value}");
    }
    // A denial wins over the temporary folder that holds it.
    deny_fixture_reads(&fixture.project, &[runs.to_str().unwrap()]);
    let denied = cat(&format!("{scratch}/acme-run/*.txt"), true);
    assert_ne!(denied["decision"], "allow", "{denied}");
}

#[cfg(unix)]
#[test]
fn wildcards_in_session_output_inside_the_agents_folder_decide_like_their_literal_paths() {
    let mut fixture = ScopedWorkingFiles::new();
    let config = fixture.scratch.parent().unwrap().join("agent-config");
    let sessions = config.join("projects/acme");
    let output = sessions.join("current/tool-results");
    let other = sessions.join("other/tool-results");
    for folder in [&output, &other] {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("one.txt"), "acme").unwrap();
        fs::write(folder.join("two.txt"), "acme").unwrap();
    }
    fs::write(sessions.join("current.jsonl"), "{}").unwrap();
    fs::write(config.join("settings.json"), "{}").unwrap();
    std::os::unix::fs::symlink(&other, output.join("linked")).unwrap();
    fixture.scope.read = vec![sessions.join("current")];
    fixture.scope.protected.push(config.clone());
    let shell = |source: &str| {
        fixture.evaluate(
            &json!({"kind":"shell","dialect":"bash","source":source}),
            true,
        )
    };
    let current = output.display();
    for source in [
        format!("cat {current}/*.txt"),
        format!("cat {current}/one.txt {current}/t*.txt"),
        format!("cat {}/*/one.txt", sessions.join("current").display()),
        format!("rg acme {current}/*.txt"),
        format!("cat {current}/*.txt | rg acme"),
    ] {
        let value = shell(&source);
        assert_eq!(value["decision"], "allow", "{source}: {value}");
    }
    for source in [
        // Another session, the transcript, settings and links out stay closed.
        format!("cat {}/*.txt", other.display()),
        format!("cat {}/*/tool-results/one.txt", sessions.display()),
        format!("cat {}/current*", sessions.display()),
        format!("cat {current}/*/../../../../other/tool-results/one.txt"),
        format!("cat {current}/linked/*.txt"),
        format!("cat {current}/link*/one.txt"),
        format!("cat {}/*.json", config.display()),
        // A command that may write is refused, as with explicit names.
        format!("rm {current}/*.txt"),
        format!("acme-tool {current}/*.txt"),
        format!("cat note.txt > {current}/*.txt"),
    ] {
        let value = shell(&source);
        assert_ne!(value["decision"], "allow", "{source}: {value}");
    }
    // Some readers write to a second operand, so a wildcard Shield can't expand
    // here stays a possible write, and an expanded one counts its real files.
    let scratch = fixture.scratch.display();
    for source in [
        format!("rm {current}/*.txt"),
        format!("uniq {current}/*.txt"),
        format!("uniq {current}/[n-u]*.txt"),
        format!("cat {current}/[k-m]*/one.txt"),
        format!("touch {scratch}/new; uniq {current}/*.txt"),
    ] {
        let refused = shell(&source);
        assert_eq!(refused["code"], "protected-access", "{source}: {refused}");
    }
}

#[test]
fn git_output_requires_writable_destinations_and_preserves_protected_paths() {
    let fixture = ScopedWorkingFiles::new();
    let ScopedWorkingFiles {
        scratch, foreign, ..
    } = &fixture;
    let git = |args: &str, scoped: bool| {
        fixture.evaluate(
            &json!({"kind":"shell","dialect":"bash","source":format!("git {args}")}),
            scoped,
        )
    };
    let patch = scratch.join("review.diff");
    let diff = format!("diff base head --output='{}'", patch.display());
    // Ordinary diff inspection needs no read grant, while its output
    // destination must still be writable under the active path policy.
    let inspection = git(&diff, true);
    assert_eq!(inspection["decision"], "allow", "{inspection}");
    assert_eq!(git(&diff, false)["decision"], "ask");
    for command in [diff, format!("show HEAD --output '{}'", patch.display())] {
        let scoped = git(&command, true);
        assert_eq!(scoped["decision"], "allow", "{command}: {scoped}");
        let unscoped = git(&command, false);
        assert_eq!(unscoped["decision"], "ask", "{command}: {unscoped}");
    }
    let foreign_file = foreign.join("file");
    let comparison = git(
        &format!(
            "diff --output='{}' file '{}'",
            patch.display(),
            foreign_file.display()
        ),
        true,
    );
    assert_eq!(comparison["decision"], "ask", "{comparison}");
    let line_prefix = git(
        &format!(
            "diff HEAD --line-prefix '--output=../label.diff' --output='{}'",
            patch.display()
        ),
        true,
    );
    assert_eq!(line_prefix["decision"], "allow", "{line_prefix}");
    assert_eq!(
        git(
            &format!(
                "diff --output='{}' --output='{}'",
                foreign_file.display(),
                patch.display()
            ),
            true,
        )["decision"],
        "ask"
    );
    // The native path guard blocks writes to Shield configuration.
    let protected_write = git("show HEAD --output=.shield/config.yml", true);
    assert_eq!(protected_write["decision"], "deny", "{protected_write}");
    assert_eq!(
        protected_write["code"], "protected-access",
        "{protected_write}"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(foreign, scratch.join("escape")).unwrap();
        assert_eq!(
            git(
                &format!(
                    "diff --output='{}'",
                    scratch.join("escape/new.txt").display()
                ),
                true,
            )["decision"],
            "ask"
        );
    }
}

#[test]
fn working_files_relocated_configuration_remains_protected_inside_temporary_roots() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let scratch = parent.join("temporary");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&scratch).unwrap();
    let context = scoped_project(&project);
    for agent in ["claude", "codex"] {
        let config = scratch.join(format!("acme-{agent}")).join("configuration");
        let outputs = config.join("session/tool-results");
        fs::create_dir_all(&outputs).unwrap();
        let scope = WorkingFiles {
            write: vec![scratch.clone()],
            read: vec![outputs.clone()],
            protected: vec![config.clone()],
            ..WorkingFiles::default()
        };
        let evaluate = |operation: Value| {
            protocol::evaluate_native(
                &project,
                &serde_json::to_vec(
                    &json!({"protocol_version":1,"request_id":"relocated-config-acme",
                    "expected_project_id":context.project_id,"cwd":project,"operation":operation,
                    "host":null,"approval_request_id":null}),
                )
                .unwrap(),
                &json!({}),
                NativeContext {
                    integration: agent,
                    event: Event::Before,
                    approval: NativeApproval::Prompt,
                    session_mode: crate::review::session_modes::Mode::Default,
                    context_complete: true,
                    working_files: Some(&scope),
                },
                None,
                &|_| {},
            )
            .0
        };
        let write =
            |path: &Path| json!({"kind":"file","action":"write","path":path,"recursive":false});
        for path in [
            config.join("settings.json"),
            config.join("config.toml"),
            outputs.join("result.json"),
        ] {
            let value = evaluate(write(&path));
            assert_eq!(value["decision"], "deny", "{agent}: {value}");
            assert_eq!(value["code"], "protected-access", "{agent}: {value}");
        }
        assert_eq!(
            evaluate(write(&scratch.join("ordinary.txt")))["decision"],
            "allow"
        );
        let read =
            |path: &Path| json!({"kind":"file","action":"read","path":path,"recursive":false});
        fs::write(outputs.join("result.json"), "acme").unwrap();
        assert_eq!(
            evaluate(read(&outputs.join("result.json")))["decision"],
            "allow"
        );
        fs::write(config.join("credentials.json"), "acme").unwrap();
        assert_eq!(
            evaluate(read(&config.join("credentials.json")))["decision"],
            "ask"
        );
        let remove = json!({"kind":"file","action":"remove","path":config,"recursive":true});
        assert_eq!(evaluate(remove)["decision"], "deny");
        let remove_parent =
            json!({"kind":"file","action":"remove","path":config.parent(),"recursive":true});
        assert_eq!(evaluate(remove_parent)["decision"], "deny");
        let shell = json!({"kind":"shell","source":format!("printf acme > '{}'",config.join("settings.json").display()),"dialect":"bash"});
        assert_eq!(evaluate(shell)["decision"], "deny");
        #[cfg(unix)]
        {
            let alias = scratch.join(format!("alias-{agent}"));
            std::os::unix::fs::symlink(&config, &alias).unwrap();
            assert_eq!(
                evaluate(write(&alias.join("settings.json")))["decision"],
                "deny"
            );
        }
    }
}

/// One native shell decision in `project` with the given working files.
#[cfg(unix)]
fn native_shell(
    project: &Path,
    context: &crate::review::Context,
    scope: &WorkingFiles,
    agent: &str,
    source: &str,
    approval: NativeApproval,
) -> Value {
    protocol::evaluate_native(
        project,
        &serde_json::to_vec(
            &json!({"protocol_version":1,"request_id":"native-shell-acme",
            "expected_project_id":context.project_id,"cwd":project,
            "operation":{"kind":"shell","source":source,"dialect":"bash"},
            "host":null,"approval_request_id":null}),
        )
        .unwrap(),
        &json!({}),
        NativeContext {
            integration: agent,
            event: Event::Before,
            approval,
            session_mode: crate::review::session_modes::Mode::Default,
            context_complete: true,
            working_files: Some(scope),
        },
        None,
        &|_| {},
    )
    .0
}

#[cfg(unix)]
#[test]
fn the_agents_own_configuration_folder_outside_the_project_keeps_shield_review() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let scratch = parent.join("temporary");
    let config = scratch.join("acme-agent/configuration");
    fs::create_dir(&project).unwrap();
    fs::create_dir_all(&config).unwrap();
    let settings = config.join("settings.json");
    fs::write(&settings, "{}").unwrap();
    let context = scoped_project(&project);
    // The folder sits inside a temporary working folder, so location rules
    // admit it and only the folder's own protection decides.
    let scope = WorkingFiles {
        write: vec![scratch],
        protected: vec![config.clone()],
        ..WorkingFiles::default()
    };
    for agent in ["claude", "codex"] {
        // A change there can be approved once; it is not fixed protected state.
        let write = native_shell(
            &project,
            &context,
            &scope,
            agent,
            &format!("printf acme > '{}'", settings.display()),
            NativeApproval::Prompt,
        );
        assert_eq!(write["decision"], "deny", "{agent}: {write}");
        assert_eq!(write["code"], "protected-access", "{agent}: {write}");
        assert_eq!(write["fixed_protection"], false, "{agent}: {write}");
    }
    // A read may reach credentials. It keeps Shield's one-time approval even
    // in Claude Code auto mode with Shield review off: auto mode never
    // decides it.
    let read = native_shell(
        &project,
        &context,
        &scope,
        "claude",
        &format!("cat '{}'", settings.display()),
        NativeApproval::ShieldReview,
    );
    assert_eq!(read["decision"], "ask", "{read}");
    assert_eq!(read["code"], "sensitive-read", "{read}");
    assert_eq!(read["disposition"], "blocked", "{read}");
}

#[cfg(unix)]
#[test]
fn relative_writes_after_cd_into_a_new_folder_use_that_folder() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let scratch = parent.join("temporary");
    let config = scratch.join("acme-agent/configuration");
    fs::create_dir(&project).unwrap();
    fs::create_dir_all(&config).unwrap();
    std::os::unix::fs::symlink(&config, scratch.join("alias")).unwrap();
    let context = scoped_project(&project);
    let scope = WorkingFiles {
        write: vec![scratch.clone()],
        protected: vec![config.clone()],
        ..WorkingFiles::default()
    };
    let shell = |agent: &str, source: String| {
        native_shell(
            &project,
            &context,
            &scope,
            agent,
            &source,
            NativeApproval::Prompt,
        )
    };
    let sub = scratch.join("sub");
    for agent in ["claude", "codex"] {
        // The reported form: the folder is created by the same command.
        let created = shell(
            agent,
            format!(
                "mkdir -p '{0}' && cd '{0}' && printf 'echo hi\\n' > t.sh",
                sub.display()
            ),
        );
        assert_eq!(created["decision"], "allow", "{agent}: {created}");
        // A new folder reached through a link stays under the link's target.
        let linked = shell(
            agent,
            format!(
                "mkdir -p '{0}' && cd '{0}' && printf acme > settings.json",
                scratch.join("alias/new").display()
            ),
        );
        assert_eq!(linked["decision"], "deny", "{agent}: {linked}");
        assert_eq!(linked["code"], "protected-access", "{agent}: {linked}");
        // Without the `mkdir`, the missing folder stays unresolved and the
        // refusal says so instead of naming protected state.
        let unresolved = shell(
            agent,
            format!(
                "cd '{}' && printf 'echo hi\\n' > t.sh",
                scratch.join("missing").display()
            ),
        );
        assert_eq!(unresolved["decision"], "deny", "{agent}: {unresolved}");
        assert_eq!(
            unresolved["code"], "cwd-unresolved",
            "{agent}: {unresolved}"
        );
        assert_eq!(
            unresolved["fixed_protection"], true,
            "{agent}: {unresolved}"
        );
        // A link with an unresolved operand after the `mkdir` may redirect
        // the new folder into protected state, so the write stays refused.
        let linked_later = shell(
            agent,
            format!(
                "mkdir -p '{0}' && ln -s '{1}'\"${{RANDOM:0:0}}\" '{0}/l' && cd '{0}/l' && printf acme > settings.json",
                scratch.join("w").display(),
                config.display()
            ),
        );
        assert_eq!(linked_later["decision"], "deny", "{agent}: {linked_later}");
        assert_eq!(
            linked_later["code"], "cwd-unresolved",
            "{agent}: {linked_later}"
        );
        // A protected target elsewhere in the request takes precedence.
        let mixed = shell(
            agent,
            format!(
                "printf acme > '{}'; cd '{}' && printf x > t.sh",
                config.join("settings.json").display(),
                scratch.join("missing").display()
            ),
        );
        assert_eq!(mixed["code"], "protected-access", "{agent}: {mixed}");
        assert_eq!(mixed["fixed_protection"], true, "{agent}: {mixed}");
    }
    assert!(!sub.exists(), "evaluation must not run the command");
}

#[cfg(unix)]
#[test]
fn relative_writes_after_a_later_mutation_keep_the_cd_folder() {
    let fixture = assert_fs::TempDir::new().unwrap();
    let parent = fixture.path().canonicalize().unwrap();
    let project = parent.join("project");
    let scratch = parent.join("temporary");
    let config = scratch.join("acme-agent/configuration");
    fs::create_dir(&project).unwrap();
    fs::create_dir_all(&config).unwrap();
    let context = scoped_project(&project);
    let scope = WorkingFiles {
        write: vec![scratch.clone()],
        protected: vec![config.clone()],
        ..WorkingFiles::default()
    };
    for agent in ["claude", "codex"] {
        // A command after the `cd` that may change files keeps the folder
        // known, so a later relative write still reaches protected state.
        let source = format!(
            "cd '{}' && mkdir -p cache && printf acme > settings.json",
            config.display()
        );
        let reply = protocol::evaluate_native(
            &project,
            &serde_json::to_vec(
                &json!({"protocol_version":1,"request_id":"cd-later-mutation-acme",
                "expected_project_id":context.project_id,"cwd":project,
                "operation":{"kind":"shell","source":source,"dialect":"bash"},
                "host":null,"approval_request_id":null}),
            )
            .unwrap(),
            &json!({}),
            NativeContext {
                integration: agent,
                event: Event::Before,
                approval: NativeApproval::Prompt,
                session_mode: crate::review::session_modes::Mode::Default,
                context_complete: true,
                working_files: Some(&scope),
            },
            None,
            &|_| {},
        )
        .0;
        assert_eq!(reply["decision"], "deny", "{agent}: {reply}");
        assert_eq!(reply["code"], "protected-access", "{agent}: {reply}");
    }
    assert!(!config.join("cache").exists(), "evaluation must not run");
}
