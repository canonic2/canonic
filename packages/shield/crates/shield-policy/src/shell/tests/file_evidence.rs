//! Behavioral regressions for preserving file evidence across read-only
//! commands and disjoint output redirections, and naming mutating blockers.

use crate::{
    configuration::{Candidate, Evaluator},
    policy::{
        Scope,
        resolution::normalized::{Context, Input},
    },
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, fmt::Write, fs, path::PathBuf};

const RUSTFMT_CHECK: &str =
    "rustfmt --edition 2024 --config skip_children=true --check src/main.rs";

struct Fixture {
    _root: assert_fs::TempDir,
    cwd: PathBuf,
    evaluator: Evaluator,
}

impl Fixture {
    fn new() -> Self {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        for dir in ["docs", "src", "target", "tools", "A", "B"] {
            fs::create_dir_all(cwd.join(dir)).unwrap();
        }
        fs::write(cwd.join("README.md"), "# Acme\n").unwrap();
        fs::write(cwd.join("docs/guide.md"), "Acme guide\n").unwrap();
        fs::write(cwd.join("src/main.rs"), "fn main() {}\n").unwrap();
        fs::write(cwd.join("src/lib.rs"), "pub fn lib() {}\n").unwrap();
        fs::write(cwd.join("src/extra.rs"), "pub fn extra() {}\n").unwrap();
        fs::write(cwd.join("tools/check.mjs"), "console.log('ok');\n").unwrap();
        fs::write(cwd.join("A/NOTES.md"), "Acme A notes\n").unwrap();
        // B/NOTES.md is intentionally absent.

        let rules = crate::policy::rules::document(&[
            json!({"id":"allow-commands","decision":"allow","conditions":{"domain":"argv",
                "executable":{"one_of":["date","uptime","sleep","whoami","id","hostname","uname","ps","[","test","gate","git","true","echo","mkdir","cargo","touch","ln","head","awk","file","du","which","sqlite3","hub","acme"]},
                "arguments":{"kind":"any"}}}),
            json!({"id":"read-project","decision":"allow","conditions":{"domain":"argv",
                "executable":{"one_of":["ls","wc","sed","grep","rg"]},
                "arguments":{"kind":"any"}},
                "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
                "on_unmet":{"decision":"deny"}}),
            json!({"id":"allow-rustfmt-check","decision":"allow","conditions":{"domain":"argv",
                "executable":"rustfmt","arguments":{"kind":"any"}},
                "requirements":{"argument_paths":{
                    "grammar":{"kind":"options","prefix":[],"flags":["--check","-l","--files-with-diff","-q","--quiet","-v","--verbose"],
                        "values":["--edition","--style-edition","--config","--config-path","--color"],
                        "operands":{"match":{"regex":"^.+\\.rs$"},"min":1}},
                    "operands":{"kind":"file","path":{"within":{"root":"project"},"match":{"regex":"^src/.+\\.rs$"}}}}},
                "on_unmet":{"decision":"ask"}}),
            json!({"id":"allow-node-script","decision":"allow","trust_execution":true,
                "conditions":{"domain":"argv","executable":"node","cwd":{"exact":{"root":"project"}},
                    "arguments":{"kind":"options","prefix":[],"flags":[],"values":[],
                        "operands":{"match":{"regex":"^tools/.+\\.mjs$"},"min":1,"max":1}}},
                "requirements":{"argument_paths":{
                    "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],
                        "operands":{"match":{"regex":"^tools/.+\\.mjs$"},"min":1,"max":1}},
                    "operands":{"kind":"file","path":{"within":{"root":"project"},"match":{"regex":"^tools/.+\\.mjs$"}}}}},
                "on_unmet":{"decision":"ask"}}),
            json!({"id":"allow-project-write","decision":"allow",
                "conditions":{"domain":"file","action":"write"},
                "requirements":{"destination":{"within":{"root":"project"}}},
                "on_unmet":{"decision":"deny"}}),
        ])
        .unwrap()
        .to_string();
        let snapshot = Candidate::from_yaml("schema_version: 1\npacks: []\nrules: rules.yml\n")
            .unwrap()
            .capture(&[], Some(&rules))
            .unwrap();
        let evaluator = Evaluator::new(vec![(Scope::Project, snapshot)]).unwrap();
        Self {
            _root: root,
            cwd,
            evaluator,
        }
    }

    fn eval(&self, source: &str, dialect: &str) -> Value {
        let cwd = self.cwd.to_str().unwrap();
        let input = Input::Shell {
            dialect: dialect.into(),
            dialect_version: None,
            source: source.into(),
            original_input: json!({}),
        };
        let context = Context {
            cwd: cwd.into(),
            environment: Some(BTreeMap::new()),
            working_files: None,
        };
        let now = crate::evidence::now();
        self.evaluator
            .evaluate_normalized(&input, &context, cwd, None, &now, &|| Ok(()))
            .unwrap()
    }

    fn decision(evaluation: &Value) -> &str {
        evaluation["decision"].as_str().unwrap_or_default()
    }

    fn message(evaluation: &Value) -> String {
        let explanation = &evaluation["explanation"];
        let mut parts = Vec::new();
        if let Some(detail) = crate::agent_message::detail(explanation) {
            parts.push(detail);
        }
        if let Some(guidance) = explanation["guidance"].as_array() {
            for item in guidance {
                if let Some(msg) = item["message"].as_str() {
                    parts.push(msg.to_owned());
                }
            }
        }
        parts.join("\n")
    }
}

#[test]
fn print_and_wait_commands_preserve_cd_wildcards_scripts_and_literal_checks() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for source in [
            "date; cd docs && ls",
            "date -u; cd docs && ls",
            "uptime; cd docs && git status -sb",
            "sleep 1; cd docs && ls",
            "whoami; cd docs && ls",
            "id -u; cd docs && ls",
            "hostname -s; cd docs && ls",
            "uname -a; cd docs && ls",
            "date; wc -l docs/*.md",
            "date -u; wc -l src/*.rs",
            "sleep 1; wc -l docs/*.md",
            "whoami; wc -l docs/*.md",
            "uptime; wc -l docs/*.md",
            "id; wc -l docs/*.md",
            "hostname; wc -l docs/*.md",
            "uname -s; wc -l docs/*.md",
            "date; node tools/check.mjs",
            "date -u; rustfmt --check --edition 2024 --config skip_children=true src/main.rs",
            "date -u; rg -n main src/*.rs | head",
            "date -u; git diff --stat -- README.md src/*.rs",
            "date -u; sed -n '1,5p' tools/check.mjs",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "allow",
                "{dialect}: {source}: {result}"
            );
        }
    }
}

#[test]
fn mutating_forms_and_pipeline_stages_invalidate_evidence_and_name_blocker() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for (source, blocker) in [
            ("date 12312359; wc -l docs/*.md", "date"),
            ("date -s 2026-01-01; wc -l docs/*.md", "date"),
            ("hostname new-host; wc -l docs/*.md", "hostname"),
            (
                "cargo build; rustfmt --check --edition 2024 --config skip_children=true src/main.rs",
                "cargo",
            ),
            (
                "cargo build | head; rustfmt --check --edition 2024 --config skip_children=true src/main.rs",
                "cargo",
            ),
            ("(cargo build) | head; wc -l docs/*.md", "cargo"),
            (
                "rustfmt --check --config emit_mode=files src/main.rs; wc -l docs/*.md",
                "rustfmt",
            ),
        ] {
            let result = fixture.eval(source, dialect);
            assert_ne!(Fixture::decision(&result), "allow", "{dialect}: {source}");
            let message = Fixture::message(&result);
            assert!(
                message.contains(&format!("an earlier `{blocker}`")),
                "{dialect}: {source}: {message}"
            );
        }
        // Unresolved operands for `date` and `hostname` may set time or host.
        for source in [
            "date -s \"$T\"; wc -l docs/*.md",
            "hostname \"$H\"; wc -l docs/*.md",
        ] {
            let result = fixture.eval(source, dialect);
            assert_ne!(Fixture::decision(&result), "allow", "{dialect}: {source}");
        }
        // A mutating pipeline stage beside a `cd` blames the pipeline stage.
        let pipeline_cd = "{ cd docs && ls; } | cargo build";
        let pipeline_result = fixture.eval(pipeline_cd, dialect);
        assert_eq!(
            Fixture::decision(&pipeline_result),
            "deny",
            "{dialect}: {pipeline_cd}"
        );
        let pipeline_message = Fixture::message(&pipeline_result);
        assert!(
            pipeline_message.contains("the `cargo` stage of its pipeline may move or link folders"),
            "{dialect}: {pipeline_message}"
        );
        assert!(
            !pipeline_message.contains("an earlier `cargo`"),
            "{dialect}: {pipeline_message}"
        );
        // A mutating command before `cd` keeps the symlink-replacement guard and names the blocker,
        // even when a preceding `mkdir` ran first.
        for blocked_cd in [
            "cargo build; cd docs && ls",
            "mkdir target/new; cargo build; cd docs && ls",
        ] {
            let result = fixture.eval(blocked_cd, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "deny",
                "{dialect}: {blocked_cd}"
            );
            let message = Fixture::message(&result);
            assert!(
                message.contains("an earlier `cargo` in this request may move or link folders"),
                "{dialect}: {blocked_cd}: {message}"
            );
            assert!(
                !message.contains("Check that the folder exists"),
                "{dialect}: {message}"
            );
        }
    }
}

#[test]
fn metadata_only_ps_preserves_file_evidence_while_unverified_ps_forms_still_block() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for source in [
            "ps -p 1234 -o pid,etime,pcpu,comm; wc -l src/*.rs",
            "ps -p 1234 -o pid,etime,pcpu,comm; rustfmt --check --edition 2024 --config skip_children=true src/main.rs",
            "ps -Ao pid,ppid,stat,comm; wc -l docs/*.md",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "allow",
                "{dialect}: {source}: {result}"
            );
        }
        // Full command lines, environments, unknown flags and redirected output keep checks.
        for source in [
            "ps -p 1234 -o pid,args; wc -l src/*.rs",
            "ps -E -p 1234 -o pid,comm; wc -l src/*.rs",
            "ps -p 1234 -o pid,etime,pcpu,comm > src/new.rs; wc -l src/*.rs",
        ] {
            let result = fixture.eval(source, dialect);
            assert_ne!(Fixture::decision(&result), "allow", "{dialect}: {source}");
        }
        let result = fixture.eval(
            "ps -p 1234 -o pid,args; rustfmt --check --edition 2024 --config skip_children=true src/main.rs",
            dialect,
        );
        assert_ne!(Fixture::decision(&result), "allow", "{dialect}");
        let message = Fixture::message(&result);
        assert!(
            message.contains("an earlier `ps` in this request may change files"),
            "{dialect}: {message}"
        );
    }
}

#[test]
fn rustfmt_check_preserves_wildcards_and_literal_file_checks_while_write_mode_does_not() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for source in [
            "rustfmt --edition 2024 --config skip_children=true --check src/lib.rs ; rg -n main src/ma*.rs",
            "rustfmt --edition 2024 --config skip_children=true --check src/main.rs && rustfmt --edition 2024 --config skip_children=true --check src/lib.rs src/extra.rs",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "allow",
                "{dialect}: {source}: {result}"
            );
        }
        for source in [
            "rustfmt --edition 2024 --config skip_children=true src/main.rs && rustfmt --edition 2024 --config skip_children=true --check src/lib.rs src/extra.rs",
            "rustfmt --edition 2024 --config skip_children=true src/lib.rs ; rg -n main src/ma*.rs",
        ] {
            let result = fixture.eval(source, dialect);
            assert_ne!(Fixture::decision(&result), "allow", "{dialect}: {source}");
            let message = Fixture::message(&result);
            assert!(
                message.contains("an earlier `rustfmt`"),
                "{dialect}: {source}: {message}"
            );
        }
    }
}

#[test]
fn inspection_and_check_commands_keep_wildcards_scripts_and_missing_paths() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for command in [
            "awk 'NR<3' README.md",
            "awk '$8>\"21:20:00\"{print $8,$NF}' README.md",
            "gate worktree list",
            "git --git-dir=.git log -1",
            "git --git-dir .git --work-tree . status",
            "git branch --show-current",
            "git branch -a --list 'acme/*'",
            "which node",
            "acme --version",
            "acme --help",
            "hub mcp serve --help",
            "file README.md",
            "file docs/*.md",
            "du -sh docs",
            "sqlite3 -readonly acme.db 'SELECT name FROM orders'",
            "cargo fmt --all --check",
            "cargo deny check",
            "hub config check",
        ] {
            for source in [
                format!("{command}; wc -l docs/*.md"),
                format!("{command} | head; wc -l docs/*.md"),
                format!("{command}; node tools/check.mjs"),
                format!("{command}; grep -n x docs/missing.md"),
            ] {
                let result = fixture.eval(&source, dialect);
                assert_eq!(
                    Fixture::decision(&result),
                    "allow",
                    "{dialect}: {source}: {result}"
                );
            }
        }
    }
}

#[test]
fn changing_forms_of_inspection_and_check_commands_invalidate_evidence() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for (command, blocker) in [
            ("awk '{print > \"docs/new.md\"}' README.md", "awk"),
            ("awk 'BEGIN{system(\"id\")}'", "awk"),
            ("awk -f prog.awk README.md", "awk"),
            ("gate worktree add ../acme", "gate"),
            ("git --git-dir=.git fetch", "git"),
            ("git branch acme", "git"),
            ("acme --version build", "acme"),
            ("hub setup", "hub"),
            ("file -C -m magic", "file"),
            ("file \"$FLAG\"", "file"),
            ("sqlite3 acme.db 'SELECT name FROM orders'", "sqlite3"),
            ("sqlite3 -readonly acme.db '.output docs/new.md'", "sqlite3"),
            ("cargo fmt --all", "cargo"),
            ("cargo deny check --graph docs", "cargo"),
        ] {
            let source = format!("{command}; wc -l docs/*.md");
            let result = fixture.eval(&source, dialect);
            assert_ne!(Fixture::decision(&result), "allow", "{dialect}: {source}");
            let message = Fixture::message(&result);
            assert!(
                command.contains("$FLAG") || message.contains(&format!("an earlier `{blocker}`")),
                "{dialect}: {source}: {message}"
            );
        }
    }
}

#[test]
fn existence_tests_gate_and_git_grep_preserve_missing_read_targets() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        for source in [
            "if [ -e docs/missing.md ]; then sed -n '1,32p' docs/missing.md; fi",
            "test -e docs/missing.md && sed -n '1,32p' docs/missing.md",
            "if [ -e docs/missing.md ]; then grep -n Test docs/missing.md; fi",
            "for p in A B; do if [ -e \"$p/NOTES.md\" ]; then sed -n '1,32p' \"$p/NOTES.md\"; fi; done",
            "gate status; grep -n x docs/missing.md",
            "git grep -n Acme -- README.md && rg -n Acme src/missing-file.rs",
            "git grep -n Acme -- README.md && rg -n Acme src/missing-file.rs | head",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "allow",
                "{dialect}: {source}: {result}"
            );
        }
        // A command that can actually create the missing file still denies and names itself.
        for (source, blocker) in [
            (
                "touch docs/missing.md && sed -n '1,32p' docs/missing.md",
                "touch",
            ),
            ("cargo build; grep -n x docs/missing.md", "cargo"),
            (
                "git grep -O vim Acme -- README.md && rg -n Acme src/missing-file.rs",
                "git",
            ),
            (
                "gate discard -- README.md; grep -n x docs/missing.md",
                "gate",
            ),
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(Fixture::decision(&result), "deny", "{dialect}: {source}");
            let message = Fixture::message(&result);
            assert!(
                message.contains(&format!(
                    "an earlier `{blocker}` in this request could create it"
                )),
                "{dialect}: {source}: {message}"
            );
        }
        // An unnamed earlier mutation keeps the cause unknown rather than blaming a later step.
        for source in [
            "($TOOL build); echo done > target/x.log; grep -n x docs/missing.md",
            "($TOOL build); touch target/a; grep -n x docs/missing.md",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(Fixture::decision(&result), "deny", "{dialect}: {source}");
            let message = Fixture::message(&result);
            assert!(
                message.contains("another operation in this request could create it"),
                "{dialect}: {source}: {message}"
            );
            assert!(
                !message.contains("output redirection") && !message.contains("earlier `touch`"),
                "{dialect}: {source}: {message}"
            );
        }
    }
}

#[test]
fn disjoint_literal_output_redirections_keep_verified_argument_paths() {
    let fixture = Fixture::new();
    fs::write(fixture.cwd.join("target/existing.log"), "prior\n").unwrap();
    for dialect in ["posix", "bash"] {
        for suffix in [
            "",
            " 2>&1",
            " > target/qa-format.log",
            " > target/qa-format.log 2>&1",
            " 2> target/qa-format.log",
            " >> target/qa-format.log",
            " > target/existing.log",
            " > target/out.log 2> target/err.log",
        ] {
            let source = format!("{RUSTFMT_CHECK}{suffix}");
            let result = fixture.eval(&source, dialect);
            assert_eq!(
                Fixture::decision(&result),
                "allow",
                "{dialect}: {source}: {result}"
            );
        }
        // Disjoint outputs merged across a subshell or conditional branch stay allowed.
        let merged_disjoint = format!(
            "(echo a > target/sub.log); if true; then echo b > target/b1.log; else echo c > target/b2.log; fi; {RUSTFMT_CHECK}"
        );
        assert_eq!(
            Fixture::decision(&fixture.eval(&merged_disjoint, dialect)),
            "allow",
            "{dialect}: {merged_disjoint}"
        );
        let merged_overlap = format!(
            "if true; then echo a > target/b1.log; else echo b > src/main.rs; fi; {RUSTFMT_CHECK}"
        );
        assert_eq!(
            Fixture::decision(&fixture.eval(&merged_overlap, dialect)),
            "ask",
            "{dialect}: {merged_overlap}"
        );
        // Crossing the 32-destination tracking limit fails closed to Ask.
        let outputs = |count: usize| {
            let mut prefix = String::new();
            for i in 0..count {
                let _ = write!(&mut prefix, "echo x > target/f{i}.log; ");
            }
            format!("{prefix}{RUSTFMT_CHECK}")
        };
        assert_eq!(
            Fixture::decision(&fixture.eval(&outputs(32), dialect)),
            "allow",
            "{dialect}: 32 distinct outputs"
        );
        assert_eq!(
            Fixture::decision(&fixture.eval(&outputs(33), dialect)),
            "ask",
            "{dialect}: 33 distinct outputs"
        );
    }
}

#[test]
fn overlapping_unresolved_and_interpreter_output_redirections_stay_blocked() {
    let fixture = Fixture::new();
    for dialect in ["posix", "bash"] {
        let overlap = format!("{RUSTFMT_CHECK} > src/main.rs");
        let overlap_result = fixture.eval(&overlap, dialect);
        assert_eq!(
            Fixture::decision(&overlap_result),
            "ask",
            "{dialect}: {overlap}"
        );
        let overlap_message = Fixture::message(&overlap_result);
        assert!(
            overlap_message.contains("may overwrite a checked input file"),
            "{dialect}: {overlap_message}"
        );
        // A missing checked input beside a disjoint redirection must not blame the redirection.
        let missing_input = "rustfmt --edition 2024 --config skip_children=true --check src/missing.rs > target/qa-format.log";
        let missing_result = fixture.eval(missing_input, dialect);
        assert_eq!(
            Fixture::decision(&missing_result),
            "ask",
            "{dialect}: {missing_input}"
        );
        let missing_message = Fixture::message(&missing_result);
        assert!(
            !missing_message.contains("may overwrite a checked input file"),
            "{dialect}: {missing_message}"
        );
        // Script interpreters do not gain disjoint-output exemptions.
        for source in [
            "echo 'code' > tools/helper.mjs; node tools/check.mjs",
            "echo 'code' > tools/helper.mjs && node tools/check.mjs",
        ] {
            let result = fixture.eval(source, dialect);
            assert_eq!(Fixture::decision(&result), "ask", "{dialect}: {source}");
        }
        for blocked in [
            format!("{RUSTFMT_CHECK} > \"$OUT\""),
            format!("{RUSTFMT_CHECK} > target"),
            format!("{RUSTFMT_CHECK} > target/missing-dir/qa.log"),
        ] {
            assert_ne!(
                Fixture::decision(&fixture.eval(&blocked, dialect)),
                "allow",
                "{dialect}: {blocked}"
            );
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        assert_eq!(
            Fixture::decision(&fixture.eval(&format!("{RUSTFMT_CHECK} > /dev/null 2>&1"), "posix")),
            "allow"
        );
        let sym_to_input = fixture.cwd.join("target/link-to-main.rs");
        symlink(fixture.cwd.join("src/main.rs"), &sym_to_input).unwrap();
        let hard_to_input = fixture.cwd.join("target/hard-to-main.rs");
        fs::hard_link(fixture.cwd.join("src/main.rs"), &hard_to_input).unwrap();
        let dangling = fixture.cwd.join("target/dangling.log");
        symlink(fixture.cwd.join("target/not-yet.log"), &dangling).unwrap();
        let input_sym = fixture.cwd.join("src/alias.rs");
        symlink(fixture.cwd.join("src/main.rs"), &input_sym).unwrap();
        assert_eq!(
            Fixture::decision(
                &fixture.eval(&format!("{RUSTFMT_CHECK} > target/dangling.log"), "posix")
            ),
            "deny"
        );
        for source in [
            format!("{RUSTFMT_CHECK} > target/link-to-main.rs"),
            format!("{RUSTFMT_CHECK} > target/hard-to-main.rs"),
            "rustfmt --edition 2024 --config skip_children=true --check src/alias.rs > src/main.rs"
                .into(),
        ] {
            let result = fixture.eval(&source, "posix");
            assert_eq!(Fixture::decision(&result), "ask", "{source}: {result}");
        }
    }
}
