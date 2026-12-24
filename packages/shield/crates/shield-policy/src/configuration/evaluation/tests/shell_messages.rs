//! Shell guidance names the command, operand or variables that caused it.

use super::*;

fn message(source: &str) -> String {
    let rules = crate::policy::rules::document(&[json!({"id":"check","decision":"allow",
        "conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"prefix","values":["check"]}}})])
    .unwrap()
    .to_string();
    let engine = Evaluator::new(vec![(Scope::Project, snapshot(&[], Some(&rules)))]).unwrap();
    let context = Context {
        cwd: if cfg!(windows) { "C:/repo" } else { "/repo" }.into(),
        environment: Some(BTreeMap::new()),
        working_files: None,
    };
    let result = evaluate_shell(&engine, source, &context, &|| Ok(())).unwrap();
    assert_eq!(result.decision, Decision::Ask, "{source}");
    result.explanation.guidance[0]
        .message
        .clone()
        .unwrap_or_else(|| panic!("no message: {source}"))
}

#[test]
fn a_long_command_is_identified_by_its_first_words() {
    let files = "src/acme-module.rs ".repeat(20);
    let long = format!("tar --format=ustar -czf acme.tar.gz {files}");
    let single = message(&long);
    assert!(
        single.starts_with("`tar --format=ustar -czf acme.tar.gz src/acme-module.rs")
            && single.ends_with(" …` matches no rule, so the user decides."),
        "{single}"
    );
    assert!(single.chars().count() < 170, "{single}");
    // The same excerpt tells which command of a list it is.
    let compound = message(&format!("acme check && {long}"));
    assert_eq!(compound, single);
    assert_eq!(
        message("tar -czf acme.tar.gz src"),
        "`tar -czf acme.tar.gz src` matches no rule, so the user decides."
    );
}

#[test]
fn an_unresolved_word_is_named() {
    for (source, expected) in [
        (
            "acme read notes.txt $(git rev-parse HEAD)",
            "uses `$(git rev-parse HEAD)`, whose output Shield cannot know before it runs",
        ),
        (
            "acme read $first $second",
            "uses `$first`, which Shield cannot resolve before it runs",
        ),
        (
            "$ACME_TOOL read",
            "uses `$ACME_TOOL`, which Shield cannot resolve before it runs",
        ),
        ("acme read $first", "uses the shell variable `$first`"),
        ("acme read `date`", "uses a command substitution"),
    ] {
        let message = message(source);
        assert!(message.contains(expected), "{source}: {message}");
    }
}

#[test]
fn a_named_word_is_bounded_and_never_shows_a_credential() {
    let long = message(&format!("acme read $first{} $second", "x-".repeat(300)));
    assert!(long.contains(" …`, which Shield cannot"), "{long}");
    assert!(long.chars().count() < 400, "{long}");
    // A long word is dropped whole, not cut in the middle.
    let header = message(&format!(
        "acme-upload -H \"Authorization: Bearer {}\"",
        "PRIVATE".repeat(40)
    ));
    assert!(!header.contains("PRIVATE"), "{header}");
    let filler = "notes.txt ".repeat(20);
    for word in [
        "--token=\"PRIVATE$first\"",
        "\"API_KEY=PRIVATE$first\"",
        "--password \"PRIVATE$first\"",
    ] {
        let message = message(&format!("acme read {filler} {word} $second"));
        assert!(!message.contains("PRIVATE"), "{message}");
        assert!(message.contains("words or control flow"), "{message}");
    }
}

#[test]
fn environment_prompts_name_the_variables_and_the_command() {
    for prefix in ["", "env "] {
        let one = message(&format!("{prefix}PATH=/opt/acme acme check"));
        assert!(
            one.starts_with("This command sets `PATH` (")
                && one.contains("which can change what `acme` runs"),
            "{one}"
        );
        assert!(!one.contains("/opt/acme"), "{one}");
        let many = message(&format!(
            "{prefix}PATH=/a HOME=/b ENV=/c BASH_ENV=/d ZDOTDIR=/e acme check"
        ));
        assert!(many.contains(" and 2 more, which can change"), "{many}");
        assert!(!many.contains("ZDOTDIR"), "{many}");
    }
    // A value known only when the command runs leaves the prefix unreviewed.
    let computed = message("ACME_TOKEN=\"PRIVATE$first\" ACME_MODE=fast acme check");
    assert_eq!(
        computed,
        "This command sets `ACME_TOKEN`, `ACME_MODE` before running `acme`, so the user decides."
    );
    let listed = message("acme check && ACME_MODE=$first acme check");
    assert!(
        listed.starts_with("Part of this command sets `ACME_MODE` before running `acme`"),
        "{listed}"
    );
}

#[test]
fn other_launchers_keep_their_guidance() {
    for (source, expected) in [
        ("nohup acme check", "runs its command through `nohup`"),
        ("xargs acme check", "runs further commands"),
        ("eval \"$first\"", "uses the shell variable `$first`"),
    ] {
        let message = message(source);
        assert!(message.contains(expected), "{source}: {message}");
    }
}
