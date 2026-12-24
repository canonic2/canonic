use super::*;
use canonic_agent_kit::opencode::{
    api::session::subagent::{Claim, Invocation, Route},
    models::Binding,
    policy::Policies,
};

fn invoke(agent: &str, session: &str, model: &str) -> Invocation {
    Invocation::parse(json!({"agent":agent,"description":"Read sample","prompt":"Only this text.","sessionID":session,"model":model})).expect("fixture invocation")
}

fn roles() -> Catalog {
    let mut roles = agents();
    roles
        .layer(&json!({"agents":{"reader":{"mode":"subagent"}}}))
        .expect("fixture role");
    roles
}

fn options(roles: &Catalog) -> Options<'_> {
    Options {
        child: "ses_new",
        message: "msg_create",
        max_depth: 1,
        agents: roles,
    }
}

fn catalog(kind: &str) -> Value {
    json!({"providers":[{"info":{"id":"lab","activation":"enabled"}}],"active":["lab"],
        "models":[{"id":"group/name","providerID":"lab","type":kind,"enabled":true,
            "variants":[{"id":"fast"},{"id":"deep"}]}]})
}

#[test]
fn an_explicit_chat_alias_and_variant_override_the_role_and_only_the_reference_is_shared() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut server = Server::new();
    let parent = server.open(&api);
    let input = invoke("helper", "", "lab/group/name#fast");
    assert_eq!(
        Invocation::schema()["properties"]["model"]["type"],
        "string"
    );
    let db = catalog("chat");
    let choice = input.selection(Binding::Anonymous).unwrap();
    let selected = choice.resolve(&db, &Policies::default()).unwrap();
    let route = Route {
        previous: None,
        selected: Some(&selected),
        delivery: Delivery::Queue,
        resume: false,
    };
    let (child, _) = input
        .dispatch(
            &parent,
            &options(&roles()),
            &route,
            |i, _| i.task().agent == "helper",
            |_| true,
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(
        child.session().info()["model"],
        json!({"providerID":"lab","id":"group/name","variant":"fast"})
    );
    assert_eq!(
        server.sent[1].body,
        Some(json!({"text":"Only this text.","delivery":"queue","resume":false,"id":"msg_create"}))
    );
}

#[test]
fn native_follow_up_switches_the_confirmed_child_and_preserves_the_model_on_later_steers() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let mut server = Server::new();
    server.current["model"]["variant"] = "persistent".into();
    let parent = server.open(&api);
    let roles = roles();
    let mut options = options(&roles);
    let mut route = Route {
        previous: None,
        selected: None,
        delivery: Delivery::Queue,
        resume: false,
    };
    invoke("reader", "", "")
        .dispatch(
            &parent,
            &options,
            &route,
            |_, _| true,
            |_| true,
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(
        server.sent[0].body.as_ref().unwrap()["model"],
        json!({"providerID":"local","id":"old"})
    );
    route.previous = Some("reader");
    route.delivery = Delivery::Steer;
    route.resume = true;
    let input = invoke("helper", "ses_new", "");
    options.message = "msg_change";
    let (child, _) = input
        .dispatch(
            &parent,
            &options,
            &route,
            |_, r| r.previous == Some("reader"),
            |c| matches!(c, Claim::Prompt(_)),
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(child.session().info()["agent"], "helper");
    assert_eq!(child.session().info()["model"]["variant"], "fast");
    assert_eq!(server.sent[2].path, "/api/session/ses_new/agent");
    assert_eq!(server.sent[3].path, "/api/session/ses_new/model");
    assert_eq!(server.sent[4].body.as_ref().unwrap()["delivery"], "steer");
    options.message = "msg_again";
    assert!(
        input
            .dispatch(
                &parent,
                &options,
                &route,
                |_, _| true,
                |_| panic!(),
                |r| server.send(r)
            )
            .is_err()
    );
    route.previous = Some("helper");
    server.child["model"]["variant"] = "selected".into();
    input
        .dispatch(
            &parent,
            &options,
            &route,
            |_, _| true,
            |_| true,
            |r| server.send(r),
        )
        .unwrap();
    assert_eq!(server.sent.len(), 6);
    assert_eq!(server.child["model"]["variant"], "selected");
    server.stale = true;
    options.message = "msg_stale";
    assert!(
        invoke("reader", "ses_new", "")
            .dispatch(
                &parent,
                &options,
                &route,
                |_, _| true,
                |_| panic!(),
                |r| server.send(r)
            )
            .is_err()
    );
    assert_eq!(server.sent.len(), 7);
    assert!(server.sent.last().unwrap().path.ends_with("/agent"));
}

#[test]
fn a_model_proposal_needs_a_matching_current_chat_selection_before_any_request() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let parent = Server::new().open(&api);
    for raw in [
        json!(null),
        json!("invalid"),
        json!("lab/model#"),
        json!({"providerID":"lab","model":"m"}),
    ] {
        assert!(
            Invocation::parse(
                json!({"agent":"reader","description":"Test","prompt":"Check","model":raw})
            )
            .is_err()
        );
    }
    let input = invoke("reader", "", "lab/group/name#fast");
    let choices = catalog("chat");
    assert!(
        invoke("reader", "", "lab/group/name#missing")
            .selection(Binding::Anonymous)
            .unwrap()
            .resolve(&choices, &Policies::default())
            .is_err()
    );
    for (kind, variant) in [
        ("chat", "deep"),
        ("image", "fast"),
        ("video", "fast"),
        ("decision", "fast"),
    ] {
        let db = catalog(kind);
        let mut choice = input.selection(Binding::Anonymous).unwrap();
        choice.variant = Some(variant);
        let selected = choice.resolve(&db, &Policies::default()).unwrap();
        let route = Route {
            previous: None,
            selected: Some(&selected),
            delivery: Delivery::Queue,
            resume: false,
        };
        assert!(
            input
                .dispatch(
                    &parent,
                    &options(&roles()),
                    &route,
                    |_, _| panic!(),
                    |_| panic!(),
                    |_| panic!()
                )
                .is_err()
        );
    }
}
