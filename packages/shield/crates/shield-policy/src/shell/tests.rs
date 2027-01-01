use super::*;

mod agent_review;
mod command_environment;
mod downloaded_code;
mod file_evidence;
mod git_fast_import_pipeline;
mod shell_words;
mod trust_inline_code;
mod trusted_execution;
mod trusted_launch;

/// The evaluation of a shell request and the message its agent would read.
pub(super) fn explain(
    evaluator: &Evaluator,
    cwd: &str,
    dialect: &str,
    source: &str,
    environment: Option<&BTreeMap<String, String>>,
) -> (Value, String) {
    use crate::policy::resolution::normalized::{Context, Input};
    let context = Context {
        cwd: cwd.into(),
        environment: environment.cloned(),
        working_files: None,
    };
    let input = Input::Shell {
        source: source.into(),
        dialect: dialect.into(),
        dialect_version: None,
        original_input: json!({"command":source}),
    };
    let now = crate::evidence::now();
    let value = evaluator
        .evaluate_normalized(&input, &context, cwd, None, &now, &|| Ok(()))
        .unwrap();
    let detail = crate::agent_message::detail(&value["explanation"]).unwrap_or_default();
    (value, detail)
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one isolated shell fixture covers both partial context and directory-option retry"
)]
fn executable_location_requires_full_shell_evidence() {
    use crate::{configuration::Candidate, policy::Scope};
    use std::{fs, os::unix::fs::PermissionsExt};

    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let executable = cwd.join("runner");
    fs::write(&executable, "#!/bin/sh\n").unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let cwd = cwd.to_str().unwrap();
    let mut rule = json!({
        "id": "review-runner",
        "conditions": {
            "domain": "argv",
            "executable": "./runner",
            "arguments": {"kind": "any"}
        },
        "requirements": {"executable_location": {"path": {"within": {"root": "project"}}}},
        "decision": "ask",
        "on_unmet": {"decision": "deny"}
    });
    let engine = |document: Value| {
        let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&document.to_string()))
            .unwrap();
        Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
    };
    let evaluator = engine(crate::policy::rules::document(std::slice::from_ref(&rule)).unwrap());
    let protected = crate::location::WorkingFiles {
        protected: vec![executable],
        ..Default::default()
    };
    for (source, scope, decision, code) in [
        ("./runner read", None, "ask", "requirement_met"),
        (
            "./runner read",
            Some(&protected),
            "deny",
            "location_excluded",
        ),
        (
            "mkdir scratch && ./runner \"$UNKNOWN\"",
            None,
            "deny",
            "evidence_unavailable",
        ),
        (
            "./runner \"$UNKNOWN\"",
            Some(&protected),
            "deny",
            "evidence_unavailable",
        ),
    ] {
        let report = analyze_with_working_files(
            source,
            Dialect::Posix,
            cwd,
            None,
            cwd,
            &evaluator,
            &|| Ok(()),
            scope,
        )
        .unwrap();
        let operation = report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["request"]["executable"] == "./runner")
            .unwrap_or_else(|| panic!("{source}: {report}"));
        assert_eq!(operation["decision"], decision, "{source}: {report}");
        assert!(
            report.to_string().contains(&format!("\"code\":\"{code}\"")),
            "{source}: {report}"
        );
    }

    let nested = root.path().join("nested");
    fs::create_dir(&nested).unwrap();
    rule["conditions"]["arguments"] = json!({"kind": "exact", "values": ["read"]});
    let document = crate::policy::rules::document_with(
        &[rule],
        &[json!({"executable":"./runner","option":"-C","repeat":"chain","paths":"follow"})],
    )
    .unwrap();
    let report = analyze(
        "./runner -C nested read",
        Dialect::Posix,
        cwd,
        cwd,
        &engine(document),
    )
    .unwrap();
    let operation = &report["operations"][0];
    assert_eq!(
        operation["policy_request"]["cwd"],
        json!(nested.canonicalize().unwrap()),
        "{report}"
    );
    assert_eq!(operation["decision"], "ask", "{report}");
    assert!(
        operation
            .to_string()
            .contains("\"code\":\"requirement_met\""),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn project_reader_globs_preserve_reader_and_path_policy() {
    use crate::configuration::Candidate;
    use crate::policy::Scope;
    use std::{fs, os::unix::fs::symlink};

    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    fs::create_dir(root.path().join("src")).unwrap();
    fs::write(root.path().join("README.md"), "read me").unwrap();
    fs::write(root.path().join("src/one.rs"), "one").unwrap();
    fs::write(root.path().join("src/two words.rs"), "two").unwrap();
    fs::write(root.path().join("src/three.txt"), "three").unwrap();
    let mut rules = vec![
        json!({"id":"reader","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["wc","cat","head","tail"]},
            "arguments":{"kind":"options","prefix":[],"flags":["-l"],
                "values":[{"name":"-n","match":{"regex":"[0-9]+"}}],
                "operands":{"match":{"regex":".+"},"min":1}}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny","message":"Read inside the project."}}),
        json!({"id":"listing","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["grep","ls"]},"arguments":{"kind":"any"}}}),
        json!({"id":"filter","decision":"allow","conditions":{"domain":"argv",
            "executable":"jq","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny","message":"Read inside the project."}}),
    ];
    let engine = |rules: &[Value]| {
        let document = crate::policy::rules::document(rules).unwrap().to_string();
        let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&document))
            .unwrap();
        Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
    };
    let evaluator = engine(&rules);
    let preview =
        |source: &str| super::analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();

    let arguments = |source: &str| {
        let result = preview(source);
        assert_eq!(result["decision"], "allow", "{source}: {result}");
        result["operations"][0]["request"]["arguments"].clone()
    };
    // Matches become the arguments the shell passes, in every command.
    assert_eq!(
        arguments("wc -l README.md src/*"),
        json!([
            "-l",
            "README.md",
            "src/one.rs",
            "src/three.txt",
            "src/two words.rs"
        ])
    );
    assert_eq!(
        arguments("ls src/t*"),
        json!(["src/three.txt", "src/two words.rs"])
    );
    // A pattern that matches nothing reaches the program unchanged.
    assert_eq!(
        arguments("grep -r --include=*.yml acme src"),
        json!(["-r", "--include=*.yml", "acme", "src"])
    );
    assert_eq!(arguments("wc -l src/?.rs"), json!(["-l", "src/?.rs"]));
    for source in [
        "cat src/*.rs",
        "head -n 1 src/*",
        "tail -n 1 src/*",
        "wc -l src/../src/*",
        "wc -l src/* && wc -l README.md",
        "ls src/[ot]*",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "allow", "{source}: {result}");
    }
    // Bash may match `.` and `..`, and a later command may see files an
    // earlier one created; neither is resolved.
    for source in ["wc -l src/.*", "wc -l --files0-from=src/list src/*"] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}: {result}");
    }
    let resolves = |source: &str| {
        let report = preview(source);
        report["operations"].as_array().unwrap().iter().any(|op| {
            op["request"]["arguments"]
                .to_string()
                .contains("src/one.rs\",\"src/three")
        })
    };
    // Reading, listing, searching and inspecting leave the files in place.
    for earlier in [
        "ls -la src",
        "/bin/ls src",
        "cat README.md",
        "head -n 1 README.md",
        "grep -rn acme src",
        "find src -type f",
        "rg -n acme src",
        "git status --short",
        "git -C src log --oneline -3",
        "git --no-pager diff --stat",
    ] {
        assert!(resolves(&format!("{earlier} && wc -l src/*")), "{earlier}");
    }
    assert_eq!(preview("ls src && wc -l src/*")["decision"], "allow");
    // Forms of the same programs that write files or run others do not.
    for earlier in [
        "rm -f src/one.rs",
        "ln -s /acme/secret src/z",
        "ls src > src/z",
        "acme",
        "./ls src",
        "find src -type f -delete",
        "find $ACME",
        "rg --pre acme x src",
        "rg $ACME",
        "git diff --output=src/z",
        "git diff --outp src/z",
        "git diff --ext-diff",
        "git -c core.fsmonitor=acme status",
        "git checkout main",
        "git $ACME",
    ] {
        assert!(!resolves(&format!("{earlier}; wc -l src/*")), "{earlier}");
    }
    // A wildcard in a folder name resolves through the folders that hold the
    // rest of the path, as Bash does.
    for (folder, file) in [
        ("a", Some("acme.json")),
        ("b", None),
        (".c", Some("acme.json")),
    ] {
        let folder = root.path().join("packages").join(folder);
        fs::create_dir_all(&folder).unwrap();
        if let Some(file) = file {
            fs::write(folder.join(file), "{}").unwrap();
        }
    }
    fs::write(root.path().join("packages/file"), "").unwrap();
    assert_eq!(
        arguments("wc -l packages/*/acme.json"),
        json!(["-l", "packages/a/acme.json"])
    );
    assert_eq!(
        arguments("wc -l */*/*.json"),
        json!(["-l", "packages/a/acme.json"])
    );
    assert_eq!(
        arguments("ls packages/*/"),
        json!(["packages/a/", "packages/b/"])
    );
    // Nothing matching, also below a missing folder, keeps the word.
    for word in ["packages/*/none.json", "missing/v*", "README.md/*"] {
        assert_eq!(arguments(&format!("ls {word}")), json!([word]));
    }
    // A matched folder that links outside is neither listed nor readable.
    let linked = outside.path().join("linked");
    fs::create_dir(&linked).unwrap();
    fs::write(linked.join("acme.json"), "{}").unwrap();
    symlink(&linked, root.path().join("packages/z")).unwrap();
    assert_eq!(preview("wc -l packages/*/acme.json")["decision"], "deny");
    assert_eq!(preview("wc -l packages/*/*.json")["decision"], "ask");
    fs::remove_file(root.path().join("packages/z")).unwrap();
    let settings = BTreeMap::from([("GLOBIGNORE".into(), "*.txt".into())]);
    let result = super::analyze_controlled(
        "wc -l src/*",
        Dialect::Bash,
        cwd,
        Some(&settings),
        cwd,
        &evaluator,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(result["decision"], "ask", "{result}");

    // Rules decide the expanded arguments like any others.
    rules.push(json!({"id":"expanded-denial","decision":"deny",
        "conditions":{"domain":"argv","executable":"wc","arguments":{"kind":"exact",
            "values":["-l","src/one.rs","src/three.txt","src/two words.rs"]}}}));
    let denied = super::analyze("wc -l src/*", Dialect::Bash, cwd, cwd, &engine(&rules)).unwrap();
    assert_eq!(denied["decision"], "deny", "{denied}");

    let external = outside.path().join("external.txt");
    fs::write(&external, "external").unwrap();
    symlink(&external, root.path().join("src/external.txt")).unwrap();
    assert_eq!(preview("wc -l src/*")["decision"], "deny");
    fs::remove_file(root.path().join("src/external.txt")).unwrap();
    // Without dotglob, `*` skips names with a leading dot.
    fs::write(root.path().join("src/.hidden"), "hidden").unwrap();
    assert!(!arguments("wc -l src/*").to_string().contains(".hidden"));
    // Project folders read like any other, hidden or linked.
    let private = root.path().join(".private");
    fs::create_dir(&private).unwrap();
    fs::write(private.join("private-filename.txt"), "private").unwrap();
    symlink(&private, root.path().join("private-alias")).unwrap();
    for source in ["wc -l .private/*", "wc -l private-alias/*"] {
        assert_eq!(preview(source)["decision"], "allow", "{source}");
    }
    // Any reader takes a hidden folder's files, by relative or absolute path.
    let agent = root.path().join(".agent");
    fs::create_dir(&agent).unwrap();
    for file in ["settings.json", "settings.local.json"] {
        fs::write(agent.join(file), "{}").unwrap();
    }
    for folder in [".agent".to_owned(), format!("{cwd}/.agent")] {
        let files = [
            format!("{folder}/settings.json"),
            format!("{folder}/settings.local.json"),
        ];
        for (command, first) in [("jq .", "."), ("wc -l", "-l")] {
            assert_eq!(
                arguments(&format!("{command} {folder}/settings*.json")),
                json!([first, files[0], files[1]])
            );
        }
    }
    // A folder outside the read roots is never listed.
    let source = format!("wc -l {}/*", outside.path().display());
    let result = preview(&source);
    assert_eq!(result["decision"], "ask", "{result}");
    assert!(!result.to_string().contains("external.txt"), "{result}");
}

#[test]
fn loop_reads_see_files_that_a_later_step_of_the_loop_changes() {
    use crate::configuration::Candidate;
    use crate::policy::Scope;

    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/a.txt"), "a").unwrap();
    let rules = [
        json!({"id":"reader","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["cat","sort"]},"arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny"}}),
        json!({"id":"other","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["ln","true","echo"]},"arguments":{"kind":"any"}}}),
    ];
    let document = crate::policy::rules::document(&rules).unwrap().to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&document))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
    let decide = |source: &str| {
        super::analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap()["decision"].clone()
    };
    // A later pass reads the link an earlier pass created, so the wildcard
    // cannot be resolved from the files that exist before the loop.
    for source in [
        "while true; do cat src/*; ln -s /acme/secret src/z; done",
        "until cat src/*; do ln -s /acme/secret src/z; done",
        "while true; do cat src/*; (ln -s /acme/secret src/z); done",
        "while true; do cat src/*; ln -s /acme/secret src/z & done",
        "while true; do cat src/*; if true; then ln -s /acme/secret src/z; fi; done",
        "while true; do cat src/*; echo x > src/z; done",
        "for ((;;)); do cat src/*; ln -s /acme/secret src/z; done",
        "for i in $X; do cat src/*; ln -s /acme/secret src/z; done",
        "while true; do sort src/*; ln -s /acme/secret src/z; done",
        "while true; do sort src/*; true < <(ln -s /acme/secret src/z); done",
        "while true; do sort src/*; true <<EOF\n$(ln -s /acme/secret src/z)\nEOF\ndone",
    ] {
        assert_ne!(decide(source), "allow", "{source}");
    }
    // A link that one path creates remains after another path exits.
    for source in [
        "for f in src/*; do ln -s /acme/secret src/z || exit 1; done; cat src/*",
        "for f in src/*; do if ln -s /acme/secret src/z; then break; fi; exit 1; done; cat src/*",
        "until ln -s /acme/secret src/z; do exit 1; done; cat src/*",
        "while ln -s /acme/secret src/z; do exit 1; done; cat src/*",
        "ln -s /acme/secret src/z || exit 1; cat src/*",
        "if ln -s /acme/secret src/z; then true; else exit 1; fi; cat src/*",
    ] {
        assert_ne!(decide(source), "allow", "{source}");
    }
    // Loops whose steps are known to change no files still read the files
    // that exist now.
    for source in [
        "while true; do cat src/*; done",
        "while true; do sort src/*; done",
        "while true; do sort src/*; echo done; done",
        "until true; do sort src/*; done",
        "while true; do sort src/* <<EOF\nplain text\nEOF\ndone",
    ] {
        assert_eq!(decide(source), "allow", "{source}");
    }
}

#[cfg(unix)]
#[test]
fn loops_over_wildcards_check_each_file_they_name() {
    use crate::configuration::Candidate;
    use crate::policy::Scope;
    use std::{fs, os::unix::fs::symlink};

    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    for folder in ["src/a/utils", "many"] {
        fs::create_dir_all(root.path().join(folder)).unwrap();
    }
    for file in ["one.service.ts", "two.service.ts", "utils/util.ts"] {
        fs::write(root.path().join("src/a").join(file), "acme").unwrap();
    }
    for index in 0..200 {
        fs::write(root.path().join(format!("many/{index}.ts")), "acme").unwrap();
    }
    let rules = [
        json!({"id":"reader","decision":"allow","conditions":{"domain":"argv",
            "executable":"cat","arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny"}}),
        json!({"id":"other","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["cd","echo","ln"]},"arguments":{"kind":"any"}}}),
    ];
    let document = crate::policy::rules::document(&rules).unwrap().to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&document))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
    let preview =
        |source: &str| super::analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
    let reads = |report: &Value| -> Vec<Value> {
        report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|operation| operation["request"]["executable"] == "cat")
            .map(|operation| operation["request"]["arguments"].clone())
            .collect()
    };

    let report = preview(
        "cd src && for f in a/*.service.ts a/utils/*util.ts; do echo \"=== $f\"; cat $f; done",
    );
    assert_eq!(report["decision"], "allow", "{report}");
    assert_eq!(
        reads(&report),
        [
            json!(["a/one.service.ts"]),
            json!(["a/two.service.ts"]),
            json!(["a/utils/util.ts"])
        ]
    );
    // The files are listed once, before a pass can add another.
    let report = preview("for f in src/a/*.ts; do cat $f; ln -s /acme/secret src/a/z.ts; done");
    assert_eq!(reads(&report).len(), 2, "{report}");
    // The loop resolves the same way when its output is filtered.
    let report = preview("for f in src/a/*.ts; do echo \"=== $f\"; cat $f; done | cat");
    assert_eq!(
        reads(&report)[..2],
        [
            json!(["src/a/one.service.ts"]),
            json!(["src/a/two.service.ts"])
        ],
        "{report}"
    );
    // An earlier change, a folder outside the project, and a pattern whose
    // matches depend on the locale or shell leave the variable unknown.
    for source in [
        "ln -s /acme/secret src/a/z.ts; for f in src/a/*.ts; do cat $f; done".to_owned(),
        format!("for f in {}/*; do cat $f; done", outside.path().display()),
        "for f in src/a/[a-z]*; do cat $f; done".to_owned(),
        "for f in src/**/*.ts; do cat $f; done".to_owned(),
    ] {
        let report = preview(&source);
        assert_eq!(report["decision"], "deny", "{source}: {report}");
        assert_eq!(reads(&report), [json!([])], "{source}: {report}");
    }
    // Too many files to check one by one stay unresolved instead of
    // exceeding the operation limit, also when loops are nested.
    let script = format!(
        "for f in many/1*; do bash -c 'echo {}'; done",
        "a".repeat(700)
    );
    for source in [
        "for f in many/*; do echo $f; echo $f; done",
        "for f in many/*; do for n in 1 2; do echo $f; done; done",
        "for f in src/a/*; do for g in many/*; do echo $f $g; done; done",
        "show() { echo $1; echo $1; }; for f in many/*; do show $f; done",
        "for f in many/*; do show() { echo $1; echo $1; }; show $f; done",
        "for f in many/1*; do echo \"$(echo $f 2>/dev/null | cat)\"; done",
        "for f in src/a/*; do echo \"$(for g in many/*; do echo $g; echo $g; done)\"; done",
        &script,
    ] {
        let report = preview(source);
        assert_ne!(report["decision"], "allow", "{source}");
        // The undone passes leave nothing behind.
        assert!(
            report["operations"].as_array().unwrap().len() < 128,
            "{source}"
        );
    }
    // A match that leads outside is decided by where it leads.
    symlink(outside.path(), root.path().join("src/a/z.ts")).unwrap();
    let report = preview("for f in src/a/*.ts; do cat $f; done");
    assert_eq!(report["decision"], "deny", "{report}");
    assert_eq!(reads(&report).len(), 3, "{report}");
}

fn analyze(
    source: &str,
    dialect: Dialect,
    cwd: &str,
    project: &str,
    evaluator: &Evaluator,
) -> Result<Value, Error> {
    super::analyze(
        source,
        dialect,
        &crate::test_support::absolute(cwd),
        &crate::test_support::absolute(project),
        evaluator,
    )
}

fn analyze_controlled(
    source: &str,
    dialect: Dialect,
    cwd: &str,
    environment: Option<&BTreeMap<String, String>>,
    project: &str,
    evaluator: &Evaluator,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Value, Error> {
    super::analyze_controlled(
        source,
        dialect,
        &crate::test_support::absolute(cwd),
        environment,
        &crate::test_support::absolute(project),
        evaluator,
        checkpoint,
    )
}

#[test]
fn pagers_require_command_policy_even_when_their_input_is_readable() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    std::fs::write(root.path().join("report.txt"), "Acme report").unwrap();
    let cwd = root.path().to_str().unwrap();
    let executables = json!({"one_of":["less", "more", "/bin/less", "/usr/bin/less", "/bin/more", "/usr/bin/more"]});
    for yielding in [false, true] {
        let mut capabilities = vec![
            "code-variables-v1",
            "location-v1",
            "requirements-v1",
            "structured-rules-v1",
        ];
        let mut rules = vec![json!({"id":"read", "decision":"allow",
            "conditions":{"domain":"file", "action":"read"},
            "requirements":{"sources":{"all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny", "message":"Read inside the project."}})];
        if yielding {
            capabilities.extend(["argument-rules-v1", "fallback-rules-v1"]);
            rules.push(json!({"id":"pager-fallback", "decision":"ask", "fallback":true,
                "conditions":{"domain":"argv", "executable":executables, "arguments":{"kind":"any"}}}));
        }
        let pack = json!({"schema_version":2, "kind":"pack", "id":"acme/read", "version":"1.0.0",
            "description":"Acme file inspection", "license":"MIT", "maintainers":["Acme"],
            "engines":{"shield":env!("CARGO_PKG_VERSION")},
            "capabilities":capabilities,
            // The pager's own variables run helper programs.
            "code_variables":[{"name":"LESS"},{"name":"LESSOPEN"},{"name":"LESSCLOSE"},{"name":"MORE"}],
            "rules":rules})
        .to_string();
        for decision in [None, Some("allow"), Some("ask"), Some("deny")] {
            let custom = decision.map(|decision| {
                json!({"schema_version":1, "kind":"custom",
                "capabilities":["argument-rules-v1", "structured-rules-v1"],
                "rules":[{"id":"pager", "decision":decision, "conditions":{
                    "domain":"argv", "executable":executables, "arguments":{"kind":"any"}}}]})
                .to_string()
            });
            let mut config = json!({"schema_version":1, "packs":[{"id":"acme/read", "version":"1.0.0", "path":"read.yml"}]});
            if custom.is_some() {
                config["rules"] = json!("rules.yml");
            }
            let candidate = Candidate::from_yaml(&config.to_string())
                .unwrap()
                .capture(std::slice::from_ref(&pack), custom.as_deref())
                .unwrap();
            let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
            // The read rule works for a modeled filter; it grants no pager authority.
            assert_eq!(
                analyze("sed -n 1p report.txt", Dialect::Bash, cwd, cwd, &evaluator).unwrap()["decision"],
                "allow"
            );
            for source in [
                "less report.txt",
                "less -F report.txt",
                "more report.txt",
                "/bin/less report.txt",
                "/usr/bin/less report.txt",
                "/bin/more report.txt",
                "/usr/bin/more report.txt",
                "LESSOPEN='|./pager-helper %s' less report.txt",
                "LESSCLOSE='./pager-cleanup %s %s' less report.txt",
                "LESS='+!./pager-helper' less report.txt",
                "MORE='+!./pager-helper' more report.txt",
                "LESSOPEN='|./pager-helper %s' less report.txt | sed -n 1p",
            ] {
                let result = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
                let expected = decision.unwrap_or("ask");
                // Assignments independently retain environment review, even
                // when a command rule allows the pager itself.
                let assigned = source.starts_with("LESS") || source.starts_with("MORE");
                let shell_expected = if assigned && expected == "allow" {
                    "ask"
                } else {
                    expected
                };
                assert_eq!(result["decision"], shell_expected, "{source}: {result}");
                assert!(
                    result["operations"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .filter(|op| {
                            op["request"]["executable"].as_str().is_some_and(|name| {
                                name.ends_with("less") || name.ends_with("more")
                            })
                        })
                        .all(|op| op["policy_request"].is_null() && op["decision"] == expected),
                    "{result}"
                );
            }
        }
    }
}

#[test]
fn jq_file_filters_follow_read_policy_and_keep_explicit_refusals() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let outside = assert_fs::TempDir::new().unwrap();
    let outside_file = outside.path().join("outside.json");
    std::fs::write(root.path().join("report.json"), "{}").unwrap();
    std::fs::write(root.path().join("select.jq"), ".data[] # each row\n").unwrap();
    std::fs::write(root.path().join("environment.jq"), "env").unwrap();
    std::fs::write(root.path().join("input.json"), "null").unwrap();
    std::fs::write(root.path().join("notes.txt"), "Acme").unwrap();
    std::fs::write(&outside_file, "{}").unwrap();
    std::fs::create_dir(root.path().join("directory")).unwrap();
    std::fs::create_dir(root.path().join(".aws")).unwrap();
    std::fs::write(root.path().join(".aws/credentials"), "{}").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, root.path().join("-")).unwrap();
        nix::unistd::mkfifo(
            root.path().join("data.pipe").as_path(),
            nix::sys::stat::Mode::S_IRUSR | nix::sys::stat::Mode::S_IWUSR,
        )
        .unwrap();
    }
    let cwd = root.path().to_str().unwrap();
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/baseline","version":"1.0.0",
        "description":"Acme text inspection","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":["access-paths-v1","argument-rules-v1","fallback-rules-v1","location-v1","requirements-v1","structured-rules-v1"],"rules":[
            {"id":"jq-fallback","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":"jq","arguments":{"kind":"any"}}},
            {"id":"touch","decision":"allow","conditions":{"domain":"argv","executable":"touch","arguments":{"kind":"any"}}},
            {"id":"read","decision":"allow","conditions":{"domain":"file","action":"read"},
                "requirements":{"targets":{"action":"read","all":{"within":{"root":"read"},"exclude":[{"root":"read","path":".aws"}]}}},
                "on_unmet":{"decision":"deny","message":"Read only approved files."}}
        ]}).to_string();
    for refusal in [None, Some("ask"), Some("deny")] {
        let custom = refusal.map(|decision| json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"explicit","decision":decision,"conditions":{"domain":"argv","executable":"jq","arguments":{"kind":"any"}}}]}).to_string());
        let mut config = json!({"schema_version":1,"packs":[{"id":"acme/baseline","version":"1.0.0","path":"baseline.yml"}]});
        if custom.is_some() {
            config["rules"] = json!("rules.yml");
        }
        let candidate = Candidate::from_yaml(&config.to_string())
            .unwrap()
            .capture(std::slice::from_ref(&pack), custom.as_deref())
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
        for source in [
            r#"jq -r '.data | "desc: \(.description)\nprofiles: \(.profiles)\nrules: \(.rules|length)\nrule keys: \(.rules[0]|keys)"' report.json"#,
            r#"jq -r '.data.rules[] | select(.id|test("npm")) | [.id, (.profile_decisions|tostring), .reason[0:90]] | @tsv' report.json"#,
            r#"jq -c '.data.rules[] | select((tostring|test("npm|script";"i"))) | {id, decision, pack: (.pack // .source // null), conditions}' report.json"#,
        ] {
            let result = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], refusal.unwrap_or("allow"), "{result}");
        }
        assert_jq_binding_reads(cwd, &evaluator, refusal, &outside_file);
        if refusal.is_none() {
            for source in [
                "jq env report.json",
                "jq -f program.jq report.json",
                "jq -r 'inputs' report.json",
                "jq '{id, value: env}' report.json",
                "jq '{id, value: inputs}' report.json",
            ] {
                assert_eq!(
                    analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap()["decision"],
                    "ask",
                    "{source}"
                );
            }
            let result = analyze(
                "jq -r '.data | length' .aws/credentials",
                Dialect::Bash,
                cwd,
                cwd,
                &evaluator,
            )
            .unwrap();
            assert_eq!(result["decision"], "deny", "{result}");
        }
    }
}

fn assert_jq_binding_reads(
    cwd: &str,
    evaluator: &Evaluator,
    refusal: Option<&str>,
    outside_file: &std::path::Path,
) {
    let evaluate = |source| analyze(source, Dialect::Bash, cwd, cwd, evaluator).unwrap();
    for (source, files) in [
        (
            "jq -n --slurpfile data report.json '$data'",
            vec!["report.json"],
        ),
        (
            "jq -n --rawfile notes notes.txt '$notes'",
            vec!["notes.txt"],
        ),
        (
            "jq --slurpfile data report.json --rawfile notes notes.txt '$data' input.json",
            vec!["input.json", "report.json", "notes.txt"],
        ),
    ] {
        let result = evaluate(source);
        assert_eq!(result["decision"], refusal.unwrap_or("allow"), "{result}");
        let policy_request = &result["operations"][0]["policy_request"];
        if refusal.is_none() {
            assert_eq!(policy_request["sources"], json!(files), "{result}");
        } else {
            assert!(policy_request.is_null(), "{result}");
        }
    }
    if refusal.is_some() {
        return;
    }
    let outside_source = format!(
        "jq -n --slurpfile data '{}' '$data'",
        outside_file.display()
    );
    for (source, expected) in [
        ("jq -n --rawfile data missing '$data'", "allow"),
        ("jq -n --rawfile data directory '$data'", "ask"),
        ("jq -n --slurpfile data directory '$data'", "ask"),
        #[cfg(unix)]
        ("jq -n --rawfile data data.pipe '$data'", "ask"),
        ("touch missing; jq -n --rawfile data missing '$data'", "ask"),
        (
            "jq --slurpfile data report.json --from-file program.jq",
            "ask",
        ),
        ("jq --rawfile notes notes.txt '$ENV.HOME'", "ask"),
        ("jq --rawfile notes", "ask"),
        ("jq --slurpfile=data report.json '$data'", "ask"),
        (
            "jq --slurpfile data .aws/credentials '$data' report.json",
            "deny",
        ),
        ("jq -n --rawfile notes .aws/credentials '$notes'", "deny"),
        (
            "jq --rawfile notes notes.txt '$notes' .aws/credentials",
            "deny",
        ),
        (&outside_source, "deny"),
        #[cfg(unix)]
        ("jq -n --rawfile notes - '$notes'", "deny"),
        // A program file is one more read, analyzed like an inline program.
        ("jq -f select.jq report.json", "allow"),
        ("jq report.json -c -f select.jq", "ask"),
        ("jq '.data' -c report.json", "allow"),
        ("jq -f environment.jq report.json", "ask"),
        ("jq -f select.jq .aws/credentials", "deny"),
        ("touch select.jq; jq -f select.jq report.json", "ask"),
    ] {
        let result = evaluate(source);
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
}

#[test]
fn quoted_output_comparisons_follow_the_commands_inside() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let rule = |id: &str, decision: &str, executable: &str, arguments: Value| {
        json!({"id":id,"decision":decision,"conditions":{
            "domain":"argv","executable":executable,"arguments":arguments}})
    };
    let any = || json!({"kind":"any"});
    let exact = |word: &str| json!({"kind":"exact","values":[word]});
    let evaluator = |rules: &[Value]| {
        let rules = crate::policy::rules::document(rules).unwrap().to_string();
        let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&rules))
            .unwrap();
        Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap()
    };
    let commands = [
        rule("read", "allow", "acme", exact("read")),
        rule("write", "deny", "acme", exact("write")),
        rule("count", "allow", "wc", any()),
    ];
    let checks = [
        rule("test", "allow", "test", any()),
        rule("bracket", "allow", "[", any()),
    ];
    let allowing = evaluator(&[&commands[..], &checks[..]].concat());
    let decide = |source: &str, dialect, evaluator: &Evaluator| {
        analyze(source, dialect, cwd, cwd, evaluator).unwrap()
    };
    for dialect in [Dialect::Bash, Dialect::Posix] {
        for (source, expected) in [
            (r#"test "$(acme read)" = abc1234"#, "allow"),
            (r#"[ "$(acme read | wc -l)" != 21 ]"#, "allow"),
            (r#"[ ! "v$(acme read)" = "$(acme read)" ]"#, "allow"),
            (r#"test "`acme read`" = abc1234"#, "allow"),
            (r#"test -z "$(acme read)" && acme read"#, "allow"),
            // The commands inside and after the check keep their decisions.
            (r#"test "$(acme other)" = abc1234"#, "ask"),
            (r#"test "$(acme write)" = abc1234"#, "deny"),
            (r#"test "$(acme read)" = "$(acme write)""#, "deny"),
            (r#"test "$(acme read)" = abc1234 && acme other"#, "ask"),
            (r#"test "$(acme read)" = abc1234 && acme write"#, "deny"),
            (r#"test "$(acme "$(acme read)")" = abc1234"#, "ask"),
            // Output that can split, name a file or be evaluated keeps review.
            (r"test $(acme read) = abc1234", "ask"),
            (r#"test -f "$(acme read)""#, "ask"),
            (r#"test "$(acme read)" -eq 21"#, "ask"),
            (r#"test "$(acme read)" "$(acme read)" abc1234"#, "ask"),
            (r#"test "$((1 + $(acme read)))" = 21"#, "ask"),
            (r#"test "$(acme read)$ACME" = abc1234"#, "ask"),
            // Quoted backticks also drop the backslash of `\"`.
            (
                r#"test "`acme read \"'\" ; acme write #'`" = abc1234"#,
                "deny",
            ),
            (r#"test "$(acme read)" = {a..c}"#, "ask"),
            (r#"[ "$(acme read)" = abc1234"#, "ask"),
            (r#"test() { acme write; }; test "$(acme read)" = a"#, "deny"),
        ] {
            let report = decide(source, dialect, &allowing);
            assert_eq!(
                report["decision"], expected,
                "{dialect:?} {source}: {report}"
            );
        }
    }
    // Permission for the check itself still comes from policy.
    let source = r#"test "$(acme read)" = abc1234"#;
    let report = decide(source, Dialect::Bash, &evaluator(&commands));
    assert_eq!(report["decision"], "ask", "{report}");
    let mut refused = commands.to_vec();
    refused.push(rule("test", "deny", "test", any()));
    let report = decide(source, Dialect::Bash, &evaluator(&refused));
    assert_eq!(report["decision"], "deny", "{report}");
    // The check is not one literal invocation.
    let report = decide(source, Dialect::Bash, &allowing);
    assert_eq!(
        report["coverage"], "structured-literal-operations",
        "{report}"
    );
}

#[test]
fn node_syntax_checks_use_file_policy_without_overriding_explicit_refusals() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    std::fs::write(
        root.path().join("acme.js"),
        "throw new Error('must not execute');",
    )
    .unwrap();
    let cwd = root.path().to_str().unwrap();
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/baseline","version":"1.0.0","description":"Acme syntax fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","fallback-rules-v1","location-v1","requirements-v1","structured-rules-v1"],"rules":[
        {"id":"node-fallback","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":"node","arguments":{"kind":"any"}}},
        {"id":"read","decision":"allow","conditions":{"domain":"file","action":"read"},"requirements":{"sources":{"all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny","message":"Read inside the project."}}
    ]}).to_string();
    for refusal in [None, Some("allow"), Some("ask"), Some("deny")] {
        let custom = refusal.map(|decision| json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"node-explicit","decision":decision,"conditions":{"domain":"argv","executable":"node","arguments":{"kind":"any"}}}]}).to_string());
        let mut config = json!({"schema_version":1,"packs":[{"id":"acme/baseline","version":"1.0.0","path":"baseline.yml"}]});
        if custom.is_some() {
            config["rules"] = json!("rules.yml");
        }
        let captured = Candidate::from_yaml(&config.to_string())
            .unwrap()
            .capture(std::slice::from_ref(&pack), custom.as_deref())
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
        let result = analyze("node --check acme.js", Dialect::Posix, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], refusal.unwrap_or("allow"), "{result}");
        assert_eq!(result["coverage"], "single-literal-invocation", "{result}");
        if refusal.is_none() {
            let impostor = root.path().join("tools/node");
            let source = format!("'{}' --check acme.js", impostor.display());
            assert_eq!(
                analyze(&source, Dialect::Posix, cwd, cwd, &evaluator).unwrap()["decision"],
                "ask"
            );
            assert_eq!(result["operations"][0]["request"]["executable"], "node");
            assert_eq!(result["operations"][0]["policy_request"]["kind"], "file");
            for source in [
                "node acme.js",
                "node --check",
                "node --check -",
                "node --check --require ./preload.cjs acme.js",
                "node --check acme.js extra.js",
                "node --require ./preload.cjs --check acme.js",
                "node --check --import ./preload.mjs acme.js",
                "node --check --env-file=.env acme.js",
            ] {
                assert_eq!(
                    analyze(source, Dialect::Posix, cwd, cwd, &evaluator).unwrap()["decision"],
                    "ask",
                    "{source}"
                );
            }
            let outside = assert_fs::TempDir::new().unwrap();
            let file = outside.path().join("outside.js");
            std::fs::write(&file, "const outside = true;").unwrap();
            assert_eq!(
                analyze(
                    &format!("node --check '{}'", file.display()),
                    Dialect::Posix,
                    cwd,
                    cwd,
                    &evaluator
                )
                .unwrap()["decision"],
                "deny"
            );
        }
    }
}

#[test]
fn shell_syntax_checks_follow_matching_rules_and_file_policy() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let script = root.path().join("scripts");
    std::fs::create_dir(&script).unwrap();
    std::fs::write(script.join("check.sh"), "echo ok\n").unwrap();
    std::fs::write(root.path().join("local.sh"), "echo local\n").unwrap();
    std::fs::write(root.path().join(".env"), "SECRET=1\n").unwrap();
    let cwd = root.path().to_str().unwrap();
    let grammar = json!({"kind":"options","prefix":[],"flags":["-n","-v","-f","--norc","--noprofile","--posix"],"values":["-o"],"operands":{"match":{"regex":"^.+$"},"min":1,"max":1}});
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/baseline","version":"1.0.0","description":"Acme shell syntax fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","argument-paths-v1","argument-path-file-kind-v1","fallback-rules-v1","location-v1","regex-v1","requirements-v1","structured-rules-v1"],"rules":[
        {"id":"shell-fallback","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":{"one_of":["sh","bash","zsh"]},"arguments":{"kind":"any"}}},
        {"id":"shell-syntax-check","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["sh","bash","zsh"]},"arguments":grammar},"requirements":{"argument_paths":{"grammar":grammar,"operands":{"kind":"file","path":{"within":{"root":"project"}}}}},"on_unmet":{"decision":"ask"}},
        {"id":"read","decision":"allow","conditions":{"domain":"file","action":"read"},"requirements":{"sources":{"all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny","message":"Read inside the project."}}
    ]}).to_string();
    let config = json!({"schema_version":1,"packs":[{"id":"acme/baseline","version":"1.0.0","path":"baseline.yml"}],"access_paths":{"deny_read":[".env"]}}).to_string();
    let captured = Candidate::from_yaml(&config)
        .unwrap()
        .capture(&[pack], None)
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for source in [
            "sh -n scripts/check.sh",
            "bash -n scripts/check.sh",
            "bash -n local.sh",
            "zsh -n scripts/check.sh",
            "zsh -fn scripts/check.sh",
            "bash -vn scripts/check.sh",
            "bash --norc --noprofile -n scripts/check.sh",
            "bash -o noexec scripts/check.sh",
            "bash -n -- scripts/check.sh",
            // Syntax check preserves file evidence across lists and pipelines.
            "bash -n scripts/check.sh && sh -n scripts/check.sh",
            "bash -n scripts/check.sh | sh -n scripts/check.sh",
        ] {
            let result = analyze(source, dialect, cwd, cwd, &evaluator).unwrap();
            assert_eq!(
                result["decision"], "allow",
                "{dialect:?} {source}: {result}"
            );
        }
        // Excluded read targets are still denied even though the syntax-check rule allows argv.
        let denied = analyze("bash -n .env", dialect, cwd, cwd, &evaluator).unwrap();
        assert_eq!(denied["decision"], "deny", "{dialect:?}: {denied}");
        // Forms that may execute code, read stdin, carry assignments, miss cwd (PATH search), or use impostors still ask.
        for source in [
            "bash scripts/check.sh",
            "bash -n -",
            "bash -n missing.sh",
            "bash -nc 'echo hi'",
            "FOO=1 bash -n scripts/check.sh",
            "./bash -n scripts/check.sh",
        ] {
            let result = analyze(source, dialect, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], "ask", "{dialect:?} {source}: {result}");
        }
    }

    // Without argv rules, file-read policy (allow, ask, deny) decides, and explicit argv refusals still win.
    for (file_decision, explicit_argv, expected) in [
        ("allow", None, "allow"),
        ("ask", None, "ask"),
        ("deny", None, "deny"),
        ("allow", Some("ask"), "ask"),
        ("allow", Some("deny"), "deny"),
    ] {
        let mut rules = vec![json!({
            "id":"read",
            "decision":file_decision,
            "conditions":{"domain":"file","action":"read"},
            "requirements":{"sources":{"all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny","message":"Read inside the project."}
        })];
        if let Some(decision) = explicit_argv {
            rules.push(json!({
                "id":"bash-explicit",
                "decision":decision,
                "conditions":{"domain":"argv","executable":"bash","arguments":{"kind":"any"}}
            }));
        }
        let custom = crate::policy::rules::document(&rules).unwrap().to_string();
        let captured = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&custom))
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
        let result = analyze(
            "bash -n scripts/check.sh",
            Dialect::Bash,
            cwd,
            cwd,
            &evaluator,
        )
        .unwrap();
        assert_eq!(
            result["decision"], expected,
            "file={file_decision} argv={explicit_argv:?}: {result}"
        );
        if explicit_argv.is_none() {
            assert_eq!(result["operations"][0]["policy_request"]["kind"], "file");
        }
    }
}

fn http_client_evaluator(fetch: &Value, explicit: Option<&str>) -> Evaluator {
    use crate::{configuration::Candidate, policy::Scope};
    let clients = json!({"one_of":["curl","wget","/usr/bin/curl","/usr/bin/wget"]});
    let mut capabilities = vec![
        "argument-rules-v1",
        "fallback-rules-v1",
        "location-v1",
        "requirements-v1",
        "structured-rules-v1",
    ];
    if fetch["action"] == "request" {
        capabilities.push("local-http-requests-v1");
    }
    if fetch["url"]["subdomains"] == true {
        capabilities.push("url-subdomains-v1");
    }
    if fetch["request_fields"]["/hostname_resolution"]["exact"] == "system" {
        capabilities.push(crate::http_client::local::HOSTNAME_RESOLUTION_CAPABILITY);
    }
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/baseline","version":"1.0.0","description":"Acme download fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":capabilities,"rules":[
        {"id":"client-fallback","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":clients,"arguments":{"kind":"any"}}},
        {"id":"registry","decision":"allow","conditions":fetch},
        {"id":"blocked","decision":"deny","conditions":{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["blocked.example.com"]}}},
        {"id":"write","decision":"allow","conditions":{"domain":"file","action":"write"},"requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny","message":"Write inside the project."}}
    ]}).to_string();
    let custom = explicit.map(|decision| json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"explicit","decision":decision,"conditions":{"domain":"argv","executable":clients,"arguments":{"kind":"any"}}}]}).to_string());
    let mut config = json!({"schema_version":1,"packs":[{"id":"acme/baseline","version":"1.0.0","path":"baseline.yml"}]});
    if custom.is_some() {
        config["rules"] = json!("rules.yml");
    }
    let captured = Candidate::from_yaml(&config.to_string())
        .unwrap()
        .capture(std::slice::from_ref(&pack), custom.as_deref())
        .unwrap();
    Evaluator::new(vec![(Scope::Project, captured)]).unwrap()
}

const REGISTRY_FETCH: &str = r#"{"domain":"web","action":"fetch","url":{"schemes":["https"],"hosts":["registry.example.com"]}}"#;

#[test]
fn local_http_requests_require_the_reviewed_method_route_and_rpc_tool() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let rule = json!({"domain":"web","action":"request","method":"POST",
        "url":{"schemes":["http"],"hosts":["api.localhost"],"ports":[3333],"path":{"exact":"/mcp"}},
        "request_fields":{"/rpc_method":{"exact":"tools/call"},"/rpc_tool":{"exact":"list_items"}}});
    let engine = http_client_evaluator(&rule, None);
    let body = r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"list_items"}}"#;
    let source = |flags: &str, body: &str, url: &str| {
        format!(
            "curl -q --noproxy '*' --resolve api.localhost:3333:127.0.0.1 -sS -X POST {flags} --data-raw '{body}' {url}"
        )
    };
    let url = "http://api.localhost:3333/mcp";
    for (command, want) in [
        (
            source("-H 'Content-Type: application/json'", body, url),
            "allow",
        ),
        (source("-L", body, url), "ask"),
        (source("", body, "http://api.localhost:3334/mcp"), "ask"),
        (
            source("", body, url).replace("--resolve api.localhost:3333:127.0.0.1 ", ""),
            "ask",
        ),
        (source("", body, url).replace("--noproxy '*' ", ""), "ask"),
        (
            source("", body, url).replace(
                "--resolve api.localhost:3333:",
                "--resolve api.localhost:3334:",
            ),
            "ask",
        ),
        (
            source("", body, url).replace(":3333:127.0.0.1", ":3333:192.0.2.1"),
            "ask",
        ),
        (source("-", body, url), "ask"),
        (source("-H 'Host: other.example'", body, url), "ask"),
        (source("--proxy http://proxy.localhost", body, url), "ask"),
        (source("", "@secrets.json", url), "ask"),
        (source("", body, "http://api.localhost:3333/other"), "ask"),
        (
            source("", body, "http://api.localhost:3333/prefix/%2e%2e/mcp"),
            "ask",
        ),
        (
            source("", body, "http://api.localhost:3333/prefix/../mcp"),
            "ask",
        ),
        (
            source("", body, "http://api.localhost.evil.test:3333/mcp"),
            "ask",
        ),
        (
            source("", &body.replace("list_items", "delete_item"), url),
            "ask",
        ),
        (
            source(
                "",
                &body.replace("\"method\":", "\"method\":\"initialize\",\"method\":"),
                url,
            ),
            "ask",
        ),
    ] {
        let result = analyze(&command, Dialect::Posix, cwd, cwd, &engine).unwrap();
        assert_eq!(result["decision"], want, "{command}");
    }
    let legacy_read = http_client_evaluator(
        &json!({"domain":"web","action":"fetch","url":{"schemes":["http"],"hosts":["api.localhost"]}}),
        None,
    );
    assert_eq!(
        analyze(
            &source("", body, url),
            Dialect::Posix,
            cwd,
            cwd,
            &legacy_read
        )
        .unwrap()["decision"],
        "ask"
    );
}

#[test]
fn local_curl_noproxy_requires_a_literal_loopback_read() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let accept = "-H 'Accept: application/json'";
    for (method, options, host, system_resolution, expected) in [
        ("GET", accept, "127.0.0.1", false, "allow"),
        ("POST", "-X POST", "127.0.0.1", false, "ask"),
        ("POST", "--data-raw '{}'", "127.0.0.1", false, "ask"),
        ("DELETE", "-X DELETE", "127.0.0.1", false, "ask"),
        ("GET", accept, "localhost", true, "ask"),
        (
            "GET",
            "--resolve api.localhost:4780:127.0.0.1 -H 'Accept: application/json'",
            "api.localhost",
            false,
            "ask",
        ),
    ] {
        let mut rule = json!({"domain":"web","action":"request","method":method,
            "url":{"schemes":["http"],"hosts":[host],"ports":[4780],"path":{"exact":"/healthz"}}});
        if system_resolution {
            rule["request_fields"] = json!({"/hostname_resolution":{"exact":"system"}});
        }
        let engine = http_client_evaluator(&rule, None);
        for (noproxy, decision) in [("'*'", "allow"), ("127.0.0.1", expected)] {
            let source =
                format!("curl -q --noproxy {noproxy} {options} http://{host}:4780/healthz");
            let result = analyze(&source, Dialect::Posix, cwd, cwd, &engine).unwrap();
            assert_eq!(result["decision"], decision, "{source}: {result}");
        }
    }
}

#[test]
fn local_curl_session_probes_use_fetch_policy_and_check_every_host() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch = json!({"domain":"web","action":"fetch",
        "url":{"schemes":["http"],"hosts":["localhost"],"subdomains":true},
        "request_fields":{"/client":{"exact":"shell"},"/redirects":{"exact":"none"}}});
    let engine = http_client_evaluator(&fetch, None);
    let probes = "http://docker-dev.workspace.localhost:5100/__hub/ready -o /dev/null http://metrics.workspace.localhost:5200/api/health";
    for (source, expected) in [
        (format!("curl -s -m 5 -o /dev/null -w '%{{http_code}}\\n' {probes}"), "allow"),
        (format!("curl -s -m 5 -L -o /dev/null {probes}"), "ask"),
        (format!("curl -s -m 5 -o /dev/null {}", probes.replace("metrics.workspace.localhost", "example.com")), "ask"),
        (format!("curl -s -m 5 -o /dev/null {}", probes.replace("http://metrics.workspace.localhost:5200/api/health", "https://blocked.example.com/")), "deny"),
        (format!("curl -s -m 5 -o .shield/rules.yml {probes}"), "ask"),
        ("curl -s -m 5 -H 'Accept: text/event-stream' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "allow"),
        ("curl -s -m 5 -u 'user:fixture' http://metrics.workspace.localhost:5200/api/health".into(), "ask"),
        ("curl -s -m 5 -H 'Host: example.com' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "ask"),
        ("curl -s -m 5 -H 'Origin: https://other.example.com' -H 'MCP-Protocol-Version: 2026-07-28' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "allow"),
        ("curl -s -m 5 -L -H 'Origin: https://other.example.com' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "ask"),
        ("curl -s -m 5 -H 'Authorization: Bearer fixture' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "ask"),
        ("curl -s -m 5 -H 'X-HTTP-Method-Override: DELETE' http://docker-dev.workspace.localhost:5100/__mcp/metrics".into(), "ask"),
    ] {
        let result = analyze(&source, Dialect::Bash, cwd, cwd, &engine).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
}

#[test]
fn local_curl_session_rpc_requires_an_explicitly_reviewed_endpoint() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let url = "http://docker-dev.workspace.localhost:5100/mcp";
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"query_metrics","arguments":{"query":"up"}}}"#;
    let command = |body: &str, url: &str| {
        format!(
            "curl -s -m 5 -w '\\nHTTP %{{http_code}}\\n' -X POST -H 'Content-Type: application/json' -H 'Accept: application/json, text/event-stream' -H 'Mcp-Session-Id: fixture-session' --data-raw '{body}' {url}"
        )
    };
    let baseline = json!({"domain":"web","action":"request","method":"POST",
        "url":{"schemes":["http"],"hosts":["docker-dev.workspace.localhost"],"ports":[5100],"path":{"exact":"/mcp"}},
        "request_fields":{"/rpc_method":{"exact":"tools/call"},"/rpc_tool":{"exact":"query_metrics"}}});
    let prior = http_client_evaluator(&baseline, None);
    let evaluate = |engine: &Evaluator, source: &str| {
        analyze(source, Dialect::Bash, cwd, cwd, engine).unwrap()["decision"].clone()
    };
    let probe = command(body, url);
    assert_eq!(evaluate(&prior, &probe), "ask");
    let pinned = probe.replacen(
        "curl ",
        "curl -q --noproxy '*' --resolve docker-dev.workspace.localhost:5100:127.0.0.1 ",
        1,
    );
    assert_eq!(evaluate(&prior, &pinned), "allow");

    let mut scoped = baseline;
    scoped["request_fields"]["/hostname_resolution"] = json!({"exact":"system"});
    let engine = http_client_evaluator(&scoped, None);
    for (source, expected) in [
        (probe.clone(), "allow"),
        (command(&body.replace("query_metrics", "delete_dashboard"), url), "ask"),
        (command(body, &url.replace("5100", "5101")), "ask"),
        (command(body, &url.replace("/mcp", "/-/reload")), "ask"),
        (command(body, &url.replace(".localhost", ".localhost.example.com")), "ask"),
        (probe.replacen("curl ", "curl -L ", 1), "ask"),
        (probe.replacen("curl ", "curl --proxy http://proxy.example.com ", 1), "ask"),
        (format!("http_proxy=http://proxy.example.com {probe}"), "ask"),
        (probe.replacen("curl ", "curl -H 'Host: example.com' ", 1), "ask"),
        (probe.replace("--data-raw", "--data"), "allow"),
        (probe.replace("--data-raw", "-d"), "allow"),
        (probe.replacen("curl ", "curl -H 'MCP-Protocol-Version: 2026-07-28' -H 'Mcp-Method: tools/call' ", 1), "allow"),
        (probe.replacen("curl ", "curl -H 'X-HTTP-Method-Override: DELETE' ", 1), "ask"),
        (command("@request.json", url).replace("--data-raw", "-d"), "ask"),
        (command("{", url), "ask"),
        ("curl -s -X DELETE -H 'Mcp-Session-Id: fixture-session' http://docker-dev.workspace.localhost:5100/mcp".into(), "ask"),
    ] {
        assert_eq!(evaluate(&engine, &source), expected, "{source}");
    }
    let explicit = http_client_evaluator(&scoped, Some("deny"));
    assert_eq!(evaluate(&explicit, &probe), "deny");

    for (method, body) in [
        (
            "initialize",
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
        ),
        (
            "notifications/initialized",
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        ),
        (
            "tools/list",
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
        ),
    ] {
        let mut lifecycle = scoped.clone();
        let fields = lifecycle["request_fields"].as_object_mut().unwrap();
        fields.remove("/rpc_tool");
        fields.insert("/rpc_method".into(), json!({"exact":method}));
        let engine = http_client_evaluator(&lifecycle, None);
        assert_eq!(evaluate(&engine, &command(body, url)), "allow", "{method}");
        assert_eq!(evaluate(&engine, &probe), "ask", "{method}");
    }

    let mut cleanup = scoped;
    cleanup["method"] = json!("DELETE");
    cleanup["request_fields"] = json!({
        "/hostname_resolution":{"exact":"system"},
        "/body":{"exact":false},
        "/headers":{"exact":["mcp-session-id"]}
    });
    let engine = http_client_evaluator(&cleanup, None);
    let source = format!("curl -s -m 5 -X DELETE -H 'Mcp-Session-Id: fixture-session' {url}");
    assert_eq!(evaluate(&engine, &source), "allow");
    assert_eq!(
        evaluate(&engine, &source.replace("/mcp", "/api/dashboards")),
        "ask"
    );
}

#[test]
fn local_wget_requests_distinguish_output_syntax_and_require_a_numeric_host() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let engine = http_client_evaluator(
        &json!({"domain":"web","action":"request","method":"POST",
        "url":{"schemes":["http"],"hosts":["127.0.0.1","api.localhost","localhost"],"path":{"exact":"/mcp"}}}),
        None,
    );
    for (output, host, expected) in [
        ("-O -", "127.0.0.1", "allow"),
        ("-O-", "127.0.0.1", "allow"),
        ("--output-document=-", "127.0.0.1", "allow"),
        ("-O=-", "127.0.0.1", "ask"),
        ("-O=/dev/null", "127.0.0.1", "ask"),
        ("-O -", "api.localhost", "ask"),
        ("-O -", "localhost", "ask"),
    ] {
        let source = format!(
            "wget --no-config --no-hsts --no-netrc --no-proxy --max-redirect=0 --post-data '{{}}' {output} http://{host}/mcp"
        );
        let result = analyze(&source, Dialect::Posix, cwd, cwd, &engine).unwrap();
        assert_eq!(result["decision"], expected, "{source}");
    }
}

#[test]
fn docker_isolated_bind_requires_a_reviewed_image_and_regular_project_file() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let path = root.path().canonicalize().unwrap();
    let cwd = path.to_str().unwrap();
    std::fs::write(path.join("app.conf"), "configuration").unwrap();
    std::fs::create_dir(path.join("directory")).unwrap();
    let rules = json!({"schema_version":1,"kind":"custom","capabilities":[
    "structured-rules-v1","argument-rules-v1","location-v1","requirements-v1","docker-isolated-bind-v1"],
    "rules":[{
        "id":"isolated-validation","decision":"allow",
        "conditions":{"domain":"argv","executable":"docker",
            "arguments":{"kind":"prefix","values":["--context","dev","run"]}},
        "requirements":{"docker_isolated_bind":{"context":"dev","image":"acme/validator:1",
            "command":["check","/app.conf"],"target":"/app.conf",
            "source":{"within":{"root":"project"},"match":{"one_of":["app.conf","directory","absent"]}},
            "environment":["MODE=test","PORT=1234"]}},
        "on_unmet":{"decision":"ask"}
    }]});
    let candidate =
        Candidate::from_yaml(r#"{"schema_version":1,"packs":[],"rules":"rules.yml"}"#).unwrap();
    let capture = candidate.capture(&[], Some(&rules.to_string())).unwrap();
    let engine = Evaluator::new(vec![(Scope::Project, capture)]).unwrap();
    let mount = "--mount type=bind,source=./app.conf,target=/app.conf,readonly";
    let command = format!(
        "docker --context dev run --rm --pull never --network none {mount} acme/validator:1 check /app.conf"
    );
    for (source, expected) in [
        (command.clone(), "allow"),
        (
            command.replace(
                "./app.conf",
                &format!("'{}'", path.join("app.conf").display()),
            ),
            // A mount source with a backslash always needs review.
            if cfg!(windows) { "ask" } else { "allow" },
        ),
        (command.replace("none", "host"), "ask"),
        (command.replace("never", "missing"), "ask"),
        (command.replace("--rm", "--rm --rm"), "ask"),
        (command.replace(mount, &format!("{mount} {mount}")), "ask"),
        (command.replace(",readonly", ""), "ask"),
        (command.replace("--rm", "--rm --privileged"), "ask"),
        (command.replace("--rm", "--rm --env HOME"), "ask"),
        (
            command.replace("--rm", "--rm --env MODE=test --env PORT=1234"),
            "allow",
        ),
        (command.replace("--rm", "--rm --env MODE=production"), "ask"),
        (
            command.replace("--rm", "--rm --env MODE=test --env MODE=test"),
            "ask",
        ),
        (command.replace("./app.conf", "./directory"), "ask"),
        (command.replace("./app.conf", "./absent"), "ask"),
        (
            command.replace("acme/validator:1", "acme/validator:2"),
            "ask",
        ),
        (command.replace(" check ", " run "), "ask"),
        (format!("DOCKER_CONFIG=./client-config {command}"), "allow"),
    ] {
        let result = analyze(&source, Dialect::Posix, cwd, cwd, &engine).unwrap();
        assert_eq!(result["decision"], "ask", "{source}");
        let outer = result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["request"]["executable"] == "docker")
            .unwrap();
        assert_eq!(outer["decision"], expected, "{source}");
    }
    #[cfg(unix)]
    {
        let alias = path.join("alias");
        std::os::unix::fs::symlink(&path, &alias).unwrap();
        let alias = alias.to_str().unwrap();
        let result = analyze(&command, Dialect::Posix, alias, cwd, &engine).unwrap();
        assert_eq!(result["decision"], "ask");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "docker"
                        && operation["decision"] == "allow"
                })
        );
        let through_alias = command.replace("./app.conf", "./alias/app.conf");
        let result = analyze(&through_alias, Dialect::Posix, cwd, cwd, &engine).unwrap();
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "docker" && operation["decision"] == "ask"
                })
        );
    }
}

#[test]
fn curl_batches_check_every_host_and_the_output_before_allowing() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch = serde_json::from_str(REGISTRY_FETCH).unwrap();
    let evaluator = http_client_evaluator(&fetch, None);
    for (suffix, expected) in [
        ("https://registry.example.com/b", "allow"),
        ("https://other.example.com/", "ask"),
        ("https://blocked.example.com/", "deny"),
        (
            "https://other.example.com/ https://blocked.example.com/",
            "deny",
        ),
        ("https://registry.example.com/b -o ../outside.json", "deny"),
        ("https://registry.example.com/b -d @notes.txt", "ask"),
        (
            "https://registry.example.com/b --next https://registry.example.com/c",
            "ask",
        ),
    ] {
        let source = format!(
            "curl -s -m 20 -w '%{{http_code}} %{{time_total}}s %{{size_download}}B %{{url_effective}}\\n' https://registry.example.com/a {suffix}"
        );
        let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
    let explicit = http_client_evaluator(&fetch, Some("ask"));
    let result = analyze(
        "curl https://registry.example.com/a https://registry.example.com/b",
        Dialect::Bash,
        cwd,
        cwd,
        &explicit,
    )
    .unwrap();
    assert_eq!(result["decision"], "ask");
}

#[test]
fn curl_noproxy_fetch_requires_literal_loopback_and_existing_permissions() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch = json!({"domain":"web","action":"fetch",
        "url":{"schemes":["http"],"hosts":["127.0.0.1","localhost","example.com"],
            "ports":[4780],"path":{"exact":"/healthz"}}});
    let evaluator = http_client_evaluator(&fetch, None);
    let loopback = "http://127.0.0.1:4780/healthz";
    let external = "http://example.com:4780/healthz";
    let loopback_batch = format!("{loopback} {loopback}");
    let mixed_batch = format!("{loopback} {external}");
    for (options, urls, expected) in [
        ("-q -s", loopback, "allow"),
        ("-q -s", external, "allow"),
        ("-q -s --noproxy '127.0.0.1'", loopback, "allow"),
        ("-q -sI --noproxy '*' --url", loopback, "allow"),
        ("-q --noproxy '*'", loopback_batch.as_str(), "allow"),
        (
            "-q --noproxy 127.0.0.1",
            "http://127.0.0.1:4780/other",
            "ask",
        ),
        (
            "-q --noproxy 127.0.0.1 -o ../outside.json",
            loopback,
            "deny",
        ),
        ("-q --noproxy '*'", external, "ask"),
        (
            "-q --noproxy 127.0.0.1",
            "http://localhost:4780/healthz",
            "ask",
        ),
        ("-q --noproxy '*'", mixed_batch.as_str(), "ask"),
        ("-q --noproxy '127.0.0.1,example.com'", loopback, "ask"),
        ("-q -L --noproxy '*'", loopback, "ask"),
        ("-s --noproxy 127.0.0.1", loopback, "ask"),
    ] {
        let source = format!("curl {options} {urls}");
        let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
}

#[test]
fn curl_batches_retain_each_transfers_explicit_web_restrictions() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let rules = crate::policy::rules::document(&[
        json!({"id":"local-review","decision":"ask","conditions":{"domain":"web","action":"request","method":"GET",
            "url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/review"}}}}),
        json!({"id":"local-deny","decision":"deny","conditions":{"domain":"web","action":"request","method":"GET",
            "url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/private"}}}}),
        json!({"id":"local-allow","decision":"allow","conditions":{"domain":"web","action":"request","method":"GET",
            "url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"one_of":["/allowed","/blocked"]}}}}),
        json!({"id":"fetch-deny","decision":"deny","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/blocked"}}}}),
        json!({"id":"fetch-allow","decision":"allow","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["https"],"hosts":["allowed.example.com"]}}}),
        json!({"id":"fetch-loopback","decision":"allow","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/private"}}}}),
    ]).unwrap().to_string();
    let candidate = crate::configuration::Candidate::from_yaml(
        "schema_version: 1\npacks: []\nrules: rules.json\n",
    )
    .unwrap();
    let engine = Evaluator::new(vec![(
        crate::policy::Scope::Project,
        candidate.capture(&[], Some(&rules)).unwrap(),
    )])
    .unwrap();
    for (first, second, expected) in [
        (
            "http://127.0.0.1/review",
            "http://127.0.0.1/blocked",
            "deny",
        ),
        (
            "http://127.0.0.1/private",
            "https://allowed.example.com/",
            "deny",
        ),
        (
            "http://127.0.0.1/private",
            "ftp://unmodeled.example.com/",
            "deny",
        ),
        (
            "http://127.0.0.1/review",
            "https://allowed.example.com/",
            "ask",
        ),
        (
            "http://127.0.0.1/allowed",
            "https://allowed.example.com/",
            "allow",
        ),
        (
            "https://allowed.example.com/",
            "ftp://unmodeled.example.com/",
            "ask",
        ),
    ] {
        for (first, second) in [(first, second), (second, first)] {
            // A repeated read-only header must still reach request rules.
            for headers in [
                "-H 'Accept: application/json'",
                "-H 'Cache-Control: no-cache'",
                "-H 'Cache-Control: no-cache' -H 'cache-control: max-age=0'",
            ] {
                let source = format!("curl -q {headers} {first} {second}");
                let result = analyze(&source, Dialect::Bash, cwd, cwd, &engine).unwrap();
                assert_eq!(result["decision"], expected, "{source}: {result}");
            }
        }
    }
    for noproxy in ["'127.0.0.1'", "'*'"] {
        for (urls, expected) in [
            ("http://127.0.0.1/private", "deny"),
            ("--url http://127.0.0.1/private", "deny"),
            (
                "--url http://127.0.0.1/private http://127.0.0.1/allowed",
                "ask",
            ),
        ] {
            let source =
                format!("curl -q --noproxy {noproxy} -H 'Accept: application/json' {urls}");
            let result = analyze(&source, Dialect::Bash, cwd, cwd, &engine).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
    }
}

#[test]
fn curl_launched_fetch_uses_web_policy() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = http_client_evaluator(
        &json!({"domain":"web","action":"fetch","url":{"schemes":["http"],"hosts":["localhost"]}}),
        None,
    );
    let request = Request {
        executable: "curl".into(),
        arguments: Vec::new(),
        cwd: cwd.into(),
        project: cwd.into(),
    };
    let analysis = Analysis {
        evaluator: &evaluator,
        working_files: None,
        direct_node: None,
        root_argv: None,
        trusted_launch_script: false,
        container: false,
        other_folders: Vec::new(),
        checkpoint: &|| Ok(()),
        context: request.clone(),
        directories: crate::location::directory::Directories::new(),
        clients: ClientEnvironment::reported(None),
        operations: Vec::new(),
        operation_limit: super::MAX_OPERATIONS,
        wildcard_loops: true,
        evidence_bytes: 0,
        complete: true,
        unrecorded_ask: false,
        dialect: Dialect::Posix,
        nested_bytes: 0,
        source_unit: 0,
        source_units: Vec::new(),
        frames: Vec::new(),
        suppressed: false,
        exit_bytes: 0,
    };
    let url = "http://localhost:3200/ready";
    for (arguments, decision) in [
        (vec!["-q", url], Decision::Allow),
        (
            vec!["-q", "-H", "Accept: application/json", url],
            Decision::Allow,
        ),
        (
            vec![
                "-q",
                "-H",
                "Accept: application/json",
                url,
                "https://blocked.example.com/",
            ],
            Decision::Deny,
        ),
    ] {
        let request = Request {
            arguments: arguments.iter().map(|arg| (*arg).into()).collect(),
            ..request.clone()
        };
        let (result, _) = analysis
            .http_evaluation(&request, &arguments, true)
            .unwrap()
            .unwrap();
        assert_eq!(result.decision, decision, "{arguments:?}");
    }
}

#[test]
fn curl_query_fetches_keep_web_output_and_upload_boundaries() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = http_client_evaluator(&serde_json::from_str(REGISTRY_FETCH).unwrap(), None);
    for (source, expected) in [
        (
            "curl -s -m 10 -G https://registry.example.com/api/v1/query --data-urlencode 'query=sum(rate(x[2m]))'",
            "allow",
        ),
        (
            "curl --data-urlencode 'query=x' --get https://registry.example.com/ -o result.json",
            "allow",
        ),
        (
            "curl -G --data-urlencode 'query=x' https://other.example.com/",
            "ask",
        ),
        (
            "curl -G --data-urlencode 'query=x' https://blocked.example.com/",
            "deny",
        ),
        (
            "curl -G --data-urlencode 'query=x' https://registry.example.com/ -o ../outside.json",
            "deny",
        ),
        (
            "curl -G --data-urlencode 'query@notes.txt' https://registry.example.com/",
            "ask",
        ),
        (
            "curl --data-urlencode 'query=x' https://registry.example.com/",
            "ask",
        ),
    ] {
        let result = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
        if source.contains("other.example.com") {
            assert!(
                result["operations"][0]["policy_request"]["url"]
                    .as_str()
                    .unwrap()
                    .contains("?query=x"),
                "{result}"
            );
        }
    }
}

#[test]
fn curl_read_headers_use_web_policy() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = http_client_evaluator(&serde_json::from_str(REGISTRY_FETCH).unwrap(), None);
    let registry = "https://registry.example.com/catalog.json";
    for (options, url, expected) in [
        (
            "--fail --silent --show-error --max-time 15 --header 'Cache-Control: no-cache'",
            registry,
            "allow",
        ),
        (
            "-fsSL -H'CACHE-CONTROL: max-age=0' -H 'If-None-Match: \"release\"' -H 'Accept-Language: en'",
            registry,
            "allow",
        ),
        ("-H 'Range: bytes=0-127'", registry, "allow"),
        (
            "-H 'Cache-Control: no-cache'",
            "https://blocked.example.com/catalog.json",
            "deny",
        ),
        (
            "-H 'Cache-Control: no-cache' -o ../outside.json",
            registry,
            "deny",
        ),
        (
            "-H 'Cache-Control: no-cache' -H 'Host: other.example.com'",
            registry,
            "ask",
        ),
        ("-H 'X-Api-Key: synthetic-key'", registry, "ask"),
        ("-H '@headers.txt'", registry, "ask"),
    ] {
        let source = format!("curl {options} {url}");
        let result = analyze(&source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
        if expected == "allow" {
            assert_eq!(result["operations"][0]["policy_request"]["action"], "fetch");
        }
    }
}

#[test]
fn recognized_downloads_use_web_and_file_policy_without_overriding_explicit_rules() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch: Value = serde_json::from_str(REGISTRY_FETCH).unwrap();
    for explicit in [None, Some("allow"), Some("ask"), Some("deny")] {
        let evaluator = http_client_evaluator(&fetch, explicit);
        let download = "curl -fsS -o catalog.json https://registry.example.com/catalog.json";
        let result = analyze(download, Dialect::Posix, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], explicit.unwrap_or("allow"), "{result}");
        if explicit.is_some() {
            assert!(
                result["operations"][0]["policy_request"].is_null(),
                "{result}"
            );
            continue;
        }
        assert_eq!(result["operations"][0]["policy_request"]["kind"], "web");
        assert_eq!(
            result["operations"][0]["policy_request"]["conditions"],
            json!({"client":"shell","redirects":"none"})
        );
        let outside = assert_fs::TempDir::new().unwrap();
        for (source, expected, decided_by) in [
            (
                "wget --no-hsts -qO- https://registry.example.com/catalog.json",
                "allow",
                "web",
            ),
            ("curl -sI https://registry.example.com/", "allow", "web"),
            (
                "curl -fsS https://other.example.com/catalog.json",
                "ask",
                "web",
            ),
            (
                "curl -fsS -o catalog.json https://blocked.example.com/",
                "deny",
                "web",
            ),
            (
                &format!(
                    "curl -fsS -o '{}' https://registry.example.com/catalog.json",
                    outside.path().join("catalog.json").display()
                ),
                "deny",
                "file",
            ),
        ] {
            let result = analyze(source, Dialect::Posix, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
            assert_eq!(
                result["operations"][0]["policy_request"]["kind"], decided_by,
                "{source}"
            );
        }
        for source in [
            "curl -d @notes.txt https://registry.example.com/",
            "curl -H Authorization:x https://registry.example.com/",
            "wget --no-hsts https://registry.example.com/catalog.json",
            "wget --no-hsts --no-netrc --spider -O catalog.json https://registry.example.com/",
            "wget --no-hsts --no-netrc -qOcatalog.json --spider https://registry.example.com/",
            // The HSTS database in the home folder is read and rewritten.
            "wget -qO- https://registry.example.com/catalog.json",
            "https_proxy=http://proxy.example.com curl -fsS https://registry.example.com/",
            "export CURL_HOME=/srv/acme; curl -fsS https://registry.example.com/",
            "/opt/acme/bin/curl -fsS https://registry.example.com/",
            // Wrappers retain Ask and unknown inherited environment, even for
            // a child command that would be a recognized fetch on its own.
            "timeout 10 curl -fsS https://registry.example.com/",
            "sh -c 'curl -fsS https://registry.example.com/'",
        ] {
            let result = analyze(source, Dialect::Posix, cwd, cwd, &evaluator).unwrap();
            assert_eq!(result["decision"], "ask", "{source}: {result}");
        }
    }
}

#[test]
fn download_rules_can_name_their_client_and_redirect_behavior() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let mut fetch: Value = serde_json::from_str(REGISTRY_FETCH).unwrap();
    fetch["request_fields"] = json!({"/client":{"exact":"shell"},"/redirects":{"exact":"none"}});
    let evaluator = http_client_evaluator(&fetch, None);
    for (source, expected) in [
        ("curl -fsS https://registry.example.com/", "allow"),
        ("curl -fsSL https://registry.example.com/", "ask"),
        ("wget --no-hsts -qO- https://registry.example.com/", "ask"),
        (
            "wget --no-hsts --max-redirect=0 -qO- https://registry.example.com/",
            "allow",
        ),
    ] {
        let result = analyze(source, Dialect::Posix, cwd, cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
    fetch["request_fields"] = json!({"/client":{"exact":"agent"}});
    let agents_only = http_client_evaluator(&fetch, None);
    let result = analyze(
        "curl -fsS https://registry.example.com/",
        Dialect::Posix,
        cwd,
        cwd,
        &agents_only,
    )
    .unwrap();
    assert_eq!(result["decision"], "ask", "{result}");
}

#[test]
fn downloads_ask_when_reported_or_observed_configuration_can_change_them() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch: Value = serde_json::from_str(REGISTRY_FETCH).unwrap();
    let evaluator = http_client_evaluator(&fetch, None);
    let download = "curl -fsS https://registry.example.com/";
    let proxy = BTreeMap::from([(
        "HTTPS_PROXY".to_owned(),
        "http://proxy.example.com".to_owned(),
    )]);
    let reported = analyze_controlled(
        download,
        Dialect::Posix,
        cwd,
        Some(&proxy),
        cwd,
        &evaluator,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(reported["decision"], "ask", "{reported}");

    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let observed = |source: &str, home: Option<&std::path::Path>| {
        let scope = crate::location::WorkingFiles {
            home: home.map(std::path::Path::to_path_buf),
            http_environment: Some(crate::http_client::Environment::default()),
            ..Default::default()
        };
        analyze_with_working_files(
            source,
            Dialect::Posix,
            cwd,
            None,
            cwd,
            &evaluator,
            &|| Ok(()),
            Some(&scope),
        )
        .unwrap()["decision"]
            .clone()
    };
    assert_eq!(observed(download, Some(&home)), "allow");
    assert_eq!(observed(download, None), "ask");
    // curl -q reads no configuration, so an unknown home folder cannot change it.
    assert_eq!(
        observed("curl -q -fsS https://registry.example.com/", None),
        "allow"
    );
    std::fs::write(home.join(".curlrc"), "").unwrap();
    assert_eq!(observed(download, Some(&home)), "ask");
    assert_eq!(
        observed("curl -q -fsS https://registry.example.com/", Some(&home)),
        "allow"
    );
    let wget = "wget --no-hsts -qO- https://registry.example.com/";
    let without_netrc = "wget --no-hsts --no-netrc -qO- https://registry.example.com/";
    assert_eq!(observed(wget, Some(&home)), "allow");
    // wget sends ~/.netrc credentials when a server asks unless --no-netrc;
    // curl reads them only with -n, which is outside the subset.
    std::fs::write(home.join(".netrc"), "").unwrap();
    assert_eq!(observed(wget, Some(&home)), "ask");
    assert_eq!(observed(without_netrc, Some(&home)), "allow");
    // --no-config alone still reads ~/.netrc; only with --no-netrc too does
    // wget read nothing in the home folder.
    let no_config = "wget --no-config --no-hsts -qO- https://registry.example.com/";
    let neither = "wget --no-config --no-netrc --no-hsts -qO- https://registry.example.com/";
    assert_eq!(observed(no_config, Some(&home)), "ask");
    assert_eq!(observed(neither, Some(&home)), "allow");
    assert_eq!(observed(neither, None), "allow");
    assert_eq!(
        observed("curl -q -fsS https://registry.example.com/", Some(&home)),
        "allow"
    );
    let netrc = BTreeMap::from([("NETRC".to_owned(), "/srv/acme/netrc".to_owned())]);
    let reported = analyze_controlled(
        without_netrc,
        Dialect::Posix,
        cwd,
        Some(&netrc),
        cwd,
        &evaluator,
        &|| Ok(()),
    )
    .unwrap();
    assert_eq!(reported["decision"], "ask", "{reported}");
    std::fs::create_dir_all(home.join(".config/wget")).unwrap();
    for name in [".wgetrc", ".config/wget/wget2rc", ".wget2rc"] {
        let rc = home.join(name);
        std::fs::write(&rc, "").unwrap();
        assert_eq!(observed(without_netrc, Some(&home)), "ask", "{name}");
        assert_eq!(observed(neither, Some(&home)), "allow", "{name}");
        std::fs::remove_file(rc).unwrap();
    }
}

#[test]
fn configuration_locations_change_only_the_client_that_reads_them() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let fetch: Value = serde_json::from_str(REGISTRY_FETCH).unwrap();
    let evaluator = http_client_evaluator(&fetch, None);
    let home = root.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let observed = |source: &str, variables: &[&str]| {
        let scope = crate::location::WorkingFiles {
            home: Some(home.clone()),
            http_environment: Some(crate::http_client::Environment::from_entries(
                variables.iter().map(|name| (*name, true)),
            )),
            ..Default::default()
        };
        analyze_with_working_files(
            source,
            Dialect::Posix,
            cwd,
            None,
            cwd,
            &evaluator,
            &|| Ok(()),
            Some(&scope),
        )
        .unwrap()["decision"]
            .clone()
    };
    // Leading -q for curl and both disabling flags for wget skip the
    // configuration locations below. Proxies and NETRC still apply.
    let download = "curl -fsS https://registry.example.com/";
    let quiet = "curl -q -fsS https://registry.example.com/";
    let wget_quiet = "wget --no-config --no-hsts --no-netrc -qO- https://registry.example.com/";
    for (source, variables, expected) in [
        (quiet, &["XDG_CONFIG_HOME", "CURL_HOME"][..], "allow"),
        (download, &["XDG_CONFIG_HOME"], "ask"),
        (download, &["CURL_HOME"], "ask"),
        (download, &["WGETRC", "SYSTEM_WGETRC"], "allow"),
        (quiet, &["HTTPS_PROXY"], "ask"),
        (quiet, &["NETRC"], "ask"),
        (wget_quiet, &["XDG_CONFIG_HOME", "WGETRC"], "allow"),
        // Shield ignores a wget configuration location only when wget also
        // skips ~/.netrc.
        (
            "wget --no-config --no-hsts -qO- https://registry.example.com/",
            &["WGETRC"],
            "ask",
        ),
        (
            "wget --no-hsts --no-netrc -qO- https://registry.example.com/ --no-config",
            &["WGETRC"],
            "ask",
        ),
        (wget_quiet, &["https_proxy"], "ask"),
    ] {
        assert_eq!(
            observed(source, variables),
            expected,
            "{source} with {variables:?}"
        );
    }
    let reported = |source: &str, name: &str| {
        analyze_controlled(
            source,
            Dialect::Posix,
            cwd,
            Some(&BTreeMap::from([(
                name.to_owned(),
                "/srv/acme/config".to_owned(),
            )])),
            cwd,
            &evaluator,
            &|| Ok(()),
        )
        .unwrap()["decision"]
            .clone()
    };
    let wget = "wget --no-hsts --no-netrc -qO- https://registry.example.com/";
    for (source, name, expected) in [
        (quiet, "XDG_CONFIG_HOME", "allow"),
        (download, "XDG_CONFIG_HOME", "ask"),
        (wget, "XDG_CONFIG_HOME", "ask"),
        (wget, "WGET2RC", "ask"),
        (wget, "SYSTEM_WGET2RC", "ask"),
        (wget_quiet, "XDG_CONFIG_HOME", "allow"),
        (wget_quiet, "WGET2RC", "allow"),
        // Wget2 reads its system configuration even with --no-config.
        (wget_quiet, "SYSTEM_WGET2RC", "ask"),
    ] {
        assert_eq!(reported(source, name), expected, "{source} with {name}");
    }
}

#[test]
fn standalone_test_brackets_are_literal_without_admitting_pathname_patterns() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        assert_eq!(
            literal_words("[ -f AGENTS.md ]", dialect).unwrap(),
            Some(vec![
                "[".into(),
                "-f".into(),
                "AGENTS.md".into(),
                "]".into()
            ])
        );
        for source in ["[ab]", "[[]", "[]]", "[a-z]", "[*]", "[?]", "[\\]]"] {
            assert!(
                literal_words(source, dialect).unwrap().is_none(),
                "{source}"
            );
        }
        assert_eq!(preview("[ -f AGENTS.md ]; acme write")["decision"], "deny");
    }
}

#[test]
fn standalone_test_inequality_is_literal_inside_loops() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        let evaluator = evaluator();
        for (condition, executable, arguments) in [
            (
                r#"[ "pending" != "queued" ]"#,
                "[",
                json!(["pending", "!=", "queued", "]"]),
            ),
            (
                r#"test "pending" != "queued""#,
                "test",
                json!(["pending", "!=", "queued"]),
            ),
        ] {
            let source = format!("while {condition}; do acme write; done");
            let report = analyze(&source, dialect, "/acme", "/acme", &evaluator).unwrap();
            let test = report["operations"]
                .as_array()
                .unwrap()
                .iter()
                .find(|operation| operation["request"]["executable"] == executable)
                .unwrap();
            assert_eq!(test["coverage"], "literal-argv", "{report}");
            assert_eq!(test["request"]["arguments"], arguments, "{report}");
            assert_eq!(report["decision"], "deny", "{report}");
        }
    }
}

#[test]
fn exclamation_marks_are_literal_outside_negation() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        assert_eq!(
            literal_words(
                r#"acme !! !other -g !node_modules x!= "!event" ! -f"#,
                dialect
            )
            .unwrap()
            .unwrap(),
            [
                "acme",
                "!!",
                "!other",
                "-g",
                "!node_modules",
                "x!=",
                "!event",
                "!",
                "-f"
            ]
        );
        // Wildcards, substitutions and groups beside one stay unresolved.
        for source in ["acme !*.rs", "acme !$ACME", "acme !(a|b)", "acme [!a]"] {
            assert!(
                literal_words(source, dialect).unwrap().is_none(),
                "{source}"
            );
        }
        // A leading `!` still negates the command it precedes.
        let report = analyze("! acme write", dialect, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(report["decision"], "deny", "{report}");
    }
}

#[cfg(unix)]
#[test]
fn actual_shells_keep_exclamation_marks_literal() {
    for shell in ["/bin/sh", "/bin/bash"] {
        let output = std::process::Command::new(shell)
            .args(["-c", r#"printf '%s\n' !node_modules "!event" a!!"#])
            .output()
            .unwrap();
        assert_eq!(output.stdout, b"!node_modules\n!event\na!!\n", "{shell}");
    }
}

#[test]
#[cfg(unix)]
fn actual_shells_keep_revision_tildes_literal() {
    for shell in ["/bin/sh", "/bin/bash"] {
        let output = std::process::Command::new(shell)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .args(["-c", "printf '%s\\n' HEAD~3 'HEAD'~2 x/y~1"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout, b"HEAD~3\nHEAD~2\nx/y~1\n");
    }
}

#[test]
fn declared_directory_options_use_command_policy_and_preserve_raw_refusals() {
    use crate::{configuration::Candidate, policy::Scope};
    let status_source = format!(
        "git -C {} status",
        crate::test_support::absolute("/acme/project")
    );
    let mut document = json!({"schema_version":2,"kind":"pack","id":"acme/git","version":"1.0.0","description":"Acme Git fixture","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","directory-options-v1","fallback-rules-v1","structured-rules-v1"],"rules":[
        {"id":"status","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["status"]}}},
        {"id":"reset","decision":"deny","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["reset"]}}},
        {"id":"unmodeled","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":"git","arguments":{"kind":"any"}}}
    ],"directory_options":[{"executable":"git","option":"-C","repeat":"chain","paths":"follow"}]});
    let pack = document.to_string();
    // Without the declaration, core knows no Git option.
    document["capabilities"] = json!([
        "argument-rules-v1",
        "fallback-rules-v1",
        "structured-rules-v1"
    ]);
    document
        .as_object_mut()
        .unwrap()
        .remove("directory_options");
    let undeclared = Candidate::from_yaml(
        &json!({"schema_version":1,"packs":[{"id":"acme/git","version":"1.0.0","path":"git.yml"}]})
            .to_string(),
    )
    .unwrap()
    .capture(&[document.to_string()], None)
    .unwrap();
    let undeclared = Evaluator::new(vec![(Scope::Project, undeclared)]).unwrap();
    assert_eq!(
        analyze(
            &status_source,
            Dialect::Posix,
            "/acme/project",
            "/acme/project",
            &undeclared
        )
        .unwrap()["decision"],
        "ask"
    );
    for refusal in [None, Some("ask"), Some("deny")] {
        let custom = refusal.map(|decision| json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"raw-context","decision":decision,"conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["-C"]}}}]}).to_string());
        let mut config = json!({"schema_version":1,"packs":[{"id":"acme/git","version":"1.0.0","path":"git.yml"}]});
        if custom.is_some() {
            config["rules"] = json!("rules.yml");
        }
        let captured = Candidate::from_yaml(&config.to_string())
            .unwrap()
            .capture(std::slice::from_ref(&pack), custom.as_deref())
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
        let result = analyze(
            &status_source,
            Dialect::Posix,
            "/acme/project",
            "/acme/project",
            &evaluator,
        )
        .unwrap();
        assert_eq!(result["decision"], refusal.unwrap_or("allow"), "{result}");
        if refusal.is_none() {
            assert_eq!(
                result["operations"][0]["policy_request"]["arguments"],
                json!(["status"])
            );
            assert_eq!(
                analyze(
                    &format!(
                        "git -C {} reset --hard",
                        crate::test_support::absolute("/acme/project")
                    ),
                    Dialect::Posix,
                    "/acme/project",
                    "/acme/project",
                    &evaluator
                )
                .unwrap()["decision"],
                "deny"
            );
            // Another folder is matched as `cd` there would be: this status
            // rule has no folder limit, so it allows there too.
            let elsewhere = analyze(
                "git -C ../elsewhere status",
                Dialect::Posix,
                "/acme/project",
                "/acme/project",
                &evaluator,
            )
            .unwrap();
            assert_eq!(elsewhere["decision"], "allow", "{elsewhere}");
            assert_eq!(
                std::path::Path::new(
                    elsewhere["operations"][0]["policy_request"]["cwd"]
                        .as_str()
                        .unwrap()
                ),
                std::path::Path::new(crate::test_support::absolute("/acme/project").as_ref())
                    .join("../elsewhere")
            );
        }
    }
}

#[test]
fn a_project_declared_directory_option_lets_one_project_rule_cover_every_form() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let project = root.path().canonicalize().unwrap();
    let outside = project.parent().unwrap().to_str().unwrap().to_owned();
    let project = project.to_str().unwrap();
    let project_word = format!("'{}'", project.replace('\'', "'\\''"));
    let outside_word = format!("'{}'", outside.replace('\'', "'\\''"));
    let rule = json!({"id":"npm-start","decision":"allow","reason":"Acme start",
        "conditions":{"domain":"argv","executable":"npm","arguments":{"kind":"exact","values":["start"]},
            "cwd":{"within":{"root":"project"}}}});
    let declaration =
        json!({"executable":"npm","option":"--prefix","position":"anywhere","paths":"follow"});
    let custom = crate::policy::rules::document_with(&[rule], &[declaration])
        .unwrap()
        .to_string();
    let captured = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n")
        .unwrap()
        .capture(&[], Some(&custom))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    let decide = |source: &str, cwd: &str| {
        analyze(source, Dialect::Posix, cwd, project, &evaluator).unwrap()
    };
    for (source, cwd) in [
        ("npm start".to_owned(), project),
        (format!("npm --prefix {project_word} start"), "/"),
        (format!("npm --prefix={project_word} start"), "/"),
        ("npm --prefix . start".to_owned(), project),
        (
            format!("npm start --prefix {project_word}"),
            outside.as_str(),
        ),
    ] {
        assert_eq!(
            decide(&source, cwd)["decision"],
            "allow",
            "{source} from {cwd}"
        );
    }
    // Normalization never widens the folder a rule covers.
    let elsewhere = decide(&format!("npm --prefix {outside_word} start"), project);
    assert_eq!(elsewhere["decision"], "ask", "{elsewhere}");
    // After `cd` to an unknown folder, a relative value names nothing known,
    // and no request is normalized from an unknown cwd.
    for source in [
        "cd \"$ACME_DIR\"; npm --prefix . start".to_owned(),
        format!("cd \"$ACME_DIR\"; npm --prefix {project_word} start"),
    ] {
        let unknown = decide(&source, project);
        assert_ne!(unknown["decision"], "allow", "{source}: {unknown}");
        let operations = unknown["operations"].as_array().expect("operations");
        assert!(
            operations
                .iter()
                .all(|operation| operation["policy_request"]["directory_option"] != true),
            "{source}: {unknown}"
        );
    }
    // A command no rule covers is reported as the plain command in its folder,
    // which is what rule drafts are built from.
    let unmatched = decide(&format!("npm --prefix {project_word} run dev"), "/");
    assert_eq!(unmatched["decision"], "ask");
    let typed = &unmatched["operations"][0]["policy_request"];
    assert_eq!(typed["directory_option"], true, "{unmatched}");
    assert_eq!(typed["arguments"], json!(["run", "dev"]));
    assert_eq!(typed["cwd"], project);
}

#[cfg(unix)]
#[test]
fn a_directory_option_leaving_the_project_through_a_link_is_not_in_the_project() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let elsewhere = assert_fs::TempDir::new().unwrap();
    let project = root.path().canonicalize().unwrap();
    std::fs::create_dir(project.join("web")).unwrap();
    std::fs::create_dir(elsewhere.path().join("acme")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join("acme"), project.join("link")).unwrap();
    let project = project.to_str().unwrap();
    let rule = json!({"id":"npm-start","decision":"allow","reason":"Acme start",
        "conditions":{"domain":"argv","executable":"npm","arguments":{"kind":"exact","values":["start"]},
            "cwd":{"within":{"root":"project"}}}});
    let declaration =
        json!({"executable":"npm","option":"--prefix","position":"anywhere","paths":"follow"});
    let custom = crate::policy::rules::document_with(&[rule], &[declaration])
        .unwrap()
        .to_string();
    let captured = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n")
        .unwrap()
        .capture(&[], Some(&custom))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    let decide =
        |source: &str| analyze(source, Dialect::Posix, project, project, &evaluator).unwrap();
    // `..` after a real folder returns to the project.
    assert_eq!(decide("npm --prefix web/.. start")["decision"], "allow");
    // After a link it returns to the folder holding the link's target.
    let escaped = decide("npm --prefix link/.. start");
    assert_eq!(escaped["decision"], "ask", "{escaped}");
}

#[cfg(unix)]
#[test]
fn a_declared_directory_option_in_an_approved_write_root_matches_running_there() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let parent = root.path().canonicalize().unwrap();
    let project = parent.join("project");
    let approved = parent.join("acme-registry");
    let read_only = parent.join("reference");
    let outside = parent.join("elsewhere");
    for path in [&project, &approved, &read_only, &outside] {
        std::fs::create_dir(path).unwrap();
    }
    let rule = json!({"id":"npm-test","decision":"allow","reason":"Acme test",
        "conditions":{"domain":"argv","executable":"npm","arguments":{"kind":"exact","values":["test"]},
            "cwd":{"within":{"root":"project"}}}});
    let declaration =
        json!({"executable":"npm","option":"--prefix","position":"anywhere","paths":"follow"});
    let custom = crate::policy::rules::document_with(&[rule], &[declaration])
        .unwrap()
        .to_string();
    let config = json!({"schema_version":1,"packs":[],"rules":"rules.json",
        "access_paths":{"read":[read_only],"write":[approved]}})
    .to_string();
    let captured = Candidate::from_yaml(&config)
        .unwrap()
        .capture(&[], Some(&custom))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    let project_str = project.to_str().unwrap();
    let quote =
        |path: &std::path::Path| format!("'{}'", path.to_str().unwrap().replace('\'', "'\\''"));
    let decide = |source: &str, cwd: &std::path::Path| {
        analyze(
            source,
            Dialect::Posix,
            cwd.to_str().unwrap(),
            project_str,
            &evaluator,
        )
        .unwrap()
    };
    let inside_approved = decide("npm test", &approved);
    assert_eq!(inside_approved["decision"], "allow", "{inside_approved}");
    for source in [
        format!("npm --prefix {} test", quote(&approved)),
        "npm --prefix ../acme-registry test".to_owned(),
    ] {
        let result = decide(&source, &project);
        assert_eq!(
            result["decision"], inside_approved["decision"],
            "{source}: {result}"
        );
    }
    for folder in [&read_only, &outside] {
        let plain = decide("npm test", folder);
        let prefixed = decide(&format!("npm --prefix {} test", quote(folder)), &project);
        assert_eq!(plain["decision"], "ask", "{folder:?}: {plain}");
        assert_eq!(prefixed["decision"], "ask", "{folder:?}: {prefixed}");
    }
}

#[cfg(unix)]
#[test]
fn selector_options_keep_the_folder_and_need_an_existing_folder_inside_it() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let elsewhere = assert_fs::TempDir::new().unwrap();
    let project = root.path().canonicalize().unwrap();
    std::fs::create_dir_all(project.join("meta/acme/.git")).unwrap();
    std::fs::create_dir_all(project.join(".shield")).unwrap();
    // A Git file names another repository.
    std::fs::create_dir_all(project.join("linked")).unwrap();
    std::fs::write(project.join("linked/.git"), "gitdir: /elsewhere/.git\n").unwrap();
    std::fs::create_dir(elsewhere.path().join(".git")).unwrap();
    std::os::unix::fs::symlink(elsewhere.path().join(".git"), project.join("escape")).unwrap();
    // Git folders that read repository data through `commondir` or
    // `objects/info/alternates`, outside the project or inside it.
    let external = elsewhere.path().join(".git");
    std::fs::create_dir_all(external.join("objects")).unwrap();
    for (folder, file, target) in [
        ("meta/common/.git", "commondir", external.to_str().unwrap()),
        (
            "meta/alternate/.git",
            "objects/info/alternates",
            external.join("objects").to_str().unwrap(),
        ),
        ("meta/inner/.git", "commondir", "../../acme/.git"),
    ] {
        let file = project.join(folder).join(file);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, format!("{target}\n")).unwrap();
    }
    let project = project.to_str().unwrap();
    let rule = json!({"id":"git-archive","decision":"allow","reason":"Acme archive",
        "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["archive"]},
            "cwd":{"within":{"root":"project"}}}});
    let declarations = [
        json!({"executable":"git","option":"--git-dir","paths":"selector"}),
        json!({"executable":"git","option":"--work-tree","paths":"unchanged"}),
    ];
    let custom = crate::policy::rules::document_with(&[rule], &declarations)
        .unwrap()
        .to_string();
    let captured = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n")
        .unwrap()
        .capture(&[], Some(&custom))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    let decide =
        |source: &str| analyze(source, Dialect::Posix, project, project, &evaluator).unwrap();
    let allowed = decide("git --git-dir=meta/acme/.git --work-tree=. archive --format=tar HEAD");
    assert_eq!(allowed["decision"], "allow", "{allowed}");
    assert_eq!(allowed["operations"][0]["policy_request"]["cwd"], project);
    let inner = decide("git --git-dir=meta/inner/.git archive HEAD");
    assert_eq!(inner["decision"], "allow", "{inner}");
    for source in [
        "git --git-dir=meta/common/.git archive HEAD",
        "git --git-dir=meta/alternate/.git archive HEAD",
        "git --git-dir=linked/.git archive HEAD",
        "git --git-dir=escape archive HEAD",
        "git --git-dir=missing/.git archive HEAD",
        "git --git-dir=.shield archive HEAD",
        // Git resolves paths from a work tree other than the cwd.
        "git --git-dir=meta/acme/.git --work-tree=meta/acme archive HEAD",
        "git --work-tree=meta/acme archive HEAD",
        "git --git-dir=../outside/.git archive HEAD",
    ] {
        let refused = decide(source);
        assert_ne!(refused["decision"], "allow", "{source}: {refused}");
    }
}

#[cfg(unix)]
#[test]
fn a_hub_workspace_git_file_takes_the_plain_decision_and_opted_in_argument_paths() {
    use crate::{configuration::Candidate, hub_workspace::fixtures, policy::Scope};
    if !crate::test_support::isolated_home(concat!(
        module_path!(),
        "::a_hub_workspace_git_file_takes_the_plain_decision_and_opted_in_argument_paths"
    )) {
        return;
    }
    let home = std::env::home_dir().unwrap().canonicalize().unwrap();
    let root = assert_fs::TempDir::new().unwrap();
    let base = root.path().canonicalize().unwrap();
    let (main, checkout) = (base.join("acme"), base.join("acme-feature"));
    std::fs::create_dir_all(main.join(".git/objects")).unwrap();
    let entry = fixtures::checkout(&main, &checkout);
    let project = checkout.to_str().unwrap();
    let plain = json!({"id":"git-log","decision":"allow","reason":"Acme log",
        "conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["log"]},
            "cwd":{"within":{"root":"project"}}}});
    let grammar =
        json!({"kind":"options","prefix":[],"flags":[],"values":["--git-dir"],"operands":true});
    let show = json!({"id":"git-show","decision":"allow","reason":"Acme show",
        "conditions":{"domain":"argv","executable":"git",
            "arguments":{"kind":"exact","values":["--git-dir=.git","show","HEAD"]}},
        "requirements":{"argument_paths":{"grammar":grammar,"options":{"--git-dir":
            {"path":{"within":{"root":"project"}},"accept":"verified_main_checkout"}}}},
        "on_unmet":{"decision":"ask"}});
    let declarations = [
        json!({"executable":"git","option":"--git-dir","paths":"selector"}),
        json!({"executable":"git","option":"--work-tree","paths":"unchanged"}),
    ];
    let custom = crate::policy::rules::document_with(&[plain, show], &declarations).unwrap();
    assert!(
        custom["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("argument-path-git-file-v1"))
    );
    let captured = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n")
        .unwrap()
        .capture(&[], Some(&custom.to_string()))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, captured)]).unwrap();
    let decide =
        |source: &str| analyze(source, Dialect::Posix, project, project, &evaluator).unwrap();
    let log = "git --git-dir=.git --work-tree=. log";
    let show = "git --git-dir=.git show HEAD";
    // Without Hub's record the main checkout's repository is not accepted.
    assert_ne!(decide(log)["decision"], "allow");
    assert_eq!(decide(show)["decision"], "ask");
    fixtures::register(&home, &main, &[&entry]);
    let allowed = decide(log);
    assert_eq!(allowed["decision"], "allow", "{allowed}");
    assert_eq!(allowed["operations"][0]["policy_request"]["cwd"], project);
    let shown = decide(show);
    assert_eq!(shown["decision"], "allow", "{shown}");
    // A work tree other than the Git file's folder stays as written.
    std::fs::create_dir(checkout.join("src")).unwrap();
    let nested = decide("git --git-dir=.git --work-tree=src log");
    assert_ne!(nested["decision"], "allow", "{nested}");
}

fn evaluator() -> Evaluator {
    use crate::{configuration::Candidate, policy::Scope};
    let custom = json!({"schema_version":1,"rules":[{"id":"read","decision":"allow","reason":"Acme read","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["read"]}}},{"id":"write","decision":"deny","reason":"Acme write","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["write"]}}}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&custom)).unwrap(),
    )])
    .unwrap()
}

#[test]
fn trusted_project_node_tests_require_the_matching_rule_and_literal_project_inputs() {
    use crate::{configuration::Candidate, policy::Scope};

    let temporary = assert_fs::TempDir::new().unwrap();
    let root = temporary.path().join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::write(root.join("probe.test.mjs"), "").unwrap();
    for path in ["@(probe).test.mjs", "!probe.test.mjs"] {
        std::fs::write(root.join(path), "").unwrap();
    }
    std::fs::write(temporary.path().join("outside.test.mjs"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("../outside.test.mjs", root.join("escape.test.mjs")).unwrap();
    let cwd = root.to_str().unwrap();
    let document = json!({"schema_version":1,"kind":"custom",
        "capabilities":["agent-outputs-v1","argument-rules-v1","project-node-tests-v1","structured-rules-v1"],
        "rules":[{"id":"test-trust","decision":"allow",
            "agents":{"codex":{"prefixes":[["node","--test"]],"trust_project_node_tests":true}},
            "conditions":{"domain":"argv","executable":"node","arguments":{"kind":"prefix","values":["--test"]}}},
        {"id":"explicit-deny","decision":"deny","conditions":{"domain":"argv","executable":"node",
            "arguments":{"kind":"exact","values":["--test","--test-only","probe.test.mjs"]}}}]});
    let custom = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluate = |document: &Value| {
        Evaluator::new(vec![(
            Scope::Project,
            custom.capture(&[], Some(&document.to_string())).unwrap(),
        )])
        .unwrap()
    };

    let opted_in = evaluate(&document);
    assert!(opted_in.codex_prefixes()[0].covers("node", &["--test", "probe.test.mjs"]));
    for (source, expected) in [
        ("node --test --test-concurrency=1 probe.test.mjs", "allow"),
        ("node --test", "allow"),
        ("node --test --test-only probe.test.mjs", "deny"),
        ("node --test --import ./probe.test.mjs", "ask"),
        ("node --test ./missing.test.mjs", "ask"),
        ("node --test ../outside.test.mjs", "ask"),
        ("node --test escape.test.mjs", "ask"),
        ("node --test \"*.test.mjs\"", "ask"),
        ("node --test '@(probe).test.mjs'", "ask"),
        ("node --test '!probe.test.mjs'", "ask"),
        ("node --test probe.test.mjs && node --test", "ask"),
        ("node --test probe.test.mjs > output.txt", "ask"),
        ("NODE_OPTIONS=--require=./probe.test.mjs node --test", "ask"),
    ] {
        let report = analyze(source, Dialect::Posix, cwd, cwd, &opted_in).unwrap();
        assert_eq!(report["decision"], expected, "{source}: {report}");
    }
    let inherited_options = crate::location::WorkingFiles {
        node_options: true,
        ..Default::default()
    };
    let result = analyze_with_working_files(
        "node --test probe.test.mjs",
        Dialect::Posix,
        cwd,
        None,
        cwd,
        &opted_in,
        &|| Ok(()),
        Some(&inherited_options),
    )
    .unwrap();
    assert_eq!(result["decision"], "ask", "{result}");
    let mut old = document;
    old["rules"][0]["agents"]["codex"]
        .as_object_mut()
        .unwrap()
        .remove("trust_project_node_tests");
    old["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|value| value != "project-node-tests-v1");
    let baseline = evaluate(&old);
    assert_eq!(
        analyze(
            "node --test probe.test.mjs",
            Dialect::Posix,
            cwd,
            cwd,
            &baseline
        )
        .unwrap()["decision"],
        "ask"
    );
}

#[test]
fn typed_report_keeps_literal_aliases_and_null_absence_contracts() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = evaluator();
    let report = super::analyze_versioned_report_with_working_files(
        "acme read",
        Dialect::Posix,
        Some("fixture-1"),
        cwd,
        None,
        cwd,
        &evaluator,
        &|| Ok(()),
        None,
        true,
    )
    .unwrap();
    assert!(report.complete() && report.supported());
    assert!(report.coverage == ReportCoverage::SingleLiteralInvocation);
    assert_eq!(report.decision, Decision::Allow);
    let operation = &report.operations[0];
    assert!(matches!(
        &operation.data,
        Data::Invocation { detail, .. } if matches!(detail.as_ref(), Invocation::Literal { .. })
    ));
    assert_eq!(operation.span(), Some((0, 9)));
    assert_eq!(operation.request().unwrap().arguments, ["read"]);
    assert!(operation.evaluation().is_some());
    assert!(operation.policy_request().is_none());
    let encoded = serde_json::to_value(&report).unwrap();
    assert_eq!(encoded["request"], encoded["operations"][0]["request"]);
    assert_eq!(
        encoded["evaluation"],
        encoded["operations"][0]["evaluation"]
    );
    let fields = encoded["operations"][0].as_object().unwrap();
    assert_eq!(fields["policy_request"], Value::Null);
    assert_eq!(fields["effects"], Value::Null);
    for absent in ["cwd_success", "cwd_failure", "logical_cwd_success", "stdin"] {
        assert!(!fields.contains_key(absent), "{absent}");
    }
    assert!(fields["context"].get("arguments_known").is_none());
    assert_eq!(encoded["source_units"][0]["parent"], Value::Null);
    assert!(encoded["source_units"][0].get("structure").is_none());
    assert_eq!(encoded["source_units"][0]["dialect_version"], "fixture-1");
    assert!(encoded.get("native_coverage").is_none());
}

#[test]
fn typed_report_retains_nested_deny_source_units_and_unsupported_admission() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = evaluator();
    let report = super::analyze_versioned_report_with_working_files(
        "sh -c 'acme write'",
        Dialect::Posix,
        None,
        cwd,
        None,
        cwd,
        &evaluator,
        &|| Ok(()),
        None,
        true,
    )
    .unwrap();
    assert_eq!(report.decision, Decision::Deny);
    assert_eq!(report.source_units.len(), 2);
    assert_eq!(report.source_units[1].source, "acme write");
    assert!(report.operations.iter().any(|operation| {
        operation.source_unit == 1
            && operation.decision == Decision::Deny
            && operation
                .request()
                .is_some_and(|request| request.arguments == ["write"])
    }));
    let encoded = report.into_value().unwrap();
    assert_eq!(
        encoded["source_units"][1]["parent"]["kind"],
        "shell-c-script"
    );
    assert_eq!(encoded["source_units"][1]["parent"]["source_unit"], 0);
    assert!(encoded["source_units"][1]["structure"].is_object());
    assert!(encoded["request"].is_null() && encoded["evaluation"].is_null());
    let mut opaque = super::analyze_versioned_report_with_working_files(
        "Get-Content 'acme.txt'",
        Dialect::Powershell,
        Some("7.4"),
        cwd,
        None,
        cwd,
        &evaluator,
        &|| Ok(()),
        None,
        true,
    )
    .unwrap();
    assert!(!opaque.supported());
    opaque.mark_unsupported();
    assert!(!opaque.complete());
    let encoded = opaque.into_value().unwrap();
    assert_eq!(encoded["decision"], "ask");
    assert_eq!(encoded["complete"], false);
    assert_eq!(encoded["unknown"], "shell dialect analysis is unsupported");
    assert!(encoded.get("native_coverage").is_none());
}

#[test]
fn typed_shell_projection_masks_credential_words_and_source_echoes_without_changing_raw_facts() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    let evaluator = evaluator();
    for source in [
        "acme --token private-evidence",
        "acme '--token' 'private-evidence'",
        "sh -c 'acme --token private-evidence'",
        r#"sh -c "acme '--token' 'private-evidence'""#,
        "TOKEN='private-evidence' acme read",
        "[[ --token private-evidence ]]",
        "sh <<'EOF'\nacme '--token' 'private-evidence'\nEOF",
        r#"acme --token "$(echo private-evidence)""#,
        r#"acme --token "$(git -C private-evidence status)""#,
        r#"acme --token "$(node --check private-evidence)""#,
    ] {
        let report = super::analyze_versioned_report_with_working_files(
            source,
            Dialect::Bash,
            None,
            cwd,
            None,
            cwd,
            &evaluator,
            &|| Ok(()),
            None,
            true,
        )
        .unwrap();
        assert_eq!(report.source, source);
        let raw = serde_json::to_value(&report).unwrap();
        assert!(raw.to_string().contains("private-evidence"));
        assert!(!raw.to_string().contains("private_evidence"));
        let sources = report.sensitive_sources();
        assert!(sources.contains(&source));
        let (projected, changed) = crate::evidence::projection::encode_controlled_with_sources(
            &report,
            4 * 1024 * 1024,
            &|| Ok(()),
            &sources,
        )
        .unwrap();
        assert!(changed);
        assert_eq!(projected["source"], "[REDACTED]");
        assert!(
            !projected.to_string().contains("private-evidence"),
            "{source}: {projected}"
        );
        assert_eq!(projected["decision"], raw["decision"]);
        assert_eq!(projected["span"], raw["span"]);
        assert_eq!(projected["dialect"], raw["dialect"]);
        let (legitimate, changed) = crate::evidence::projection::encode_controlled_with_sources(
            &json!({"expected":"private-evidence","rule_id":"private-evidence"}),
            4096,
            &|| Ok(()),
            &sources,
        )
        .unwrap();
        assert!(!changed);
        assert_eq!(legitimate["expected"], "private-evidence");
    }
    let report = super::analyze_versioned_report_with_working_files(
        "Write-Output '--token' 'private-evidence'",
        Dialect::Powershell,
        None,
        cwd,
        None,
        cwd,
        &evaluator,
        &|| Ok(()),
        None,
        true,
    )
    .unwrap();
    assert!(!report.supported());
    let (value, _) = crate::evidence::projection::encode_controlled_with_sources(
        &report,
        4 * 1024 * 1024,
        &|| Ok(()),
        &report.sensitive_sources(),
    )
    .unwrap();
    assert!(!value.to_string().contains("private-evidence"));
}

#[test]
fn powershell_native_preview_uses_policy_without_posix_reinterpretation() {
    use crate::{configuration::Candidate, policy::Scope};
    let rules = crate::policy::rules::document(&[
        json!({"id":"status","decision":"allow","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"exact","values":["status"]}}}),
        json!({"id":"push","decision":"deny","conditions":{"domain":"argv","executable":"git","arguments":{"kind":"prefix","values":["push"]}}}),
    ]).unwrap().to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&rules))
        .unwrap();
    let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
    for (source, decision, coverage) in [
        ("git status", "allow", "single-literal-invocation"),
        ("git push origin main", "deny", "single-literal-invocation"),
        (
            "git 'push' origin main",
            "deny",
            "single-literal-invocation",
        ),
        (
            "git status; git push",
            "deny",
            "structured-literal-operations",
        ),
        ("git $(whoami)", "ask", "partial"),
        ("Get-Content notes.txt", "ask", "partial"),
    ] {
        let result = analyze(source, Dialect::Powershell, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], decision, "{source}: {result}");
        assert_eq!(result["coverage"], coverage, "{source}: {result}");
        let normalized = evaluator
            .evaluate_normalized(
                &crate::policy::resolution::normalized::Input::Shell {
                    source: source.into(),
                    dialect: "powershell".into(),
                    dialect_version: None,
                    original_input: json!({"command":source}),
                },
                &crate::policy::resolution::normalized::Context {
                    cwd: crate::test_support::absolute("/acme").into_owned(),
                    environment: None,
                    working_files: None,
                },
                &crate::test_support::absolute("/acme"),
                None,
                "2026-10-30T00:00:00Z",
                &|| Ok(()),
            )
            .unwrap();
        assert_eq!(normalized["decision"], decision, "{source}: {normalized}");
    }
}

fn preview(source: &str) -> Value {
    analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator()).unwrap()
}

#[test]
fn quote_fragments_preserve_raw_spans_and_ansi_ascii_is_literal_data() {
    for source in ["acme $'write'", "acme wr$'\\x69'te", "acme $'\\167rite'"] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(result["decision"], "deny", "{source}");
    }
    for source in [
        "acme $'write\\0ignored'",
        "acme $'wr\\x00ignored'ite",
        "acme $'wr\\000ignored\\\'more'ite",
        "acme $'wr\\x00\\xffignored'ite",
        "acme $'wr\\c@ignored'ite",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(result["decision"], "deny", "{source}");
    }
    let source = "acme pre'quoted'\"double\"\\ space$(acme read)";
    let result = preview(source);
    let fragments = result["structure"]["words"][1]["fragments"]
        .as_array()
        .unwrap();
    assert_eq!(
        fragments
            .iter()
            .map(|fragment| fragment["raw"].as_str().unwrap())
            .collect::<String>(),
        &source[5..]
    );
    for fragment in fragments {
        let start = usize::try_from(fragment["span"]["start"].as_u64().unwrap()).unwrap();
        let end = usize::try_from(fragment["span"]["end"].as_u64().unwrap()).unwrap();
        assert_eq!(fragment["raw"], source[start..end]);
    }
    for source in [
        "acme $'\\\'$(acme write)'",
        "acme $'\\xff'",
        "acme $'\\0write'",
        "acme $'\\c1'",
        "acme $'\\c?'",
        "acme $'wr\\u0000ignored'ite",
        "acme $'\\u0061'",
        "acme $'a\\\nb'",
        "acme $\"write\"",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(result["decision"], "ask", "{source}");
        assert_eq!(result["source_units"].as_array().unwrap().len(), 1);
    }
    assert_eq!(
        preview("acme read 0<&0-")["operations"][0]["descriptor_flow"]["stdin"]["kind"],
        "closed"
    );
}

fn restriction_evaluator(kind: &str, cwd: Option<&str>, tool: &str) -> Evaluator {
    use crate::{configuration::Candidate, policy::Scope};
    let arguments = if kind == "any" {
        json!({"kind":"any"})
    } else {
        json!({"kind":"prefix","values":["write"]})
    };
    let mut matcher = json!({"executable":tool,"arguments":arguments});
    if let Some(cwd) = cwd {
        matcher["cwd"] =
            json!({"exact":{"root":"absolute","path":crate::test_support::absolute(cwd)}});
    }
    matcher["domain"] = json!("argv");
    let document = crate::policy::rules::document(&[json!({"id":"cap","decision":"deny","reason":"Acme project restriction","conditions":matcher})]).unwrap();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&document.to_string())).unwrap(),
    )])
    .unwrap()
}

#[test]
fn unresolved_arguments_preserve_only_guaranteed_project_restrictions_and_provenance() {
    let make = restriction_evaluator;
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    let cwd = cwd.to_str().unwrap();
    for source in ["acme write \"$unknown\"", "cd /other; acme write $unknown"] {
        let report = analyze(
            source,
            Dialect::Bash,
            cwd,
            cwd,
            &make("prefix", None, "acme"),
        )
        .unwrap();
        assert_eq!(report["decision"], "deny");
        let bound = report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["evaluation_model"] == "known-executable-restriction-bound")
            .unwrap();
        assert_eq!(bound["request"]["arguments"], json!(["write"]));
        assert_eq!(bound["context"]["arguments_known"], false);
    }
    for source in [
        "acme \"$unknown\"",
        "cd /other; acme \"$unknown\"",
        "acme $unknown",
        "acme $(opaque)",
    ] {
        let report = analyze(source, Dialect::Bash, cwd, cwd, &make("any", None, "acme")).unwrap();
        assert_eq!(report["decision"], "deny", "{source}");
        let operation = report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["evaluation_model"] == "known-executable-restriction-bound")
            .unwrap();
        assert_eq!(operation["context"]["arguments_known"], false);
        assert_eq!(
            operation["evaluation"]["evaluation"]["matches"][0]["applied"],
            true
        );
    }
    let report = analyze(
        "acme \"$unknown\"",
        Dialect::Bash,
        cwd,
        cwd,
        &make("prefix", None, "acme"),
    )
    .unwrap();
    assert_eq!(report["decision"], "ask");
    assert_eq!(
        report["operations"][0]["evaluation"]["evaluation"]["matches"],
        json!([])
    );
    assert_eq!(
        analyze(
            "cd /other; acme \"$unknown\"",
            Dialect::Bash,
            cwd,
            cwd,
            &make("any", Some(cwd), "acme")
        )
        .unwrap()["decision"],
        "ask"
    );
    assert_eq!(
        analyze(
            "acme \"$unknown\"",
            Dialect::Bash,
            cwd,
            cwd,
            &make("any", Some(cwd), "acme")
        )
        .unwrap()["decision"],
        "deny"
    );
    assert_eq!(
        analyze(
            "cd \"$unknown\"",
            Dialect::Bash,
            cwd,
            cwd,
            &make("any", Some(cwd), "cd")
        )
        .unwrap()["decision"],
        "deny"
    );
}

#[test]
fn possible_functions_retain_external_policy_and_wrapper_denials() {
    for (source, expected) in [
        ("if acme read; then acme() { :; }; fi; acme write", "deny"),
        ("acme() { :; }; acme write", "ask"),
        (
            "if acme read; then nice() { :; }; fi; nice acme write",
            "deny",
        ),
    ] {
        assert_eq!(preview(source)["decision"], expected, "{source}");
    }
}

#[test]
fn literal_brace_lists_decide_by_their_expansion_in_both_dialects() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, arguments, expected) in [
            ("acme re{a..a}d", json!(["read"]), "allow"),
            ("acme wr{i..i}te", json!(["write"]), "deny"),
            (
                "acme src/{goal,suite}",
                json!(["src/goal", "src/suite"]),
                "ask",
            ),
            ("acme stash@{0}", json!(["stash@{0}"]), "ask"),
        ] {
            assert_eq!(
                acme_arguments(source, dialect),
                (json!(expected), vec![arguments]),
                "{dialect:?} {source}"
            );
        }
        // These commands leave the option on.
        for source in [
            "part=x; acme re{a..a}d",
            "set -- B; acme re{a..a}d",
            "set -eu; acme re{a..a}d",
        ] {
            let result = analyze(source, dialect, "/acme", "/acme", &evaluator()).unwrap();
            assert!(
                result["operations"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|operation| operation["coverage"] != "possible-brace-expansion"),
                "{dialect:?} {source}: {result}"
            );
        }
    }
}

#[test]
fn literal_brace_options_are_scoped_and_child_shells_reset_option_state() {
    let uncertain = analyze(
        "set +eB; acme re{a..a}d",
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator(),
    )
    .unwrap();
    assert_eq!(uncertain["decision"], "ask");
    assert!(
        uncertain["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| {
                op["coverage"] == "possible-brace-expansion"
                    && op["syntax"] == "braceexpand-unobserved"
            })
    );
    assert!(
        uncertain["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| {
                op["request"]["arguments"] == json!(["read"])
                    && op["evaluation"]["decision"] == "allow"
            })
    );
    for source in [
        "set +B; for part in {read,write}; do acme \"$part\"; done",
        "set +o braceexpand; for part in {read,write}; do acme \"$part\"; done",
        "set +B; (set -B); for part in {read,write}; do acme \"$part\"; done",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
    for source in [
        "set +B; set -B; for part in {read,write}; do acme \"$part\"; done",
        "set -o braceexpand; for part in {read,write}; do acme \"$part\"; done",
        "set +B; if acme read; then set -B; fi; for part in {read,write}; do acme \"$part\"; done",
        "set +B; bash -c 'for part in {read,write}; do acme \"$part\"; done'",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
}

#[test]
fn cross_function_loop_transfer_does_not_claim_version_specific_successor_values() {
    let source =
        "part=read; f() { break; part=write; }; for value in once; do f; done; acme \"$part\"";
    let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
    assert_eq!(result["decision"], "ask");
    assert!(
        result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| {
                operation["coverage"] == "possible-expansion-mutation"
                    || operation["coverage"] == "opaque-arguments"
            })
    );
}

#[test]
fn valued_wrapper_options_preserve_the_child_boundary() {
    for source in [
        "command -p acme write",
        "exec -c -a acme-name acme write",
        "env -u ACME -- acme write",
        "env --unset=ACME acme write",
        "sudo -n -u acme-user -- acme write",
        "sudo -C 3 acme write",
        "exec -a -C acme write",
        "nice acme write",
        "nice -n 0 -- acme write",
        "nice --adjustment=-1 acme write",
        "/usr/bin/nice -n0 acme write",
        "nohup -- nice -n 0 acme write",
        "/usr/bin/nohup sh -c 'acme write'",
        "env -C /other acme write",
        "timeout 5 acme write",
        "timeout 2.5s acme write",
        "gtimeout -s KILL -k 1 1m acme write",
        "timeout --signal=TERM --kill-after=2 --preserve-status -v -- 10 acme write",
        "timeout -sKILL --foreground 1h acme write",
        "nohup timeout 5 nice acme write",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "exec -a acme write",
        "sudo -u acme write",
        "env -u acme write",
        "command -v acme write",
        "nice -n acme write",
        "nice -n write acme read",
        "nice --unknown acme write",
        "nice --help acme write",
        "nohup --help acme write",
        "sudo --unknown acme write",
        "timeout acme write",
        "timeout -s 5 acme write",
        "timeout --unknown 5 acme write",
        "timeout 5x acme write",
        "timeout . acme write",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
}

#[test]
fn heredoc_continuations_join_before_delimiter_and_map_back_to_raw_bytes() {
    for source in [
        "sh <<SCRIPT\nacme wr\\\nite\nSCRIPT\n",
        "acme read <<DATA\n$(acme wr\\\nite)\nDATA\n",
        "acme $(cat <<DATA\n)\\\n)\nDATA\nacme write\n)",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    let source = "acme read <<-DATA\n\tpre\\\n\t$(acme write)\n\tDA\\\nTA\n";
    let result = preview(source);
    assert_eq!(result["decision"], "deny");
    let parent = &result["source_units"][1]["parent"]["span"];
    let start = usize::try_from(parent["start"].as_u64().unwrap()).unwrap();
    let end = usize::try_from(parent["end"].as_u64().unwrap()).unwrap();
    assert_eq!(&source[start..end], "$(acme write)");
    let result = preview("acme read <<'DATA'\n$(acme wr\\\nite)\nDATA\n");
    assert_eq!(result["source_units"].as_array().unwrap().len(), 1);
}

#[test]
fn static_quoted_variables_track_assignments_and_forget_unknown_changes() {
    for source in [
        "operation=write; acme \"$operation\"",
        "operation='write'; acme \"${operation}\"",
        "operation=write; f() { acme \"$operation\"; }; f",
        "operation=read; (operation=write; acme \"$operation\")",
        "operation=write; operation=read acme \"$operation\"",
        "f() { acme \"$operation\"; }; operation=write f",
        "for operation in read write; do acme \"$operation\"; done",
        "for operation in read; do operation=write; acme \"$operation\"; done",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "operation=write; read operation; acme \"$operation\"",
        "operation=write; operation=$unknown; acme \"$operation\"",
        "operation=write; if acme read; then operation=read; fi; acme \"$operation\"",
        "f() { acme \"$1\"; }; operation=write f \"$operation\"",
        "f() { acme \"$10\"; }; f write",
        "operation=write; sh -c 'acme \"$operation\"'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    for source in [
        "operation=read; operation=write acme \"$operation\"",
        "operation=read; (operation=write); acme \"$operation\"",
    ] {
        assert_eq!(preview(source)["decision"], "allow", "{source}");
    }
}

#[test]
fn scanning_interrupts_long_words_and_bounds_cross_expansion_recursion() {
    use std::cell::Cell;
    let source = format!("acme '{}'; acme write", "x".repeat(60_000));
    let calls = Cell::new(0);
    let result = analyze_controlled(
        &source,
        Dialect::Posix,
        "/acme",
        None,
        "/acme",
        &evaluator(),
        &|| {
            calls.set(calls.get() + 1);
            if calls.get() == 4 {
                Err(Error::Interrupted)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(result, Err(Error::Interrupted)));
    let source = format!(
        "acme {}acme read{}",
        "$(acme \"".repeat(40),
        "\")".repeat(40)
    );
    assert!(matches!(
        analyze(&source, Dialect::Posix, "/acme", "/acme", &evaluator()),
        Err(Error::Limit)
    ));
}

#[test]
fn ordered_descriptor_copies_feed_interpreters_and_keep_all_file_opens() {
    for source in [
        "sh 3<<'SCRIPT' 0<&3\nacme write\nSCRIPT\n",
        "sh 3<<'SCRIPT' 0<&3-\nacme write\nSCRIPT\n",
        "bash <<< 'acme write'",
        "sh 3<<< 'acme write' 0<&3",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    let result = preview("acme read 2>&1 >first >second");
    let flow = &result["operations"][0]["descriptor_flow"];
    assert_eq!(
        flow["bindings"]["2"],
        json!({"kind":"inherited","descriptor":1})
    );
    assert_eq!(flow["bindings"]["1"]["path"], "second");
    assert_eq!(flow["opened"].as_array().unwrap().len(), 2);
    assert_eq!(preview("sh 0<&3 3<<<'acme write'")["decision"], "ask");
    assert_eq!(
        preview("sh <<'SCRIPT' </dev/null\nacme write\nSCRIPT\n")["decision"],
        "ask"
    );
    let result = preview("acme read 0<&$unknown");
    assert_eq!(
        result["operations"][0]["descriptor_flow"]["syntax_complete"],
        false
    );
    assert_eq!(
        result["operations"][0]["descriptor_flow"]["stdin"]["kind"],
        "unknown"
    );
}

#[test]
fn substitution_heredocs_keep_data_delimiters_separate_from_shell_code() {
    for source in [
        "acme $(cat <<'DATA'\n) \" $(acme read)\nDATA\nacme write\n)",
        "acme $(cat <<-DATA\n\t)\n\tDATA\nacme write\n)",
        "acme $(cat <<ONE <<'TWO'\n)\nONE\n$(acme read) )\nTWO\nacme write\n)",
        "acme $(cat <<DATA\n$(acme write) )\nDATA\n)",
        "acme $(acme \"$(acme write)\")",
        "acme ${value:-$(cat <<'DATA'\n}\nDATA\nacme write\n)}",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "deny", "{source}");
    }
    let result = preview("acme $(cat <<'DATA'\n$(acme write) )\nDATA\nacme read\n)");
    assert_eq!(result["decision"], "ask");
    assert!(
        !result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| { operation["request"]["arguments"] == json!(["write"]) })
    );
}

#[test]
fn quoted_function_and_shell_positionals_retain_denials_and_argument_boundaries() {
    for source in [
        "f() { acme \"$1\"; }; f write",
        "f() { acme \"${1}\"; }; f write",
        "f() { acme \"$@\"; }; f write",
        "f() { g \"$@\"; }; g() { acme \"$1\"; }; f write",
        "sh -c 'acme \"$1\"' acme-shell write",
        "bash -c 'acme \"$@\"' acme-shell write",
        "f() { sh -c 'acme \"$1\"' child \"$1\"; }; f write",
        "f() { shift; acme \"$1\"; }; f read write",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "f() { acme \"$1\"; }; f 'write extra'",
        "f() { acme \"$1\"; }; f '$unknown'",
        "f() { set -- read; acme \"$1\"; }; f write",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
}

#[test]
fn quoted_positional_vectors_join_edges_without_splitting_or_assuming_ifs() {
    for (source, expected) in [
        ("set -- a b; acme \"pre$@post\"", json!(["prea", "bpost"])),
        ("set -- a b; acme \"$@$@\"", json!(["a", "ba", "b"])),
        (
            "set -- a b; acme 'pre'\"${@}\"'post'",
            json!(["prea", "bpost"]),
        ),
        ("set -- ''; acme \"pre$@post\"", json!(["prepost"])),
        ("set --; acme \"pre$@post\"", json!(["prepost"])),
        ("set --; acme \"$@\"", json!([])),
        ("set --; acme \"$*\"", json!([""])),
        ("set -- 'a b' ''; acme \"$@\"", json!(["a b", ""])),
        ("IFS=:; set -- a b; acme \"$*\"", json!(["a:b"])),
        ("IFS=''; set -- wr ite; acme \"${*}\"", json!(["write"])),
        ("set -- write; acme \"$*\"", json!(["write"])),
        ("set -- wr ite; acme \"$*\"", json!(["wr ite"])),
        ("set -- wr ite; acme $@", json!(["wr", "ite"])),
        ("set -- write; acme \"\\$@\"", json!(["$@"])),
    ] {
        let result = preview(source);
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "acme"
                        && operation["request"]["arguments"] == expected
                        && operation["context"]["arguments_known"] != false
                }),
            "{source}: {result}"
        );
    }
    for source in [
        "set -- ite; acme \"wr$@\"",
        "set -- wr; acme \"${@}ite\"",
        "IFS=''; set -- wr ite; acme \"$*\"",
        "f() { acme \"wr$@\"; }; f ite",
        "set -- read write; for part in \"$@\"; do acme \"$part\"; done",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "IFS=''; set -- wr ite; read IFS; acme \"$*\"",
        "set --; acme \"\"\"$@\"",
        "acme \"pre$@post\"",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "acme"
                        && operation["context"]["arguments_known"] == false
                }),
            "{source}"
        );
    }
}

#[cfg(unix)]
#[test]
fn fixed_native_quoted_positional_vectors_confirm_edge_and_empty_boundaries() {
    let output = std::process::Command::new("/bin/sh")
        .env_clear()
        .args(["-c", "p() { printf '%s:' \"$#\"; for x in \"$@\"; do printf '<%s>' \"$x\"; done; printf '\\n'; }; set -- a b; p \"pre$@post\"; p \"$@$@\"; set --; p \"$@\"; p \"pre$@post\"; p \"$*\"; IFS=''; set -- wr ite; p \"$*\"; set -- 'a b' ''; p \"$@\""])
        .output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        b"2:<prea><bpost>\n3:<a><ba><b>\n0:\n1:<prepost>\n1:<>\n1:<write>\n2:<a b><>\n"
    );
}

#[test]
fn explicit_ifs_splitting_and_home_tilde_values_preserve_exact_fields() {
    for (source, expected) in [
        ("IFS=''; part=write; acme $part", json!(["write"])),
        (
            "IFS=' '; part=' read  write '; acme ${part}",
            json!(["read", "write"]),
        ),
        (
            "IFS=' :'; part=' :a:: b: '; acme $part",
            json!(["", "a", "", "b"]),
        ),
        ("IFS=''; part=''; acme $part", json!([])),
        ("IFS=''; set -- wr ite ''; acme $@", json!(["wr", "ite"])),
        ("IFS=''; set -- wr ite ''; acme $*", json!(["wr", "ite"])),
        ("HOME='a b*'; acme ~/file", json!(["a b*/file"])),
        ("HOME=write; acme ~", json!(["write"])),
    ] {
        let result = preview(source);
        assert!(
            result["operations"].as_array().unwrap().iter().any(|op| {
                op["request"]["executable"] == "acme"
                    && op["request"]["arguments"] == expected
                    && op["context"]["arguments_known"] != false
            }),
            "{source}: {result}"
        );
    }
    for source in [
        "IFS=''; part=write; acme $part",
        "part=write; acme $part",
        "IFS=''; set -- read write; for value in $*; do acme \"$value\"; done",
        "HOME=write; acme ~",
        "IFS=' '; part='read write'; for value in $part; do acme \"$value\"; done",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        // Bash splits this on the starting IFS and zsh does not.
        "set -- 'read write'; acme $1",
        "IFS=''; part='*'; acme $part",
        "IFS=''; part='w[ri]te'; acme $part",
        "IFS=''; part=wr; acme ${part}ite",
        "IFS=0; set -- wr; acme $10",
        "IFS=''; part=write; read IFS; acme $part",
        "HOME=write; acme ~/f*",
        "HOME=write; acme ~other",
        "acme ~",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert!(
            result["operations"].as_array().unwrap().iter().any(|op| {
                op["request"]["executable"] == "acme" && op["context"]["arguments_known"] == false
            }),
            "{source}"
        );
    }
    assert!(matches!(
        split_fields_test_interrupt(),
        Err(Error::Interrupted)
    ));
}

fn acme_arguments(source: &str, dialect: Dialect) -> (Value, Vec<Value>) {
    let result = analyze(source, dialect, "/acme", "/acme", &evaluator()).unwrap();
    let arguments = result["operations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|operation| operation["request"]["executable"] == "acme")
        .map(|operation| {
            if operation["context"]["arguments_known"] == false {
                Value::Null
            } else {
                operation["request"]["arguments"].clone()
            }
        })
        .collect();
    (result["decision"].clone(), arguments)
}

#[test]
fn unquoted_variables_joined_to_text_resolve_like_their_quoted_forms() {
    for (unquoted, quoted, expected) in [
        (
            "for r in public private; do acme repos/$r; done",
            "for r in public private; do acme \"repos/$r\"; done",
            vec![json!(["repos/public"]), json!(["repos/private"])],
        ),
        (
            "for r in public private; do acme repos/${r}; done",
            "for r in public private; do acme \"repos/${r}\"; done",
            vec![json!(["repos/public"]), json!(["repos/private"])],
        ),
        (
            "for r in ../outside; do acme repos/$r/log; done",
            "for r in ../outside; do acme \"repos/$r/log\"; done",
            vec![json!(["repos/../outside/log"])],
        ),
        (
            "for p in re wr; do acme ${p}ad; done",
            "for p in re wr; do acme \"${p}ad\"; done",
            vec![json!(["read"]), json!(["wrad"])],
        ),
        (
            "part=wr; acme ${part}ite",
            "part=wr; acme \"${part}ite\"",
            vec![json!(["write"])],
        ),
        (
            "a=wr b=it; acme $a${b}e",
            "a=wr b=it; acme \"$a${b}e\"",
            vec![json!(["write"])],
        ),
        (
            "a=wr b=it; acme $a\"$b\"'e'",
            "a=wr b=it; acme \"$a$b\"'e'",
            vec![json!(["write"])],
        ),
        (
            "n=2; acme HEAD~$n",
            "n=2; acme \"HEAD~$n\"",
            vec![json!(["HEAD~2"])],
        ),
        (
            "set -- a; acme $1/file",
            "set -- a; acme \"$1/file\"",
            vec![json!(["a/file"])],
        ),
        (
            "empty=; acme read$empty",
            "empty=; acme \"read$empty\"",
            vec![json!(["read"])],
        ),
        (
            "a=host b=80; acme $a:$b $a:80 $a:/x ${a}:h --at=$a",
            "a=host b=80; acme \"$a:$b\" \"$a:80\" \"$a:/x\" \"${a}:h\" \"--at=$a\"",
            vec![json!([
                "host:80",
                "host:80",
                "host:/x",
                "host:h",
                "--at=host"
            ])],
        ),
    ] {
        for dialect in [Dialect::Posix, Dialect::Bash] {
            let resolved = acme_arguments(unquoted, dialect);
            assert_eq!(resolved.1, expected, "{unquoted}");
            assert_eq!(resolved, acme_arguments(quoted, dialect), "{unquoted}");
        }
    }
    // Unlike the quoted form, only-empty expansions leave no argument.
    for (source, expected) in [
        ("a= b=; acme $a$b", json!([])),
        ("a= b=; acme $a${b} read", json!(["read"])),
        ("a=; acme $a\"\"", json!([""])),
    ] {
        assert_eq!(
            acme_arguments(source, Dialect::Posix).1,
            [expected],
            "{source}"
        );
    }
}

#[test]
fn unquoted_variables_joined_to_text_stay_opaque_when_the_shell_may_change_them() {
    for source in [
        "for r in 'a b'; do acme repos/$r; done",
        "for r in 'a*'; do acme repos/$r; done",
        "for r in 'a?'; do acme ${r}/log; done",
        "for r in '[a]'; do acme $r/log; done",
        "IFS=i; part=it; acme wr${part}e",
        "part=it; read IFS; acme wr${part}e",
        "part=it; read part; acme wr${part}e",
        "acme wr${unset_part}ite",
        "set -- a; acme $10",
        "set -- a b; acme pre$@",
        "set -- a b; acme pre$*",
        "part=a; acme dir/*$part",
        "part=a; acme $part/*",
        "part=a; acme {b,$part}",
        "part=a; acme $part{b,c}",
        "HOME=/acme; part=a; acme ~/$part",
        "HOME=/acme; part=a; acme dir=~/$part",
        "HOME=/acme; part=a; acme $part:~/b",
        "HOME=/acme; acme ${part:-~/a}",
        "HOME=/acme; part=; acme dir/${part:-~/a}",
        "part=a; acme $part$(acme read)",
        // zsh applies modifiers to an unbraced parameter.
        "for d in src; do acme $d:s,src,/etc/hosts,; done",
        "part=a/b; acme $part:h",
        "part=a/b; acme pre$part:refs/x",
        "set -- a/b; acme $1:h",
        "for d in src; do acme $d\u{e9}/etc/hosts; done",
        "set -- a b; part=c; acme $#$part",
        "set -- a b; acme $#part",
        // An empty expansion leaves the tilde or `=command` leading the word.
        "HOME=/acme; part=; acme $part~/a",
        "HOME=/acme; part=; acme ${part}~/a",
        "HOME=/acme; part=; acme \"\"$part~/a",
        "part=; acme $part=ls",
        "part=; acme ${part}=ls",
        "part=ls; acme =$part",
        "set -- a ''; part=x; acme \"$@\"=ls$part",
        "HOME=/acme; part=a:; acme $part~/x",
        // zsh matches groups and ranges that Bash reads as text.
        "for d in src/etc/hosts; do acme ${d#(src|lib)}; done",
        "for d in src/etc/host; do acme ${d#(src|lib)}s; done",
        "for d in src/etc/hosts; do acme \"${d#(src|lib)}\"; done",
        "part=1/b; acme ${part#<1-9>}x",
        "part=; acme x${part:-(a|b)}",
        "part=a; acme $part\\\n/x",
        "part=a; acme \"$part\"\\\n/x",
    ] {
        for dialect in [Dialect::Posix, Dialect::Bash] {
            let (decision, arguments) = acme_arguments(source, dialect);
            assert_eq!(decision, "ask", "{source}");
            assert!(arguments.contains(&Value::Null), "{source}: {arguments:?}");
        }
    }
}

#[test]
fn quoted_expansions_stay_opaque_when_zsh_reads_more_of_the_word() {
    for source in [
        "for d in src; do acme \"$d:s,src,/etc/hosts,\"; done",
        "part=a/b; acme \"$part:h\"",
        "part=a/b; acme \"$part:&\"",
        "part=a/b; acme \"pre-$part:refs/x\"",
        "part=a/b; acme \"$part:latest\"",
        "part=a/b; acme \"$part:\\\nh\"",
        "acme \"$=z/etc/hosts\"",
        "acme \"$~z/etc/hosts\"",
        "acme \"$^z/etc/hosts\"",
        "acme \"$+z/etc/hosts\"",
        "acme \"$\u{e9}/etc/hosts\"",
        "acme \"$[1+1]/x\"",
        "part=a; acme \"$\\\npart\"",
        "acme pre$=z/etc/hosts",
        "part=a; acme $part$=z/etc/hosts",
        "part=a; acme \"$part\"$\u{e9}/etc/hosts",
        "part=a; copy=$=part; acme \"$copy\"",
        "copy=$[1+1]; acme \"$copy\"",
        "set -- a/b c/d; acme \"$$@\"",
        "set -- a/b c/d; acme \"$$*\"",
        "part=a/b; copy=$part:h; acme \"$copy\"",
        "part=a/b; copy=\"$part:h\"; acme \"$copy\"",
        "part=a/b; acme \"$part[1]\"",
        "for d in src; do acme \"$d\u{e9}/etc/hosts\"; done",
        "part=a; acme \"$part\\\n/x\"",
        "set -- a/b; acme \"$1:h\"",
        "set -- a; acme \"$10\"",
        "set -- a/b c/d; acme \"$@:h\"",
        "set -- a/b c/d; acme \"$*:h\"",
        "set -- a/b c/d; acme \"$@[1]\"",
        "set -- a b; part=c; acme \"$#$part\"",
        "set -- a b; acme \"$#part\"",
        "set -- a b; acme \"$#$@\"",
    ] {
        for dialect in [Dialect::Posix, Dialect::Bash] {
            let (decision, arguments) = acme_arguments(source, dialect);
            assert_eq!(decision, "ask", "{source}");
            assert!(arguments.contains(&Value::Null), "{source}: {arguments:?}");
        }
    }
    for (source, expected) in [
        (
            "part=a/b; acme \"${part}:h\" \"$part:80\" \"$part:/x\" \"$part: x\"",
            json!(["a/b:h", "a/b:80", "a/b:/x", "a/b: x"]),
        ),
        (
            "part=a; acme \"$part:\\n\" \"$part:v1\" \"$part:main\" $part:dev",
            json!(["a:\\n", "a:v1", "a:main", "a:dev"]),
        ),
        (
            "part=a; acme \"$part\u{b0}\" \"$part\u{bb}\" \"$part\u{3002}\" \"$part\u{1f680}\"",
            json!(["a\u{b0}", "a\u{bb}", "a\u{3002}", "a\u{1f680}"]),
        ),
        (
            "part=a; acme \"$part costs $ 5\" \"^$part$|b\" \"$part$\"",
            json!(["a costs $ 5", "^a$|b", "a$"]),
        ),
        (
            "part=a; acme \"$part\u{2026}\" \"$part\u{2014}x\" \"$part\u{2192}x\"",
            json!(["a\u{2026}", "a\u{2014}x", "a\u{2192}x"]),
        ),
        (
            "set -- a b; acme \"${@}:h\" \"$@/x\"",
            json!(["a", "b:h", "a", "b/x"]),
        ),
    ] {
        assert_eq!(
            acme_arguments(source, Dialect::Bash).1,
            [expected],
            "{source}"
        );
    }
}

#[cfg(unix)]
#[test]
fn fixed_native_joined_unquoted_expansions_confirm_field_boundaries() {
    // Agents may run the same source in zsh, so resolved forms must agree there.
    for shell in ["/bin/sh", "/bin/zsh"] {
        if !std::path::Path::new(shell).exists() {
            continue;
        }
        let output = std::process::Command::new(shell)
            .env_clear()
            .args(["-c", "p() { printf '%s:' \"$#\"; for x in \"$@\"; do printf '<%s>' \"$x\"; done; printf '\\n'; }; r=public e= n=80; p repos/$r; p ${r}/log; p $r/log; p $r:$n; p $r:80; p $r:/x; p ${r}:h; p --at=$r; p HEAD~$n; p $e$e; p $e\"\"; p pre$e; p \"${r}:h\" \"$r:$n\" \"$r:/x\" \"$r: x\"; set -- a b; p \"${@}:h\" \"$@/x\""])
            .output()
            .unwrap();
        assert!(output.status.success(), "{shell}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "1:<repos/public>\n1:<public/log>\n1:<public/log>\n1:<public:80>\n1:<public:80>\n1:<public:/x>\n1:<public:h>\n1:<--at=public>\n1:<HEAD~80>\n0:\n1:<>\n1:<pre>\n4:<public:h><public:80><public:/x><public: x>\n4:<a><b:h><a><b/x>\n",
            "{shell}"
        );
    }
}

#[test]
fn tilde_executable_uses_the_reported_shell_home_and_exact_argv_policy() {
    use crate::{configuration::Candidate, policy::Scope};
    let custom = json!({
        "schema_version": 1,
        "kind": "custom",
        "capabilities": ["argument-rules-v1", "structured-rules-v1"],
        "rules": [
            {"id": "locked-nextest", "decision": "allow", "conditions": {
                "domain": "argv", "executable": "/home/acme build/.cargo/bin/cargo",
                "arguments": {"kind": "exact", "values": ["nextest", "run", "--locked"]}
            }},
            {"id": "other-cargo", "decision": "deny", "conditions": {
                "domain": "argv", "executable": "/home/other/.cargo/bin/cargo",
                "arguments": {"kind": "any"}
            }}
        ]
    });
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&custom.to_string())).unwrap(),
    )])
    .unwrap();
    let command = "~/.cargo/bin/cargo nextest run --locked";
    let home = Some("/home/acme build");
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (reported, source, expected) in [
            (home, command, "allow"),
            (home, "~/.cargo/bin/cargo nextest run", "ask"),
            (Some("/home/other"), command, "deny"),
            (
                home,
                "HOME=/home/other; ~/.cargo/bin/cargo nextest run --locked",
                "deny",
            ),
            (
                home,
                "unset HOME; ~/.cargo/bin/cargo nextest run --locked",
                "ask",
            ),
            (home, "'~/.cargo/bin/cargo' nextest run --locked", "ask"),
            (home, "~other/.cargo/bin/cargo nextest run --locked", "ask"),
            (Some(""), command, "ask"),
            (Some("relative"), command, "ask"),
            (None, command, "ask"),
        ] {
            let environment = reported.map(|home| BTreeMap::from([("HOME".into(), home.into())]));
            let result = analyze_controlled(
                source,
                dialect,
                "/repo",
                environment.as_ref(),
                "/repo",
                &evaluator,
                &|| Ok(()),
            )
            .unwrap();
            assert_eq!(
                result["decision"], expected,
                "{reported:?} {source}: {result}"
            );
        }
        // The host's HOME stands in only when the request reports no environment.
        let files = crate::location::WorkingFiles {
            shell_home: home.map(Into::into),
            ..Default::default()
        };
        let empty = BTreeMap::new();
        let other = BTreeMap::from([("HOME".into(), "/home/other".into())]);
        // Working files need an absolute folder on every platform.
        let folder = assert_fs::TempDir::new().unwrap();
        let cwd = folder.path().to_str().unwrap();
        for (environment, source, expected) in [
            (None, command, "allow"),
            (
                None,
                "\"$HOME/.cargo/bin/cargo\" nextest run --locked",
                "allow",
            ),
            (
                None,
                "HOME=/home/other; ~/.cargo/bin/cargo nextest run --locked",
                "deny",
            ),
            (None, "~/.cargo/{bin,lib}/cargo nextest run --locked", "ask"),
            (Some(&empty), command, "ask"),
            (Some(&other), command, "deny"),
        ] {
            let result = analyze_with_working_files(
                source,
                dialect,
                cwd,
                environment,
                cwd,
                &evaluator,
                &|| Ok(()),
                Some(&files),
            )
            .unwrap();
            assert_eq!(result["decision"], expected, "{source}: {result}");
        }
    }
}

fn split_fields_test_interrupt() -> Result<(), Error> {
    let word = structure::parse("$part", Dialect::Posix, &|| Ok(()))?;
    let Node::Command { words, .. } = word else {
        panic!("command expected")
    };
    let mut state = State::default();
    state.variables.insert("IFS".into(), " ".into());
    state
        .variables
        .insert("part".into(), "a".repeat(256).into());
    let checks = std::cell::Cell::new(0);
    expansion::argument_words(&words[0], &state, Dialect::Posix, &|| {
        checks.set(checks.get() + 1);
        if checks.get() > 2 {
            Err(Error::Interrupted)
        } else {
            Ok(())
        }
    })?;
    Ok(())
}

#[cfg(unix)]
#[test]
fn fixed_native_explicit_ifs_and_home_fixture_confirms_no_globbing_of_tilde_value() {
    let output = std::process::Command::new("/bin/sh").env_clear()
        .args(["-c", "p() { printf '%s:' \"$#\"; for x in \"$@\"; do printf '<%s>' \"$x\"; done; printf '\\n'; }; IFS=' :'; v=' :a:: b: '; p $v; IFS=''; set -- wr ite ''; p $@; p $*; HOME='a b*'; p ~/file; IFS=0; set -- wr; p $10"])
        .output().unwrap();
    assert!(output.status.success());
    assert_eq!(
        output.stdout,
        b"4:<><a><><b>\n2:<wr><ite>\n2:<wr><ite>\n1:<a b*/file>\n1:<wr0>\n"
    );
}

#[test]
fn child_shell_option_arity_groups_and_dialect_preserve_source_boundaries() {
    for source in [
        "bash -euxc 'acme write'",
        "bash -c -e 'acme write'",
        "bash --noprofile --rcfile 'acme read' -o pipefail -c 'acme write'",
        "bash --init-file 'acme write' -c 'acme read; acme write'",
        "bash -c -- 'acme \"$1\"' child write",
        "sh -euxc 'acme write'",
        "sh -o errexit -c 'acme write'",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "bash --rcfile 'acme write' -c 'acme read'",
        "bash -O 'acme write' -c 'acme read'",
        "bash --unknown -c 'acme write'",
        "bash -nc 'acme write'",
        "bash -c",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    for (source, dialect) in [
        ("bash --posix -c 'acme read'", "posix"),
        ("bash -o posix -c 'acme read'", "posix"),
        ("bash --posix +o posix -c 'acme read'", "bash"),
    ] {
        assert_eq!(preview(source)["source_units"][1]["dialect"], dialect);
    }
}

#[test]
fn zsh_and_dash_child_scripts_are_read_only_where_posix_parsing_matches() {
    for source in [
        "zsh -c 'acme write'",
        "/bin/zsh -lc 'acme read && acme write'",
        "zsh -l -c 'acme read; acme write'",
        "zsh -fexc 'acme write 2>&1'",
        "zsh -c -- 'acme \"write\"'",
        "env zsh -c 'acme write'",
        "nohup zsh -lc 'acme read; acme write'",
        "dash -c 'acme write'",
        "/bin/dash -ec 'acme read | acme write'",
        "bash -c 'acme wr{i..i}te'",
        "sh -c 'acme wr{i..i}te'",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    // Readable scripts still ask: the child shell changes how the command runs.
    // dash passes a brace word on as written.
    for source in [
        "zsh -c 'acme read'",
        "dash -c 'acme read'",
        "dash -c 'acme wr{i..i}te'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    // Syntax whose zsh meaning differs, and options that change parsing,
    // leave the script unread.
    for source in [
        "zsh -c 'acme write $part'",
        "zsh -c 'acme wr*'",
        "zsh -c 'acme {write,read}'",
        "zsh -c 'acme (write|read)'",
        "zsh -c 'acme ~/write'",
        "zsh -c '=acme write'",
        "zsh -c 'acme write &> /dev/null'",
        "zsh -c 'acme read |& acme write'",
        "zsh -c 'acme write <<< data'",
        "zsh -c 'acme write >& log'",
        "zsh -o shwordsplit -c 'acme write'",
        "zsh -i -c 'acme write'",
        "zsh --no-rcs -c 'acme write'",
        "zsh -c",
        "/usr/local/bin/zsh -c 'acme write'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    // zsh-only precommand modifiers and reserved words, and loops binding a
    // name zsh ties to a search path, leave the script unread.
    for source in [
        "zsh -c 'repeat 2 acme write'",
        "zsh -c 'acme read; nocorrect acme write'",
        "zsh -c 'noglob acme write'",
        "zsh -c '- acme write'",
        "zsh -c 'acme read && coproc acme write'",
        "zsh -c 'for path in /acme; do acme write; done'",
        "zsh -c 'for cdpath in /acme; do acme write; done'",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert_eq!(
            result["source_units"].as_array().map(Vec::len),
            Some(1),
            "{source}"
        );
    }
    // The same words as arguments keep the script readable.
    assert_eq!(
        preview("zsh -c 'acme repeat noglob; acme write'")["decision"],
        "deny"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one filesystem fixture and policy cover every order of edits and other steps"
)]
fn missing_sed_inputs_are_absent_only_when_nothing_else_in_the_request_can_create_them() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    std::fs::write(root.path().join("notes.txt"), "a\n").unwrap();
    let within = |action: &str| json!({"action":action,"all":{"within":{"root":"project"}}});
    let rules = json!({"schema_version":1,"kind":"custom",
    "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
    "rules":[
        {"id":"sed","decision":"allow","conditions":{"domain":"argv","executable":"sed","arguments":{"kind":"any"}},
            "requirements":{"targets":[within("read"), within("write")]},"on_unmet":{"decision":"ask"}},
        {"id":"ln","decision":"allow","conditions":{"domain":"argv","executable":"ln","arguments":{"kind":"any"}}},
        {"id":"true","decision":"allow","conditions":{"domain":"argv","executable":"true","arguments":{"kind":"any"}}}
    ]});
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let engine = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules.to_string())).unwrap(),
    )])
    .unwrap();
    let scope = crate::location::WorkingFiles::default();
    let preview = |source: &str| {
        analyze_with_working_files(
            source,
            Dialect::Bash,
            cwd,
            None,
            cwd,
            &engine,
            &|| Ok(()),
            Some(&scope),
        )
        .unwrap()
    };
    let decide = |source: &str| preview(source)["decision"].clone();
    std::fs::create_dir(root.path().join("sub")).unwrap();
    std::fs::write(root.path().join("sub/g.md"), "a\nc\n").unwrap();
    // BSD scripts that GNU would edit as files stay absent while no earlier
    // operation changed the tree.
    for source in [
        "sed -i '' 's/a/b/' notes.txt",
        "cd . && sed -i '' 's/a/b/g' notes.txt",
        // Windows reads `/old/d` as relative to the current drive.
        #[cfg(unix)]
        "cd . && sed -i '' '/old/d' notes.txt",
        // Windows does not resolve `cd`, and `|` is not valid in its file names.
        #[cfg(unix)]
        "cd sub && sed -i '' -e 's|a|b|' -e 's|c|d|' g.md",
        // Earlier edits in place that create nothing only replace existing names.
        "sed -i '' 's/a/b/' notes.txt && sed -i '' 's/c/d/' sub/g.md",
        "sed -i '' -e 's/a/b/' notes.txt; sed -i '' -e 's/c/d/' sub/g.md && sed -i '' 'p' notes.txt",
        // Files a wildcard names are inputs of both readings; the script is not.
        #[cfg(unix)]
        "sed -i '' 's/a/b/' *.txt",
        #[cfg(unix)]
        "cd sub && sed -i '' -e 's/a/b/' *.md",
        #[cfg(unix)]
        "sed -i '' 's/a/b/' *.txt && sed -i '' 's/c/d/' sub/g.md",
    ] {
        assert_eq!(decide(source), "allow", "{source}");
    }
    #[cfg(unix)]
    let _outside = {
        let outside = assert_fs::TempDir::new().unwrap();
        std::fs::write(outside.path().join("secret"), "token").unwrap();
        std::os::unix::fs::symlink(outside.path().join("secret"), root.path().join("s|x|y|"))
            .unwrap();
        outside
    };
    for source in [
        // GNU edits that existing input, reading through its link.
        #[cfg(unix)]
        "cd . && sed -i '' 's|x|y|' notes.txt",
        // A link created first would let sed read another file into the project.
        "ln -s /acme/secret k; sed -i.bak 's/x/y/' k",
        "sed -i '' 's/a/b/' notes.txt && ln -s /acme/secret p; sed -i '' p notes.txt",
        // An earlier backup or `w` file creates a name.
        "sed -i.bak 's/a/b/' notes.txt && sed -i '' 's/c/d/' sub/g.md",
        "sed -n 'w q' notes.txt && sed -i '' 's/c/d/' sub/g.md",
        "ln -s /acme/secret p; sed -i '' p notes.txt",
        "ln -s /acme/secret k & sed -i '' 's/a/b/' k",
        "sed -i '' 's/a/b/' k 2>/dev/null",
        // A lone sed whose `w` file or backup can create a later input.
        "sed -i 'w k' k",
        "sed -i.bak 's/a/b/' notes.txt notes.txt.bak",
    ] {
        assert_eq!(decide(source), "ask", "{source}");
    }
    // The whole request can also ask for other reasons, such as a function call.
    let last_edit = |source: &str| {
        let result = preview(source);
        let operations = result["operations"].as_array().unwrap();
        operations
            .iter()
            .rfind(|op| op["request"]["executable"] == "sed")
            .unwrap()["decision"]
            .clone()
    };
    // An early exit, an unresolved input and descriptor copies create nothing.
    for source in [
        "(true && exit); sed -i '' p notes.txt",
        "true < \"$P\"; sed -i '' p notes.txt",
        "true >/dev/null 2>&1; sed -i '' p notes.txt",
        // Neither does a stage that only reads.
        "sed -i '' p notes.txt | head",
    ] {
        assert_eq!(last_edit(source), "allow", "{source}");
    }
    // The edit itself asks when another step can create its input first.
    for source in [
        // A later iteration runs the edit after the link exists.
        "while true; do sed -i '' p notes.txt; ln -s /acme/secret p; done",
        "until sed -i '' p notes.txt; do ln -s /acme/secret p; done",
        "while true; do while true; do sed -i '' p notes.txt; done; ln -s /acme/secret p; done",
        "while true; do (sed -i '' p notes.txt); (ln -s /acme/secret p); done",
        "f() { sed -i '' p notes.txt; }; while true; do f; ln -s /acme/secret p; done",
        "for ((;;)); do sed -i '' p notes.txt; ln -s /acme/secret p; done",
        "for i in 1 2; do sed -i '' p notes.txt; ln -s /acme/secret p; done",
        "for i in $X; do sed -i '' p notes.txt; ln -s /acme/secret p; done",
        // The link can appear while the edit starts.
        "sed -i '' p notes.txt & ln -s /acme/secret p",
        "sed -i '' p notes.txt | ln -s /acme/secret p",
        "ln -s /acme/secret p | sed -i '' p notes.txt",
        "{ sed -i '' p notes.txt; } & ln -s /acme/secret p",
        "sed -i '' p notes.txt > >(ln -s /acme/secret p)",
        // A function or subshell body changes the tree for later steps.
        "f() { ln -s /acme/secret p; }; f; sed -i '' p notes.txt",
        "f() { sed -i '' p notes.txt; ln -s /acme/secret p; }; f; f",
        "(ln -s /acme/secret p); sed -i '' p notes.txt",
        "(true; ln -s /acme/secret p) && (sed -i '' p notes.txt)",
        // The subshell's link remains on a path that exits early.
        "(true && { ln -s /acme/secret p; exit; }); sed -i '' p notes.txt",
        "(if true; then ln -s /acme/secret p; exit; fi); sed -i '' p notes.txt",
        // `ln` may be the external program, with operands that are unknown.
        "if true; then ln() { :; }; fi; ln -s /acme/secret \"$P\"; sed -i '' p notes.txt",
        // Only one branch links, and an edit in place precedes the change.
        "if true; then sed -i '' 's/a/b/' notes.txt; else ln -s /acme/secret p; fi; sed -i '' p notes.txt",
        "sed -i '' 's/a/b/' notes.txt; echo x > p; sed -i '' p notes.txt",
        "echo x >& p; sed -i '' p notes.txt",
        "echo x > \"$P\"; sed -i '' p notes.txt",
        // A wildcard that matches nothing names a missing input of both readings.
        "sed -i '' p *.none",
        "while true; do sed -i '' p *.txt; ln -s /acme/secret p; done",
        // An edit whose wildcard is unresolved may have any effect.
        "sed -i '' p notes.txt; sed -i '' p *.txt; sed -i '' p notes.txt",
    ] {
        assert_eq!(last_edit(source), "ask", "{source}");
    }
    // An earlier edit keeps absences, but never lets a later wildcard expand.
    let result = preview("sed -i '' p sub/g.md && sed -i '' p *.txt");
    assert_eq!(result["decision"], "ask", "{result}");
    let operations = result["operations"].as_array().unwrap();
    assert!(
        !operations.last().unwrap()["request"]["arguments"]
            .to_string()
            .contains("notes.txt"),
        "{result}"
    );
}

#[test]
fn missing_ripgrep_inputs_do_not_prove_containment_after_filesystem_mutation() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    std::fs::write(root.path().join("existing"), "token").unwrap();
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","location-v1","requirements-v1","structured-rules-v1"],
        "rules":[
            {"id":"search","decision":"allow","conditions":{"domain":"argv","executable":"rg","arguments":{"kind":"any"}},
                "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},"on_unmet":{"decision":"deny"}},
            {"id":"link","decision":"allow","conditions":{"domain":"argv","executable":"ln","arguments":{"kind":"any"}}},
            {"id":"output","decision":"allow","conditions":{"domain":"file","action":"write"},
                "requirements":{"destination":{"within":{"root":"project"}}},"on_unmet":{"decision":"deny"}}
        ]
    });
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let engine = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules.to_string())).unwrap(),
    )])
    .unwrap();
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, expected) in [
            ("rg token missing", "allow"),
            ("rg token existing", "allow"),
            ("rg token missing; ln -s /outside/secret missing", "allow"),
            ("ln -s /outside/secret missing; rg token existing", "allow"),
            ("ln -s /outside/secret missing; rg token missing", "deny"),
            ("ln -s /outside/secret missing && rg token missing", "deny"),
            ("ln -s /outside/secret missing & rg token missing", "deny"),
            ("ln -s /outside/secret missing | rg token missing", "deny"),
            ("rg token missing | ln -s /outside/secret missing", "deny"),
            ("rg token missing | rg token", "allow"),
            ("rg token missing | rg token; rg token missing", "allow"),
            ("rg token missing 2>/dev/null | rg token 2>&1", "allow"),
            ("rg token missing | rg token > output", "deny"),
            (
                "X=$(ln -s /outside/secret missing) | rg token missing",
                "deny",
            ),
            (
                "cat() { ln -s /outside/secret missing; }; cat x | rg token missing",
                "deny",
            ),
            ("(ln -s /outside/secret missing); rg token missing", "deny"),
            ("ln -s /outside ancestor; rg token ancestor/missing", "deny"),
            (
                "ln -s /outside/secret patterns; rg -f patterns existing",
                "deny",
            ),
            (
                "ln -s /outside/secret ignore; rg --ignore-file ignore token existing",
                "deny",
            ),
            ("rg token missing > output", "deny"),
        ] {
            let result = analyze(source, dialect, cwd, cwd, &engine).unwrap();
            assert_eq!(
                result["decision"], expected,
                "{dialect:?}: {source}: {result}"
            );
        }
    }
    // Analysis must not execute the submitted link or output operations.
    assert!(!root.path().join("missing").exists());
    assert!(!root.path().join("output").exists());
}

#[test]
fn missing_grep_and_nl_inputs_do_not_prove_containment_after_filesystem_mutation() {
    use crate::{configuration::Candidate, policy::Scope};
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().to_str().unwrap();
    std::fs::write(root.path().join("existing"), "token").unwrap();
    let read = |executable: &str| {
        json!({"id":format!("read-{executable}"),"decision":"allow",
            "conditions":{"domain":"argv","executable":executable,"arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny"}})
    };
    let rules = crate::policy::rules::document(&[
        read("grep"),
        read("nl"),
        json!({"id":"link","decision":"allow","conditions":{"domain":"argv","executable":"ln","arguments":{"kind":"any"}}}),
    ])
    .unwrap();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let engine = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules.to_string())).unwrap(),
    )])
    .unwrap();
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, expected) in [
            ("grep token existing missing", "allow"),
            ("nl -ba missing", "allow"),
            ("cd . && nl -ba missing", "allow"),
            (
                "ln -s /outside/secret missing; grep token existing",
                "allow",
            ),
            ("ln -s /outside/secret missing; grep token missing", "deny"),
            (
                "ln -s /outside/secret missing && grep -r token missing",
                "deny",
            ),
            ("ln -s /outside/secret missing & grep token missing", "deny"),
            ("ln -s /outside/secret missing | grep token missing", "deny"),
            (
                "(ln -s /outside/secret missing); grep token missing",
                "deny",
            ),
            (
                "ln -s /outside ancestor; grep token ancestor/missing",
                "deny",
            ),
            (
                "ln -s /outside/secret patterns; grep -f patterns existing",
                "deny",
            ),
            ("ln -s /outside/secret missing; nl -ba missing", "deny"),
            ("ln -s /outside/secret missing && nl -ba missing", "deny"),
            ("ln -s /outside/secret missing | nl -ba missing", "deny"),
        ] {
            let result = analyze(source, dialect, cwd, cwd, &engine).unwrap();
            assert_eq!(
                result["decision"], expected,
                "{dialect:?}: {source}: {result}"
            );
        }
    }
    assert!(!root.path().join("missing").exists());
}

#[test]
fn coprocess_commands_are_evaluated_and_ask() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, expected) in [
            ("coproc acme write", "deny"),
            ("coproc { acme read; acme write; }", "deny"),
            ("coproc ACME { acme write; }", "deny"),
            ("coproc ACME (acme write)", "deny"),
            ("acme read; coproc acme write > /dev/null", "deny"),
            ("coproc acme read", "ask"),
            ("coproc ACME { acme read; }", "ask"),
        ] {
            let result = analyze(source, dialect, "/acme", "/acme", &evaluator()).unwrap();
            assert_eq!(result["decision"], expected, "{dialect:?}: {source}");
        }
    }
}

#[test]
fn known_assignment_expansions_are_sequential_without_field_splitting() {
    for source in [
        "part=write; next=\"$part\"; acme \"$next\"",
        "part=wr; next=\"${part}ite\"; acme \"$next\"",
        "part=write next=$part; acme \"$next\"",
        "part=write next=${part}; acme \"$next\"",
        "part=write; next=$part sh -c 'acme \"$next\"'",
        "part=write; next=\"$part\" sh <<'EOF'\nacme \"$next\"\nEOF\n",
        "part=write; next=$part bash <<<'acme \"$next\"'",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "part='write extra'; next=$part; acme \"$next\"",
        "next=$unknown; acme \"$next\"",
        "part=write; next=$part sh -c 'acme read'; acme \"$next\"",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    assert_eq!(
        preview("part=read; part=write acme \"$part\"")["decision"],
        "allow"
    );
    let result = preview("number=$((1+1)); acme \"$number\"");
    assert!(
        result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| { operation["request"]["arguments"] == json!(["2"]) })
    );
}

#[test]
fn abrupt_exits_preserve_reachable_state_and_inspect_isolated_successors() {
    for source in [
        "part=read; f() { part=write; return; part=read; }; f; acme \"$part\"",
        "part=read; f() { part=write; command return; part=read; }; f; acme \"$part\"",
        "part=read; f() { part=write; builtin return; part=read; }; f; acme \"$part\"",
        "part=read; f() { (return); part=write; }; f; acme \"$part\"",
        "part=read; f() { sh -c 'return'; part=write; }; f; acme \"$part\"",
        "part=read; f() { printf '%s' \"$(return)\"; part=write; }; f; acme \"$part\"",
        "f() { return; acme write; }; f",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(result["decision"], "deny", "{source}");
    }
    for source in [
        "part=read; f() { if acme read; then local part=write; return; fi; part=write; }; f; acme \"$part\"",
        "part=read; f() { if acme read; then local part=write; else part=write; fi; }; f; acme \"$part\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
    for (source, decision) in [
        (
            "part=read; f() { return; part=write; }; f; acme \"$part\"",
            "ask",
        ),
        (
            "part=read; f() { if acme read; then part=write; return; fi; part=read; }; f; acme \"$part\"",
            "ask",
        ),
        (
            "part=read; for value in one; do break; part=write; done; acme \"$part\"",
            "allow",
        ),
        (
            "part=read; for value in one; do continue; part=write; done; acme \"$part\"",
            "allow",
        ),
        (
            "part=read; f() { return \"$unknown\"; part=write; }; f; acme \"$part\"",
            "ask",
        ),
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], decision, "{source}");
        assert!(
            !result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "acme"
                        && operation["request"]["arguments"] == json!(["write"])
                }),
            "{source}"
        );
    }
}

#[test]
fn opaque_arithmetic_and_parameter_mutations_do_not_leave_stale_bindings() {
    for source in [
        "part=read; printf '%s' \"$((part=1))\"; acme \"$part\"",
        "part=''; printf '%s' \"${part:=write}\"; acme \"$part\"",
        "part=read; acme \"$((part=1))\" \"$part\"",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| { operation["coverage"] == "possible-expansion-mutation" })
        );
        assert!(
            !result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| {
                    operation["request"]["executable"] == "acme"
                        && operation["request"]["arguments"] == json!(["read"])
                }),
            "{source}"
        );
    }
}

#[test]
fn literal_braces_and_scalar_trimming_retain_denials_and_expansion_bounds() {
    for source in [
        "for part in {read,write}; do acme \"$part\"; done",
        "for part in {read,{other,write}}; do acme \"$part\"; done",
        "for part in {1..3}; do acme write; done",
        "part=write-extra; acme \"${part%-extra}\"",
        "part=pre-write; acme \"${part#pre-}\"",
        "part=write-extra; acme \"${part%%-extra}\"",
        "part=pre-write; acme \"${part##pre-}\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
    let report = analyze(
        "acme{a,b}{1,2}",
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator(),
    )
    .unwrap();
    let derived = report["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["request"]["executable"] == "acmea1")
        .unwrap();
    assert_eq!(report["decision"], "ask");
    assert_eq!(
        derived["request"]["arguments"],
        json!(["acmea2", "acmeb1", "acmeb2"])
    );
    let length = preview("part=write; acme \"${#part}\"");
    assert!(
        length["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| { operation["request"]["arguments"] == json!(["5"]) })
    );
    assert!(matches!(
        analyze(
            "acme {1..10000}",
            Dialect::Bash,
            "/acme",
            "/acme",
            &evaluator()
        ),
        Err(Error::Limit)
    ));
    assert!(matches!(
        brace::expand("{a,b}", &|| Err(Error::Interrupted)),
        Err(Error::Interrupted)
    ));
    // Bash leaves an empty pair literal, including before a later expansion.
    // Expansions remain shell source, so the pair is quoted.
    for (word, expected) in [
        ("{}", vec!["'{''}'"]),
        ("a{}b", vec!["a'{''}'b"]),
        ("{}{x,y}", vec!["'{''}'x", "'{''}'y"]),
        // So is a pair that is neither a list nor a sequence, such as Git's
        // reflog and upstream suffixes; lists inside or after it still expand.
        ("stash@{0}", vec!["stash@'{'0'}'"]),
        ("@{u}", vec!["@'{'u'}'"]),
        ("{a{b,c}}", vec!["'{'ab'}'", "'{'ac'}'"]),
        ("HEAD@{1}{x,y}", vec!["HEAD@'{'1'}'x", "HEAD@'{'1'}'y"]),
    ] {
        assert_eq!(
            brace::expand(word, &|| Ok(())).unwrap(),
            Some(expected.into_iter().map(str::to_owned).collect())
        );
    }
    for (source, argument) in [
        ("acme stash@{0}", "stash@{0}"),
        ("acme @{upstream}", "@{upstream}"),
    ] {
        let bash =
            |source: &str| analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        let result = bash(source);
        let quoted = bash(&format!("acme '{argument}'"));
        assert_eq!(result["coverage"], quoted["coverage"], "{source}");
        assert_eq!(result["decision"], quoted["decision"], "{source}");
        assert_eq!(
            result["request"]["arguments"],
            json!([argument]),
            "{source}"
        );
    }
    for source in [
        "acme {001..003}",
        "acme {1..3..2}",
        "acme {,write}",
        "part=write; acme \"${part%*}\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
}

#[test]
fn known_finite_loops_keep_sequential_values_and_break_continue_endpoints() {
    for source in [
        "for part in read write; do :; done; acme \"$part\"",
        "part=read; for value in one; do part=write; done; acme \"$part\"",
        "for part in read write; do continue; part=read; done; acme \"$part\"",
        "part=read; for value in one two; do part=write; break; part=read; done; acme \"$part\"",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "for RANDOM in write; do acme \"$RANDOM\"; done",
        "select RANDOM in write; do acme \"$RANDOM\"; done",
        "for EUID in write; do acme \"$EUID\"; done",
        // A dynamic name without an uppercase letter keeps no loop value.
        "for _ in write; do acme \"$_\"; done",
        "part=read; for value in one two; do if acme read; then break; fi; part=write; done; acme \"$part\"",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    assert_eq!(
        preview("for part in read write; do break; done; acme \"$part\"")["decision"],
        "allow"
    );
}

#[test]
fn finite_loops_aggregate_command_policy_without_a_structural_ask() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        for (source, expected) in [
            ("for value in one two; do acme read; done", "allow"),
            ("for value in one two; do acme read && break; done", "allow"),
            (
                "for value in one two; do continue; acme read; done",
                "allow",
            ),
            ("for value in read write; do acme \"$value\"; done", "deny"),
            ("for value in read absent; do acme \"$value\"; done", "ask"),
            ("for value in one two; do acme absent && break; done", "ask"),
            ("for value in one two; do break; acme write; done", "deny"),
            ("for value in one; do (break); acme read; done", "ask"),
            ("for value in one; do break 0; done", "ask"),
            ("for PATH in /acme/bin; do acme read; done", "ask"),
            // A possibly exported name reaches the launched commands.
            ("for HOME in /acme/home; do acme read; done", "ask"),
            ("for HOME in /acme/home; do :; done; acme read", "ask"),
            (
                "for https_proxy in http://proxy.example.com; do acme read; done",
                "ask",
            ),
            ("for path in /acme/bin; do acme read; done", "ask"),
            ("for value in one; do break \"$UNKNOWN\"; done", "ask"),
            ("for value in \"$UNKNOWN\"; do acme read; done", "ask"),
        ] {
            let result = analyze(source, dialect, "/acme", "/acme", &evaluator()).unwrap();
            assert_eq!(result["decision"], expected, "{dialect:?}: {source}");
        }
    }
    // A lowercase name the host reports as environment is inherited too.
    let source = "for acme_home in /acme/home; do acme read; done";
    let reported = std::collections::BTreeMap::from([("acme_home".to_owned(), "/acme".to_owned())]);
    for (environment, expected) in [(None, "allow"), (Some(&reported), "ask")] {
        let result = super::analyze_controlled(
            source,
            Dialect::Bash,
            &crate::test_support::absolute("/acme"),
            environment,
            &crate::test_support::absolute("/acme"),
            &evaluator(),
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(result["decision"], expected, "{environment:?}");
    }
}

#[test]
fn resolved_loop_transfers_preserve_explicit_policy_restrictions() {
    use crate::{configuration::Candidate, policy::Scope};
    for decision in ["ask", "deny"] {
        let custom = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"transfer","decision":decision,"conditions":{"domain":"argv","executable":{"one_of":["break","continue"]},"arguments":{"kind":"any"}}}]}).to_string();
        let candidate =
            Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
        let evaluator = Evaluator::new(vec![(
            Scope::Project,
            candidate.capture(&[], Some(&custom)).unwrap(),
        )])
        .unwrap();
        for source in [
            "for value in one; do break; done",
            "for value in one; do continue; done",
        ] {
            let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(result["decision"], decision, "{source}");
        }
    }
    let pack = json!({"schema_version":2,"kind":"pack","id":"acme/control","version":"1.0.0","description":"Acme loop restrictions","license":"MIT","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1","fallback-rules-v1"],"rules":[{"id":"transfer","decision":"ask","fallback":true,"conditions":{"domain":"argv","executable":{"one_of":["break","continue"]},"arguments":{"kind":"any"}}}]}).to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\npacks:\n  - id: acme/control\n    version: 1.0.0\n    path: control.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[pack], None).unwrap(),
    )])
    .unwrap();
    for source in [
        "for value in one; do break; done",
        "for value in one; do continue; done",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
            "ask"
        );
    }
}

#[test]
fn a_literal_exit_leaves_the_decision_to_the_other_commands() {
    let decide = |source: &str| preview(source)["decision"].clone();
    for source in [
        "exit",
        "exit 1",
        "if acme read; then acme read; else exit 1; fi",
        "acme read || exit 1; acme read",
        "(acme read; exit 0); acme read",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "allow", "{source}: {result}");
        assert_ne!(result["coverage"], "partial", "{source}: {result}");
    }
    // Commands after an exit are still checked.
    for source in ["exit 0; acme write", "acme read || exit 1; acme write"] {
        assert_eq!(decide(source), "deny", "{source}");
    }
    // Shield cannot tell what these run or whether the shell ends.
    for source in [
        "exit \"$unknown\"",
        "exit soon",
        "exit 1 2",
        "env exit 1",
        "env MODE=ci exit 1",
        "MODE=ci exit 1",
        "exit() { acme read; }; exit 1",
    ] {
        assert_eq!(decide(source), "ask", "{source}");
    }
}

#[test]
fn explicit_rules_still_decide_a_literal_exit() {
    use crate::{configuration::Candidate, policy::Scope};
    for decision in ["ask", "deny"] {
        let custom = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"leave","decision":decision,"conditions":{"domain":"argv","executable":"exit","arguments":{"kind":"any"}}}]}).to_string();
        let candidate =
            Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
        let evaluator = Evaluator::new(vec![(
            Scope::Project,
            candidate.capture(&[], Some(&custom)).unwrap(),
        )])
        .unwrap();
        let result = analyze("exit 1", Dialect::Bash, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], decision, "{result}");
    }
}

#[test]
fn server_smoke_loop_checks_each_invocation_and_keeps_runtime_pid_uncertainty() {
    let source = "(PORT=3999 node src/server.js & pid=$!; for i in 1 2 3 4 5 6 7 8 9 10; do curl -s localhost:3999/health && break; sleep 0.3; done; echo; kill $pid)";
    let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
    assert_eq!(result["decision"], "ask");
    let operations = result["operations"].as_array().unwrap();
    for executable in ["node", "curl", "sleep", "echo", "kill"] {
        assert!(
            operations.iter().any(|operation| {
                operation["request"]["executable"] == executable
                    && operation["evaluation"].is_object()
            }),
            "missing policy lookup: {executable}"
        );
    }
    for operation in operations
        .iter()
        .filter(|operation| operation["request"]["executable"] == "break")
    {
        assert_eq!(operation["decision"], "allow");
    }
    assert!(operations.iter().any(|operation| {
        operation["request"]["executable"] == "kill"
            && operation["coverage"] == "background-job-kill"
            && operation["decision"] == "ask"
    }));
}

#[test]
fn background_pid_provenance_survives_whole_references_and_variable_copies() {
    for source in [
        "sleep 10 & kill $!",
        "sleep 10 & pid=$!; kill $pid",
        "sleep 10 & pid=\"$!\"; copy=${pid}; kill -TERM \"$copy\"",
        "sleep 10 & pid=$!; copy=$pid; pid=123; kill -- \"${copy}\"",
        "sleep 10 & pid=$!; if acme read; then copy=$pid; else copy=$pid; fi; kill $copy",
        "sleep 10 & pid=$!; for i in 1 2 3; do acme read; done; kill -s TERM \"$pid\"",
        "sleep 10 & pid=$!; IFS=1; kill \"$pid\"",
        "sleep 10 & pid=$!; pid=123 kill \"$pid\"",
        "sleep 10 & pid=$!; pid=123 command kill \"$pid\"",
        "sleep 10 & pid=$!; IFS=1 kill $pid",
        "sleep 10 & f() { kill \"$pid\"; }; pid=$! f",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        let kill = result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|operation| operation["coverage"] == "background-job-kill")
            .unwrap_or_else(|| panic!("missing provenance: {source}: {result}"));
        assert_eq!(kill["decision"], "ask");
        assert_eq!(kill["runtime_ownership"], "unverified");
        assert_eq!(kill["context"]["arguments_known"], false);
        assert_eq!(kill["targets"].as_array().unwrap().len(), 1);
        let span = &kill["targets"][0]["span"];
        let start = usize::try_from(span["start"].as_u64().unwrap()).unwrap();
        let end = usize::try_from(span["end"].as_u64().unwrap()).unwrap();
        assert_eq!(&source[start..end], "sleep 10");
        assert!(!kill["request"]["arguments"].to_string().contains("123"));
    }
}

#[test]
fn background_pid_provenance_is_not_invented_from_unknown_or_modified_values() {
    for source in [
        "pid=$!; kill $pid",
        "sleep 10 & pid=$! kill $pid",
        "sleep 1 & pid=$(cat pidfile); pid=$! kill \"$pid\"",
        "sleep 1 & pid=$(cat pidfile); pid=$! command kill \"$pid\"",
        "sleep 10 & pid='$!'; kill $pid",
        "sleep 10 & pid=$!; pid=$(cat pidfile); kill $pid",
        "sleep 10 & pid=$!; unset pid; kill $pid",
        "sleep 10 & pid=$!; read pid; kill $pid",
        "sleep 10 & pid=$!; eval 'pid=123'; kill $pid",
        "sleep 10 & pid=$!; source settings.sh; kill $pid",
        "sleep 10 & pid=$!; if acme read; then pid=123; fi; kill $pid",
        "sleep 10 & pid=$!; if acme read; then sleep 20 & pid=$!; fi; kill $pid",
        "(sleep 10 & pid=$!); kill $pid",
        "sleep 10 & (kill $!)",
        "sleep 10 & pid=$!; IFS=1; kill $pid",
        "sleep 10 & pid=$!; IFS=1; IFS=' ' kill $pid",
        "sleep 10 & pid=$!; kill -$pid",
        "sleep 10 & pid=$!; kill 0 $pid",
        "sleep 10 & pid=$!; kill ${pid:-123}",
        "sleep 10 & pid=$!; kill $((pid + 1))",
        "sleep 10 & pid=$!; kill 1$pid",
        "sleep 10 & pid=$!; kill ${!pid}",
        "sleep 10 & pid=$!; kill -l $pid",
        "sleep 10 & { sleep 20; } & pid=$!; kill $pid",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert!(
            !result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| operation["coverage"] == "background-job-kill"),
            "{source}: {result}"
        );
    }
}

#[test]
fn background_pid_tracking_never_grants_kill_permission_or_hides_policy_denial() {
    use crate::{configuration::Candidate, policy::Scope};
    for decision in ["allow", "ask", "deny"] {
        let custom = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],
            "rules":[{"id":"kill","decision":decision,"conditions":{"domain":"argv","executable":"kill","arguments":{"kind":"any"}}}]}).to_string();
        let candidate =
            Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
        let evaluator = Evaluator::new(vec![(
            Scope::Project,
            candidate.capture(&[], Some(&custom)).unwrap(),
        )])
        .unwrap();
        let result = analyze(
            "sleep 10 & p=$!; kill \"$p\"",
            Dialect::Bash,
            "/acme",
            "/acme",
            &evaluator,
        )
        .unwrap();
        let kill = result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|op| op["coverage"] == "background-job-kill")
            .unwrap();
        assert_eq!(
            kill["decision"],
            if decision == "deny" { "deny" } else { "ask" }
        );
    }
}

#[test]
fn builtin_mutations_and_special_variable_values_cannot_be_literal_allow_shortcuts() {
    use crate::{configuration::Candidate, policy::Scope};
    for name in [
        "typeset",
        "let",
        "getopts",
        "mapfile",
        "readarray",
        "enable",
        "shopt",
        "hash",
        "bind",
        "ulimit",
        "umask",
        "dirs",
        "history",
        "fc",
        "compgen",
        "complete",
        "compopt",
        "fg",
        "bg",
        "disown",
        "suspend",
        "printf",
        "python2.7",
        "python3.11",
        "python3.13t",
        "pypy3",
        "lua5.4",
        "ruby3.4",
        "perl5.40",
        "tclsh8.6",
    ] {
        let rules = json!({"schema_version":1,"rules":[{"id":"literal","decision":"allow","reason":"Acme builtin preview","conditions":{"domain":"argv","executable":name,"arguments":{"kind":"any"}}}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]});
        let candidate =
            Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
        let engine = Evaluator::new(vec![(
            Scope::Project,
            candidate.capture(&[], Some(&rules.to_string())).unwrap(),
        )])
        .unwrap();
        let source = if name == "printf" {
            "printf -v part '%s' write".into()
        } else {
            format!("{name} acme")
        };
        assert_eq!(
            analyze(&source, Dialect::Bash, "/acme", "/acme", &engine).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
    for variable in ["RANDOM", "SECONDS", "LINENO", "SHLVL", "BASH_VERSION", "_"] {
        let source = format!("{variable}=write; acme \"${variable}\"");
        assert_eq!(preview(&source)["decision"], "ask", "{source}");
    }
    for source in [
        "part=read; printf '%5n' part; acme \"$part\"",
        "part=read; printf -vpart '%s' write; acme \"$part\"",
        "env SHLVL=write sh -c 'acme \"$SHLVL\"'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    let source = "eval() { acme read; }; eval 'acme write'";
    assert_eq!(preview(source)["decision"], "deny");
    assert_eq!(
        analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
        "ask"
    );
}

#[test]
fn interpreter_version_queries_follow_policy_and_other_forms_still_ask() {
    use crate::{configuration::Candidate, policy::Scope};
    let allow = ["python3", "python3.12", "node", "bash"].map(|name| {
        json!({"id":name,"decision":"allow","reason":"Acme interpreter",
            "conditions":{"domain":"argv","executable":name,"arguments":{"kind":"any"}}})
    });
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","structured-rules-v1"],"rules":allow});
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let engine = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules.to_string())).unwrap(),
    )])
    .unwrap();
    let decide = |source: &str| {
        analyze(source, Dialect::Bash, "/acme", "/acme", &engine).unwrap()["decision"].clone()
    };
    for source in [
        "python3 --version",
        "python3 -V",
        "python3.12 --version",
        "node -v",
        "bash --version",
    ] {
        assert_eq!(decide(source), "allow", "{source}");
    }
    for source in [
        "python3 -c 'print(1)'",
        "python3 --version script.py",
        "python3 -v",
        "bash -V",
    ] {
        assert_eq!(decide(source), "ask", "{source}");
    }
}

#[test]
fn builtin_queries_follow_policy_and_their_changing_forms_still_ask() {
    use crate::{configuration::Candidate, policy::Scope};
    let allow = ["command", "ulimit"].map(|name| {
        json!({"id":name,"decision":"allow","reason":"Acme builtin query",
            "conditions":{"domain":"argv","executable":name,"arguments":{"kind":"any"}}})
    });
    let rules = json!({"schema_version":1,"kind":"custom",
        "capabilities":["argument-rules-v1","structured-rules-v1"],"rules":allow});
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let engine = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules.to_string())).unwrap(),
    )])
    .unwrap();
    let decide = |source: &str| {
        analyze(source, Dialect::Bash, "/acme", "/acme", &engine).unwrap()["decision"].clone()
    };
    for source in [
        "command -v acme",
        "command -V acme",
        "command -pv acme",
        "command -p -v acme",
        "ulimit",
        "ulimit -a",
        "ulimit -n",
        "ulimit -Sn",
    ] {
        assert_eq!(decide(source), "allow", "{source}");
    }
    for source in [
        "command acme write",
        "command -p acme write",
        "ulimit -n 4096",
        "ulimit unlimited",
    ] {
        assert_eq!(decide(source), "ask", "{source}");
    }
}

#[test]
fn scalar_quote_concatenation_and_positional_updates_keep_exact_operands() {
    for source in [
        "part=wr; acme \"${part}ite\"",
        "part=ite; acme \"wr$part\"",
        "part=ite; acme wr\"$part\"",
        "part=ite; acme 'wr'\"$part\"",
        "part=wr; acme \"$part\"ite",
        "part=''; acme \"${part:-write}\"",
        "part=read; acme \"${part:+write}\"",
        "part=''; acme \"${part+write}\"",
        "part=write; acme \"${part:-read}\"",
        "f() { acme \"${2-write}\"; }; f read",
        "f() { acme \"wr${1}\"; }; f ite",
        "set -- read write; shift; acme \"$1\"",
        "set -- write; shift 2; acme \"$1\"",
        "set -- read read write; shift 2; acme \"$1\"",
        "set -- write; shift 0; acme \"$@\"",
        "part=write; acme $part",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "part='write extra'; acme \"$part\"",
        "part=write; acme \"\\$part\"",
        "acme \"${unknown:-write}\"",
        "part=''; acme \"${part-write}\"",
        "part=''; acme \"${part:+write}\"",
        "set -- ''; acme \"${1-write}\"",
        "set -- write; set --; acme \"$@\"",
        "set -- write; shift; acme \"$1\"",
        "set -- write; shift \"$unknown\"; acme \"$1\"",
        "set -- write; acme \"$10\"",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    let value = preview("set -- 'write extra'; acme \"prefix ${1} suffix\"");
    assert!(
        value["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| { op["request"]["arguments"] == json!(["prefix write extra suffix"]) })
    );
}

#[test]
fn explicit_export_and_wrapper_environments_reach_only_the_declared_child() {
    for source in [
        "export part=write; sh -c 'acme \"$part\"'",
        "part=write; export part; sh -c 'acme \"$part\"'",
        "part=read; export part; part=write; bash -c 'acme \"$part\"'",
        "part=write sh -c 'acme \"$part\"'",
        "env -i part=write sh -c 'acme \"$part\"'",
        "part=write sh <<'SCRIPT'\nacme \"$part\"\nSCRIPT\n",
        "export part=write; sh <<'SCRIPT'\nacme \"$part\"\nSCRIPT\n",
        "env -i part=write sh <<'SCRIPT'\nacme \"$part\"\nSCRIPT\n",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "part=write; sh -c 'acme \"$part\"'",
        "export part=write; env -i sh -c 'acme \"$part\"'",
        "export part=write; /usr/bin/env --ignore-environment sh -c 'acme \"$part\"'",
        "export part=write; env -u part sh -c 'acme \"$part\"'",
        "export part=write; env --unset=part sh -c 'acme \"$part\"'",
        "export part=write; exec -c sh -c 'acme \"$part\"'",
        "export part=write; sudo -E sh -c 'acme \"$part\"'",
        "export part=write; unset part; part=read; sh -c 'acme \"$part\"'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
}

#[test]
fn literal_bash_locals_restore_callers_and_preserve_dynamic_scope() {
    for source in [
        "part=read; f() { local part=write; acme \"$part\"; }; f",
        "part=write; f() { local part=read; }; f; acme \"$part\"",
        "f() { local part=write; g; }; g() { acme \"$part\"; }; f",
        "part=write; f() { local part=read; g; }; g() { local part=other; }; f; acme \"$part\"",
        "part=write; f() { local part=read; local part=other; }; f; acme \"$part\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
    for source in [
        "part=read; f() { local part=write; }; f; acme \"$part\"",
        "part=read; f() { local -n part=other; acme \"$part\"; }; f",
        "part=read; f() { local part; acme \"$part\"; }; f",
        "f() { local part=write; bash -c 'local part=read; acme \"$part\"'; }; f",
        "part=write; f() { if unknown; then local part=read; else part=other; fi; }; f; acme \"$part\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
}

#[test]
fn implicit_positional_loops_and_empty_menus_have_distinct_execution_candidates() {
    for source in [
        "f() { for operation; do acme \"$operation\"; done; }; f write",
        "set -- read write; for operation; do acme \"$operation\"; done",
        "set -- read write; for operation in \"$@\"; do acme \"$operation\"; done",
        "select operation in read; do acme \"${operation:-write}\"; done",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for (source, decision) in [
        ("for operation in; do acme write; done", "allow"),
        ("set --; for operation; do acme write; done", "ask"),
        (
            "set --; for operation in \"$@\"; do acme write; done",
            "ask",
        ),
        ("select operation in; do acme write; done", "ask"),
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], decision, "{source}");
        assert!(
            !result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|op| op["request"]["arguments"] == json!(["write"]))
        );
    }
}

#[test]
fn literal_eval_reparses_joined_arguments_and_parent_builtins_keep_state() {
    for source in [
        "eval 'acme write'",
        "eval acme write",
        "part=write; eval 'acme \"$part\"'",
        "eval 'part=write'; acme \"$part\"",
        "eval 'f() { acme write; }'; f",
        "f() { acme write; }; command eval f",
        "command set -- write; acme \"$1\"",
        "set -- read write; command shift; acme \"$1\"",
        "command export part=write; sh -c 'acme \"$part\"'",
        "command cd /other; acme write",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "builtin eval 'acme write'",
        "builtin set -- write; acme \"$1\"",
        "eval -- 'acme write'",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
    for source in [
        "eval 'printf acme write'",
        "eval 'acme \"write extra\"'",
        "eval \"$unknown\"",
        "f() { acme write; }; command f",
        "builtin acme write",
        "sh -c ''",
        "eval '# acme write'",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    assert_eq!(preview("# acme write")["decision"], "allow");
    let result = preview("eval 'acme' 'write'");
    assert_eq!(result["source_units"][1]["source"], "acme write");
    assert_eq!(result["source_units"][1]["parent"]["kind"], "eval-script");
}

#[test]
fn constant_arithmetic_preserves_precedence_and_asks_on_side_effects_or_width_uncertainty() {
    use crate::{configuration::Candidate, policy::Scope};
    let doc = json!({"schema_version":1,"rules":[{"id":"two","decision":"deny","reason":"Acme two","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["2"]}}},{"id":"three","decision":"allow","reason":"Acme three","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["3"]}}}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]});
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&doc.to_string())).unwrap(),
    )])
    .unwrap();
    for source in [
        "IFS=' '; acme $((1+1))",
        "acme $((1+1))",
        "acme \"$((8 / 3))\"",
        "IFS=''; acme $((010-6))",
        "IFS=' '; acme $((0x10 / (4 * 2)))",
    ] {
        assert_eq!(
            analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
    assert_eq!(
        analyze(
            "acme \"$((1+4/2))\"",
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator
        )
        .unwrap()["decision"],
        "allow"
    );
    for source in [
        "IFS=2; acme $((1+1))",
        "acme $((unknown+1))",
        "acme $((1++2))",
        "acme $((2147483647+1))",
        "acme $((1/0))",
        "acme $((x=2))",
        "acme $((08))",
        "acme $((2**1))",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
            "ask",
            "{source}"
        );
    }
    for (source, result) in [
        ("-7/3", "-2"),
        ("-7%3", "-1"),
        ("2*3+4", "10"),
        ("2*(3+4)", "14"),
    ] {
        assert_eq!(arithmetic::constant(source).as_deref(), Some(result));
    }
    assert!(arithmetic::constant(&format!("{}1{}", "(".repeat(40), ")".repeat(40))).is_none());
}

#[test]
fn definite_function_effects_survive_return_without_leaking_bash_prefix_bindings() {
    for source in [
        "part=read; f() { part=write; }; f; acme \"$part\"",
        "f() { part=write; }; f; acme \"$part\"",
        "f() { g() { acme write; }; }; f; g",
        "f() { set -- read; }; set -- write; f; acme \"$1\"",
        "if unknown; then part=write; else part=write; fi; acme \"$part\"",
        "if unknown; then f() { part=write; }; else f() { part=write; }; fi; f; acme \"$part\"",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "part=write; f() { :; }; part=read f; acme \"$part\"",
        "part=write; f() { part=other; }; part=read f; acme \"$part\"",
    ] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "deny",
            "{source}"
        );
    }
    assert_eq!(
        preview("part=write; f() { :; }; part=read f; acme \"$part\"")["decision"],
        "ask"
    );
    assert_eq!(
        preview("part=read; if unknown; then f() { part=write; }; fi; f; acme \"$part\"")["decision"],
        "ask"
    );
}

#[test]
fn dense_explanations_cannot_accumulate_past_the_shared_evidence_budget() {
    use crate::{configuration::Candidate, policy::Scope};
    let rules: Vec<_> = (0..200)
        .map(|id| {
            json!({"id":format!("acme-{id}"),"decision":"allow","reason":"x".repeat(4096),"conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"}}})
        })
        .collect();
    let custom = json!({"schema_version":1,"rules":rules,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&custom)).unwrap(),
    )])
    .unwrap();
    assert_eq!(
        analyze("acme read", Dialect::Posix, "/acme", "/acme", &evaluator).unwrap()["decision"],
        "allow"
    );
    assert!(matches!(
        analyze(
            &"acme read;".repeat(12),
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator
        ),
        Err(Error::Limit)
    ));
}

#[test]
fn dense_background_kill_explanations_respect_the_shared_evidence_budget() {
    use crate::{configuration::Candidate, policy::Scope};
    let rules: Vec<_> = (0..200)
        .map(|id| {
            json!({"id":format!("kill-{id}"),"decision":"ask","reason":"x".repeat(4096),"conditions":{"domain":"argv","executable":"kill","arguments":{"kind":"any"}}})
        })
        .collect();
    let custom = json!({"schema_version":1,"rules":rules,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]}).to_string();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&custom)).unwrap(),
    )])
    .unwrap();
    let launch = "sleep 10 & pid=$!;";
    let kill = "kill \"$pid\";";
    // Source is analyzed, never executed. Unknown-argument evaluation retains
    // restrictions, so Ask rules supply dense evidence without granting Allow.
    let result = analyze(
        &format!("{launch}{kill}"),
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator,
    )
    .unwrap();
    let operation = result["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["coverage"] == "background-job-kill")
        .unwrap();
    assert_eq!(operation["decision"], "ask");
    assert_eq!(operation["runtime_ownership"], "unverified");
    assert!(matches!(
        analyze(
            &format!("{launch}{}", kill.repeat(12)),
            Dialect::Bash,
            "/acme",
            "/acme",
            &evaluator,
        ),
        Err(Error::Limit)
    ));
}

#[test]
fn expressions_arithmetic_loops_and_compound_functions_inspect_possible_code() {
    for source in [
        "[[ $(acme write) = value ]]",
        "acme ${ acme write; }",
        "acme ${| acme write; }",
        "(( $(acme write) + 1 ))",
        "for ((i=0; i<$(acme write); i++)); do acme read; done",
        "for ((i=0; i<2; i++)); do acme write; done",
        "f() if acme read; then acme write; fi; f",
        "f() { acme write; } >target; f",
        "time -p acme write",
        "( (acme write) )",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator())
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(result["decision"], "deny", "{source}");
    }
    assert_eq!(preview("( (acme write) )")["decision"], "deny");
    for source in ["[[ value = value ]]", "(( i++ ))"] {
        assert_eq!(
            analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap()["decision"],
            "ask"
        );
    }
}

#[test]
fn expansions_assignments_and_compound_redirects_keep_nested_denials() {
    for source in [
        "acme `acme write`",
        "acme \"`acme write`\"",
        "acme ${value:-$(acme write)}",
        "acme ${value:-$(acme '}' ; acme write)}",
        "acme $((1 + $(acme write)))",
        "ACME=value acme write",
        "ACME=$(acme write) acme read",
        "! acme write",
        "time acme write",
        "acme read |& acme write",
        "{ acme read; acme write; } >target",
        "(acme write)  >target",
        "{ acme write; } 2>target",
        "(acme write) 2>&1",
        "acme read <<<$(acme write)",
        "case x in a) acme read ;& b) acme write;; esac",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in ["acme '${value:-$(acme write)}'", "acme '`acme write`'"] {
        assert_eq!(preview(source)["source_units"].as_array().unwrap().len(), 1);
    }
    let result = preview("ACME=value acme read; acme read");
    assert_eq!(
        result["operations"].as_array().unwrap().last().unwrap()["context"]["environment_known"],
        true
    );
    let current = analyze(
        "acme ${ cd /other; }; acme read",
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator(),
    )
    .unwrap();
    assert_eq!(
        current["operations"].as_array().unwrap().last().unwrap()["context"]["cwd_known"],
        false
    );
    let isolated = preview("acme $(cd /other); acme read");
    assert_eq!(
        isolated["operations"].as_array().unwrap().last().unwrap()["context"]["cwd_known"],
        true
    );
    let result = preview("case x in a) cd /other ;& b) acme read;; esac");
    assert_eq!(
        result["operations"].as_array().unwrap().last().unwrap()["context"]["cwd_known"],
        false
    );
    assert_eq!(preview("case x in a) ;; esac")["decision"], "ask");
    for source in [
        "acme ${unfinished",
        "acme `unfinished",
        "!",
        "acme read >>>target",
    ] {
        assert!(
            analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn functions_loops_cases_and_nested_substitutions_preserve_reachable_denials() {
    for source in [
        "f() { acme write; }; f",
        "f() { acme write; }; f $unknown",
        "command -- acme write",
        "env -i ACME=value acme write",
        "sudo -- acme write",
        "exec acme write",
        "function f { acme write; }; f",
        "for item in a b; do acme write; done",
        "for item; do acme write; done",
        "case value in a) acme read;; b|c) acme write;; esac",
        "acme $(acme write)",
        "acme \"$(acme read; acme write)\"",
        "acme $(acme $(acme write))",
        "acme $(case value in a) acme write;; b) acme read;; esac)",
        "acme $(acme read # ignored )\nacme write)",
        "acme $(acme case; acme write)",
        "acme <(acme write)",
        "acme >(acme write)",
        "for item in $(acme write); do acme read; done",
        "case $(acme write) in a) acme read;; esac",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    assert_eq!(preview("f() { acme write; }; acme read")["decision"], "ask");
    assert_eq!(
        preview("acme '$(acme write)'")["source_units"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let case = preview("case value in a|b) acme write;; esac");
    assert_eq!(case["structure"]["arms"][0]["patterns"][1]["raw"], "b");
    let nested = preview("acme \"$(acme write)\"");
    assert_eq!(
        nested["source_units"][1]["parent"]["span"],
        json!({"start":6,"end":19})
    );
    assert_eq!(nested["operations"][0]["source_unit"], 1);
    assert!(matches!(
        analyze(
            "f() { f; }; f",
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator()
        ),
        Err(Error::Limit)
    ));
}

#[test]
fn function_binding_redefinitions_and_subshells_keep_owned_state() {
    assert_eq!(
        preview("f() { acme write; }; f() { acme read; }; f")["decision"],
        "ask"
    );
    assert_eq!(
        preview("f() { acme read; }; (f() { acme write; }); f")["decision"],
        "ask"
    );
    assert_eq!(
        preview("if acme read; then f() { acme write; }; else f() { acme read; }; fi; f")["decision"],
        "deny"
    );
    assert_eq!(
        preview("f() { cd /other; }; f; acme read")["operations"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()["context"]["cwd_known"],
        false
    );
    for source in [
        "for 1 in a; do acme read; done",
        "case a in a acme write",
        "f() acme read",
    ] {
        assert!(
            analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator()).is_err(),
            "{source}"
        );
    }
}

#[test]
fn null_device_redirections_need_no_location_policy() {
    for source in [
        "acme read 2>/dev/null",
        "acme read >/dev/null 2>&1",
        "acme read &>/dev/null",
        "acme read >>/dev/null",
        "acme read </dev/null",
        "acme read 2>'/dev/null'",
        "acme read 2>&1",
        "acme read >&2",
        "acme read 3>&1 1>&2 2>&3 3>&-",
        "acme read 0<&0-",
    ] {
        assert_eq!(preview(source)["decision"], "allow", "{source}");
    }
    assert!(
        preview("acme read 2>/dev/null")["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| operation["coverage"] == "null-device-redirection")
    );
    assert_eq!(preview("acme write 2>/dev/null")["decision"], "deny");
    for source in [
        "acme read >&target",
        "acme read 2>&$fd",
        "acme read 2>/dev/null2",
        "acme read 2>dev/null",
        "acme read 2>/dev/../dev/null",
        "acme read 2>/dev/null/",
        "acme read 2>$NULL",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
}

#[test]
fn inline_input_redirections_do_not_add_approval_to_permitted_commands() {
    for source in [
        "acme read <<'EOF'\n$(acme write)\nEOF\n",
        "acme read <<EOF\nliteral data\nEOF\n",
        "acme read <<-EOF\n\tdata\n\tEOF\n",
        "acme read <<A <<'B'\none\nA\ntwo\nB\n",
        "acme read <<< 'literal data'",
    ] {
        let result = analyze(source, Dialect::Bash, "/acme", "/acme", &evaluator()).unwrap();
        assert_eq!(result["decision"], "allow", "{source}: {result}");
    }
    for source in [
        "acme read <<EOF\n$(acme write)\nEOF\n",
        "acme read <<< \"$(acme write)\"",
        "acme write <<'EOF'\ndata\nEOF\n",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    assert_eq!(
        preview("acme read <<EOF\ndata\nEOF\nacme unknown")["decision"],
        "ask"
    );
}

#[test]
fn redirects_and_heredocs_preserve_code_data_and_descriptor_boundaries() {
    for source in [
        "acme write>target",
        "acme write 2>>target",
        "acme read >$(acme write)",
        "sh <<'EOF'\nacme write\nEOF\n",
        "env -i sh <<'EOF'\nacme write\nEOF\n",
        "command bash -s <<'EOF'\nacme write\nEOF\n",
        "ACME=value sh <<'EOF'\nacme write\nEOF\n",
        "cat <<EOF\n$(acme write)\nEOF\n",
        "cat <<EOF\n'$(acme write)'\nEOF\n",
        "cat <<EOF\ndata\nEOF\nacme write",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    for source in [
        "cat <<'EOF'\nacme write\nEOF\n",
        "cat <<'EOF'\n$(acme write)\nEOF\n",
        "cat <<EOF\nacme write\nEOF\n",
        "cat <<-EOF\n\tdata\n\tEOF\n",
        "cat <<A <<'B'\none\nA\ntwo\nB\n",
        ">target",
        "sh <<EOF\nEOF\n",
        "sh -c 'acme read' <<'EOF'\nacme write\nEOF\n",
        "cat <<\"E\\x\"\ndata\nE\\x\n",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    let redirected = preview("acme read 2>>target");
    assert_eq!(
        redirected["structure"]["redirections"][0]["descriptor"],
        "2"
    );
    let source = "cat <<-EOF\n\t\tfirst\n\t$(acme write)\n\tEOF\n";
    let stripped = preview(source);
    assert_eq!(stripped["decision"], "deny");
    let parent = &stripped["source_units"][1]["parent"]["span"];
    let start = usize::try_from(parent["start"].as_u64().unwrap()).unwrap();
    let end = usize::try_from(parent["end"].as_u64().unwrap()).unwrap();
    assert_eq!(&source[start..end], "$(acme write)");
    assert_eq!(
        redirected["structure"]["words"].as_array().unwrap().len(),
        2
    );
    assert_eq!(
        preview("acme read 2 >target")["structure"]["redirections"][0]["descriptor"],
        Value::Null
    );
    for source in ["acme read >", "cat <<EOF\nmissing", "cat <<", "cat <<EOF"] {
        assert!(
            analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator()).is_err(),
            "{source}"
        );
    }
    let nested_wrappers = format!("{}acme read", "env ".repeat(34));
    assert!(matches!(
        analyze(
            &nested_wrappers,
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator()
        ),
        Err(Error::Limit)
    ));
}

#[test]
fn unquoted_shell_heredocs_expand_known_values_and_keep_unknown_bodies_opaque() {
    let has_coverage = |result: &Value, coverage: &str| {
        result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["coverage"] == coverage)
    };
    for source in [
        "sh <<EOF\nacme write\nEOF\n",
        "d=write; sh <<EOF\nacme $d\nEOF\n",
        "d=write; sh <<-EOF\n\tacme $d\n\tEOF\n",
        "d=write; sh <<EOF\nacme ${d}\nEOF\n",
        "d=write; sh <<EOF\nacme '$d'\nEOF\n",
        "d=write; bash <<EOF\nacme \"$d\"\nEOF\n",
        "cmd='acme write'; sh <<EOF\n$cmd\nEOF\n",
        "d=write; env -i sh <<EOF\nacme $d\nEOF\n",
        "d=write; command bash -s <<EOF\nacme $d\nEOF\n",
        "f() { sh <<EOF\nacme $1\nEOF\n}; f write",
        "sh <<EOF\nacme \"write\"\nEOF\n",
        "sh <<EOF\necho $(acme write)\nEOF\n",
        "sh <<EOF\necho `acme write`\nEOF\n",
        "sh <<EOF\nacme write\necho $USER\nEOF\n",
        "sh <<EOF\necho $USER\nacme write\nEOF\n",
        "sh <<EOF\necho $(acme read)\nacme write\nEOF\n",
        "sh <<EOF\necho \"\\$(acme write)\" $USER\nEOF\n",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    let plain = preview("sh <<EOF\nacme read\nEOF\n");
    assert_eq!(plain["decision"], "ask");
    assert_eq!(plain["source_units"].as_array().unwrap().len(), 2);
    assert!(!has_coverage(&plain, "opaque"));
    let empty_expansion = preview("d=''; sh <<EOF\n$d\nEOF\n");
    assert_eq!(empty_expansion["decision"], "ask");
    assert_eq!(empty_expansion["source_units"].as_array().unwrap().len(), 1);
    assert!(!has_coverage(&empty_expansion, "opaque"));
    for source in [
        "sh <<EOF\nacme $d\nEOF\n",
        "sh <<EOF\nacme '$d'\nEOF\n",
        "bash <<EOF\ncat '$d'\nEOF\n",
        "d=write sh <<EOF\nacme $d\nEOF\n",
        "sh <<EOF\nacme $((x+1))\nEOF\n",
        "sh <<EOF\necho $(acme read)\nEOF\n",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert_eq!(result["coverage"], "partial", "{source}");
        assert!(has_coverage(&result, "opaque"), "{source}");
    }
    assert_eq!(
        acme_arguments("d=write sh <<EOF\nacme $d\nEOF\n", Dialect::Posix),
        (json!("ask"), vec![Value::Null])
    );
    assert!(
        analyze(
            "sh <<EOF\n$cmd (\nEOF\n",
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator()
        )
        .is_err()
    );
    assert_eq!(
        acme_arguments("d=write; sh <<'EOF'\nacme '$d'\nEOF\n", Dialect::Posix),
        (json!("ask"), vec![json!(["$d"])])
    );
    assert_eq!(
        acme_arguments("d=read; d=write sh <<EOF\nacme $d\nEOF\n", Dialect::Posix),
        (json!("ask"), vec![json!(["read"])])
    );
}

#[test]
fn unquoted_heredoc_mutation_invalidation_keeps_outer_variables_accurate() {
    assert_eq!(
        preview("d=write; cat <<EOF\n$(printf %s \"${a[0]}\")\nEOF\nacme $d")["decision"],
        "deny"
    );
    for source in [
        "d=; X=${d:=write} sh <<EOF\nacme $d\nEOF\n",
        "d=; sh 3<<A <<B\n${d:=write}\nA\nacme $d\nB\n",
        "i=1; bash 3<<A <<B\n${x:i++}\nA\nacme $i\nB\n",
        "i=1; bash 3<<A <<B\n$[i=5]\nA\nacme $i\nB\n",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert_eq!(result["coverage"], "partial", "{source}");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|op| op["coverage"] == "opaque"),
            "{source}"
        );
        assert_eq!(
            acme_arguments(source, Dialect::Posix),
            (json!("ask"), vec![Value::Null]),
            "{source}"
        );
    }
    assert_eq!(
        acme_arguments(
            "export p=; X=${p:=write} sh <<EOF\nacme \"\\$p\"\nEOF\n",
            Dialect::Posix
        ),
        (json!("ask"), vec![Value::Null])
    );
}

#[test]
fn unquoted_shell_heredocs_apply_posix_escapes_arithmetic_and_nested_budget() {
    for source in [
        "d=write sh <<EOF\nacme \\$d\nEOF\n",
        "IFS=:; d=write sh <<EOF\nacme \\$d\nEOF\n",
        "d=read; d=write sh <<EOF\nacme \\$d\nEOF\n",
        "sh <<EOF\necho \\$(acme write)\nEOF\n",
        "sh <<EOF\necho \\`acme write\\`\nEOF\n",
        "sh <<EOF\nacme \\\\\nwrite\nEOF\n",
    ] {
        assert_eq!(preview(source)["decision"], "deny", "{source}");
    }
    // Outer `\$` becomes `$` for the child shell; unexported `d` does not cross.
    let escaped_unexported = preview("d=write; sh <<EOF\nacme \\$d\nEOF\n");
    assert_eq!(escaped_unexported["decision"], "ask");
    assert!(
        escaped_unexported["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|op| op["coverage"] == "opaque-arguments" && op["request"]["executable"] == "acme")
    );
    // Double quotes are ordinary characters in an unquoted heredoc, so `\"` stays escaped.
    assert_eq!(
        acme_arguments("sh <<EOF\nacme \\\"write\\\"\nEOF\n", Dialect::Posix),
        (json!("ask"), vec![json!(["\"write\""])])
    );
    assert_eq!(
        acme_arguments("sh <<EOF\nacme $((1+1))\nEOF\n", Dialect::Posix),
        (json!("ask"), vec![json!(["2"])])
    );
    assert_eq!(
        acme_arguments(
            "label=''; sh <<EOF\nacme ${label:-100%}\nEOF\n",
            Dialect::Posix
        ),
        (json!("ask"), vec![json!(["100%"])])
    );
    assert_eq!(
        acme_arguments(
            "label=''; sh <<EOF\nacme ${label:-a#b}\nEOF\n",
            Dialect::Posix
        ),
        (json!("ask"), vec![json!(["a#b"])])
    );
    let large = format!(
        "x={}; sh <<EOF\n{}\nEOF\n",
        "a".repeat(4000),
        "$x".repeat(20)
    );
    assert!(matches!(
        analyze(&large, Dialect::Posix, "/acme", "/acme", &evaluator()),
        Err(Error::Limit)
    ));
}

#[cfg(unix)]
#[test]
fn fixed_harmless_shell_heredocs_confirm_delimiter_quote_semantics() {
    // These are fixed test-owned probes, never submitted analyzer source.
    // Bash (macOS /bin/sh) joins a backslash-newline before it compares a line
    // with an unquoted heredoc delimiter, so `EO\` + `F` ends the body. Dash
    // (Debian and Ubuntu /bin/sh) compares each physical line, so that body runs
    // to the end of input and the joined `EOF` stays in it.
    let bash = !std::process::Command::new("/bin/sh")
        .args(["-c", "printf %s \"${BASH_VERSION-}\""])
        .output()
        .unwrap()
        .stdout
        .is_empty();
    let split_delimiter = if bash { "prepost\n" } else { "prepost\nEOF\n" };
    for (source, expected) in [
        (
            "cat <<'EOF'\n$(printf expanded)\nEOF\n",
            "$(printf expanded)\n",
        ),
        ("cat <<EOF\n'$(printf expanded)'\nEOF\n", "'expanded'\n"),
        ("cat <<-EOF\n\tdata\n\tEOF\n", "data\n"),
        ("cat <<EOF\npre\\\npost\nEO\\\nF\n", split_delimiter),
        ("cat <<'EOF'\npre\\\npost\nEOF\n", "pre\\\npost\n"),
        (
            "d=outer; cat <<EOF\n\\$d \\\"quoted\\\" $((1+1))\nEOF\n",
            "$d \\\"quoted\\\" 2\n",
        ),
        ("cat <<EOF\npre\\\\\npost\nEOF\n", "pre\\\npost\n"),
        ("f() { printf '<%s>' \"$@\"; }; f 'a b' ''", "<a b><>"),
        (
            "printf '<%s>' $((1+1)) $((-7/3)) $((-7%3)) $((010+2)) $((0x10))",
            "<2><-2><-1><10><16>",
        ),
        ("part=ite; printf '<%s>' \"wr${part}\"", "<write>"),
        (
            "part=pre-write-extra; part=\"${part#pre-}\"; printf '<%s>' \"${part%-extra}\" \"${#part}\"",
            "<write><11>",
        ),
        (
            "part=read; f() { part=write; return; part=read; }; f; printf '<%s>' \"$part\"",
            "<write>",
        ),
        (
            "part=read; for value in one; do break; part=write; done; printf '<%s>' \"$part\"",
            "<read>",
        ),
        (
            "part=read; for value in one; do continue; part=write; done; printf '<%s>' \"$part\"",
            "<read>",
        ),
        ("part=write next=$part; printf '<%s>' \"$next\"", "<write>"),
        (
            "part='write extra'; next=$part; printf '<%s>' \"$next\"",
            "<write extra>",
        ),
        (
            "part=write; next=\"$part\" /bin/sh -c 'printf \"<%s>\" \"$next\"'",
            "<write>",
        ),
        (
            "/bin/sh -euxc 'printf \"<%s>\" \"$1\"' child write",
            "<write>",
        ),
        (
            "/bin/sh -c -e 'printf \"<%s>\" \"$1\"' child write",
            "<write>",
        ),
        (
            "part=''; printf '<%s>' \"${part:-write}\" \"${part-write}\" \"${part+write}\"",
            "<write><><write>",
        ),
        ("set -- read write; shift; printf '<%s>' \"$1\"", "<write>"),
        (
            "command set -- read write; command shift; printf '<%s>' \"$1\"",
            "<write>",
        ),
        ("set -- write; eval 'printf \"<%s>\" \"$1\"'", "<write>"),
        (
            "part=read; f() { local part=write; printf '<%s>' \"$part\"; }; f; printf '<%s>' \"$part\"",
            "<write><read>",
        ),
        (
            "export part=write; /bin/sh -c 'printf \"<%s>\" \"$part\"'",
            "<write>",
        ),
    ] {
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", source])
            .output()
            .unwrap();
        assert!(output.status.success(), "{source:?}: {output:?}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            expected,
            "{source:?}"
        );
    }
    // A shift past the last parameter fails. Bash reports it and continues with
    // the parameters unchanged; dash, like POSIX for a special built-in error,
    // exits the shell. The analyzer models the Bash continuation (`$1` stays
    // `write`), which covers both shells.
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "set -- write; shift 2; printf '<%s>' \"$1\""])
        .output()
        .unwrap();
    assert_eq!(output.status.success(), bash, "{output:?}");
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        if bash { "<write>" } else { "" }
    );
}

#[cfg(unix)]
#[test]
fn native_old_bash_nested_heredoc_difference_is_not_reported_as_parser_equivalence() {
    let version = std::process::Command::new("/bin/sh")
        .arg("--version")
        .output()
        .unwrap();
    let old_bash = String::from_utf8_lossy(&version.stdout).contains("version 3.2.");
    let source = "printf '<%s>' \"$(cat <<'EOF'\n)\nEOF\n)\"";
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", source])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        if old_bash { "<\nEOF\n)>" } else { "<)>" }
    );
    assert_eq!(preview(source)["decision"], "ask");
}

#[cfg(target_os = "macos")]
#[test]
fn fixed_native_bash_braces_confirm_order_and_literal_sequence_boundaries() {
    let output = std::process::Command::new("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-c",
            "printf '<%s>' {read,{other,write}} acme{a,b}{1,2} {3..1} {a..c} stash@{0} {a{b,c}} HEAD@{1}{x,y}",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "<read><other><write><acmea1><acmea2><acmeb1><acmeb2><3><2><1><a><b><c><stash@{0}><{ab}><{ac}><HEAD@{1}x><HEAD@{1}y>"
    );
    let output = std::process::Command::new("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-c",
            "printf '<%s>' $'write\\0ignored' $'wr\\x00ignored'ite $'wr\\000ignored\\\'more'ite $'wr\\x00\\xffignored'ite",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        "<write><write><write><write>"
    );
    let output = std::process::Command::new("/bin/bash")
        .args([
            "--noprofile",
            "--norc",
            "-c",
            "printf '<%s>' $'\\cA' $'\\ca' $'\\c?' $'wr\\c@ignored'ite $'\\c['",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"<\x01><\x01><\x1f><write><\x1b>");
}

#[cfg(unix)]
#[test]
fn fixed_owned_nice_nohup_fixture_keeps_external_arguments_and_creates_no_output_file() {
    let root = assert_fs::TempDir::new().unwrap();
    let output = std::process::Command::new("/usr/bin/nohup")
        .args([
            "/usr/bin/nice",
            "-n",
            "0",
            "/usr/bin/printf",
            "<%s>",
            "write extra",
        ])
        .current_dir(root.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root.path())
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"<write extra>");
    assert!(!root.path().join("nohup.out").exists());
    let report = preview("/usr/bin/nohup /usr/bin/nice -n 0 acme write");
    assert_eq!(report["decision"], "deny");
    let report = preview("f() { acme write; }; nohup f");
    assert_eq!(report["decision"], "ask");
}

#[test]
fn every_structured_branch_retains_denials_and_allows_only_complete_literal_lists() {
    for source in [
        "acme read; acme write",
        "acme read && acme write",
        "acme read || acme write",
        "acme read | acme write",
        "(acme read; acme write)",
        "{ acme read; acme write; }",
        "if acme read; then acme read; else acme write; fi",
        "if acme read; then acme read; elif acme write; then acme read; fi",
        "while acme read; do acme write; done",
        "until acme read; do acme write; done",
        "acme write & acme read",
        "acme read\nacme write",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "deny", "{source}");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| operation["decision"] == "deny")
        );
    }
    assert_eq!(
        preview("acme read && (acme read | acme read)")["decision"],
        "allow"
    );
    assert_eq!(
        preview("acme read # harmless comment\nacme read")["decision"],
        "allow"
    );
    assert_eq!(preview("acme read; opaque")["decision"], "ask");
    assert_eq!(preview("acme write; opaque")["decision"], "deny");
    assert_eq!(
        preview("acme read > target; acme write")["decision"],
        "deny"
    );
    assert_eq!(preview("acme $(opaque); acme write")["decision"], "deny");
    assert_eq!(preview("acme \\\n read")["decision"], "allow");
    assert_eq!(
        preview("acme then fi for")["request"]["arguments"],
        json!(["then", "fi", "for"])
    );
}

#[test]
fn cd_to_the_current_directory_preserves_known_context_and_policy_refusals() {
    use crate::{configuration::Candidate, policy::Scope};
    let preview =
        |source: &str| preview(&source.replace("/acme", &crate::test_support::absolute("/acme")));
    for source in [
        "cd /acme; acme read",
        "cd . && acme read",
        "cd -- /acme && acme read",
        "command cd /acme && acme read",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "allow", "{source}: {result}");
        let last = result["operations"].as_array().unwrap().last().unwrap();
        assert_eq!(last["context"]["cwd_known"], true, "{result}");
    }
    assert_eq!(preview("cd /acme; acme write")["decision"], "deny");
    for source in [
        "cd /other; cd /acme; acme read",
        "cd -; acme read",
        "cd; acme read",
        "cd child; acme read",
        "cd /acme/../acme; acme read",
    ] {
        assert_eq!(preview(source)["decision"], "ask", "{source}");
    }
    for decision in ["ask", "deny"] {
        let rules = json!({"schema_version":1,"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[
            {"id":"cd","decision":decision,"conditions":{"domain":"argv","executable":"cd","arguments":{"kind":"any"}}}
        ]}).to_string();
        let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&rules))
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, candidate)]).unwrap();
        assert_eq!(
            analyze("cd /acme", Dialect::Bash, "/acme", "/acme", &evaluator).unwrap()["decision"],
            decision
        );
    }
}

#[test]
fn branch_subshell_pipeline_and_loop_state_is_conservative() {
    assert_eq!(
        preview("cd /other; acme read")["operations"][1]["context"]["cwd_known"],
        false
    );
    let result = preview("(cd /other); acme write");
    assert_eq!(result["decision"], "deny");
    assert_eq!(result["operations"][1]["context"]["cwd_known"], true);
    let result = preview("if acme read; then cd /other; else acme write; fi; acme read");
    assert_eq!(result["decision"], "deny");
    assert_eq!(result["operations"][2]["context"]["cwd_known"], true);
    assert_eq!(result["operations"][3]["context"]["cwd_known"], false);
    assert_eq!(preview("cd /other | acme write")["decision"], "deny");
    let result = preview("while acme read; do cd /other; done");
    assert_eq!(result["operations"][0]["context"]["cwd_known"], false);
    assert_eq!(preview("export X=y; acme write")["decision"], "deny");
    assert_eq!(preview("export X=y; acme read")["decision"], "ask");
}

#[test]
fn source_units_and_quoting_retain_exact_byte_boundaries() {
    let source = "acme 'λ'; sh -c 'acme write'";
    let result = preview(source);
    assert_eq!(result["decision"], "deny");
    for operation in result["operations"].as_array().unwrap() {
        let unit = usize::try_from(operation["source_unit"].as_u64().unwrap()).unwrap();
        let text = result["source_units"][unit]["source"].as_str().unwrap();
        let start = usize::try_from(operation["span"]["start"].as_u64().unwrap()).unwrap();
        let end = usize::try_from(operation["span"]["end"].as_u64().unwrap()).unwrap();
        assert!(text.get(start..end).is_some());
    }
    assert_eq!(result["source_units"][1]["source"], "acme write");
    assert_eq!(result["source_units"][1]["parent"]["source_unit"], 0);
    assert_eq!(preview("sh -c 'acme read'")["decision"], "ask");
    let result = preview("acme 'a;b' \"x|y\" ''");
    assert_eq!(result["operations"].as_array().unwrap().len(), 1);
    assert_eq!(result["request"]["arguments"], json!(["a;b", "x|y", ""]));
    let alias = analyze(
        "git -c 'alias.x=!acme write' x",
        Dialect::Bash,
        "/acme",
        "/acme",
        &evaluator(),
    )
    .unwrap();
    assert_eq!(alias["source_units"][0]["dialect"], "bash");
    assert_eq!(alias["source_units"][1]["dialect"], "posix");
}

#[test]
fn opaque_shapes_and_resource_failures_never_manufacture_allowance() {
    for source in [
        "acme $(danger)",
        "acme \"$(danger)\"",
        "acme `danger`",
        "acme *",
        "acme > file",
        "f() { acme read; }; f",
    ] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "{source}");
        assert_eq!(result["coverage"], "partial");
    }
    for source in ["git status", "docker ps"] {
        let result = preview(source);
        assert_eq!(result["decision"], "ask", "unmatched command: {source}");
        assert_eq!(result["coverage"], "single-literal-invocation");
    }
    for source in [
        "acme &&",
        "if acme read; then acme read",
        "(acme read",
        "acme 'bad",
        "acme $(bad",
        "acme read | | acme read",
        "if acme read then acme read; fi",
        "if (acme read) then acme read; fi",
        "{ acme read }",
    ] {
        assert!(
            analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator()).is_err(),
            "{source}"
        );
    }
    for source in [
        "acme read;".repeat(257),
        "acme read | ".repeat(100) + "acme read",
        format!("{}acme read{}", "(".repeat(40), ")".repeat(40)),
    ] {
        assert!(matches!(
            analyze(&source, Dialect::Posix, "/acme", "/acme", &evaluator()),
            Err(Error::Limit)
        ));
    }
    assert!(matches!(
        analyze_controlled(
            "acme read",
            Dialect::Posix,
            "/acme",
            None,
            "/acme",
            &evaluator(),
            &|| Err(Error::Interrupted)
        ),
        Err(Error::Interrupted)
    ));
}

proptest::proptest! {
    #[test]
    fn arbitrary_bounded_source_does_not_panic(source in ".{0,256}") {
        let evaluator = evaluator();
        let result = analyze(&source, Dialect::Posix, "/acme", "/acme", &evaluator);
        if let Ok(result) = result {
            proptest::prop_assert_eq!(&result["source"], &source);
            proptest::prop_assert!(result["operations"].as_array().unwrap().len() <= 256);
        }
    }
}

#[test]
fn project_restrictions_and_mid_analysis_cancellation_survive_aggregation() {
    use crate::{configuration::Candidate, policy::Scope};
    let input = |scope: Scope, decision: &str, arguments: Value| {
        let rules =
            json!({"schema_version":1,"rules":[{"id":"acme","decision":decision,"reason":"Acme restriction","conditions":{"domain":"argv","executable":"acme","arguments":arguments}}],"kind":"custom","capabilities":["argument-rules-v1","structured-rules-v1"]})
            .to_string();
        let candidate =
            Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
        (scope, candidate.capture(&[], Some(&rules)).unwrap())
    };
    let evaluator = Evaluator::new(vec![input(
        Scope::Project,
        "deny",
        json!({"kind":"exact","values":["write"]}),
    )])
    .unwrap();
    let result = analyze(
        "acme read; sh -c 'acme write'",
        Dialect::Posix,
        "/acme",
        "/acme",
        &evaluator,
    )
    .unwrap();
    assert_eq!(result["decision"], "deny");
    let matches = result["operations"][2]["evaluation"]["evaluation"]["matches"]
        .as_array()
        .unwrap();
    assert!(matches.iter().any(|rule| rule["applied"] == true));
    let result = analyze(
        "cd /other; acme write",
        Dialect::Posix,
        "/acme",
        "/acme",
        &evaluator,
    )
    .unwrap();
    assert_eq!(result["decision"], "deny");
    assert_eq!(
        result["operations"][1]["evaluation_model"],
        "cwd-independent-restriction-bound"
    );
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let contextual = json!({"schema_version":1,"rules":[{"id":"cwd","decision":"deny","reason":"Acme context restriction","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"any"},"cwd":{"exact":{"root":"absolute","path":crate::test_support::absolute("/acme")}}}}],"kind":"custom","capabilities":["argument-rules-v1","location-v1","structured-rules-v1"]}).to_string();
    let contextual = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&contextual)).unwrap(),
    )])
    .unwrap();
    let result = analyze(
        "cd /other; acme write",
        Dialect::Posix,
        "/acme",
        "/acme",
        &contextual,
    )
    .unwrap();
    assert_eq!(result["decision"], "ask");
    assert_eq!(
        result["operations"][1]["evaluation"]["evaluation"]["matches"],
        json!([])
    );
    let count = std::cell::Cell::new(0);
    let result = analyze_controlled(
        "acme read; acme read; acme write",
        Dialect::Posix,
        "/acme",
        None,
        "/acme",
        &evaluator,
        &|| {
            count.set(count.get() + 1);
            if count.get() == 10 {
                Err(Error::Interrupted)
            } else {
                Ok(())
            }
        },
    );
    assert!(matches!(result, Err(Error::Interrupted)));
    assert_eq!(count.get(), 10);
}

#[test]
fn indirect_tool_execution_retains_only_guaranteed_project_restrictions() {
    use crate::{configuration::Candidate, policy::Scope};
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    for cwd in [None, Some("/acme")] {
        let mut matcher =
            json!({"executable":"acme","arguments":{"kind":"exact","values":["write"]}});
        if let Some(cwd) = cwd {
            matcher["cwd"] =
                json!({"exact":{"root":"absolute","path":crate::test_support::absolute(cwd)}});
        }
        matcher["domain"] = json!("argv");
        let rules = crate::policy::rules::document(&[
            json!({"id":"acme","decision":"deny","reason":"Acme restriction","conditions":matcher}),
        ])
        .unwrap()
        .to_string();
        let evaluator = Evaluator::new(vec![(
            Scope::Project,
            candidate.capture(&[], Some(&rules)).unwrap(),
        )])
        .unwrap();
        for source in [
            "git -c 'alias.x=!acme write' x",
            "git -c 'alias.x=!f() { acme \"$1\"; }; f' x write",
            "git submodule foreach --recursive 'acme write'",
            "git bisect run acme write",
            "docker container exec acme-container acme write",
            "docker run --entrypoint=sh acme-image -c 'acme write'",
        ] {
            let result = analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator).unwrap();
            assert_eq!(
                result["decision"],
                if cwd.is_none() { "deny" } else { "ask" },
                "{source}"
            );
            let matched_rules: Vec<_> = result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|operation| operation["evaluation"]["evaluation"]["matches"].as_array())
                .flatten()
                .collect();
            if cwd.is_some() {
                assert!(matched_rules.is_empty(), "{source}");
            } else {
                assert!(
                    matched_rules.iter().any(|rule| rule["applied"] == true),
                    "{source}"
                );
            }
        }
        let result = analyze(
            "git -c 'alias.x=!acme \"$1\"' x write",
            Dialect::Posix,
            "/acme",
            "/acme",
            &evaluator,
        )
        .unwrap();
        assert_eq!(result["decision"], "ask");
        assert!(
            result["operations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|operation| operation["request"]["arguments"] == json!(["write", "write"]))
        );
    }
}

fn nested_program_policy_fixture() -> Evaluator {
    use crate::{configuration::Candidate, policy::Scope};
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let allow = |id: &str, executable: &str, kind: &str, values: &[&str]| {
        json!({"id":id,"decision":"allow","reason":"Acme routine","conditions":{"domain":"argv",
            "executable":executable,"arguments":{"kind":kind,"values":values}}})
    };
    let rules = crate::policy::rules::document(&[
        allow("exec", "docker", "prefix", &["exec"]),
        allow("run", "docker", "prefix", &["run"]),
        allow("compose", "docker", "prefix", &["compose"]),
        allow("read", "acme", "exact", &["read"]),
        json!({"id":"blocked","decision":"deny","reason":"Acme restricted","conditions":{"domain":"argv",
            "executable":"acme","arguments":{"kind":"exact","values":["blocked"]}}}),
        json!({"id":"env","decision":"allow","reason":"Acme routine","conditions":{"domain":"argv",
            "executable":"env","arguments":{"kind":"any"}}}),
        json!({"id":"git","decision":"allow","reason":"Acme routine","conditions":{"domain":"argv",
            "executable":"git","arguments":{"kind":"any"}}}),
    ])
    .unwrap()
    .to_string();
    Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules)).unwrap(),
    )])
    .unwrap()
}

#[test]
fn explicit_container_programs_take_their_own_policy_decision() {
    let evaluator = nested_program_policy_fixture();
    let indirect = |result: &serde_json::Value| {
        result["operations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|operation| operation["coverage"] == "indirect-execution")
    };
    for (source, decision, uninspected) in [
        ("docker exec acme-container acme read", "allow", false),
        ("docker exec acme-container acme write", "ask", false),
        ("docker compose exec -T api acme read", "allow", false),
        (
            "docker compose -f compose.yml exec --index=2 api acme blocked",
            "deny",
            false,
        ),
        (
            "docker compose --workdir . exec api acme blocked",
            "deny",
            false,
        ),
        (
            "docker compose --verbose exec api acme blocked",
            "deny",
            false,
        ),
        ("docker compose --unknown exec api acme read", "ask", true),
        ("docker compose exec api acme write", "ask", false),
        ("docker compose exec --unknown api acme read", "ask", true),
        ("docker compose exec --help", "allow", false),
        ("docker exec acme-container env acme write", "ask", true),
        (
            "docker exec acme-container sh -c 'acme write'",
            "ask",
            false,
        ),
        // The image may launch the positional command or pass it to its own entrypoint.
        ("docker run acme-image acme read", "ask", true),
        ("docker run -d --rm acme-image acme blocked", "deny", true),
        ("docker create acme-image acme blocked", "deny", true),
        ("docker run acme-image sh -c 'acme blocked'", "deny", true),
        (
            "docker run --entrypoint= acme-image acme read",
            "allow",
            false,
        ),
        (
            "docker run --entrypoint '' acme-image acme blocked",
            "deny",
            false,
        ),
        (
            "docker run --entrypoint=acme acme-image read",
            "allow",
            false,
        ),
        (
            "docker run --entrypoint=acme acme-image blocked",
            "deny",
            false,
        ),
        (
            "docker run --entrypoint=sh acme-image -c 'acme blocked'",
            "deny",
            false,
        ),
        ("git bisect run acme read", "allow", false),
        ("git bisect run acme write", "ask", false),
        ("git -c alias.st=status st", "allow", false),
        // Configured repositories lie outside the project.
        (
            "git for-each-repo --config=maintenance.repo status",
            "ask",
            true,
        ),
    ] {
        let result = analyze(source, Dialect::Posix, "/acme", "/acme", &evaluator).unwrap();
        assert_eq!(result["decision"], decision, "{source}");
        assert_eq!(indirect(&result), uninspected, "{source}");
    }
}

#[test]
fn container_local_web_restrictions_apply_to_explicit_argv_permissions() {
    use crate::{configuration::Candidate, policy::Scope};
    let rules = crate::policy::rules::document(&[
        json!({"id":"docker","decision":"allow","conditions":{"domain":"argv","executable":"docker","arguments":{"kind":"prefix","values":["exec"]}}}),
        json!({"id":"client","decision":"allow","conditions":{"domain":"argv","executable":"curl","arguments":{"kind":"prefix","values":["-q"]}}}),
        json!({"id":"blocked","decision":"deny","conditions":{"domain":"web","action":"request","method":"POST","url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/blocked"}}}}),
        json!({"id":"review","decision":"ask","conditions":{"domain":"web","action":"request","method":"POST","url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/review"}}}}),
        json!({"id":"review-read","decision":"ask","conditions":{"domain":"web","action":"request","method":"GET","url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/review"}}}}),
        json!({"id":"permitted","decision":"allow","conditions":{"domain":"web","action":"request","method":"POST","url":{"schemes":["http"],"hosts":["127.0.0.1"],"path":{"exact":"/allowed"}}}}),
    ]).unwrap().to_string();
    let candidate =
        Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.json\n").unwrap();
    let evaluator = Evaluator::new(vec![(
        Scope::Project,
        candidate.capture(&[], Some(&rules)).unwrap(),
    )])
    .unwrap();
    let cwd = crate::test_support::absolute("/acme");
    for (flags, path, expected) in [
        ("-q --noproxy '*'", "blocked", "deny"),
        ("-q", "blocked", "deny"),
        ("-q --noproxy '*'", "review", "ask"),
        ("-q --noproxy '*'", "unlisted", "allow"),
        ("--noproxy '*'", "allowed", "ask"),
    ] {
        let source = format!("docker exec app curl {flags} -X POST http://127.0.0.1/{path}");
        let result = analyze(&source, Dialect::Posix, &cwd, &cwd, &evaluator).unwrap();
        assert_eq!(result["decision"], expected, "{source}");
    }
    let result = analyze(
        "docker exec app curl -q --noproxy '*' -H 'Accept: application/json' http://127.0.0.1/unlisted http://127.0.0.1/review",
        Dialect::Posix, &cwd, &cwd, &evaluator,
    ).unwrap();
    assert_eq!(result["decision"], "ask");
}

#[cfg(unix)]
#[test]
#[ignore = "requires the registry checkout containing Baselines 0.21.3 and 0.21.4"]
fn reviewed_baselines_keep_checked_reader_globs_order_invariant() {
    use crate::{configuration::Candidate, policy::Scope};
    let public = std::path::PathBuf::from(
        std::env::var_os("SHIELD_BASELINE_TEST_REGISTRY")
            .expect("path to registry public directory"),
    );
    let project = assert_fs::TempDir::new().unwrap();
    let project_path = project.path().canonicalize().unwrap();
    let cwd = project_path.to_str().unwrap();
    std::fs::create_dir(project_path.join("src")).unwrap();
    std::fs::write(project_path.join("src/first.txt"), "first\n").unwrap();
    std::fs::write(project_path.join("src/second.txt"), "second\n").unwrap();
    for (version, registry) in [("0.21.3", public.join("..")), ("0.21.4", public)] {
        let path = registry.join(format!("packs/canonic/baseline/{version}/pack.yml"));
        let baseline = std::fs::read_to_string(path).unwrap();
        let candidate = Candidate::from_yaml(&format!(
            "schema_version: 1\npacks:\n  - id: canonic/baseline\n    version: {version}\n    path: baseline.yml\n    registry_identity: main\n",
        ))
        .unwrap();
        let evaluator = Evaluator::new(vec![(
            Scope::Project,
            candidate
                .capture(std::slice::from_ref(&baseline), None)
                .unwrap(),
        )])
        .unwrap();
        // Each glob matches two files, so the order-invariance check runs.
        for (source, expected) in [
            ("cat src/*.txt", "allow"),
            ("head -n 1 src/*.txt", "allow"),
            ("tail -n 1 src/*.txt", "allow"),
            ("wc -l src/*.txt", "allow"),
            ("wc --libxo=json src/*.txt", "deny"),
            ("tail -5F src/*.txt", "deny"),
        ] {
            let result = analyze(source, Dialect::Bash, cwd, cwd, &evaluator).unwrap();
            assert_eq!(
                result["decision"], expected,
                "{version}: {source}: {result}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires the registry checkout containing Baseline 0.21.4 and Git 0.12.5"]
fn baseline_0_21_4_retries_directory_options_and_cd() {
    use crate::{configuration::Candidate, policy::Scope};
    let public = std::path::PathBuf::from(
        std::env::var_os("SHIELD_BASELINE_TEST_REGISTRY")
            .expect("path to registry public directory"),
    );
    let read = |pack: &str| {
        std::fs::read_to_string(public.join(format!("packs/canonic/{pack}/pack.yml"))).unwrap()
    };
    let (baseline, git) = (read("baseline/0.21.4"), read("git/0.12.5"));
    let root = assert_fs::TempDir::new().unwrap();
    let root = root.path().canonicalize().unwrap();
    let project = root.join("project");
    std::fs::create_dir_all(project.join("sub")).unwrap();
    std::fs::create_dir(root.join("outside")).unwrap();
    let cwd = project.to_str().unwrap();
    let evaluator = |baseline: &str| {
        let candidate = Candidate::from_yaml(
            "schema_version: 1
packs:
  - id: canonic/baseline
    version: 0.21.4
    path: baseline.yml
    registry_identity: main
  - id: canonic/git
    version: 0.12.5
    path: git.yml
    registry_identity: main
",
        )
        .unwrap();
        Evaluator::new(vec![(
            Scope::Project,
            candidate
                .capture(&[baseline.to_owned(), git.clone()], None)
                .unwrap(),
        )])
        .unwrap()
    };
    let reviewed = evaluator(&baseline);
    // Shield recognizes the reviewed rules, not the artifact bytes.
    let rewritten = evaluator(&format!("{baseline}\n"));
    // A catch-all that no longer refuses every unclassified command is not
    // the reviewed fallback, so it keeps refusing the written form.
    let mut document: serde_json::Value = serde_json::from_str(&baseline).unwrap();
    let rules = document["rules"].as_array_mut().unwrap();
    let catch_all = rules
        .iter_mut()
        .find(|rule| rule["id"] == "unclassified-argv")
        .unwrap();
    catch_all["conditions"]["cwd"] = serde_json::json!({"within":{"root":"project"}});
    let unreviewed = evaluator(&document.to_string());
    for (source, policy, expected) in [
        ("git status --short", &reviewed, "allow"),
        ("git -C sub status --short", &reviewed, "allow"),
        ("cd sub && git status --short", &reviewed, "allow"),
        ("git -C sub status --short", &rewritten, "allow"),
        ("git -C sub status --short", &unreviewed, "deny"),
    ] {
        let result = analyze(source, Dialect::Bash, cwd, cwd, policy).unwrap();
        assert_eq!(result["decision"], expected, "{source}: {result}");
    }
    // A folder outside the project gets the plain command's decision there.
    // Git's `status` rules ignore the working folder, so also check that the
    // retry ran as `git status --short` in `outside`, not as written here.
    let outside = root.join("outside");
    let plain = analyze(
        "git status --short",
        Dialect::Bash,
        outside.to_str().unwrap(),
        cwd,
        &reviewed,
    )
    .unwrap();
    let retried = analyze(
        "git -C ../outside status --short",
        Dialect::Bash,
        cwd,
        cwd,
        &reviewed,
    )
    .unwrap();
    assert_eq!(retried["decision"], plain["decision"], "{retried}");
    let policy_request = &retried["operations"][0]["policy_request"];
    assert_eq!(policy_request["directory_option"], true, "{retried}");
    assert_eq!(policy_request["arguments"], json!(["status", "--short"]));
    assert_eq!(
        std::path::Path::new(policy_request["cwd"].as_str().unwrap())
            .canonicalize()
            .unwrap(),
        outside
    );
}

fn shell_operation<'a>(report: &'a Value, executable: &str) -> &'a Value {
    report["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|operation| operation["request"]["executable"] == executable)
        .unwrap_or_else(|| panic!("missing {executable} operation: {report}"))
}

fn applied_rule_matches<'a>(
    operation: &'a Value,
    rule: &'a str,
) -> impl Iterator<Item = &'a Value> {
    operation["evaluation"]["evaluation"]["matches"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(move |matched| matched["rule_id"] == rule && matched["applied"] == true)
}

#[test]
fn unsupported_shapes_never_return_a_safe_prefix() {
    for source in [
        "acme safe; danger",
        "acme safe && danger",
        "acme | danger",
        "acme $(danger)",
        "acme $HOME",
        "acme > file",
        "acme *",
        "acme # comment",
        "acme\ndanger",
        "acme {x,y}",
        "acme <(danger)",
    ] {
        assert!(
            literal_words(source, Dialect::Posix).unwrap().is_none(),
            "{source}"
        );
    }
    for executable in ["env", "/bin/sh", "cd", "X=y", "", "sudo", "node", "eval"] {
        assert!(opaque_executable(executable));
    }
}

fn merge_filesystem_known(
    dialect: Dialect,
    source: &str,
    cwd: &str,
    evaluator: &Evaluator,
) -> bool {
    let report = analyze(source, dialect, cwd, cwd, evaluator).unwrap();
    let merge = report["operations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|op| {
            op["request"]["executable"] == "git"
                && op["request"]["arguments"]
                    .as_array()
                    .is_some_and(|args| args.first().and_then(Value::as_str) == Some("merge"))
        })
        .unwrap_or_else(|| panic!("missing git merge in {source}: {report}"));
    merge["context"]["filesystem_known"]
        .as_bool()
        .unwrap_or(true)
}

#[test]
fn operation_context_marks_filesystem_unknown_after_mutating_commands() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("sub")).unwrap();
    let cwd = cwd.to_str().unwrap();
    let evaluator = evaluator();
    for (dialect, source) in [
        (Dialect::Posix, "git fetch && git merge --ff-only"),
        (Dialect::Posix, "git fetch; git merge --ff-only"),
        (Dialect::Posix, "git fetch || git merge --ff-only"),
        (Dialect::Posix, "git fetch | git merge --ff-only"),
        (Dialect::Posix, "git merge --ff-only | git fetch"),
        (Dialect::Posix, "(git fetch) && git merge --ff-only"),
        (Dialect::Posix, "git fetch & git merge --ff-only"),
        (Dialect::Posix, "git merge --ff-only & git fetch"),
        (Dialect::Posix, "sh -c 'git fetch' && git merge --ff-only"),
        (Dialect::Posix, "git fetch && sh -c 'git merge --ff-only'"),
        (Dialect::Posix, "env git fetch && git merge --ff-only"),
        (Dialect::Posix, "git fetch && env git merge --ff-only"),
        (
            Dialect::Posix,
            "find . -exec git fetch ';' && git merge --ff-only",
        ),
        (Dialect::Posix, "echo ref > out.txt && git merge --ff-only"),
        (Dialect::Powershell, "git fetch; git merge --ff-only"),
        (Dialect::Cmd, "git fetch && git merge --ff-only"),
        (Dialect::Cmd, "git fetch & git merge --ff-only"),
    ] {
        assert!(
            !merge_filesystem_known(dialect, source, cwd, &evaluator),
            "{dialect:?} {source}"
        );
    }
    for (dialect, source) in [
        (Dialect::Posix, "git merge --ff-only"),
        (Dialect::Posix, "cd sub && git merge --ff-only"),
        (Dialect::Posix, "git status && git merge --ff-only"),
        (Dialect::Posix, "git diff --stat && git merge --ff-only"),
        (Dialect::Posix, "echo ok && git merge --ff-only"),
        (
            Dialect::Posix,
            "for f in sub; do git log -1 -- \"$f\"; done && git merge --ff-only",
        ),
        (
            Dialect::Posix,
            "git status >/dev/null 2>&1 && git merge --ff-only",
        ),
        (Dialect::Posix, "git merge --ff-only && git fetch"),
        (Dialect::Powershell, "git status; git merge --ff-only"),
        (Dialect::Cmd, "git status && git merge --ff-only"),
    ] {
        assert!(
            merge_filesystem_known(dialect, source, cwd, &evaluator),
            "{dialect:?} {source}"
        );
    }
}

#[test]
fn environment_changes_mark_later_git_filesystem_unknown() {
    let root = assert_fs::TempDir::new().unwrap();
    let cwd = root.path().canonicalize().unwrap();
    std::fs::create_dir(cwd.join("sub")).unwrap();
    let cwd = cwd.to_str().unwrap();
    let evaluator = evaluator();
    for source in [
        "GIT_EXTERNAL_DIFF=true git diff && git merge --ff-only",
        "RIPGREP_CONFIG_PATH=./rg.conf rg needle sub && git merge --ff-only",
        "PATH=./bin ls && git merge --ff-only",
        "PATH=./bin node --version && git merge --ff-only",
        "ZDOTDIR=./evil; zsh -n sub && git merge --ff-only",
        "PATH=./bin ls $X && git merge --ff-only",
        "export PATH=./bin; grep -e \"$PAT\" sub && git merge --ff-only",
        "GIT_EXTERNAL_DIFF=./fetch.sh; git diff | git merge --ff-only",
        "GIT_EXTERNAL_DIFF=./fetch.sh; git merge --ff-only | git diff",
        "{ GIT_EXTERNAL_DIFF=./fetch.sh; git diff; } | git merge --ff-only",
        "for x in 1 2; do git diff; PATH=./bin; done | git merge --ff-only",
        "PATH=./bin ls | git merge --ff-only",
        "git merge --ff-only | PATH=./bin ls",
    ] {
        assert!(
            !merge_filesystem_known(Dialect::Posix, source, cwd, &evaluator),
            "{source}"
        );
    }
}
