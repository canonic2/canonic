use canonic_agent_kit::opencode::attachments::command::{Draft, Mention, PathAttachment, Pending};
use serde_json::json;

fn draft() -> Draft {
    Draft {
        body: json!({"name":"review","text":"🦀 @one @one","delivery":"queue",
            "files":[{"name":"inline","uri":"data:,text"}],"skills":[{"id":"review"}]}),
        paths: vec![
            PathAttachment {
                path: "résumé #1?.md".into(),
                name: "one".into(),
                mime: "text/markdown".into(),
                mentions: [3, 8]
                    .map(|start| Mention {
                        start,
                        end: start + 4,
                        text: "@one".into(),
                    })
                    .into(),
            },
            PathAttachment {
                path: "/other/path".into(),
                name: "two".into(),
                mime: String::new(),
                mentions: vec![],
            },
        ],
    }
}

#[test]
fn repeated_spans_are_distinct_and_rejection_restores_both_kinds_of_file() {
    let mut slot = Some(draft());
    let expected = "file:///project/r%C3%A9sum%C3%A9%20%231%3F.md";
    let pending = Pending::take(&mut slot, "one", "/project/", |body| {
        body["files"][1]["uri"] == expected && body["files"][2]["uri"] == expected
    })
    .unwrap();
    assert!(slot.is_none());
    let body = pending.body();
    assert_eq!(body["files"][0]["uri"], "data:,text");
    assert_eq!(body["files"][1]["mention"]["start"], 3);
    assert_eq!(body["files"][2]["mention"]["end"], 12);
    assert_eq!(body["files"][1]["mime"], "text/markdown");
    assert_eq!(
        body["files"][3],
        json!({"uri":"file:///other/path","name":"two"})
    );
    assert_eq!(body["skills"][0]["id"], "review");
    assert!(body.get("metadata").is_none());
    assert!(pending.restore("one", &mut slot).is_ok());
    let restored = slot.unwrap();
    assert_eq!(restored.paths.len(), 2);
    assert_eq!(restored.body["files"].as_array().unwrap().len(), 1);
}

#[test]
fn path_grammar_belongs_to_the_destination_and_never_opens_a_local_file() {
    let mut doc = draft();
    for (root, path, expected) in [
        (
            r"C:\notes",
            r"new file\100%",
            "file:///C:/notes/new%20file/100%25",
        ),
        ("/other", r"D:\demo\file.txt", "file:///D:/demo/file.txt"),
        (
            "/other",
            r"\\demo.invalid\share\a b",
            "file://demo.invalid/share/a%20b",
        ),
        ("/other", "//[::1]/share/a", "file://[::1]/share/a"),
        ("/", "a+b", "file:///a%2Bb"),
    ] {
        path.clone_into(&mut doc.paths[0].path);
        assert_eq!(doc.command(root).unwrap()["files"][1]["uri"], expected);
    }
    for (root, path) in [
        ("relative", "file"),
        ("/", "D:relative"),
        ("/", "//user@demo.invalid/share/file"),
        ("/", "bad\0path"),
        ("/", "//%2f/private"),
    ] {
        path.clone_into(&mut doc.paths[0].path);
        assert!(doc.command(root).is_err());
    }
}

#[test]
fn invalid_or_unapproved_commands_cannot_consume_a_draft_or_overwrite_an_edit() {
    let mut slot = Some(draft());
    assert!(Pending::take(&mut slot, "one", "/demo", |_| false).is_err());
    slot.as_mut().unwrap().paths[0].mentions[0].start = 1;
    assert!(Pending::take(&mut slot, "one", "/demo", |_| panic!()).is_err());
    slot.as_mut().unwrap().paths[0].mentions[0].start = 3;
    let pending = Pending::take(&mut slot, "one", "/demo", |_| true).unwrap();
    assert!(pending.restore("two", &mut slot).is_err());
    assert!(slot.is_none());
    let pending = Pending::take(&mut Some(draft()), "one", "/demo", |_| true).unwrap();
    slot = Some(Draft {
        body: json!({"name":"new"}),
        paths: vec![],
    });
    let previous = pending.restore("one", &mut slot).err().unwrap();
    assert_eq!(slot.unwrap().body["name"], "new");
    assert_eq!(previous.body["name"], "review");
}
