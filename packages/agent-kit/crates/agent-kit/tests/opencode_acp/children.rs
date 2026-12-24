use super::{Error, Event, Value, connected, json};
use canonic_agent_kit::opencode::acp::children::{Family, Notice, Payload, Status};

fn event(params: Value) -> Event {
    let mut client = connected();
    let mut frame = json!({"jsonrpc":"2.0","method":"opencode/session/child_update"});
    frame["params"] = params;
    client.receive(frame).expect("child notification")
}

fn status(child: &str, parent: &str, depth: u64, value: &str) -> Value {
    json!({"rootSessionId":"root","childSessionId":child,"parentSessionId":parent,
        "depth":depth,"type":"status","status":value})
}

#[test]
fn nested_status_is_bounded_and_can_resume_after_an_idle_parent() {
    assert!(Family::new(" ", 8).is_err());
    let mut family = Family::new("root", 3).unwrap();
    let child = event(status("one", "root", 1, "created"));
    let other = event(status("two", "root", 1, "running"));
    let nested = event(status("three", "one", 2, "running"));
    assert!(Notice::read(&nested).unwrap().is_some());
    assert!(matches!(family.observe(&nested), Err(Error::Scope)));
    family.observe(&child).unwrap();
    family.observe(&other).unwrap();
    family.observe(&nested).unwrap();
    for (parent, depth) in [("two", 2), ("root", 1), ("one", 3), ("missing", 2)] {
        let bad = event(status("three", parent, depth, "completed"));
        assert!(matches!(family.observe(&bad), Err(Error::Scope)));
    }
    assert_eq!(family.status("three"), Some(Status::Running));
    let overflow = event(status("four", "three", 3, "created"));
    assert!(matches!(family.observe(&overflow), Err(Error::Limit)));
    let mut failed = status("three", "one", 2, "failed");
    failed["error"] = json!({"type":"offline","message":"private detail"});
    let failed = event(failed);
    let notice = family.observe(&failed).unwrap().unwrap();
    assert!(
        matches!(notice.payload,Payload::Status{status:Status::Failed,error:Some(e)} if e["type"]=="offline")
    );
    assert_eq!(family.status("three"), Some(Status::Failed));
    for (status_name, expected) in [
        ("running", Status::Running),
        ("interrupted", Status::Interrupted),
        ("completed", Status::Completed),
    ] {
        family
            .observe(&event(status("three", "one", 2, status_name)))
            .unwrap();
        assert_eq!(family.status("three"), Some(expected));
    }
    assert_eq!(family.status("one"), Some(Status::Created));
}

#[test]
fn restored_lineage_requires_known_parents_and_preserves_a_live_status() {
    use canonic_agent_kit::opencode::acp::{Child, sessions::Listing};
    let mut family = Family::new("root", 2).unwrap();
    let row = Listing {
        session: "one",
        cwd: std::path::Path::new("project"),
        roots: vec![],
        child: Some(Child {
            id: "one",
            parent: "root",
            depth: None,
            title: None,
        }),
        raw: &Value::Null,
    };
    family.restore(&row).unwrap();
    let nested = event(status("two", "one", 2, "running"));
    family.observe(&nested).unwrap();
    family
        .observe(&event(status("one", "root", 1, "completed")))
        .unwrap();
    family.restore(&row).unwrap();
    assert_eq!(family.status("one"), Some(Status::Completed));
    assert_eq!(family.status("two"), Some(Status::Running));
    assert!(
        family
            .restore(&Listing {
                session: "different",
                ..row
            })
            .is_err()
    );
}

#[test]
fn inner_and_outer_identities_and_prefixed_tools_must_agree() {
    let mut family = Family::new("root", 1).unwrap();
    let mut params = json!({"rootSessionId":"root","childSessionId":"one","parentSessionId":"root","depth":1,
        "title":"notes","type":"update","update":{"sessionUpdate":"tool_call","toolCallId":"one:read",
            "_meta":{"opencode/child-session":{"id":"one","parentID":"root","title":"notes","depth":1}},
            "rawInput":{"file":"original"}}});
    for (path, value) in [
        ("/rootSessionId", json!("other")),
        ("/childSessionId", json!("two")),
        ("/parentSessionId", json!("other")),
        ("/depth", json!(0)),
        ("/depth", json!(2)),
        ("/title", json!("wrong")),
        ("/update/toolCallId", json!("other:read")),
        ("/update/toolCallId", json!("one:")),
        ("/update/_meta", Value::Null),
    ] {
        let mut bad = params.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(family.observe(&event(bad)).is_err());
    }
    let original = event(params.clone());
    let notice = family.observe(&original).unwrap().unwrap();
    let Payload::Update(projected) = notice.payload else {
        panic!("missing update")
    };
    assert_eq!(projected.data, params["update"]);
    assert_eq!(projected.session, "root");
    assert_eq!(family.status("one"), None);
    params["type"] = json!("status");
    params["status"] = json!("running");
    assert!(Notice::read(&event(params)).is_err());
    assert!(family.observe(&Event::Update(projected)).unwrap().is_none());
}

#[test]
fn unrelated_notifications_are_ignored_and_invalid_status_cannot_replace_a_known_child() {
    let mut family = Family::new("root", 1).unwrap();
    let mut notification = Event::Notification {
        method: "_opencode/session/child_update".into(),
        params: status("one", "root", 1, "running"),
    };
    family.observe(&notification).unwrap();
    if let Event::Notification { method, .. } = &mut notification {
        *method = "other".into();
    }
    assert!(family.observe(&notification).unwrap().is_none());
    let mut bad = status("one", "root", 1, "unknown");
    assert!(family.observe(&event(bad.clone())).is_err());
    bad["status"] = json!("completed");
    bad["error"] = json!({"message":"private"});
    assert!(matches!(family.observe(&event(bad)), Err(Error::Invalid)));
    let mut wrong = status("two", "elsewhere", 1, "created");
    wrong["rootSessionId"] = json!("elsewhere");
    assert!(matches!(family.observe(&event(wrong)), Err(Error::Scope)));
    assert_eq!(family.status("one"), Some(Status::Running));
}
