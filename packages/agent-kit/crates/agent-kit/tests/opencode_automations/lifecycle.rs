use super::{Api, Delivery, Plan, Schedule, Store, Value, json, schema};
use canonic_agent_kit::opencode::api::{
    Error,
    automation::lifecycle::{
        Admission, Completion, Edit, Expiry, Failures, Outcome, Record, Source, Status, Target,
    },
};

const NATIVE: Expiry = Expiry::OPENCODE;
fn info() -> Value {
    json!({
        "id":"aut_watch","projectID":"project","sessionID":"ses_actor","directory":"/project",
        "name":"alert","tz":"UTC","trigger":{"type":"at","at":"in 5 minutes"},"nextDueAt":100,
        "action":{"type":"prompt","prompt":"check","to":{"session":"ses_actor"}},"state":5
    })
}
fn owner() -> Value {
    json!({"id":"ses_actor","projectID":"project","location":{"directory":"/project"},"permissions":[]})
}
fn none(_: &Value, _: &str, _: u64, _: u64) -> Result<u64, Error> {
    panic!()
}

#[test]
fn strict_and_native_expiry_apply_to_both_admission_and_the_durable_claim() {
    let mut timer = info();
    timer["expires"] = 100.into();
    assert!(Record::new(&timer, None, 1, Expiry::Exclusive).is_err());
    let row = Record::new(&timer, None, 1, NATIVE).unwrap();
    assert!(row.claim(Source::Scheduled, 99, NATIVE).is_none());
    assert!(row.claim(Source::Scheduled, 100, NATIVE).is_some());
    assert!(row.claim(Source::Scheduled, 60_099, NATIVE).is_some());
    assert!(row.claim(Source::Scheduled, 60_100, NATIVE).is_none());
    let done = row.expire(60_100, NATIVE).unwrap();
    assert_eq!(done.status(), Status::Done);
    assert_eq!(done.row().unwrap()["last_outcome"], "expired");
    assert_eq!(done.next_due(), None);
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let body = json!({"name":"test","sessionID":"ses_actor","action":{"type":"code","code":"return {}"},
                      "trigger":timer["trigger"],"expires":"in 5 minutes"});
    let plan = Plan::new(
        &api,
        "auto",
        "v1",
        body,
        Schedule::Once { at: 100 },
        Some(100),
        |_, _, _| true,
    )
    .unwrap();
    assert_eq!(plan.next(None, |_, _| panic!()).unwrap(), None);
    let plan = plan.with_expiry(NATIVE);
    assert_eq!(plan.next(None, |_, _| panic!()).unwrap(), Some(100));
    let root = tempfile::tempdir().unwrap();
    let store = Store::new(root.path().canonicalize().unwrap()).unwrap();
    let admit = |when| {
        plan.deliver(
            &store,
            Delivery::Timer(100),
            Value::Null,
            when,
            None,
            |_, _| panic!(),
        )
    };
    assert!(admit(60_100).is_err());
    assert!(admit(101).is_ok());
}

#[test]
fn settling_preserves_a_changed_trigger_and_explicitly_replaced_state() {
    let timer = Record::new(&info(), None, 1, NATIVE).unwrap();
    let claim = timer.claim(Source::Scheduled, 100, NATIVE).unwrap();
    let paused = timer.pause(101, None).unwrap();
    assert!(
        paused
            .settle(&claim, Completion::default(), 102, &mut none)
            .is_err()
    );
    let mut changed = info();
    changed["trigger"] = json!({"type":"cron","cron":"0 0 * * *"});
    changed["nextDueAt"] = 400.into();
    changed["state"] = Value::Null;
    let replacement = Record::new(&changed, None, 101, NATIVE).unwrap();
    let updated = paused
        .edit(
            &replacement,
            Edit {
                state: true,
                expiry: false,
            },
            101,
            NATIVE,
        )
        .unwrap();
    let committed = updated
        .settle(
            &claim,
            Completion {
                ran: Some(100),
                updated: Some(102),
                state: Some(json!(7)),
                done: true,
                failures: Some(Failures::Reset),
                outcome: Some(Outcome::Fired),
                ..Completion::default()
            },
            102,
            &mut none,
        )
        .unwrap();
    assert_eq!(committed.state(), &Value::Null);
    assert_eq!(committed.count(), 1);
    assert_eq!(committed.status(), Status::Paused);
    assert_eq!(committed.next_due(), Some(400));
    assert!(
        committed
            .settle(&claim, Completion::default(), 105, &mut none)
            .is_err()
    );
    assert!(committed.note(1, 106, Outcome::Failed, None).is_none());
    assert!(
        committed
            .resume(551, NATIVE, &mut |_, _, _, now| Ok(now))
            .is_err()
    );
    let resumed = committed
        .resume(551, NATIVE, &mut |trigger, zone, phase, now| {
            assert_eq!(trigger["type"], "cron");
            assert_eq!((zone, phase, now), ("UTC", 400, 551));
            Ok(700)
        })
        .unwrap();
    assert_eq!(resumed.next_due(), Some(700));
    assert!(resumed.note(0, 552, Outcome::Failed, None).is_none());
}

#[test]
fn position_only_updates_survive_restart_but_disabled_watches_reset_replay() {
    let mut source = info();
    source.as_object_mut().unwrap().remove("nextDueAt");
    source["trigger"] = json!({"type":"event","server":"local","event":"changed"});
    let active = Record::new(&source, Some("build"), 1, NATIVE).unwrap();
    let event = || Source::Event {
        cursor: Some("c1".into()),
    };
    let ticket = active.claim(event(), 2, NATIVE).unwrap();
    let advanced = active
        .settle(&ticket, Completion::default(), 3, &mut none)
        .unwrap();
    let reopened = Record::restore(advanced.row().unwrap()).unwrap();
    assert_eq!(reopened.count(), 0);
    assert_eq!(reopened.watch(&owner(), "build").unwrap(), Some("c1"));
    assert!(reopened.watch(&owner(), "other").is_err());
    let mut moved = owner();
    moved["location"]["directory"] = "/new".into();
    assert!(reopened.watch(&moved, "build").is_err());
    assert!(
        reopened
            .settle(&ticket, Completion::default(), 4, &mut none)
            .is_err()
    );
    let deferred = reopened.defer(0, 5, 15).unwrap();
    assert!(deferred.claim(event(), 14, NATIVE).is_none());
    assert!(deferred.claim(event(), 15, NATIVE).is_some());
    assert_eq!(deferred.watch(&owner(), "build").unwrap(), None);
    let mut malformed = deferred.row().unwrap();
    malformed["next_due_at"] = 9.into();
    assert!(Record::restore(malformed).is_err());
}

#[test]
fn manual_prompt_admission_uses_stable_identity_and_coalesces_pending_input() {
    let row = Record::new(&info(), None, 1, NATIVE).unwrap();
    let ticket = row.claim(Source::Manual, 10, NATIVE).unwrap();
    let Admission::Submit(request) = ticket
        .prompt(Target::Session(&owner()), "exact", None, &[], 60_000)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(request["id"], "msg_aut_watch_1");
    assert_eq!(request["text"], "exact");
    assert_eq!(
        request["metadata"]["automation"],
        json!({"id":"aut_watch","name":"alert",
        "trigger":"manual","run":1,"dueAt":10,"late":false})
    );
    let delivered = row
        .settle(
            &ticket,
            Completion {
                ran: Some(10),
                message: Some("msg_aut_watch_1".into()),
                ..Completion::default()
            },
            11,
            &mut none,
        )
        .unwrap();
    let next = delivered.claim(Source::Scheduled, 100, NATIVE).unwrap();
    let inbox = [request];
    let mut target = owner();
    assert!(matches!(
        next.prompt(Target::Session(&target), "again", None, &inbox, 60_000)
            .unwrap(),
        Admission::Pending { wake: true }
    ));
    target["revert"] = json!({"messageID":"msg_old"});
    assert!(matches!(
        next.prompt(Target::Session(&target), "again", None, &inbox, 60_000)
            .unwrap(),
        Admission::Pending { wake: false }
    ));
    target["projectID"] = "other".into();
    assert!(
        next.prompt(Target::Session(&target), "again", None, &[], 60_000)
            .is_err()
    );
}

#[test]
fn relocating_a_stored_schedule_invalidates_an_earlier_claim_without_resetting_history() {
    use canonic_agent_kit::opencode::api::session::Move;
    let timer = Record::new(&info(), None, 1, NATIVE).unwrap();
    let claim = timer.claim(Source::Manual, 2, NATIVE).unwrap();
    let event = json!({"type":"session.moved","data":{"sessionID":"ses_actor","projectID":"destination",
        "location":{"directory":"/new"}}});
    let moved = timer.relocate(&Move::from_event(&event).unwrap()).unwrap();
    let mut expected = timer.info(false);
    expected["directory"] = "/new".into();
    expected["projectID"] = "destination".into();
    assert_eq!(moved.info(false), expected);
    assert!(
        moved
            .settle(&claim, Completion::default(), 3, &mut none)
            .is_err()
    );
}

#[test]
fn adopting_a_previous_run_child_requires_the_exact_authority_and_model() {
    let mut source = info();
    source["action"]["to"] = json!({"subagent":"review","model":"p/m"});
    let row = Record::new(&source, None, 1, NATIVE).unwrap();
    let claim = row.claim(Source::Scheduled, 100, NATIVE).unwrap();
    assert_eq!(claim.child_id(), "ses_aut_watch_1");
    let parent = owner();
    let expected = json!({"providerID":"p","id":"m"});
    let mut child = parent.clone();
    child["id"] = claim.child_id().into();
    child["agent"] = "review".into();
    child["parentID"] = "ses_actor".into();
    child["model"] = json!({"providerID":"p","id":"m","variant":"default"});
    let send = |child: &Value| {
        claim.prompt(
            Target::Child {
                creator: &parent,
                child,
                agent: "review",
                model: Some(&expected),
            },
            "check",
            None,
            &[],
            60_000,
        )
    };
    assert!(matches!(send(&child).unwrap(), Admission::Submit(_)));
    for key in [
        "projectID",
        "id",
        "parentID",
        "permissions",
        "location",
        "agent",
        "model",
    ] {
        let mut wrong = child.clone();
        wrong[key] = Value::Null;
        assert!(send(&wrong).is_err());
    }
}
