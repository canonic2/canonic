use super::{Connection, Protocol, RefCell, Remote, Value, endpoint, json};
use canonic_agent_kit::dispatch::t3::{
    links::thread,
    remote::threads::{Audience, Client, Entry, Filter, Links, Page, Window, read},
};

fn client(links: Links<'_>) -> Client<'_> {
    Client {
        environment: "dev",
        current: Some("work"),
        audience: Audience::Agent,
        groups: false,
        links,
    }
}

fn detail(id: &str) -> Value {
    json!({
        "threadId":id,"projectId":"acme","title":"Réviser Straße","createdBy":"user",
        "creationSource":"desktop","status":"waiting","model":"local","providerInstanceId":"p",
        "runtimeMode":"full-access","interactionMode":"default","latestRunId":"active",
        "pinned":false,"group":{"id":"g"},"settled":false,"settledAt":null,"snoozed":false,
        "snoozedUntil":null,"waitingForInput":true,"pullRequests":[],"parentThreadId":null,
        "relationshipToParent":null,"itemCount":8,"readOnly":false
    })
}

fn row<'a>(id: &'a str, detail: Option<&'a Value>) -> Entry<'a> {
    Entry {
        id,
        project: "acme",
        title: "Réviser Straße",
        archived: false,
        subagent: false,
        settled: false,
        detail,
    }
}

#[test]
fn disappearing_details_and_a_soft_wire_limit_preserve_the_resume_index() {
    let first = detail("task:1");
    let second = detail("task:2");
    let entries = [
        row("gone", None),
        row("task:1", Some(&first)),
        row("lost", None),
        row("task:2", Some(&second)),
    ];
    let agent = client(Links::Bare);
    let filter = Filter {
        project: Some("acme"),
        title: Some("reviser strasse"),
        ..Filter::default()
    };
    let page = Page {
        bytes: 1,
        ..Page::default()
    };
    let reply = agent.list(&entries, &filter, page).unwrap();
    assert_eq!(reply["total"], 4);
    assert_eq!(reply["nextCursor"], 3);
    let a = &reply["threads"][0];
    assert_eq!(a["link"], "t3-thread://v2/dev/task:1");
    assert_eq!(a["waitingForInput"], true);
    assert_eq!(a["readOnly"], false);
    for key in [
        "projectId",
        "latestRunId",
        "settled",
        "pinned",
        "snoozed",
        "interactionMode",
        "group",
        "pullRequests",
    ] {
        assert!(a.get(key).is_none());
    }
    let next = agent
        .list(&entries, &filter, Page { cursor: 3, ..page })
        .unwrap();
    assert_eq!(next["threads"][0]["threadId"], "task:2");
    assert!(next["nextCursor"].is_null());
    let live = Filter {
        statuses: &["waiting"],
        snoozed: Some(false),
        ..filter
    };
    let reply = agent.list(&entries, &live, page).unwrap();
    assert_eq!(reply["total"], 2);
    assert_eq!(reply["nextCursor"], 1);
}

#[test]
fn only_authorized_shells_with_matching_identity_reach_the_selected_audience() {
    let first = detail("work");
    let wrong = detail("other");
    let entry = row("work", Some(&first));
    let mut session = client(Links::Hosted("https://review.example.com"));
    session.groups = true;
    session.audience = Audience::External;
    let filter = Filter::default();
    let reply = session.list(&[entry], &filter, Page::default()).unwrap();
    let external = &reply["threads"][0];
    assert_eq!(external["projectId"], "acme");
    assert_eq!(external["group"]["id"], "g");
    assert_eq!(
        external["link"],
        "https://review.example.com/threads/dev/work"
    );
    assert_eq!(external["interactionMode"], "default");
    assert_eq!(external["latestRunId"], "active");
    assert!(
        session
            .list(&[row("work", Some(&wrong))], &filter, Page::default())
            .is_err()
    );
    assert!(
        session
            .list(
                &[row("work", None), row("work", Some(&first))],
                &filter,
                Page::default()
            )
            .is_err()
    );
    let other = Filter {
        project: Some("other"),
        ..Filter::default()
    };
    assert_eq!(
        session
            .list(&[row("work", Some(&first))], &other, Page::default())
            .unwrap()["total"],
        0
    );
}

#[test]
fn first_and_final_forward_pages_retain_live_status_and_never_drop_offsets() {
    let page = json!({
        "thread":{"threadId":"work","title":"Review","itemCount":9,"status":"waiting","link":"t3-thread://v2/dev/work"},
        "hasMore":true,"nextPosition":6,
        "items":[
            {"position":5,"sourceThreadId":"work","visibility":"local","status":"completed","messageId":null,
                "commandInput":"date","commandOutput":"today","text":"$ date\ntoday"},
            {"position":6,"sourceThreadId":"other","visibility":"shared","status":"failed",
                "text":"retry","textTruncated":true,"textOffset":5}
        ]
    });
    assert_eq!(
        read(Audience::External, "work", Window::Item, page.clone()).unwrap(),
        page
    );
    assert!(read(Audience::Agent, "other", Window::Item, page.clone()).is_err());
    for (window, more, full) in [
        (Window::First, true, true),
        (Window::Before(9), true, true),
        (Window::Before(7), false, false),
        (Window::After, true, false),
        (Window::After, false, true),
        (Window::Item, false, false),
    ] {
        let mut input = page.clone();
        input["hasMore"] = more.into();
        let out = read(Audience::Agent, "work", window, input).unwrap();
        assert_eq!(out["thread"].get("status").is_some(), full);
        assert_eq!(out["thread"]["link"], page["thread"]["link"]);
        assert_eq!(
            out["items"][0],
            json!({"position":5,"commandInput":"date","commandOutput":"today"})
        );
        assert_eq!(out["items"][1], page["items"][1]);
        assert_eq!(out["nextPosition"], 6);
    }
}

fn list_reply() -> Value {
    let source = detail("work");
    client(Links::Labeled)
        .list(
            &[row("work", Some(&source))],
            &Filter::default(),
            Page::default(),
        )
        .expect("listed thread")
}

#[test]
fn labeled_links_round_trip_through_both_mcp_sessions() {
    for protocol in [Protocol::Initialize, Protocol::Discover] {
        let accepted = RefCell::new(Vec::new());
        let mut server = endpoint(&accepted);
        server.list = Some(list_reply());
        let wire = Connection::open(
            server,
            protocol,
            &json!({"name":"client","version":"1"}),
            &json!({}),
        )
        .unwrap();
        let mut remote = Remote::connect(wire).unwrap();
        let result = remote
            .call("t3_thread_list", json!({"allProjects":true}))
            .unwrap();
        let row = &result["structuredContent"]["threads"][0];
        let found = thread::mentions(row["link"].as_str().unwrap());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label.as_deref(), row["title"].as_str());
        assert_eq!(found[0].link.environment.as_deref(), Some("dev"));
        assert_eq!(found[0].link.id, "work");
    }
}
