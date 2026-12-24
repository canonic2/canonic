use super::*;
use canonic_agent_kit::opencode::tools::edit::hints::{Hint, Issue};

fn diagnose(source: &str, old: &str, new: &str, allowed: bool) -> (usize, Option<Hint>) {
    let root = std::env::temp_dir();
    let edit = plan(
        &root,
        Proposal::Replace {
            path: "target",
            old,
            new,
            all: false,
        },
    );
    let mut seen = None;
    let result = edit.preview_reporting(
        |_| Ok(Some(source.to_owned())),
        |conflict| {
            assert_eq!(conflict.path(), root.join("target"));
            let count = conflict.count();
            let hint = conflict
                .hint(|target| {
                    assert_eq!(
                        target.checks("read").map(|c| c.action).collect::<Vec<_>>(),
                        ["read"]
                    );
                    allowed
                })
                .expect("bounded hint");
            assert!(seen.replace((count, hint)).is_none());
        },
    );
    assert!(matches!(result, Err(Error::Conflict)));
    seen.expect("reported")
}

#[test]
fn diagnostic_paths_belong_to_the_proposal_and_denial_never_reveals_replacement_state() {
    let issue = |old, new| {
        Proposal::Replace {
            path: "note",
            old,
            new,
            all: false,
        }
        .issue()
    };
    assert!(matches!(issue("", "a"), Some(Issue::Empty("note"))));
    assert!(matches!(issue("a", "a"), Some(Issue::Identical("note"))));
    let content = "a long replacement already in this file";
    assert!(matches!(
        diagnose(content, "not there", content, true),
        (0, Some(Hint::PossiblyApplied))
    ));
    assert!(matches!(
        diagnose(content, "not there", content, false),
        (0, None)
    ));
    assert!(matches!(
        diagnose("two two", "two", "other", false),
        (2, None)
    ));
    assert!(matches!(
        diagnose("four", "four!", "other", true),
        (0, None)
    ));
    assert!(matches!(
        diagnose("() [] {}", "() [] ()", "other", true),
        (0, None)
    ));
}

#[test]
fn duplicate_location_counts_anchor_after_leading_breaks_and_never_split_a_character() {
    let source = "zero\r\n  on hit hit\r\nnext\r\n  on hit";
    let (
        3,
        Some(Hint::Multiple {
            shown,
            omitted_lines: 0,
        }),
    ) = diagnose(source, "hit", "changed", true)
    else {
        panic!("multiple lines")
    };
    assert_eq!(shown.len(), 2);
    assert_eq!(
        (
            shown[0].line.number,
            shown[0].count,
            shown[0].line.text.as_str()
        ),
        (2, 2, "on hit hit")
    );
    assert_eq!(shown[1].line.number, 4);
    for (old, new, expected) in [
        ("\n  on", "\n  off", vec![2, 4]),
        ("\r\n", "\n", vec![1, 2, 3]),
    ] {
        let (_, Some(Hint::Multiple { shown, .. })) = diagnose(source, old, new, true) else {
            panic!("boundaries")
        };
        assert_eq!(
            shown
                .iter()
                .map(|item| item.line.number)
                .collect::<Vec<_>>(),
            expected
        );
    }
    let text = format!("{}🌏 word\n", "x".repeat(119)).repeat(7);
    let (
        7,
        Some(Hint::Multiple {
            shown,
            omitted_lines: 2,
        }),
    ) = diagnose(&text, "word", "other", true)
    else {
        panic!("capped lines")
    };
    assert_eq!(shown.len(), 5);
    assert_eq!(shown[0].line.text, format!("{}…", "x".repeat(119)));
}

fn nearby(source: &str, old: &str) -> Vec<(usize, String)> {
    let (0, Some(Hint::Nearby(lines))) = diagnose(source, old, "other", true) else {
        panic!("expected nearby lines")
    };
    lines
        .into_iter()
        .map(|line| (line.number, line.text))
        .collect()
}

#[test]
fn bounded_windows_focus_on_the_first_difference_and_ignore_blank_padding() {
    let text = (1..=20)
        .map(|i| format!("row_{i} = {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let search = text.replace("row_16 = 16", "row_16 = 123");
    let lines = nearby(&text, &search);
    assert_eq!(lines.len(), 12);
    assert_eq!(lines[0].0, 9);
    assert_eq!(lines[7], (16, "row_16 = 16".into()));
    assert_eq!(
        nearby(
            "skip\n\tlabel = 7\nfinal\nprivate",
            "\n  label = 8\nfinal\n\n\n"
        ),
        [(2, "\tlabel = 7".into()), (3, "final".into())]
    );
    assert_eq!(
        nearby("start\n  const abc = 1\nend", "const abc = 2\n"),
        [(2, "  const abc = 1".into())]
    );
    assert_eq!(
        nearby(
            "same first\nsame second\nsame first\nsame second",
            "same first!\nsame second!"
        ),
        [(1, "same first".into()), (2, "same second".into())]
    );
    assert_eq!(nearby("写入数据🌏 = 42", "写入数据🌏 = 43")[0].0, 1);
}

#[test]
fn hints_have_a_separate_failure_path_and_never_modify_the_preview_result() {
    let root = std::env::temp_dir();
    let build = |old| {
        Proposal::Replace {
            path: "test",
            old,
            new: "ok",
            all: false,
        }
        .plan(
            &root,
            None,
            Limits {
                comparison_bytes: 30,
                ..limits()
            },
            |name| Ok(root.join(name)),
        )
        .expect("plan")
    };
    let mut exhausted = false;
    let result = build("missing").preview_reporting(
        |_| Ok(Some("existing".into())),
        |error| {
            exhausted = matches!(error.hint(|_| true), Err(Error::Limit));
        },
    );
    assert!(exhausted);
    assert!(matches!(result, Err(Error::Conflict)));
    assert!(
        build("existing")
            .preview_reporting(|_| Ok(Some("existing".into())), |_| panic!())
            .is_ok()
    );
}
