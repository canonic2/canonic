use super::{CHILD, PARENT};
use canonic_agent_kit::claude::rewind::{Action, Error, Limits, cursor, memory};
use serde_json::{Value, json};
use std::{io::Cursor, path::Path};

fn transcript(rows: &[Value]) -> Vec<u8> {
    let mut data = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut data, row).expect("test transcript");
        data.push(b'\n');
    }
    data
}

fn note(uuid: &str, parent: &str, before: Option<&str>, after: &str) -> Value {
    json!({"uuid":uuid,"sessionId":PARENT,"parentUuid":parent,"toolUseResult":{
        "filePath":"memory/state.md","originalFile":before,"content":after}})
}

fn approved(path: &Path) -> bool {
    path == Path::new("memory/state.md")
}

#[test]
fn recent_entries_work_with_a_budget_smaller_than_the_file() {
    let mut data = transcript(&[json!({"uuid":"root","message":"a".repeat(18_000)})]);
    let tail = transcript(&[
        json!({"uuid":"keep","parentUuid":"root"}),
        note("later", "keep", None, "created"),
    ]);
    let length = tail.len() as u64;
    data.extend(tail);
    let limits = Limits {
        tail: length,
        transcript: length,
        line: length,
        ..Limits::default()
    };
    assert_eq!(
        cursor(PARENT, "keep", limits, |_| Ok(Some(Cursor::new(&data))))
            .unwrap()
            .as_deref(),
        Some("keep")
    );
    let plan = memory(
        &mut Cursor::new(&data),
        PARENT,
        None,
        Some("keep"),
        limits,
        approved,
    )
    .unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0].path(), Path::new("memory/state.md"));
    assert!(matches!(
        plan[0].action(Some("created")),
        Some(Action::Remove)
    ));
    assert!(plan[0].action(Some("unrelated edit")).is_none());
    assert!(plan[0].action(None).is_none());
    let cut = Limits {
        tail: length - 1,
        ..limits
    };
    assert_eq!(
        cursor(PARENT, "keep", cut, |_| Ok(Some(Cursor::new(&data)))),
        Err(Error::Limit)
    );
}

#[test]
fn a_fork_can_trace_a_cursor_through_an_authorized_parent_but_not_a_cycle() {
    let root = "00000000-0000-4000-8000-000000000003";
    let copy = |to: &str, from: &str, uuid: &str, message: &str| {
        transcript(&[json!({
            "sessionId":to,"uuid":uuid,"forkedFrom":{"sessionId":from,"messageUuid":message}
        })])
    };
    let child = copy(CHILD, PARENT, "new", "middle");
    let parent = copy(PARENT, root, "middle", "original");
    let mut opened = Vec::new();
    let found = cursor(CHILD, "original", Limits::default(), |key| {
        opened.push(key.to_owned());
        Ok(Some(Cursor::new(if key == CHILD {
            &child
        } else {
            &parent
        })))
    })
    .unwrap();
    assert_eq!(found.as_deref(), Some("new"));
    assert_eq!(opened, [CHILD, PARENT]);
    let back = copy(PARENT, CHILD, "middle", "new");
    assert_eq!(
        cursor(CHILD, "missing", Limits::default(), |key| {
            Ok(Some(Cursor::new(if key == CHILD { &child } else { &back })))
        }),
        Err(Error::Invalid)
    );
    assert_eq!(
        cursor(CHILD, "original", Limits::default(), |key| {
            Ok((key == CHILD).then(|| Cursor::new(&child)))
        })
        .unwrap(),
        None
    );
    assert_eq!(
        cursor(
            CHILD,
            "original",
            Limits {
                sessions: 1,
                ..Limits::default()
            },
            |_| { Ok(Some(Cursor::new(&child))) }
        ),
        Err(Error::Limit)
    );
}

#[test]
fn partial_ancestry_falls_back_and_preserves_an_interleaved_writer() {
    let newest = json!({"uuid":"latest","logicalParentUuid":"edited","parentUuid":null,
        "toolUseResult":{"filePath":"memory/state.md","originalFile":"cat cat","oldString":"cat",
            "newString":"dog","replaceAll":true}});
    let tail = transcript(&[newest]);
    let mut data = transcript(&[
        json!({"uuid":"root"}),
        note("previous", "root", None, "owned"),
        note("edited", "previous", Some("another writer"), "cat cat"),
        note("other", "previous", Some("owned"), "branch"),
        json!({"uuid":"ignored","isSidechain":true,"toolUseResult":{"filePath":"memory/state.md"}}),
    ]);
    let limits = Limits {
        tail: tail.len() as u64,
        ..Limits::default()
    };
    data.extend(tail);
    let mut file = Cursor::new(data);
    let plan = memory(
        &mut file,
        PARENT,
        Some("latest"),
        Some("root"),
        limits,
        approved,
    )
    .unwrap();
    assert_eq!(plan.len(), 1);
    assert!(matches!(
        plan[0].action(Some("dog dog")),
        Some(Action::Replace("another writer"))
    ));
    assert!(plan[0].action(Some("dog cat")).is_none());
    assert!(
        memory(&mut file, PARENT, None, Some("root"), limits, |_| false)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        memory(&mut file, PARENT, None, Some("other"), limits, approved),
        Err(Error::Unreachable)
    ));
}

#[test]
fn only_the_front_matter_stamp_may_differ() {
    let before = "---\nmodified: yesterday\n---\ntext";
    let after = "---\nmodified: today\n---\ntext";
    let mut file = Cursor::new(transcript(&[
        json!({"uuid":"root"}),
        note("one", "root", None, before),
        note("two", "one", Some(after), after),
    ]));
    let plan = memory(&mut file, PARENT, None, None, Limits::default(), approved).unwrap();
    assert!(matches!(plan[0].action(Some(before)), Some(Action::Remove)));
    assert!(
        plan[0]
            .action(Some("---\nmodified: today\n---\nmodified: today"))
            .is_none()
    );
    assert!(
        plan[0]
            .action(Some("---\nname: today\n---\ntext"))
            .is_none()
    );
}

#[test]
fn missing_foreign_cyclic_and_oversize_evidence_never_returns_a_partial_plan() {
    let limits = Limits {
        memory_bytes: 50,
        ..Limits::default()
    };
    for row in [
        json!({"uuid":"a","sessionId":CHILD}),
        json!({"uuid":"a","parentUuid":"a"}),
        json!({"uuid":"a","parentUuid":"missing"}),
        json!({"uuid":"a","toolUseResult":{"filePath":"memory/state.md","originalFile":"ooo",
            "oldString":"o","newString":"repeated replacement","replaceAll":true}}),
    ] {
        let mut input = Cursor::new(transcript(&[row, note("latest", "a", None, "valid")]));
        assert!(memory(&mut input, PARENT, None, None, limits, approved).is_err());
    }
}
