use super::oauth;
use canonic_agent_kit::opencode::tools::{
    Error,
    edit::{Limits, Proposal, hints::Hint},
};
use serde_json::{Value, json};

#[test]
#[ignore = "requires installed edit tool under offline confinement"]
fn isolated_edit_plugin_conflicts_preserve_read_gate_and_line_selection() {
    let root = std::env::temp_dir();
    let mut cases = Vec::new();
    for (source, old, new, allow) in [
        (
            "before\r\nalpha\r\nchanged\r\nomega\r\nafter",
            "alpha\nwrong\nomega",
            "new",
            true,
        ),
        (
            "private\nalpha\nchanged\nomega\nprivate",
            "alpha\nwrong\nomega",
            "new",
            false,
        ),
        (
            "a long replacement already here",
            "old text",
            "a long replacement already here",
            true,
        ),
        (
            "a long replacement already here",
            "old text",
            "a long replacement already here",
            false,
        ),
        ("first word\nnext word", "word", "value", false),
        ("abc", "xy", "other", true),
    ] {
        let proposal = Proposal::Replace {
            path: "file",
            old,
            new,
            all: false,
        };
        let plan = proposal
            .plan(
                &root,
                None,
                Limits {
                    input: 1024,
                    paths: 1,
                    total_bytes: 1024,
                    comparison_bytes: 4096,
                },
                |name| Ok(root.join(name)),
            )
            .unwrap();
        let mut detail = None;
        let result = plan.preview_reporting(
            |_| Ok(Some(source.to_owned())),
            |conflict| {
                let count = conflict.count();
                let hint = match conflict.hint(|_| allow).unwrap() {
                    Some(Hint::PossiblyApplied) => json!("present"),
                    Some(Hint::Nearby(lines)) => json!(
                        lines
                            .into_iter()
                            .map(|row| format!("{}: {}", row.number, row.text))
                            .collect::<Vec<_>>()
                    ),
                    Some(Hint::Multiple { .. }) => panic!("denied snippets"),
                    None => Value::Null,
                };
                detail = Some(
                    json!({"source":source,"input":{"path":"file","oldString":old,"newString":new},
                "allow":allow,"count":count,"hint":hint}),
                );
            },
        );
        assert!(matches!(result, Err(Error::Conflict)));
        cases.push(detail.unwrap());
    }
    oauth::exercise_input(
        "AGENT_KIT_LIVE_EDIT_HINTS",
        serde_json::to_vec(&cases).unwrap(),
    );
}
