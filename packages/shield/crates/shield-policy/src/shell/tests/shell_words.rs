//! Wildcards, plain variables and unknown search patterns in one request.
use super::*;
use crate::{
    configuration::Candidate,
    policy::{
        Scope,
        resolution::normalized::{Context, Input},
    },
};
use std::fs;

fn evaluator(extra: &[Value]) -> Evaluator {
    let mut rules = vec![
        json!({"id":"reader","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["cat","wc","grep"]},"arguments":{"kind":"any"}},
            "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny","message":"Read inside the project."}}),
        json!({"id":"other","decision":"allow","conditions":{"domain":"argv",
            "executable":{"one_of":["echo","cp","git","rm","cd"]},"arguments":{"kind":"any"}}}),
        json!({"id":"output","decision":"allow","conditions":{"domain":"file",
            "action":"write"},
            "requirements":{"targets":{"action":"write","all":{"within":{"root":"project"}}}},
            "on_unmet":{"decision":"deny"}}),
    ];
    rules.extend_from_slice(extra);
    let document = crate::policy::rules::document(&rules).unwrap().to_string();
    let candidate = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
        .unwrap()
        .capture(&[], Some(&document))
        .unwrap();
    Evaluator::new(vec![(Scope::Project, candidate)]).unwrap()
}

/// A project with files at two depths, and what each executable receives.
struct Project {
    root: assert_fs::TempDir,
    evaluator: Evaluator,
}

impl Project {
    fn new(extra: &[Value]) -> Self {
        let root = assert_fs::TempDir::new().unwrap();
        fs::create_dir_all(root.path().join("src/deep")).unwrap();
        for file in ["notes.md", "top.rs", "src/one.rs", "src/deep/two.rs"] {
            fs::write(root.path().join(file), "acme").unwrap();
        }
        Self {
            root,
            evaluator: evaluator(extra),
        }
    }

    fn analyze(&self, source: &str) -> Value {
        let cwd = self.root.path().to_str().unwrap();
        analyze(source, Dialect::Bash, cwd, cwd, &self.evaluator).unwrap()
    }

    fn assert(&self, source: &str, decision: &str) -> Value {
        let report = self.analyze(source);
        assert_eq!(report["decision"], decision, "{source}: {report}");
        report
    }

    fn arguments(&self, source: &str, executable: &str) -> Value {
        let report = self.assert(source, "allow");
        report["operations"]
            .as_array()
            .unwrap()
            .iter()
            .rfind(|operation| operation["request"]["executable"] == executable)
            .unwrap_or_else(|| panic!("{source}: {report}"))["request"]["arguments"]
            .clone()
    }

    fn message(&self, source: &str) -> String {
        let cwd = self.root.path().to_str().unwrap();
        self.evaluator
            .evaluate_normalized(
                &Input::Shell {
                    dialect: "bash".into(),
                    dialect_version: None,
                    source: source.into(),
                    original_input: json!({}),
                },
                &Context {
                    cwd: cwd.into(),
                    environment: None,
                    working_files: None,
                },
                cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap()["explanation"]["guidance"]
            .to_string()
    }
}

#[test]
fn wildcards_resolve_after_outputs_that_cannot_match() {
    let project = Project::new(&[]);
    for source in [
        "echo acme > build.log; cat src/*.rs",
        "echo acme > src/build.log && cat src/*.rs",
        // An existing file adds no name.
        "echo acme > src/one.rs; cat src/*.rs",
        "(echo acme > build.log); cat src/*.rs",
    ] {
        assert_eq!(
            project.arguments(source, "cat"),
            json!(["src/one.rs"]),
            "{source}"
        );
    }
    for source in [
        "echo acme > src/new.rs; cat src/*.rs",
        "(echo acme > src/new.rs); cat src/*.rs",
        "echo acme > src/deep/new.rs; cat src/*/new.rs",
        "echo acme > \"$UNKNOWN\"; cat src/*.rs",
        "cp top.rs src/new.rs; cat src/*.rs",
    ] {
        let report = project.analyze(source);
        assert_ne!(report["decision"], "allow", "{source}: {report}");
    }
    let changed = project.message("cp top.rs src/new.rs; cat src/*.rs");
    assert!(
        changed.contains("an earlier `cp` in this request may change before the command runs"),
        "{changed}"
    );
    let unlisted = project.message("cat /acme-unapproved/*.rs");
    assert!(unlisted.contains("could not list"), "{unlisted}");
}

#[cfg(unix)]
#[test]
fn an_output_through_a_dangling_link_blocks_later_wildcards() {
    let project = Project::new(&[]);
    std::os::unix::fs::symlink("src/new.rs", project.root.path().join("link.log")).unwrap();
    let report = project.analyze("echo acme > link.log; cat src/*.rs");
    assert_ne!(report["decision"], "allow", "{report}");
}

#[test]
fn recursive_wildcards_cover_what_either_shell_reads() {
    let project = Project::new(&[]);
    // Bash reads `src/one.rs` alone; zsh also reads the other depths.
    assert_eq!(
        project.arguments("cat **/*.rs", "cat"),
        json!(["src/deep/two.rs", "src/one.rs", "top.rs"])
    );
    // Both shells pass the same file, so any program can receive it.
    assert_eq!(
        project.arguments("rm src/**/two.rs", "rm"),
        json!(["src/deep/two.rs"])
    );
    // A program that writes could act on a file only one shell passes.
    for source in ["rm **/*.rs", "cp **/*.rs", "cat ***/*.rs"] {
        let report = project.analyze(source);
        assert_ne!(report["decision"], "allow", "{source}: {report}");
    }
    fs::write(project.root.path().join("-f.rs"), "acme").unwrap();
    let report = project.analyze("cat **/*.rs");
    assert_ne!(report["decision"], "allow", "{report}");
}

/// A rule can restrict the exact files one shell passes, though not both lists.
#[test]
fn a_rule_about_one_shells_files_applies_to_a_recursive_wildcard() {
    for files in [
        json!(["src/one.rs"]),
        json!(["src/deep/two.rs", "src/one.rs", "top.rs"]),
    ] {
        let project = Project::new(&[json!({"id":"files","decision":"deny","conditions":{
            "domain":"argv","executable":"cat","arguments":{"kind":"exact","values":files}}})]);
        project.assert("cat **/*.rs", "deny");
        project.assert("cat notes.md", "allow");
    }
}

#[test]
fn a_new_output_matches_wildcards_as_a_listed_file_does() {
    let project = Project::new(&[]);
    // A wildcard never lists a hidden file.
    assert_eq!(
        project.arguments("echo acme > src/.new.rs; cat src/*.rs", "cat"),
        json!(["src/one.rs"])
    );
    // Whether `?` matches this one character depends on the locale.
    let report = project.analyze("echo acme > src/é.rs; cat src/?.rs");
    assert_ne!(report["decision"], "allow", "{report}");
}

#[test]
fn an_output_before_a_command_with_its_own_environment_keeps_wildcards() {
    let project = Project::new(&[]);
    project.assert(
        "echo acme > build.log; ACME=1 cat notes.md; cat src/*.rs",
        "allow",
    );
    let report = project.analyze("ACME=1 cp top.rs src/new.rs; cat src/*.rs");
    assert_ne!(report["decision"], "allow", "{report}");
}

#[test]
fn plain_assignments_are_decided_by_the_commands_that_use_them() {
    let project = Project::new(&[]);
    for (source, executable, arguments) in [
        ("f=notes.md; cat \"$f\"", "cat", json!(["notes.md"])),
        ("f=notes.md; cat $f", "cat", json!(["notes.md"])),
        (
            "R=/acme; P=src/one\ngit -C $R show main:$P.rs",
            "git",
            json!(["-C", "/acme", "show", "main:src/one.rs"]),
        ),
        ("f=a; f=notes.md && cat \"$f\"", "cat", json!(["notes.md"])),
    ] {
        assert_eq!(project.arguments(source, executable), arguments, "{source}");
    }
    project.assert("for _ in 1 2; do cat notes.md; done", "allow");
    project.assert("f=/acme-unapproved; cat \"$f\"", "deny");
    for source in [
        "PATH=/acme; cat notes.md",
        "HOME=/acme; cat notes.md",
        "IFS=,; cat notes.md",
        "https_proxy=http://example.com; cat notes.md",
        "f=$(cat notes.md); echo acme",
        "export f=notes.md; f=top.rs; cat \"$f\"",
        // A value that names the program keeps its own review.
        "p=rm; \"$p\" -rf src",
        "p=rm; $p -rf src",
        "p=rm; X=1 \"$p\" src",
        "p=rm; env \"$p\" src",
        "a=1 PATH=/acme; cat notes.md",
        "D=/acme; $D/rm src",
        "p=rm; command \"$p\" src",
    ] {
        project.assert(source, "ask");
    }
    let message = project.message("p=rm; \"$p\" -rf src");
    assert!(message.contains("named by a variable"), "{message}");
}

#[test]
fn reported_environment_names_keep_their_assignment_review() {
    let project = Project::new(&[]);
    let cwd = project.root.path().to_str().unwrap();
    let environment = BTreeMap::from([("acme_mode".to_owned(), "fast".to_owned())]);
    for (source, decision) in [
        ("acme_mode=slow; cat notes.md", "ask"),
        ("ACME_OTHER=slow; cat notes.md", "allow"),
    ] {
        let report = analyze_controlled(
            source,
            Dialect::Bash,
            cwd,
            Some(&environment),
            cwd,
            &project.evaluator,
            &|| Ok(()),
        )
        .unwrap();
        assert_eq!(report["decision"], decision, "{source}: {report}");
    }
    // A hook observes names only. An empty exported variable stays exported.
    let mut files = crate::location::WorkingFiles::default();
    files.observe_environment(std::iter::once("acme_mode".into()));
    files.empty_environment.insert("acme_empty".into());
    for (source, decision) in [
        ("acme_mode=slow; cat notes.md", "ask"),
        ("acme_empty=slow; cat notes.md", "ask"),
        ("acme_other=slow; cat notes.md", "allow"),
    ] {
        let report = analyze_with_working_files(
            source,
            Dialect::Bash,
            cwd,
            None,
            cwd,
            &project.evaluator,
            &|| Ok(()),
            Some(&files),
        )
        .unwrap();
        assert_eq!(report["decision"], decision, "{source}: {report}");
    }
}

/// A folder change is certain only while the command that made it succeeded.
#[test]
fn an_assignment_does_not_confirm_an_earlier_folder_change() {
    let project = Project::new(&[]);
    // Not a command that only reads, which is checked in the new folder alone.
    let report = project.analyze("cd src; f=one.rs && touch \"$f\"");
    let folders: std::collections::BTreeSet<_> = report["operations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|operation| operation["request"]["executable"] == "touch")
        .map(|operation| operation["cwd"].to_string())
        .collect();
    assert_eq!(folders.len(), 2, "{report}");
}

#[test]
fn unknown_search_patterns_leave_paths_and_options_to_policy() {
    let project = Project::new(&[]);
    for source in [
        "grep -e \"$UNKNOWN\" notes.md",
        "grep -rn --regexp \"$UNKNOWN\" src",
        "grep -n -- \"$UNKNOWN\" notes.md",
        "grep -e \"acme $UNKNOWN\" -e \"${OTHER}\" notes.md",
        "cat notes.md | grep -e \"$UNKNOWN\"",
    ] {
        project.assert(source, "allow");
    }
    for source in [
        "grep -e \"$UNKNOWN\" /acme-unapproved",
        "grep \"$UNKNOWN\" notes.md",
        "grep -e $UNKNOWN notes.md",
        "grep -e acme \"$UNKNOWN\"",
        "grep -f \"$UNKNOWN\" notes.md",
        "grep -e \"$@\" notes.md",
        // zsh passes one word for each element.
        "grep -e \"$UNKNOWN[@]\" notes.md",
        "grep -e \"${UNKNOWN[@]}\" notes.md",
        "grep -e \"$UNKNOWN:h\" notes.md",
        "grep notes.md -e \"$UNKNOWN\"",
    ] {
        let report = project.analyze(source);
        assert_ne!(report["decision"], "allow", "{source}: {report}");
    }
    // A refused path is reported with the path, not as an unknown word.
    let report = project.assert("grep -e \"$UNKNOWN\" /acme-unapproved", "deny");
    assert_eq!(
        report["operations"][0]["request"]["arguments"],
        json!(["-e", "$UNKNOWN", "/acme-unapproved"]),
        "{report}"
    );
    let message = project.message("grep \"$UNKNOWN\" notes.md");
    assert!(message.contains("-e \\\"$UNKNOWN\\\""), "{message}");
}

#[test]
fn a_rule_about_the_search_text_still_applies_to_an_unknown_pattern() {
    let rule = |decision: &str, arguments: Value| {
        json!({"id":"secret","decision":decision,"conditions":{"domain":"argv",
            "executable":{"one_of":["grep","test"]},"arguments":arguments}})
    };
    let source = "grep -e \"$UNKNOWN\" notes.md";
    for arguments in [
        json!({"kind":"exact","values":["-e","secret","notes.md"]}),
        json!({"kind":"prefix","values":["-e","secret"]}),
        json!({"kind":"risk_tokens","prefix":[],"any_of":["secret"]}),
    ] {
        let project = Project::new(&[rule("deny", arguments.clone())]);
        project.assert("grep -e acme notes.md", "allow");
        let report = project.analyze(source);
        assert_ne!(report["decision"], "allow", "{arguments}: {report}");
    }
    // The other arguments already rule these out.
    for arguments in [
        json!({"kind":"exact","values":["--version"]}),
        json!({"kind":"prefix","values":["-r","secret"]}),
    ] {
        Project::new(&[rule("deny", arguments)]).assert(source, "allow");
    }
    let mut single = rule(
        "deny",
        json!({"kind":"exact","values":["-e","secret","notes.md"]}),
    );
    single["conditions"]["executable"] = json!("grep");
    let report = Project::new(std::slice::from_ref(&single)).analyze(source);
    assert_ne!(report["decision"], "allow", "{report}");
    single["expires_at"] = json!("2020-01-01T00:00:00Z");
    Project::new(&[single]).assert(source, "allow");
}

#[test]
fn a_rule_about_compared_output_still_applies_to_the_output() {
    let any = json!({"id":"check","decision":"allow","conditions":{"domain":"argv",
        "executable":"test","arguments":{"kind":"any"}}});
    let source = "test \"$(echo acme)\" = secret";
    Project::new(std::slice::from_ref(&any)).assert(source, "allow");
    let deny = json!({"id":"exact","decision":"deny","conditions":{"domain":"argv",
        "executable":"test","arguments":{"kind":"exact","values":["acme","=","secret"]}}});
    let report = Project::new(&[any, deny]).analyze(source);
    assert_ne!(report["decision"], "allow", "{report}");
}
