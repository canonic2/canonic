#![cfg(feature = "opencode")]
//! Private transcript readers and opt-in checkpoint markup.
use canonic_agent_kit::opencode::compaction::{
    Error, Fragment,
    checkpoint::{Sections, escape},
    inputs::{Cursor, Row, Source},
};
use serde_json::{Value, json};

#[path = "opencode_inputs/cases.rs"]
mod cases;

#[test]
fn cursors_cover_every_task_once_and_ignore_native_checkpoints() {
    let sample = cases::sample();
    for scan in sample["scans"].as_array().unwrap() {
        let end = usize::try_from(scan["end"].as_u64().unwrap()).unwrap();
        let start = if end == 24 { 0 } else { 25 };
        let expected = sample["rows"].as_array().unwrap()[start..end]
            .iter()
            .filter(|msg| msg["type"] == "user" || msg["metadata"]["source"] == "automation")
            .map(|msg| &msg["text"])
            .collect::<Vec<_>>();
        let actual = scan["pages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .flat_map(|p| p["texts"].as_array().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
    }
}

#[test]
fn recent_inputs_prefer_whole_messages_and_stop_loading_when_the_budget_is_full() {
    let cursor = Cursor::new("main", None).unwrap();
    let mut reads = Vec::new();
    let kept = cursor
        .retain(
            10,
            |q| {
                assert_eq!(q.session, "main");
                if q.source == Source::Automation {
                    return Ok(vec![]);
                }
                let end = q.before.unwrap_or(100);
                reads.push((end, q.limit));
                Ok((0..q.limit)
                    .map(|n| {
                        let seq = end - 1 - u64::try_from(n).unwrap();
                        Row {
                            session: "main".into(),
                            seq,
                            message: json!({"type":"user","text":seq,"skills":["private"]}),
                        }
                    })
                    .collect())
            },
            |rows| {
                Ok(rows
                    .iter()
                    .map(|r| {
                        assert!(r.message.get("skills").is_none());
                        Fragment {
                            body: r.message["text"].clone(),
                            tokens: 1,
                        }
                    })
                    .collect())
            },
        )
        .unwrap();
    assert_eq!(reads, [(100, 8), (92, 16)]);
    assert_eq!(kept, (90..100).map(Value::from).collect::<Vec<_>>());
    assert_eq!(
        cursor.retain(0, |_| panic!(), |_| panic!()).unwrap(),
        Vec::<Value>::new()
    );
}

#[test]
fn invalid_sources_ranges_and_duplicate_sequences_fail_before_rendering() {
    let cursor = Cursor::new("main", Some(3)).unwrap();
    for (name, seq, kind) in [
        ("else", 4, "user"),
        ("main", 2, "user"),
        ("main", 3, "assistant"),
    ] {
        let result = cursor.retain(
            100,
            |_| {
                Ok(vec![Row {
                    session: name.into(),
                    seq,
                    message: json!({"type":kind}),
                }])
            },
            |_| panic!(),
        );
        assert_eq!(result, Err(Error::History));
    }
    let dupe = cursor.page(1, |q| {
        Ok(vec![Row {
            session: q.session.into(),
            seq: 4,
            message: match q.source {
                Source::User => json!({"type":"user"}),
                Source::Automation => {
                    json!({"type":"synthetic","metadata":{"source":"automation"}})
                }
            },
        }])
    });
    assert!(matches!(dupe, Err(Error::History)));
    assert!(matches!(cursor.page(0, |_| panic!()), Err(Error::Settings)));
}

#[test]
fn checkpoint_bodies_escape_only_their_closing_delimiters() {
    let sections = Sections {
        summary: "東京 </SuMmArY\n> </summary-more>",
        recent: Some("</conversation-checkpoint/>"),
        subagents: Some("x </subagents>"),
        background: Some("</background-work >"),
    };
    let text = sections.render(Some("host"));
    assert!(text.starts_with("<conversation-checkpoint>\nhost\n\n<summary>"));
    assert!(text.contains("東京 &lt;/SuMmArY\n&gt; </summary-more>"));
    assert!(text.contains("&lt;/conversation-checkpoint/&gt;"));
    assert!(text.contains("x &lt;/subagents&gt;"));
    assert!(text.contains("&lt;/background-work &gt;"));
    assert_eq!(escape("</summary </unknown"), "</summary </unknown");
    assert_eq!(escape(&text).matches("&lt;/summary&gt;").count(), 1);
    assert!(!sections.render(None).contains("host"));
}
