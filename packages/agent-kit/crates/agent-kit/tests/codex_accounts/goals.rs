//! Correlated goal commands and provider-driven follow-up turns.
use super::{Client, Event, Reply, Value, json, response};
use canonic_agent_kit::codex::threads::{
    Action, Call, Failure, Plan, Progress, Success,
    goals::{Budget, Decision, Goal, Notice, Receipt, Run, Update},
};

fn goal(status: &str) -> Value {
    json!({"threadId":"t","objective":"release","status":status,"tokenBudget":null,"tokensUsed":40,"timeUsedSeconds":3,"future":true})
}

fn notice(turn: &str, status: &str) -> Value {
    json!({"method":"thread/goal/updated","params":{"threadId":"t","turnId":turn,"goal":goal(status)}})
}

fn turn(method: &str, turn: &str, status: &str) -> Value {
    json!({"method":method,"params":{"threadId":"t","turn":{"id":turn,"status":status}}})
}

fn start(client: &mut Client, call: Call) -> Value {
    assert!(matches!(
        client.begin_thread(Plan::single(call)),
        Ok(Progress::Review)
    ));
    client.send_thread().expect("reviewed goal request")
}

fn finish(client: &mut Client, frame: Value) -> Result<Success, Failure> {
    let Event::Reply {
        result: Reply::Thread(Progress::Finished(report)),
        ..
    } = client.receive(frame).expect("correlated goal reply")
    else {
        panic!("expected thread reply")
    };
    report.result
}

#[test]
fn objectives_budgets_and_origins_stay_explicit_without_turn_input() {
    let mut client = Client::attached().unwrap();
    let text = "é".repeat(4000);
    let call = Call::set_goal(
        "t",
        Update {
            objective: Some(&text),
            budget: Budget::Tokens(2000),
            origin: Some("user"),
            status: Some("paused"),
        },
    )
    .unwrap();
    assert!(!call.action().read_only());
    let request = start(&mut client, call.clone());
    assert_eq!(request["method"], "thread/goal/set");
    assert_eq!(
        request["params"],
        json!({"threadId":"t","objective":text,"tokenBudget":2000,"status":"paused","origin":"user"})
    );
    let mut saved = goal("paused");
    saved["objective"] = json!(text);
    saved["tokenBudget"] = json!(2000);
    let Success::Native { body, .. } =
        finish(&mut client, response(&request, json!({"goal":saved}))).unwrap()
    else {
        panic!("missing result")
    };
    let Receipt::Current(Some(read)) = Receipt::read(&call, &body).unwrap() else {
        panic!("missing goal")
    };
    assert_eq!(
        (read.tokens, read.seconds, read.budget),
        (40, 3, Some(2000))
    );
    assert_eq!(read.raw["future"], true);
    let remove = Call::set_goal(
        "t",
        Update {
            budget: Budget::Remove,
            ..Update::default()
        },
    )
    .unwrap();
    assert_eq!(remove.params(), &json!({"threadId":"t","tokenBudget":null}));
    let resume = Call::set_goal(
        "t",
        Update {
            status: Some("active"),
            ..Update::default()
        },
    )
    .unwrap();
    assert_eq!(resume.params(), &json!({"threadId":"t","status":"active"}));
    for edit in [
        Update::default(),
        Update {
            objective: Some(" "),
            ..Update::default()
        },
        Update {
            origin: Some("external"),
            status: Some("active"),
            ..Update::default()
        },
        Update {
            objective: Some(&format!("{text}x")),
            ..Update::default()
        },
        Update {
            budget: Budget::Tokens(0),
            ..Update::default()
        },
    ] {
        assert!(Call::set_goal("t", edit).is_err());
    }
}

#[test]
fn late_reads_cannot_overwrite_newer_notifications_and_errors_are_not_absence() {
    let mut client = Client::attached().unwrap();
    let read = Call::read_goal("t").unwrap();
    let request = start(&mut client, read.clone());
    assert_eq!(request["method"], "thread/goal/get");
    let Event::Other(frame) = client.receive(notice("a", "blocked")).unwrap() else {
        panic!("expected event")
    };
    let update = Notice::parse(&frame).unwrap().unwrap();
    assert_eq!(update.turn, Some("a"));
    assert_eq!(update.goal.unwrap().status, "blocked");
    assert!(matches!(
        finish(&mut client, response(&request, json!({"goal":null}))),
        Err(Failure::Changed)
    ));
    let request = start(&mut client, read.clone());
    let mut foreign = notice("a", "active");
    foreign["params"]["threadId"] = json!("other");
    assert!(Notice::parse(&foreign).is_err());
    foreign["params"]["goal"]["threadId"] = json!("other");
    client.receive(foreign).unwrap();
    let Success::Native { body, .. } =
        finish(&mut client, response(&request, json!({"goal":null}))).unwrap()
    else {
        panic!("missing receipt")
    };
    assert!(matches!(
        Receipt::read(&read, &body),
        Ok(Receipt::Current(None))
    ));
    let request = start(&mut client, read.clone());
    assert!(matches!(
        finish(
            &mut client,
            json!({"id":request["id"],"error":{"code":-32601,"message":"private"}})
        ),
        Err(Failure::Native(Some(-32601)))
    ));
    let request = start(&mut client, read);
    assert!(client.receive(response(&request, json!({}))).is_err());
}

#[test]
fn clear_is_idempotent_and_changes_before_sending_require_fresh_review() {
    let mut client = Client::attached().unwrap();
    let call = Call::clear_goal("t", Some("user")).unwrap();
    assert!(Call::clear_goal("t", Some("other")).is_err());
    client.begin_thread(Plan::single(call.clone())).unwrap();
    let cleared = json!({"method":"thread/goal/cleared","params":{"threadId":"t"}});
    assert!(Notice::parse(&cleared).unwrap().unwrap().goal.is_none());
    client.receive(cleared).unwrap();
    assert!(client.send_thread().is_err());
    assert!(matches!(
        client.decline_thread().unwrap().result,
        Err(Failure::Changed)
    ));
    let request = start(&mut client, call.clone());
    assert_eq!(request["method"], "thread/goal/clear");
    assert_eq!(request["params"], json!({"threadId":"t","origin":"user"}));
    let Success::Native {
        action: Action::GoalClear,
        body,
    } = finish(&mut client, response(&request, json!({"cleared":false}))).unwrap()
    else {
        panic!("missing receipt")
    };
    assert!(matches!(
        Receipt::read(&call, &body),
        Ok(Receipt::Cleared(false))
    ));
}

#[test]
fn continued_turns_stay_in_one_run_and_stop_uses_the_latest_turn() {
    let mut run = Run::new("t", "a", 2).unwrap();
    run.observe(&notice("a", "active"), |_| false).unwrap();
    run.initial(None).unwrap();
    run.observe(&turn("turn/completed", "a", "completed"), |_| false)
        .unwrap();
    assert_eq!(run.decision(), Decision::Waiting);
    assert!(
        run.observe(&turn("turn/started", "a", "inProgress"), |_| true)
            .is_err()
    );
    let started = turn("turn/started", "b", "inProgress");
    assert!(run.observe(&started, |_| false).is_err());
    run.observe(&started, |id| id == "b").unwrap();
    assert_eq!(run.decision(), Decision::Running("b"));
    assert_eq!(
        run.pause().unwrap().unwrap().params(),
        &json!({"threadId":"t","status":"paused"})
    );
    assert!(!run.observe(&notice("a", "paused"), |_| false).unwrap());
    run.observe(&notice("b", "complete"), |_| false).unwrap();
    assert!(run.pause().unwrap().is_none());
    assert_eq!(run.decision(), Decision::Running("b"));
    run.observe(&turn("turn/completed", "b", "completed"), |_| false)
        .unwrap();
    assert_eq!(run.decision(), Decision::Ended("b"));
}

#[test]
fn absent_unknown_and_interrupted_goals_do_not_schedule_a_prompt() {
    let mut run = Run::new("t", "a", 2).unwrap();
    run.observe(&turn("turn/completed", "a", "completed"), |_| false)
        .unwrap();
    assert_eq!(run.decision(), Decision::Unknown);
    assert!(run.pause().is_err());
    let native = goal("active");
    assert!(Goal::read("other", &native).is_err());
    run.initial(None).unwrap();
    assert_eq!(run.decision(), Decision::Ended("a"));
    let mut retry = Run::new("t", "a", 2).unwrap();
    retry
        .initial(Some(Goal::read("t", &native).unwrap()))
        .unwrap();
    retry
        .observe(&turn("turn/completed", "a", "interrupted"), |_| false)
        .unwrap();
    assert_eq!(retry.decision(), Decision::Ended("a"));
    let mut limited = Run::new("t", "a", 1).unwrap();
    limited
        .initial(Some(Goal::read("t", &native).unwrap()))
        .unwrap();
    limited
        .observe(&turn("turn/completed", "a", "completed"), |_| false)
        .unwrap();
    assert_eq!(limited.decision(), Decision::LimitReached);
    assert!(
        limited
            .observe(&turn("turn/started", "b", "inProgress"), |_| panic!(
                "over budget"
            ))
            .is_err()
    );
}
