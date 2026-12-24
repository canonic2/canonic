#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    api::session::Input,
    mentions::{Pick, Target, expand, reopen},
};
use serde_json::{Value, json};

fn model(offset: usize) -> Pick {
    Pick {
        offset,
        target: Target::Model {
            provider: "acme".into(),
            id: "text-2".into(),
            name: "Fast".into(),
        },
    }
}

fn project(offset: usize) -> Pick {
    Pick {
        offset,
        target: Target::Project {
            id: "proj".into(),
            name: "Lab".into(),
            directory: "/work/tree".into(),
        },
    }
}

fn draft() -> Value {
    json!({
        "id":"msg_review","delivery":"queue","resume":false,
        "text":"💡 @Lab @Fast @x @y @z",
        "metadata":{"application":"test","comments":[{"note":"stay"}]},
        "files":[{"uri":"file:///x","mention":{"start":14,"end":16,"text":"@x"}}],
        "skills":[{"id":"y","mention":{"start":17,"end":19,"text":"@y"}}],
        "agents":[{"name":"z","mention":{"start":20,"end":22,"text":"@z"}}]
    })
}

#[test]
fn selected_identities_survive_delivery_and_edits_without_retargeting_other_mentions() {
    let original = draft();
    let body = expand(original.clone(), vec![model(8), project(3)]).unwrap();
    assert_eq!(
        body["text"],
        "💡 @project:Lab (/work/tree) @acme/text-2 @x @y @z"
    );
    assert_eq!(body["metadata"]["displayText"], original["text"]);
    assert_eq!(
        body["metadata"]["comments"],
        original["metadata"]["comments"]
    );
    assert_eq!(body["metadata"]["application"], "test");
    assert_eq!(
        body["metadata"]["catalogMentions"],
        json!([
            {"start":3,"displayStart":3,"target":{"type":"project","id":"proj","name":"Lab","directory":"/work/tree"}},
            {"start":29,"displayStart":8,"target":{"type":"model","id":"text-2","name":"Fast","provider":"acme"}}
        ])
    );
    for (name, at) in [("files", 42), ("skills", 45), ("agents", 48)] {
        assert_eq!(body[name][0]["mention"]["start"], at);
        assert_eq!(body[name][0]["mention"]["end"], at + 2);
    }
    let (method, request, _) = Input::User
        .admit("ses_test", body.clone(), |_| true)
        .unwrap();
    assert_eq!(method, "session.prompt");
    assert_eq!(request["text"], body["text"]);
    assert!(request.get("model").is_none());
    let (mut edited, picks) = reopen(body.clone()).unwrap();
    assert_eq!(edited["text"], original["text"]);
    assert_eq!(edited["files"], original["files"]);
    assert!(picks == [project(3), model(8)]);
    assert_eq!(expand(edited.clone(), picks).unwrap(), body);
    edited["text"] = json!("💡 @Lab @Fast @x @y @z later");
    let next = expand(edited, vec![model(8)]).unwrap();
    assert_eq!(next["text"], "💡 @Lab @acme/text-2 @x @y @z later");
    assert_eq!(next["files"][0]["mention"]["start"], 21);
    assert_eq!(
        next["metadata"]["catalogMentions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn an_unselected_label_is_literal_and_offsets_distinguish_repeated_names() {
    let raw = json!({"text":"@Fast, @Fast"});
    assert_eq!(expand(raw.clone(), vec![]).unwrap(), raw);
    let body = expand(raw, vec![model(7)]).unwrap();
    assert_eq!(body["text"], "@Fast, @acme/text-2");
    assert_eq!(body["metadata"]["attachments"], json!([]));
    assert!(body.get("files").is_none());
    assert!(body.get("agents").is_none());
    let (restored, picks) = reopen(body).unwrap();
    assert_eq!(restored["text"], "@Fast, @Fast");
    assert!(picks == [model(7)]);
}

#[test]
fn malformed_edits_and_stale_queue_metadata_never_change_the_draft() {
    for picks in [
        vec![project(1)],
        vec![model(3)],
        vec![model(8), model(8)],
        vec![model(usize::MAX)],
    ] {
        assert!(expand(draft(), picks).is_err());
    }
    let mut source = draft();
    source["files"][0]["mention"] = json!({"text":"@Lab","start":3,"end":7});
    assert!(expand(source, vec![project(3)]).is_err());
    let body = expand(draft(), vec![project(3), model(8)]).unwrap();
    assert!(expand(body.clone(), vec![project(3)]).is_err());
    assert!(expand(body.clone(), vec![]).is_err());
    for (key, replacement) in [
        ("/text", json!("changed")),
        ("/metadata/displayText", json!("changed")),
        (
            "/metadata/catalogMentions/0/target/directory",
            json!("/other"),
        ),
        (
            "/metadata/catalogMentions/1/target/provider",
            json!("other"),
        ),
        ("/metadata/catalogMentions/1/displayStart", json!(7)),
        ("/metadata/catalogMentions/1/start", json!(3)),
        ("/skills/0/mention/end", json!(46)),
    ] {
        let mut changed = body.clone();
        *changed.pointer_mut(key).unwrap() = replacement;
        assert!(reopen(changed).is_err(), "{key}");
    }
}
