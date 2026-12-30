//! Ordered T3 workflow updates, including legacy repeated full snapshots.
#![cfg(feature = "relay")]
use canonic_agent_kit::dispatch::t3::runs::{Feed, Limits, Unlisted, View};
use serde_json::{Value, json};

fn limits() -> Limits {
    Limits {
        frame_bytes: 8192,
        runs: 4,
        questions: 3,
    }
}

fn run(id: &str, minute: u8) -> Value {
    json!({
        "runId":id, "workflow":"review", "version":3, "title":"Acme", "status":"waiting",
        "startedAt":format!("2026-12-27T10:{minute:02}:00Z"), "updatedAt":"2026-12-27T10:30:00Z",
        "detail":null,"result":null,"pauses":0,"retired":false,"resumesAt":null,
        "parentRunId":null,"parentStep":null,"endedAt":null
    })
}

fn question(run: &str, name: &str) -> Value {
    json!({
        "runId":run, "name":name, "kind":"review", "askedAt":"2026-12-27T10:30:00Z",
        "request":{"title":"Publish?","choices":["yes","no"]},
        "thread":{"threadId":"acme","environmentId":"remote"}
    })
}

fn snapshot() -> Value {
    json!({
        "workflows":[{"name":"review","version":3,"triggers":[]}],
        "runs":[run("a", 20), run("b", 20), run("c", 10)],
        "questions":[question("a", "send"), question("b","send")],
        "definition":{"revision":7,"problem":"Acme has a newer invalid definition"},
        "unlisted":{"runs":10,"questions":1}
    })
}

fn changes() -> Value {
    json!({"_tag":"changed","runs":[],"removed":[],"questions":[],"closed":[]})
}

fn submit<'a>(feed: &'a mut Feed, frame: &Value) -> &'a View {
    feed.receive(&serde_json::to_vec(frame).expect("frame"))
        .expect("valid payload");
    feed.view().expect("current")
}

#[test]
fn ordered_changes_keep_registration_and_remove_only_the_named_question() {
    let mut feed = Feed::new(limits());
    let before = submit(&mut feed, &snapshot());
    assert_eq!(
        before.unlisted(),
        Unlisted {
            runs: 10,
            questions: 1
        }
    );
    let stale = before.review("a", "send").expect("open");
    let valid = before.review("b", "send").expect("other run");
    let mut delta = changes();
    let mut changed = run("a", 20);
    changed["result"] = json!({"future":true});
    delta["removed"] = json!(["c"]);
    delta["runs"] = json!([changed, run("d", 20), run("e", 20)]);
    delta["closed"] = json!([{"runId":"a","name":"send"}]);
    let mut earlier = question("unlisted", "a");
    earlier["askedAt"] = json!("2026-12-27T10:05:00Z");
    delta["questions"] = json!([question("b", "check"), earlier]);
    let current = submit(&mut feed, &delta);
    assert_eq!(current.workflows().len(), 1);
    assert_eq!(current.definition().expect("state")["revision"], 7);
    assert_eq!(current.unlisted(), Unlisted::default());
    assert_eq!(current.run("a").expect("row")["result"]["future"], true);
    assert!(current.run("c").is_none());
    assert_eq!(
        current
            .runs()
            .map(|v| v["runId"].as_str().expect("id"))
            .collect::<Vec<_>>(),
        ["d", "e", "a", "b"]
    );
    assert_eq!(
        current
            .questions()
            .map(|v| v["name"].as_str().expect("name"))
            .collect::<Vec<_>>(),
        ["a", "check", "send"]
    );
    assert!(
        feed.answer(&stale, "yes", None, |_, _| panic!("retired"))
            .is_err()
    );
    let body = feed
        .answer(&valid, "no", Some("review"), |q, out| {
            q["thread"]["environmentId"] == "remote" && out["choice"] == "no"
        })
        .expect("reviewed");
    assert_eq!(
        body,
        json!({"runId":"b","name":"send","choice":"no","reason":"review"})
    );
    assert!(feed.answer(&valid, "no", None, |_, _| true).is_err());
}

#[test]
fn scope_replacement_and_repetition_never_authorize_an_answer() {
    let mut feed = Feed::new(limits());
    let old = submit(&mut feed, &snapshot())
        .review("a", "send")
        .expect("open");
    let mut other = Feed::new(limits());
    submit(&mut other, &snapshot());
    assert!(
        other
            .answer(&old, "yes", None, |_, _| panic!("foreign"))
            .is_err()
    );

    let mut delta = changes();
    let mut updated = question("a", "send");
    updated["request"]["title"] = json!("Replace?");
    delta["questions"] = json!([updated]);
    let next = submit(&mut feed, &delta)
        .review("a", "send")
        .expect("revised");
    assert!(
        feed.answer(&old, "yes", None, |_, _| panic!("obsolete"))
            .is_err()
    );
    assert!(feed.answer(&next, "yes", None, |_, _| false).is_err());
    let body = feed
        .answer(&next, "yes", None, |row, _| {
            row["request"]["title"] == "Replace?"
        })
        .expect("ok");
    assert!(body.get("reason").is_none());
    assert!(submit(&mut feed, &delta).review("a", "send").is_none());
    let latest = submit(&mut feed, &snapshot());
    assert!(latest.review("a", "send").is_none());
    assert_eq!(latest.questions().len(), 2);

    delta["closed"] = json!([{"runId":"a","name":"send"}]);
    let reopened = submit(&mut feed, &delta)
        .review("a", "send")
        .expect("reopened");
    assert!(feed.answer(&next, "yes", None, |_, _| true).is_err());
    assert!(feed.answer(&reopened, "no", None, |_, _| true).is_ok());
}

#[test]
fn loss_corruption_or_capacity_invalidates_the_view_until_a_fresh_snapshot() {
    let mut feed = Feed::new(limits());
    let delta = serde_json::to_vec(&changes()).expect("delta");
    assert!(feed.receive(&delta).is_err());
    let mut duplicate = changes();
    duplicate["runs"] = json!([run("d", 5), run("d", 5)]);
    let mut excess = changes();
    excess["runs"] = json!([run("d", 5), run("e", 6)]);
    let mut missing = changes();
    missing["removed"] = json!(["a"]);
    missing["questions"] = json!([{"runId":"private"}]);
    for value in [
        duplicate,
        excess,
        missing,
        json!({"_tag":"next"}),
        json!("x".repeat(8192)),
    ] {
        let selected = submit(&mut feed, &snapshot())
            .review("a", "send")
            .expect("review");
        let error = feed
            .receive(&serde_json::to_vec(&value).expect("payload"))
            .expect_err("invalidated");
        assert!(!error.to_string().contains("private"));
        assert!(feed.view().is_none());
        assert!(feed.receive(&delta).is_err());
        submit(&mut feed, &snapshot());
        assert!(
            feed.answer(&selected, "yes", None, |_, _| panic!("lost"))
                .is_err()
        );
    }
}

#[test]
fn detailed_choices_and_reasons_are_checked_before_seeking_approval() {
    let mut feed = Feed::new(limits());
    let mut frame = snapshot();
    frame["questions"][0]["request"]["choices"] = json!([
        "no", {"value":"yes","description":"Publish now","requireReason":true}
    ]);
    let review = submit(&mut feed, &frame).review("a", "send").expect("open");
    for (choice, reason) in [("absent", Some("why")), ("yes", None), ("yes", Some("\t"))] {
        assert!(
            feed.answer(&review, choice, reason, |_, _| panic!("invalid"))
                .is_err()
        );
    }
    let body = feed
        .answer(&review, "yes", Some("reviewed"), |_, _| true)
        .expect("accepted");
    assert_eq!(body["reason"], "reviewed");
    frame["questions"][1]["request"]["choices"] =
        json!(["no", {"value":"no","requireReason":true}]);
    let ambiguous = submit(&mut feed, &frame).review("b", "send").expect("open");
    assert!(
        feed.answer(&ambiguous, "no", Some("reason"), |_, _| panic!("duplicate"))
            .is_err()
    );
}

#[test]
fn rotations_do_not_consume_a_lifetime_quota() {
    let mut feed = Feed::new(Limits {
        runs: 1,
        ..limits()
    });
    let mut initial = snapshot();
    initial["runs"] = json!([run("0", 0)]);
    submit(&mut feed, &initial);
    for n in 1..=1000 {
        let mut delta = changes();
        delta["removed"] = json!([(n - 1).to_string()]);
        delta["runs"] = json!([run(&n.to_string(), 1)]);
        let view = submit(&mut feed, &delta);
        assert_eq!(view.runs().len(), 1);
        assert!(view.run(&n.to_string()).is_some());
    }
}
