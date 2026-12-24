#![cfg(all(feature = "opencode", feature = "relay"))]

use canonic_agent_kit::{
    dispatch::workflow::{Kind, Outcome, Status, Store, Trigger},
    opencode::api::{
        Api, Response,
        automation::{
            Change, Event, Filter, Jobs,
            host::{Delivery, Plan, Schedule},
        },
    },
};
use serde_json::{Value, json};
use std::num::NonZeroU64;

#[path = "opencode_automations/cancel.rs"]
mod cancel;
#[path = "opencode_automations/code.rs"]
mod code;
#[path = "opencode_automations/lifecycle.rs"]
mod lifecycle;
#[path = "fixtures/service.rs"]
mod service;
#[path = "opencode_automations/tools.rs"]
mod tools;

const ROUTES: &[service::Route] = &[
    (
        "experimental.automation.create",
        "post",
        "/api/experimental/automation",
        "",
        true,
        200,
    ),
    (
        "experimental.automation.list",
        "get",
        "/api/experimental/automation",
        "sessionID directory",
        false,
        200,
    ),
    (
        "experimental.automation.get",
        "get",
        "/api/experimental/automation/{automationID}",
        "",
        false,
        200,
    ),
    (
        "experimental.automation.update",
        "patch",
        "/api/experimental/automation/{automationID}",
        "",
        true,
        200,
    ),
    (
        "experimental.automation.delete",
        "delete",
        "/api/experimental/automation/{automationID}",
        "",
        false,
        204,
    ),
    (
        "experimental.automation.pause",
        "post",
        "/api/experimental/automation/{automationID}/pause",
        "",
        false,
        200,
    ),
    (
        "experimental.automation.resume",
        "post",
        "/api/experimental/automation/{automationID}/resume",
        "",
        false,
        200,
    ),
    (
        "experimental.automation.run",
        "post",
        "/api/experimental/automation/{automationID}/run",
        "",
        false,
        200,
    ),
    (
        "experimental.artifacts.providers",
        "get",
        "/api/experimental/artifacts/providers",
        "location",
        false,
        200,
    ),
    (
        "experimental.artifacts.list",
        "get",
        "/api/experimental/artifacts",
        "location sessionID provider",
        false,
        200,
    ),
    (
        "experimental.artifacts.create",
        "post",
        "/api/experimental/artifacts",
        "location",
        true,
        200,
    ),
    (
        "experimental.artifacts.get",
        "get",
        "/api/experimental/artifacts/{artifactID}",
        "location",
        false,
        200,
    ),
    (
        "experimental.artifacts.update",
        "patch",
        "/api/experimental/artifacts/{artifactID}",
        "location",
        true,
        200,
    ),
    (
        "experimental.artifacts.delete",
        "delete",
        "/api/experimental/artifacts/{artifactID}",
        "location",
        false,
        204,
    ),
    (
        "experimental.artifacts.view",
        "get",
        "/api/experimental/artifacts/{artifactID}/view/*",
        "location",
        false,
        200,
    ),
    (
        "experimental.job.list",
        "get",
        "/api/experimental/job",
        "sessionID kind status descendants",
        false,
        200,
    ),
    (
        "experimental.job.cancel",
        "post",
        "/api/experimental/job/{id}/cancel",
        "quiet",
        false,
        204,
    ),
];

fn schema() -> Value {
    let mut doc = service::schema(ROUTES);
    doc["components"]["schemas"]["Automation.CreatePayload"] = json!({
        "type":"object","required":["name","action","trigger"]
    });
    doc["paths"]["/api/experimental/artifacts/{artifactID}/view/*"]["get"]["responses"]["200"]["content"] =
        json!({"application/octet-stream":{"schema":{"type":"string","format":"binary"}}});
    doc
}

fn data(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value})),
    }
}

fn local(value: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":value,"location":{"directory":"/sample"}})),
    }
}

fn done() -> Response {
    Response {
        status: 204,
        body: None,
    }
}

fn timer() -> Value {
    json!({"name":"tick","directory":"/sample",
        "trigger":{"type":"every","every":"1 second"},
        "action":{"type":"shell","command":"fixture"},"timeout":"30 seconds"})
}

#[test]
fn timer_recovery_keeps_the_original_claim_and_skipped_intervals_stay_anchored() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let schedule = Schedule::Every {
        first: 100,
        interval: NonZeroU64::new(1000).unwrap(),
    };
    let plan = Plan::new(
        &api,
        "timer",
        "1",
        timer(),
        schedule,
        None,
        |body, timing, _| body["action"]["command"] == "fixture" && timing == schedule,
    )
    .unwrap();
    assert_eq!(plan.next(None, |_, _| panic!()).unwrap(), Some(100));
    assert_eq!(plan.next(Some(1100), |_, _| panic!()).unwrap(), Some(2100));
    assert_eq!(plan.next(Some(4510), |_, _| panic!()).unwrap(), Some(5100));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = Store::new(root.clone()).unwrap();
    let fire = |s: &Store, due, now| {
        plan.deliver(
            s,
            Delivery::Timer(due),
            Value::Null,
            now,
            None,
            |_, _| panic!(),
        )
    };
    assert!(fire(&store, 100, 99).is_err());
    assert!(fire(&store, 101, 102).is_err());
    let run = fire(&store, 100, 101).unwrap();
    assert!(matches!(run.current().unwrap().kind, Kind::Shell));
    assert!(matches!(run.trigger(), Trigger::Scheduled { due_ms: 100 }));
    let mut key = String::new();
    assert!(
        store
            .execute(&run, |claim| {
                key = claim.operation_id();
                Err(canonic_agent_kit::Error::invalid("lost response"))
            })
            .is_err()
    );
    drop(store);
    let store = Store::new(root).unwrap();
    let recovered = fire(&store, 100, 105).unwrap();
    assert_eq!(recovered.operation_id(), key);
    assert_eq!(recovered.status(), &Status::Running);
    assert!(store.claim(&recovered).is_err());
    let completed = store
        .finish(&recovered, Outcome::Complete(json!({"exit":0})), 106)
        .unwrap();
    assert_eq!(completed.status(), &Status::Completed);
    assert_eq!(fire(&store, 100, 110).unwrap().outputs()[0]["exit"], 0);
}

#[test]
fn manual_delivery_never_shifts_the_calendar_and_expiry_is_exclusive() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let body = json!({"name":"scheduled","sessionID":"ses_a","expires":"in 1 hour",
        "trigger":{"type":"cron","cron":"0 12 * * *","tz":"America/Toronto"},
        "action":{"type":"prompt","prompt":"approved","to":{"subagent":"reader","model":"local/model#v"}}});
    let cron = Schedule::Cron { first: 100 };
    let plan = Plan::new(&api, "scheduled", "1", body, cron, Some(300), |_, _, _| {
        true
    })
    .unwrap();
    assert!(plan.next(Some(100), |_, last| Ok(last)).is_err());
    assert_eq!(
        plan.next(Some(100), |v, _| {
            assert_eq!(v["tz"], "America/Toronto");
            Ok(200)
        })
        .unwrap(),
        Some(200)
    );
    assert_eq!(plan.next(Some(200), |_, _| Ok(300)).unwrap(), None);
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().canonicalize().unwrap()).unwrap();
    let manual = |now| {
        plan.deliver(
            &store,
            Delivery::Manual("reviewed"),
            Value::Null,
            now,
            None,
            |_, _| panic!(),
        )
    };
    assert!(matches!(
        manual(10).unwrap().current().unwrap().kind,
        Kind::Agent
    ));
    assert_eq!(plan.next(None, |_, _| panic!()).unwrap(), Some(100));
    assert!(manual(300).is_err());
}

#[test]
fn event_projection_is_explicit_bounded_and_keeps_control_text_inside_json() {
    let data = json!({"description":"\u{200b} \n","summary":"notes\u{202e} \n new","title":"unused",
        "payload":"```\n\u{0085}\u{2028}\u{2029}","2":1.0,"1":1e-8});
    let event = Event {
        id: "id`1",
        timestamp: "2026-01-02T00:00Z",
        data: &data,
    };
    let prompt = event.opencode_prompt("`host`").unwrap();
    assert!(prompt.starts_with("`host`\n\nExternal MCP event"));
    assert_eq!(prompt.matches("```").count(), 2);
    assert!(prompt.contains(r#"{"1":1e-8,"2":1,"description":"#));
    assert!(prompt.contains(r"\u0060\u0060\u0060\n\u0085\u2028\u2029"));
    let body = prompt.split_once("```json\n").unwrap().1;
    let rendered: Value = serde_json::from_str(body.strip_suffix("\n```").unwrap()).unwrap();
    assert_eq!(rendered["id"], "id`1");
    assert_eq!(rendered["data"]["payload"], data["payload"]);
    assert_eq!(
        event.opencode_description("\t ", " docs\r ", "edit"),
        "Automation \"Unnamed\" · docs/edit: notes new"
    );
    let name = "🚀".repeat(25);
    let label = event.opencode_description(&name, "docs", "edit");
    assert!(label.contains(&format!("{}…", "🚀".repeat(23))));
    let room = 32768 - event.opencode_prompt("").unwrap().len();
    assert_eq!(
        event.opencode_prompt(&"a".repeat(room)).unwrap().len(),
        32768
    );
    assert!(event.opencode_prompt(&"é".repeat(room)).is_none());
    let invalid = Event {
        data: &Value::Null,
        ..event
    };
    assert!(invalid.opencode_prompt("host").is_none());
}

#[test]
fn event_watch_is_local_only_and_redelivery_cannot_change_state_or_origin() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let body = json!({"sessionID":"ses_a","name":"incoming",
        "trigger":{"type":"event","server":"desk","event":"updated"},
        "action":{"type":"code","code":"return input.state","args":{"user":"dev"}}});
    assert!(api.create_automation(body.clone(), |_| panic!()).is_err());
    assert!(
        Plan::new(
            &api,
            "watch",
            "1",
            body.clone(),
            Schedule::Event,
            None,
            |_, _, _| false
        )
        .is_err()
    );
    let plan = Plan::new(
        &api,
        "watch",
        "1",
        body,
        Schedule::Event,
        None,
        |_, _, _| true,
    )
    .unwrap();
    let temp = tempfile::tempdir().unwrap();
    let store = Store::new(temp.path().canonicalize().unwrap()).unwrap();
    let event = |server: &str, value| {
        plan.deliver(
            &store,
            Delivery::Event {
                server,
                event: "updated",
                key: "e1",
                data: json!({"delta":1}),
            },
            json!(value),
            5,
            None,
            |_, _| panic!(),
        )
    };
    assert!(event("other", 1).is_err());
    let run = event("desk", 1).unwrap();
    assert!(matches!(run.trigger(), Trigger::McpEvent));
    assert_eq!(run.input(), &json!({"state":1,"event":{"delta":1}}));
    assert!(event("desk", 2).is_err());
    assert!(
        plan.deliver(
            &store,
            Delivery::Manual("run"),
            Value::Null,
            6,
            None,
            |_, _| panic!()
        )
        .is_err()
    );
}

#[test]
fn sdk_changes_require_fresh_automation_details_and_the_selected_scope() {
    let scope = Filter {
        session: Some("ses_owner"),
        directory: Some("/sample"),
    };
    let mut row = timer();
    row["sessionID"] = "ses_owner".into();
    row["projectID"] = "project".into();
    row["id"] = "aut_one".into();
    row["status"] = "active".into();
    let selected = || scope.snapshot("aut_one", row.clone()).unwrap();
    assert_eq!(
        selected().change(&row, Change::Run).unwrap(),
        (
            "experimental.automation.run",
            json!({"automationID":"aut_one"})
        )
    );
    assert_eq!(
        selected()
            .change(&row, Change::Edit(json!({"timeout":false})))
            .unwrap(),
        (
            "experimental.automation.update",
            json!({"automationID":"aut_one","timeout":false})
        )
    );
    assert!(
        selected()
            .change(&row, Change::Edit(json!({"state":null})))
            .is_ok()
    );
    for edit in [
        json!({}),
        json!({"prompt":"needs an action"}),
        json!({"tz":"UTC","id":"another"}),
        json!({"automationID":"aut_two"}),
        json!({"trigger":{"type":"event"}}),
        json!(null),
    ] {
        assert!(selected().change(&row, Change::Edit(edit)).is_err());
    }
    let mut concurrent = row.clone();
    concurrent["action"]["command"] = "changed".into();
    assert!(selected().change(&concurrent, Change::Run).is_err());
    assert!(selected().remove(&concurrent).is_err());
    concurrent["running"] = "false".into();
    assert!(scope.snapshot("aut_one", concurrent.clone()).is_err());
    concurrent["running"] = false.into();
    let idle = scope.snapshot("aut_one", concurrent.clone()).unwrap();
    assert!(idle.change(&concurrent, Change::Run).is_ok());
    concurrent["running"] = true.into();
    let claimed = scope.snapshot("aut_one", concurrent.clone()).unwrap();
    assert!(claimed.change(&concurrent, Change::Run).is_err());
    concurrent["directory"] = "/elsewhere".into();
    assert!(scope.snapshot("aut_one", concurrent).is_err());
    assert!(scope.snapshot("aut_two", row).is_err());
}

#[test]
fn reopening_a_watch_checks_fresh_scope_and_delivery_progress_before_resume() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let info = json!({"id":"aut_saved", "sessionID":"ses_owner", "projectID":"p",
        "directory":"/sample","status":"paused","runCount":1,
        "trigger":{"type":"event","server":"docs","event":"updated"},
        "action":{"type":"prompt","prompt":"inspect update"}});
    let scope = Filter {
        session: Some("ses_owner"),
        directory: Some("/sample"),
    };
    let review = || scope.snapshot("aut_saved", info.clone()).unwrap();
    for (key, replacement) in [
        ("runCount", json!(2)),
        ("status", json!("active")),
        ("sessionID", json!("ses_other")),
        ("projectID", json!("q")),
        ("action", json!({"type":"prompt","prompt":"changed"})),
    ] {
        let mut changed = info.clone();
        changed[key] = replacement;
        assert!(
            review()
                .reopen(&api, |request| {
                    assert_eq!(request.method, "GET");
                    Ok(data(&changed))
                })
                .is_err()
        );
    }
    let saved = review()
        .reopen(&api, |request| {
            assert_eq!(request.path, "/api/experimental/automation/aut_saved");
            assert!(request.body.is_none());
            Ok(data(&info))
        })
        .unwrap();
    let mut active = info;
    active["status"] = "active".into();
    let resumed = saved
        .change(Change::Resume, |request| {
            assert!(request.path.ends_with("/aut_saved/resume"));
            Ok(data(&active))
        })
        .unwrap();
    assert_eq!(resumed.info(), &active);
}

#[test]
fn automation_controls_preserve_scope_and_forbid_running_paused_timers() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let mut info = timer();
    info["projectID"] = json!("project");
    info["id"] = json!("aut_1");
    info["status"] = json!("active");
    let entry = api.create_automation(timer(), |_| Ok(data(&info))).unwrap();
    assert_eq!(entry.info()["id"], "aut_1");
    let filter = Filter {
        session: None,
        directory: Some("/elsewhere"),
    };
    assert!(
        api.automations(filter, |_| Ok(data(&json!([info]))))
            .is_err()
    );
    assert!(api.automation("aut_other", |_| Ok(data(&info))).is_err());
    let mut paused = info.clone();
    paused["status"] = json!("paused");
    let suspended = entry
        .change(Change::Pause, |r| {
            assert!(r.path.ends_with("/pause"));
            Ok(data(&paused))
        })
        .unwrap();
    assert!(suspended.change(Change::Run, |_| panic!()).is_err());
    let saved = api.automation("aut_1", |_| Ok(data(&paused))).unwrap();
    let active = saved.change(Change::Resume, |_| Ok(data(&info))).unwrap();
    let edited = active
        .change(Change::Edit(json!({"timeout":false})), |r| {
            assert_eq!(r.method, "PATCH");
            assert_eq!(r.body.unwrap()["timeout"], false);
            Ok(data(&info))
        })
        .unwrap();
    let ran = edited
        .change(Change::Run, |r| {
            assert!(r.path.ends_with("/run"));
            Ok(data(&info))
        })
        .unwrap();
    ran.remove(|r| {
        assert_eq!(r.method, "DELETE");
        Ok(done())
    })
    .unwrap();
}
#[test]
fn sdk_cancellation_rechecks_the_exact_running_job_and_owner() {
    let jobs = Jobs {
        session: Some("ses_one"),
        kind: Some("shell"),
        status: Some("running"),
        descendants: false,
    };
    let row = json!({"id":"sh_1","sessionID":"ses_one","status":"running","kind":"shell","command":"example"});
    let page = json!([row]);
    assert_eq!(
        jobs.operation(),
        (
            "experimental.job.list",
            json!({"sessionID":"ses_one","kind":"shell","status":"running","descendants":false})
        )
    );
    jobs.check(&page).unwrap();
    assert_eq!(
        jobs.cancel_operation(&row, &page, true).unwrap(),
        ("experimental.job.cancel", json!({"id":"sh_1","quiet":true}))
    );
    let mut updated = row.clone();
    updated["command"] = "replaced".into();
    assert!(
        jobs.cancel_operation(&row, &json!([updated]), true)
            .is_err()
    );
    assert!(jobs.cancel_operation(&row, &json!([]), false).is_err());
    assert!(jobs.check(&json!([row, row])).is_err());
    let nested = Jobs {
        descendants: true,
        ..jobs
    };
    assert!(nested.cancel_operation(&row, &page, false).is_err());
    updated["sessionID"] = "ses_child".into();
    assert!(jobs.check(&json!([updated])).is_err());
}

#[test]
fn cancellation_uses_explicit_session_filter_and_notification_preference() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let row = json!({"id":"job","kind":"subagent","sessionID":"ses_child","status":"running","childSessionID":"ses_leaf"});
    let mut filter = Jobs {
        session: Some("ses_root"),
        status: Some("running"),
        kind: Some("subagent"),
        descendants: false,
    };
    assert!(api.jobs(filter, |_| Ok(data(&json!([row])))).is_err());
    filter.descendants = true;
    let job = api
        .jobs(filter, |request| {
            assert!(
                request
                    .query
                    .contains(&("descendants".into(), "true".into()))
            );
            Ok(data(&json!([row])))
        })
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(job.info()["childSessionID"], "ses_leaf");
    job.cancel(true, |request| {
        assert_eq!(request.path, "/api/experimental/job/job/cancel");
        assert_eq!(request.query, [("quiet".into(), "true".into())]);
        Ok(done())
    })
    .unwrap();
}

#[test]
fn publication_binds_the_exact_audience_and_replacements_cannot_switch_identity() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope=api.location(None,|_|Ok(Response{status:200,body:Some(json!({
        "directory":"/sample","project":{"id":"p","directory":"/sample","canonical":"/sample"}
    }))})).unwrap();
    let providers = scope
        .artifact_providers(|_| {
            Ok(local(&json!([{
                "id":"demo","audiences":["private"],"capabilities":["static"]
            }])))
        })
        .unwrap();
    let info = json!({"id":"art_1","provider":"demo","visibility":"private","url":"https://example.com/view"});
    let mut body =
        json!({"provider":"demo","visibility":"public","title":"demo","files":{"index.html":"hi"}});
    assert!(
        providers
            .create(body.clone(), |_, _| panic!(), |_| panic!())
            .is_err()
    );
    body["visibility"] = json!("private");
    assert!(
        providers
            .create(body.clone(), |_, _| false, |_| panic!())
            .is_err()
    );
    let entry = providers
        .create(body, |p, b| p["id"] == b["provider"], |_| Ok(local(&info)))
        .unwrap();
    assert_eq!(entry.info()["id"], "art_1");
    assert!(entry.view("../index.html").is_err());
    assert_eq!(
        entry.view("index.html").unwrap().path,
        "/api/experimental/artifacts/art_1/view/index.html"
    );
    let content = entry
        .content(|_| {
            Ok(local(&json!({"info":info,"files":{"index.html":"hi"},
        "omitted":{"large.txt":8192},"source":"snapshot"})))
        })
        .unwrap();
    assert_eq!(content["omitted"]["large.txt"], 8192);
    let mut different = info.clone();
    different["url"] = json!("https://example.com/other");
    assert!(
        entry
            .replace(
                json!({"files":{"index.html":"bye"}}),
                |_, _| true,
                |_| Ok(local(&different))
            )
            .is_err()
    );
    let saved = scope
        .artifacts(None, Some("demo"), |_| Ok(local(&json!([info]))))
        .unwrap()
        .pop()
        .unwrap();
    saved.remove(|_| Ok(done())).unwrap();
}
