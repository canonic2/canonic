//! Rule scope, requirement transitions and honest summary bounds.
use super::*;
use serde_json::json;

#[test]
fn web_subdomains_are_visible_in_the_confirmation_headline_and_scope() {
    let change = json!({"change":"added","rule":{
        "id":"local-web","decision":"allow","conditions":{"domain":"web","action":"fetch",
            "url":{"schemes":["http","https"],"hosts":["localhost"],"subdomains":true}}}});
    let lines = rule_lines(&change, "");
    assert!(
        lines[0].contains("localhost and their subdomains on any port"),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("hosts: localhost and their subdomains")),
        "{lines:?}"
    );
}

#[test]
fn confirmation_names_exact_commands_before_rule_metadata() {
    for (decision, expected) in [
        ("allow", "Allow `npm test` without asking."),
        ("ask", "Ask before running `npm test`."),
        ("deny", "Block `npm test`."),
    ] {
        let lines = rule_lines(
            &json!({"change":"added","rule":{
                "id":"agent-chosen-name","decision":decision,"conditions":{
                    "domain":"argv","executable":"npm",
                    "arguments":{"kind":"exact","values":["test"]}
                }
            }}),
            "",
        );
        assert_eq!(lines[0], expected);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("no additional arguments"))
        );
        assert_eq!(lines.last().unwrap(), "Rule ID: agent-chosen-name (added).");
    }
    let lines = rule_lines(
        &json!({"change":"added","rule":{
            "id":"example","decision":"allow","conditions":{
                "domain":"argv","executable":"acme",
                "arguments":{"kind":"exact","values":["two words", ""]}
            }
        }}),
        "",
    );
    assert_eq!(lines[0], "Allow `acme 'two words' ''` without asking.");
}

#[test]
fn confirmation_states_plainly_when_rule_trusts_inline_code() {
    let lines = rule_lines(
        &json!({
            "change":"added",
            "rule":{
                "id":"inline-python",
                "decision":"allow",
                "trust_inline_code":true,
                "conditions":{
                    "domain":"argv",
                    "executable":"python3",
                    "cwd":{"within":{"root":"write"}},
                    "arguments":{
                        "kind":"options",
                        "prefix":[],
                        "flags":[],
                        "values":["-c"],
                        "require_all":["-c"],
                        "operands":false
                    }
                }
            }
        }),
        "",
    );
    assert!(
        lines.iter().any(
            |line| line.contains("inline program supplied by the caller")
                && line.contains("files it changes")
                && line.contains("programs it starts")
        ),
        "{lines:?}"
    );
}

#[test]
fn confirmation_marks_exact_arguments_omitted_from_the_headline() {
    for count in [8, 10] {
        let values: Vec<_> = (0..count).map(|i| format!("arg{i}")).collect();
        let lines = rule_lines(
            &json!({"change":"added","rule":{
                "id":"long-command","decision":"allow","conditions":{
                    "domain":"argv","executable":"acme",
                    "arguments":{"kind":"exact","values":values}
                }
            }}),
            "",
        );
        assert!(lines[0].contains("arg7"));
        assert_eq!(lines[0].contains('…'), count > 8);
        assert_eq!(
            lines
                .iter()
                .any(|line| line.contains("not a complete scope description")),
            count > 8
        );
        if count > 8 {
            assert!(lines[0].ends_with("arg7 …` without asking."));
        }
    }
}

#[test]
fn confirmation_shows_path_roots_exclusions_patterns_and_quantifiers() {
    let scope = json!({"cwd":{"within":{"root":"project","path":"src"}},
        "sources":{"all":{"within":{"root":"read"},"exclude":[{"root":"absolute","path":"/srv/private"}],"match":{"glob":"*.txt"}}},
        "destination":{"exact":{"root":"write","path":"reports/out.txt"}},
        "targets":[{"action":"read","all":{"within":{"root":"read"}}},
            {"action":"write","any":{"outside":{"root":"project"}}}]});
    let description = predicates(&scope, "file", false);
    for expected in [
        "working directory: within project directory / src",
        "source paths: all within approved read folders",
        "excluding /srv/private",
        "path matching glob: *.txt",
        "destination: exactly approved write folders / reports/out.txt",
        "read: all within approved read folders",
        "write: at least one outside project directory",
    ] {
        assert!(description.contains(expected), "{description}");
    }
    assert!(!description.contains('{'));
}

#[test]
fn confirmation_shows_conditions_requirements_and_unmet_changes_separately() {
    let before = json!({"id":"fetch", "decision":"allow",
        "conditions":{"domain":"web","action":"fetch","method":"GET", "url":{"schemes":["https"],"hosts":["docs.example.com"],"ports":[443],"path":{"prefix":"/guide"}}},
        "requirements":{"url":{"schemes":["https"],"hosts":["docs.example.com"],"path":{"exact":"/guide/start"}}},
        "on_unmet":{"decision":"deny"}});
    let mut after = before.clone();
    after["requirements"]["url"]["path"] = json!({"prefix":"/guide"});
    after["on_unmet"]["decision"] = json!("ask");
    let message = rule_lines(
        &json!({"kind":"rule","change":"edited","before":before,"rule":after}),
        "",
    )
    .join("\n");
    let (before, after) = message.split_once("After: ").unwrap();
    assert!(before.contains("Before: allow for web fetch requests"));
    assert!(before.contains("HTTP method: GET"));
    assert!(before.contains("ports: 443"));
    assert!(before.contains("Requirements: URL schemes: https; hosts: docs.example.com; ports: any; URL path: exact: /guide/start"));
    assert!(before.contains("If requirements fail or cannot be verified: deny"));
    assert!(after.contains("URL path: prefix: /guide"));
    assert!(after.contains("If requirements fail or cannot be verified: ask"));
    assert!(!message.contains('{'));
}

#[test]
fn confirmation_shows_a_risk_exception_as_the_only_rule_edit() {
    let before = json!({"id":"review-config","decision":"deny","conditions":{
        "domain":"argv","executable":"acme","arguments":{"kind":"risk_tokens","prefix":["run"],"any_of":["--config"]}
    }});
    let mut after = before.clone();
    after["conditions"]["arguments"]["except_options"] = json!([
        {"kind":"options","prefix":["run"],"flags":[],
         "values":[{"name":"--config","match":{"exact":"mode=preview"}}],
         "operands":false,"require_all":["--config"]},
        {"kind":"options","prefix":["run"],"flags":[],
         "values":[{"name":"--config","match":{"exact":"mode=check"}}],
         "operands":false,"require_all":["--config"]}
    ]);
    let message = rule_lines(
        &json!({"kind":"rule","change":"edited","before":before,"rule":after}),
        "",
    )
    .join("\n");
    let (_, comparison) = message.split_once("Before: ").unwrap();
    let (before, after) = comparison.split_once("After: ").unwrap();
    assert!(before.contains("conservative risk detection"), "{message}");
    assert!(!before.contains("Exception"), "{message}");
    for expected in [
        "Exception 1",
        "Exception 2",
        "whole command matches",
        "mode=preview",
        "mode=check",
        "all required options: --config",
    ] {
        assert!(after.contains(expected), "missing {expected}: {message}");
    }
}

#[test]
fn confirmation_does_not_silently_hide_unlisted_or_truncated_scope() {
    let hosts: Vec<_> = (0..10).map(|i| format!("docs{i}.example.com")).collect();
    let message = rule_lines(&json!({"kind":"rule","change":"added","rule":{
        "id":"fetch","decision":"allow","conditions":{"domain":"web","action":"fetch"},
        "requirements":{"url":{"schemes":["https"],"hosts":hosts}},"on_unmet":{"decision":"deny"}
    }}), "").join("\n");
    assert!(message.contains("2 more entries not shown"));
    assert!(message.contains("not a complete scope description"));
    let message = rule_lines(&json!({"kind":"rule","change":"added","rule":{
        "id":"file","decision":"allow","conditions":{"domain":"file","action":"read"},
        "requirements":{"sources":{"all":{"within":{"root":"absolute","path":format!("/srv/{}", "folder".repeat(80))}}}},"on_unmet":{"decision":"deny"}
    }}), "").join("\n");
    assert!(message.contains('…'));
    assert!(message.contains("not a complete scope description"));
}

#[test]
fn confirmation_keeps_required_arguments_and_mcp_fields_visible() {
    assert!(predicates(&json!({"arguments":{"kind":"options","prefix":["inspect"],"flags":["--safe"],"values":[],"operands":false,"require_all":["--safe"]}}), "argv", false).contains("all required options: --safe"));
    let fields = predicates(
        &json!({"arguments":{"kind":{"exact":"preview"}}}),
        "mcp",
        true,
    );
    assert!(fields.contains("request field constraints: kind: exact: preview"));
    let paths = predicates(
        &json!({"argument_paths":{
            "grammar":{"kind":"options","prefix":["read"],"flags":[],"values":["--input"],"operands":false},
            "options":{"--input":{"path":{"within":{"root":"project","path":"src"}},"recursive":false}}
        }}),
        "argv",
        false,
    );
    assert!(
        paths.contains("option --input paths: within project directory / src; recursive: disabled")
    );
}

#[test]
fn confirmation_says_which_executables_a_location_check_accepts() {
    let mut requirements = json!({"executable_location":{"path":{"within":{"root":"write"}}}});
    assert_eq!(
        predicates(&requirements, "argv", false),
        "executable file: within approved write folders"
    );
    let location = &mut requirements["executable_location"];
    location["resolve"] = json!("folder");
    location["marker"] = json!({"file":"pyvenv.cfg","levels_above":2});
    assert_eq!(
        predicates(&requirements, "argv", false),
        "executable file, which may link to a program elsewhere: within approved write folders; requires file pyvenv.cfg, 2 levels above it"
    );
}

#[test]
fn confirmation_names_the_only_operands_checked_as_paths() {
    let mut requirements = json!({"argument_paths":{
        "grammar":{"kind":"options","prefix":[],"flags":[],"values":[],"operands":true},
        "operands":{"path":{"within":{"root":"project"}},"recursive":false}
    }});
    let every = predicates(&requirements, "argv", false);
    assert!(
        every.contains("operand paths: within project directory"),
        "{every}"
    );
    requirements["argument_paths"]["operand_indices"] = json!([0, 2]);
    let selected = predicates(&requirements, "argv", false);
    assert!(
        selected.contains(
            "operand paths (only operand 0, 2, counting from 0; other operands are not checked as paths): within project directory"
        ),
        "{selected}"
    );
}

#[test]
fn confirmation_names_the_folder_a_path_resolves_from() {
    let paths = predicates(
        &json!({"argument_paths":{
            "grammar":{"kind":"options","prefix":[],"flags":[],"values":["--cwd","-d","--config"],"operands":false},
            "options":{"--config":{"path":{"within":{"root":"project"}},"recursive":false,"relative_to":["--cwd","-d"]}}
        }}),
        "argv",
        false,
    );
    assert!(
        paths.contains("recursive: disabled; relative to the folder --cwd, -d names"),
        "{paths}"
    );
}

#[test]
fn confirmation_distinguishes_regular_file_argument_paths() {
    let mut rule = json!({"id":"inspect","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme-check",
            "arguments":{"kind":"options","prefix":["inspect"],"flags":[],"values":["--input"],"operands":true}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":["inspect"],"flags":[],"values":["--input"],"operands":true},
            "options":{"--input":{"path":{"within":{"root":"project","path":"src"}},"recursive":false}},
            "operands":{"path":{"within":{"root":"project","path":"tests"}},"recursive":false}}},
        "on_unmet":{"decision":"ask"}});
    let before = rule.clone();
    let paths = &mut rule["requirements"]["argument_paths"];
    paths["options"]["--input"]["kind"] = json!("file");
    paths["operands"]["kind"] = json!("file");
    let form = rule_lines(
        &json!({"kind":"rule","change":"edited","before":before,"rule":rule}),
        "",
    )
    .join("\n");
    let (before, after) = form.split_once("After: ").unwrap();
    assert!(!before.contains("existing regular file"), "{before}");
    assert!(
        after
            .contains("option --input paths: existing regular file within project directory / src"),
        "{after}"
    );
    assert!(
        after.contains("operand paths: existing regular file within project directory / tests"),
        "{after}"
    );
}

#[test]
fn confirmation_describes_session_temp_root_and_accept_opt_in() {
    let rule = json!({"id":"yarn-test","decision":"allow",
        "conditions":{"domain":"argv","executable":"yarn",
            "arguments":{"kind":"options","prefix":["test"],"flags":[],"values":["--config"],"operands":true},
            "cwd":{"within":{"root":"session_temp"}}},
        "requirements":{"argument_paths":{
            "grammar":{"kind":"options","prefix":["test"],"flags":[],"values":["--config"],"operands":true},
            "options":{"--config":{"path":{"within":{"root":"project"}},"kind":"file","accept":"verified_session_temp","recursive":false}}}},
        "on_unmet":{"decision":"ask"}});
    let form = rule_lines(&json!({"kind":"rule","change":"added","rule":rule}), "").join("\n");
    assert!(
        form.contains("working directory: within verified session temporary folder"),
        "{form}"
    );
    assert!(
        form.contains("option --config paths: existing regular file within project directory, or a verified session temporary folder; recursive: disabled"),
        "{form}"
    );
}

#[test]
fn confirmation_describes_git_fast_import_pipeline_requirement() {
    let rule = json!({"id":"fast-import-local","decision":"allow",
        "conditions":{"domain":"argv","executable":"git",
            "arguments":{"kind":"options","prefix":["fast-import"],"flags":["--done","--quiet"],"values":[],"operands":false}},
        "requirements":{"git_fast_import_pipeline":{
            "producer":"local_git_fast_export",
            "destination":{"within":{"root":"write"},"exclude":[{"root":"project","path":".shield"}]}}},
        "on_unmet":{"decision":"ask"}});
    let form = rule_lines(&json!({"kind":"rule","change":"added","rule":rule}), "").join("\n");
    assert!(
        form.contains("verified local git fast-export pipeline into destination repository: within approved write folders; excluding project directory / .shield"),
        "{form}"
    );
}
