//! Argv requests that launch a command through a wrapper get the decision of
//! the equivalent shell command, on every path that evaluates argv.

use super::*;
use crate::policy::resolution::normalized::Input;

const WRAPPERS: [&str; 7] = [
    "env",
    "timeout",
    "gtimeout",
    "nohup",
    "nice",
    "/usr/bin/env",
    "/opt/acme/bin/timeout",
];

fn argv_rule(id: &str, decision: &str, executable: &Value, arguments: &Value) -> Value {
    json!({"id":id,"decision":decision,"reason":"Acme operation","conditions":{
        "domain":"argv","executable":executable,"arguments":arguments}})
}

fn acme_rules() -> Vec<Value> {
    let any = json!({"kind":"any"});
    vec![
        argv_rule(
            "test",
            "allow",
            &json!("acme"),
            &json!({"kind":"prefix","values":["test"]}),
        ),
        argv_rule(
            "write",
            "deny",
            &json!("acme"),
            &json!({"kind":"exact","values":["write"]}),
        ),
        argv_rule("shells", "allow", &json!("bash"), &any),
    ]
}

/// Rules that allow every wrapper, as a pack that names only the wrapper does.
fn wrapper_rules() -> Vec<Value> {
    let mut rules = acme_rules();
    rules.push(argv_rule(
        "wrappers",
        "allow",
        &json!({"one_of":WRAPPERS}),
        &json!({"kind":"any"}),
    ));
    rules
}

fn evaluator(rules: &[Value]) -> Evaluator {
    let rules = policy::rules::document(rules).unwrap().to_string();
    Evaluator::new(vec![(Scope::Project, snapshot(&[], Some(&rules)))]).unwrap()
}

struct Fixture {
    _root: assert_fs::TempDir,
    context: Context,
}

impl Fixture {
    fn new() -> Self {
        let root = assert_fs::TempDir::new().unwrap();
        let cwd = root.path().canonicalize().unwrap();
        Self {
            context: Context {
                cwd: cwd.to_str().unwrap().into(),
                environment: None,
                working_files: None,
            },
            _root: root,
        }
    }

    fn request(&self, argv: &[&str]) -> Request {
        Request {
            executable: argv[0].into(),
            arguments: argv[1..].iter().map(|&word| word.into()).collect(),
            cwd: self.context.cwd.clone(),
            project: self.context.cwd.clone(),
        }
    }

    fn report(&self, engine: &Evaluator, argv: &[&str]) -> NormalizedEvaluation {
        engine
            .evaluate_normalized_report(
                &input(argv),
                &self.context,
                &self.context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )
            .unwrap()
    }

    /// The decision every argv path agrees on.
    fn decision(&self, engine: &Evaluator, argv: &[&str]) -> Decision {
        let request = self.request(argv);
        let report = self.report(engine, argv).decision;
        let direct = engine.evaluate(&request).unwrap();
        assert_eq!(direct.decision, report, "direct {argv:?}");
        assert_eq!(direct.evaluation().decision, report, "evidence {argv:?}");
        let resource = engine
            .evaluate_resource(&request, &input(argv), &self.context, &|| Ok(()))
            .unwrap();
        assert_eq!(resource.decision, report, "resource {argv:?}");
        report
    }

    fn shell(&self, engine: &Evaluator, source: &str) -> NormalizedEvaluation {
        evaluate_shell(engine, source, &self.context, &|| Ok(())).unwrap()
    }
}

fn input(argv: &[&str]) -> Input {
    Input::Argv {
        executable: argv[0].into(),
        arguments: argv[1..].iter().map(|&word| word.into()).collect(),
        original_input: json!({}),
    }
}

#[test]
fn wrapped_argv_gets_the_decision_of_the_equivalent_shell_command() {
    use Decision::{Allow, Ask, Deny};
    let fixture = Fixture::new();
    let engine = evaluator(&wrapper_rules());
    for (argv, shell, decision) in [
        (
            &["timeout", "5", "acme", "write"][..],
            "timeout 5 acme write",
            Deny,
        ),
        (
            &["gtimeout", "-k", "1", "5", "acme", "write"],
            "gtimeout -k 1 5 acme write",
            Deny,
        ),
        (&["nohup", "acme", "write"], "nohup acme write", Deny),
        (
            &["nice", "-n", "5", "acme", "write"],
            "nice -n 5 acme write",
            Deny,
        ),
        (
            &["env", "ACME_MODE=1", "acme", "write"],
            "env ACME_MODE=1 acme write",
            Deny,
        ),
        (
            &["/usr/bin/env", "acme", "write"],
            "/usr/bin/env acme write",
            Deny,
        ),
        // Nested wrappers and scripts reach the command they finally run.
        (
            &["nohup", "timeout", "5", "env", "A=1", "acme", "write"],
            "nohup timeout 5 env A=1 acme write",
            Deny,
        ),
        (
            &["timeout", "5", "bash", "-c", "acme test; acme write"],
            "timeout 5 bash -c 'acme test; acme write'",
            Deny,
        ),
        (
            &["env", "ACME_MODE=1", "bash", "-c", "acme test"],
            "env ACME_MODE=1 bash -c 'acme test'",
            Ask,
        ),
        // The command decides an env that only sets ordinary variables.
        (
            &["env", "ACME_MODE=1", "acme", "test"],
            "env ACME_MODE=1 acme test",
            Allow,
        ),
        (
            &["env", "ACME_MODE=1", "acme", "other"],
            "env ACME_MODE=1 acme other",
            Ask,
        ),
        (
            &["timeout", "5", "acme", "test"],
            "timeout 5 acme test",
            Ask,
        ),
        // Forms Shield can't parse are not decided by the wrapper's Allow.
        (&["env", "-S", "acme write"], "env -S 'acme write'", Ask),
        (
            &["timeout", "--unknown", "5", "acme", "write"],
            "timeout --unknown 5 acme write",
            Ask,
        ),
        (
            &["gtimeout", "--unknown", "5", "acme", "write"],
            "gtimeout --unknown 5 acme write",
            Ask,
        ),
        (
            &["nice", "--unknown", "acme", "write"],
            "nice --unknown acme write",
            Ask,
        ),
        (
            &["nohup", "--unknown", "acme", "write"],
            "nohup --unknown acme write",
            Ask,
        ),
        (
            &["/opt/acme/bin/timeout", "5", "acme", "write"],
            "/opt/acme/bin/timeout 5 acme write",
            Ask,
        ),
        // A program path with `=` is not an assignment before the command.
        (&["A=1/env", "acme", "test"], "'A=1/env' acme test", Ask),
        (
            &["env", "-i", "A=1/env", "acme", "test"],
            "env -i A=1/env acme test",
            Allow,
        ),
    ] {
        assert_eq!(fixture.decision(&engine, argv), decision, "{argv:?}");
        assert_eq!(fixture.shell(&engine, shell).decision, decision, "{shell}");
    }
}

#[test]
fn wrapped_argv_reports_the_reason_of_the_equivalent_shell_command() {
    let fixture = Fixture::new();
    let engine = evaluator(&acme_rules());
    for argv in [
        ["env", "A=1", "acme", "test"],
        ["env", "A=1", "acme", "write"],
        ["env", "A=1", "acme", "other"],
    ] {
        let shell = fixture.shell(&engine, &argv.join(" ")).explanation.reason;
        assert_eq!(
            fixture.report(&engine, &argv).explanation.reason,
            shell,
            "{argv:?}"
        );
    }
}

#[test]
fn wrapped_argv_yields_only_an_unmatched_env_to_its_command() {
    let fixture = Fixture::new();
    let command = ["env", "ACME_MODE=1", "acme", "test"];
    let engine = evaluator(&acme_rules());
    assert_eq!(fixture.decision(&engine, &command), Decision::Allow);
    for (decision, expected) in [("ask", Decision::Ask), ("deny", Decision::Deny)] {
        let mut rules = acme_rules();
        rules.push(argv_rule(
            "env",
            decision,
            &json!("env"),
            &json!({"kind":"any"}),
        ));
        assert_eq!(fixture.decision(&evaluator(&rules), &command), expected);
    }
}

#[test]
fn env_argv_that_sets_a_code_variable_asks_and_names_it() {
    let fixture = Fixture::new();
    let engine = evaluator(&wrapper_rules());
    let argv = ["env", "LD_PRELOAD=/tmp/acme.so", "acme", "test"];
    assert_eq!(fixture.decision(&engine, &argv), Decision::Ask);
    let direct = value(&engine.evaluate(&fixture.request(&argv)).unwrap());
    let report = serde_json::to_value(fixture.report(&engine, &argv)).unwrap();
    for guidance in [
        &direct["evaluation"]["guidance"],
        &report["explanation"]["guidance"],
    ] {
        assert!(
            guidance[0]["message"]
                .as_str()
                .unwrap()
                .contains("`LD_PRELOAD`"),
            "{guidance}"
        );
    }
    assert_eq!(report["normalized_request"]["kind"], "argv");
    assert_eq!(
        report["normalized_request"]["arguments"],
        json!(argv[1..].to_vec())
    );
}

#[test]
fn wrapped_argv_keeps_each_argument_literal() {
    let fixture = Fixture::new();
    for word in [
        "two words",
        "$(acme write)",
        "it's; acme write",
        "*",
        "~",
        "",
        "{a,b}",
        "line\nacme write",
    ] {
        let mut rules = acme_rules();
        rules.push(argv_rule(
            "literal",
            "allow",
            &json!("acme"),
            &json!({"kind":"exact","values":["read",word]}),
        ));
        assert_eq!(
            fixture.decision(&evaluator(&rules), &["env", "A=1", "acme", "read", word]),
            Decision::Allow,
            "{word:?}"
        );
    }
}

#[test]
fn an_exact_request_allows_reviewed_wrapped_argv_but_not_a_denied_command() {
    let fixture = Fixture::new();
    // The exact request also outranks a broader rule for the wrapper itself.
    let mut denied_wrapper = acme_rules();
    denied_wrapper.push(argv_rule(
        "wrappers",
        "deny",
        &json!("timeout"),
        &json!({"kind":"any"}),
    ));
    for base in [wrapper_rules(), denied_wrapper] {
        for (operation, expected) in [("test", Decision::Allow), ("write", Decision::Deny)] {
            let argv = ["timeout", "5", "acme", operation];
            let mut rules = base.clone();
            rules.push(
                json!({"id":"reviewed","decision":"allow","reason":"Acme reviewed","conditions":{
                "domain":"exact_request","input":input(&argv),
                "context":{"cwd":fixture.context.cwd,"environment":null},"executable":null}}),
            );
            assert_eq!(fixture.decision(&evaluator(&rules), &argv), expected);
        }
    }
}

#[test]
fn wrapped_argv_that_launches_no_known_program_asks() {
    let fixture = Fixture::new();
    let engine = evaluator(&wrapper_rules());
    for argv in [
        &["env"][..],
        &["env", ""],
        &["env", "A=1", ""],
        &["nohup", ""],
        // env runs a program named cd, not the shell's own.
        &["env", "cd", "."],
        &["env", "A=1", "cd", "."],
        &["env", "command", "cd", "."],
    ] {
        assert_eq!(fixture.decision(&engine, argv), Decision::Ask, "{argv:?}");
    }
    assert_eq!(fixture.shell(&engine, "cd .").decision, Decision::Allow);
}

#[test]
fn a_wrapped_script_with_broken_syntax_is_refused_as_in_shell() {
    let fixture = Fixture::new();
    let engine = evaluator(&wrapper_rules());
    let argv = ["timeout", "5", "bash", "-c", "acme 'test"];
    assert!(engine.evaluate(&fixture.request(&argv)).is_err());
    let source = r#"timeout 5 bash -c "acme 'test""#;
    assert!(evaluate_shell(&engine, source, &fixture.context, &|| Ok(())).is_err());
}

#[test]
fn wrapped_argv_in_an_unobserved_folder_asks() {
    let fixture = Fixture::new();
    let engine = evaluator(&wrapper_rules());
    let decide = |argv: &[&str]| {
        engine
            .evaluate_context(&fixture.request(argv), &|| Ok(()), false)
            .unwrap()
            .decision
    };
    assert_eq!(decide(&["env", "A=1", "acme", "test"]), Decision::Ask);
    assert_eq!(decide(&["env", "A=1", "acme", "write"]), Decision::Deny);
}
