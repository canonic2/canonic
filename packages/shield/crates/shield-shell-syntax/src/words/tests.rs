#![allow(clippy::unwrap_used)]

use super::{Dialect, literal_words};

#[test]
fn embedded_revision_tildes_are_literal_while_home_and_assignment_tildes_stay_unresolved() {
    for dialect in [Dialect::Posix, Dialect::Bash] {
        assert_eq!(
            literal_words("acme HEAD~3 'HEAD'~2 x/y~1", dialect).unwrap(),
            Some(vec![
                "acme".into(),
                "HEAD~3".into(),
                "HEAD~2".into(),
                "x/y~1".into()
            ])
        );
        for source in [
            "acme ~",
            "acme ~/path",
            "acme ~someone",
            "acme X=~",
            "X=~/path acme",
        ] {
            assert!(
                literal_words(source, dialect).unwrap().is_none(),
                "{source}"
            );
        }
    }
}

#[test]
fn preserves_literal_boundaries_and_quote_concatenation() {
    assert_eq!(
        literal_words(
            "acme '' a'b c'\"d\" \\* 'λ 😀' \"\\q \\$ \\\"\"",
            Dialect::Posix
        )
        .unwrap()
        .unwrap(),
        ["acme", "", "ab cd", "*", "λ 😀", "\\q $ \""]
    );
    assert_eq!(
        literal_words("acme a\\\nb \\\n x", Dialect::Bash)
            .unwrap()
            .unwrap(),
        ["acme", "ab", "x"]
    );
    assert_eq!(
        literal_words("acme a\u{a0}b a#b", Dialect::Posix)
            .unwrap()
            .unwrap(),
        ["acme", "a\u{a0}b", "a#b"]
    );
}

#[test]
fn malformed_supported_subset_and_budgets_fail() {
    for source in ["", "  ", "acme 'unfinished", "acme \"unfinished", "acme \\"] {
        assert!(literal_words(source, Dialect::Posix).is_err());
    }
    assert!(literal_words(&format!("acme {}", "x".repeat(4097)), Dialect::Posix).is_err());
    assert!(literal_words(&format!("acme {}", "x ".repeat(257)), Dialect::Posix).is_err());
}

#[cfg(unix)]
#[test]
fn harmless_posix_shell_probe_agrees_with_extracted_arguments() {
    // Only fixed printf source is executed here, never caller input.
    let source = "printf '%s\\0' '' a'b c'\"d\" \\* 'λ 😀' \"\\q \\$ \\\"\" a\\\nb";
    let words = literal_words(source, Dialect::Posix).unwrap().unwrap();
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", source])
        .output()
        .unwrap();
    assert!(output.status.success());
    let actual: Vec<_> = output
        .stdout
        .split(|byte| *byte == 0)
        .take(words.len() - 2)
        .map(|word| String::from_utf8(word.to_vec()).unwrap())
        .collect();
    assert_eq!(actual, words[2..]);
}
