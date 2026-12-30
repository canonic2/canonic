use super::{Value, json};
use canonic_agent_kit::opencode::api::{
    Error,
    automation::tools::{self, Call, Host, Receipt, Tool},
};

const ACTOR: &str = "ses_caller";
fn session() -> Value {
    json!({"id":ACTOR,"projectID":"project","location":{"directory":"/project"}})
}
fn record() -> Value {
    json!({"id":"aut_item","sessionID":"ses_creator","projectID":"project","directory":"/other-worktree",
        "name":"daily","trigger":{"type":"cron","cron":"0 0 * * *"},"tz":"Asia/Tokyo","runCount":1,
        "action":{"type":"shell","command":"pwd"},"nextDueAt":12,"state":null,
        "lastRunAt":10,"expires":20,"lastOutcome":"fired","status":"active","running":true,
        "time":{"created":1,"updated":10},"internal":"never display"})
}
fn bind<'a>(owner: &'a Value, name: &str, input: Value) -> Result<Call<'a>, Error> {
    Call::bind(ACTOR, owner, name, input, true, |project, key| {
        assert_eq!((project, key), ("project", "aut_item"));
        Ok(record())
    })
}

#[test]
fn create_injects_only_the_authenticated_session_and_keeps_event_watches_local() {
    let owner = session();
    let mut request = json!({"name":"notify","trigger":{"type":"event","server":"dev","event":"update","args":{"repo":"demo"}},
                      "action":{"type":"code","code":"return {done:true}","args":[true]}});
    let call = bind(&owner, "automation_create", request.clone()).unwrap();
    assert_eq!(call.input()["sessionID"], ACTOR);
    assert!(call.sdk(&owner, None, true).is_err());
    assert_eq!(call.input()["action"], request["action"]);
    request["trigger"] = json!({"type":"at","at":"in 10 minutes"});
    request["action"] = json!({"type":"prompt","prompt":"unchanged"});
    let call = bind(&owner, "automation.create", request.clone()).unwrap();
    let (operation, fields) = call.sdk(&owner, None, true).unwrap();
    assert_eq!(operation, "experimental.automation.create");
    assert_eq!(fields["action"], request["action"]);
    assert_eq!(fields["sessionID"], ACTOR);
    for key in ["sessionID", "directory", "projectID", "id"] {
        let mut forged = request.clone();
        forged[key] = "ses_other".into();
        assert!(bind(&owner, "automation_create", forged).is_err());
    }
    for target in [
        json!({"session":ACTOR,"subagent":"agent"}),
        json!({"subagent":"agent","model":"model"}),
        json!({"session":ACTOR,"model":"p/m"}),
    ] {
        request["action"]["to"] = target;
        assert!(bind(&owner, "automation_create", request.clone()).is_err());
    }
    assert!(
        call.output(Receipt::Saved(record()), |_, _| panic!())
            .is_err()
    );
}

#[test]
fn reviewed_changes_refuse_moved_callers_stale_records_and_untrusted_receipts() {
    let owner = session();
    let input = json!({"id":"aut_item","state":null,"expires":false});
    let call = bind(&owner, "automation.update", input.clone()).unwrap();
    let mut newer = record();
    newer["time"]["updated"] = 11.into();
    let mut moved = owner.clone();
    moved["location"]["directory"] = "/new".into();
    assert!(call.sdk(&moved, Some(&record()), true).is_err());
    assert!(call.sdk(&owner, Some(&newer), true).is_err());
    assert!(call.sdk(&owner, Some(&record()), false).is_err());
    let (op, body) = call.sdk(&owner, Some(&record()), true).unwrap();
    assert_eq!(op, "experimental.automation.update");
    assert_eq!(
        body,
        json!({"automationID":"aut_item","state":null,"expires":false})
    );
    newer["sessionID"] = ACTOR.into();
    assert!(call.output(Receipt::Saved(newer), |_, _| panic!()).is_err());
    for invalid in [
        json!({"id":"aut_item"}),
        json!({"id":"aut_item","prompt":"oops"}),
        json!({"id":"aut_item","expires":true}),
        json!({"name":"rename"}),
    ] {
        assert!(bind(&owner, "automation_update", invalid).is_err());
    }
    let name = "automation.update";
    assert!(Call::bind(ACTOR, &owner, name, input.clone(), false, |_, _| panic!()).is_err());
    let mut foreign = record();
    foreign["projectID"] = "elsewhere".into();
    assert!(Call::bind(ACTOR, &owner, name, input, true, |_, _| Ok(foreign)).is_err());
}

#[test]
fn only_the_project_view_and_local_dates_reach_the_tool() {
    let owner = session();
    let list = || bind(&owner, "automation_list", json!({})).unwrap();
    assert!(list().sdk(&owner, None, true).is_err());
    let reply = |rows| Receipt::Listed {
        now: "2024-01-01T00:00:00.000Z".into(),
        rows,
    };
    let output = list()
        .output(reply(vec![record()]), |tz, at| Ok(format!("{tz} {at}")))
        .unwrap();
    let row = &output["automations"][0];
    assert_eq!(row["sessionID"], "ses_creator");
    assert_eq!(row["nextDueAt"], "Asia/Tokyo 12");
    assert_eq!(row["lastRunAt"], "Asia/Tokyo 10");
    assert_eq!(row["expires"], "Asia/Tokyo 20");
    assert_eq!(row.get("state"), Some(&Value::Null));
    for key in ["directory", "projectID", "time", "running", "internal"] {
        assert!(row.get(key).is_none());
    }
    let mut foreign = record();
    foreign["projectID"] = "other".into();
    for rows in [vec![record(), record()], vec![foreign]] {
        assert!(
            list()
                .output(reply(rows), |_, _| Ok(String::new()))
                .is_err()
        );
    }
}

struct Local {
    row: Value,
    race: bool,
    saved: bool,
}
impl Host for Local {
    fn caller(&mut self, id: &str) -> Result<(Value, bool), Error> {
        assert_eq!(id, ACTOR);
        Ok((session(), true))
    }
    fn get(&mut self, project: &str, id: &str) -> Result<Value, Error> {
        assert_eq!((project, id), ("project", "aut_item"));
        Ok(self.row.clone())
    }
    fn approve(&mut self, call: &Call<'_>) -> Result<(), Error> {
        assert_eq!(call.tool(), Tool::Pause);
        assert_eq!(call.previous(), Some(&self.row));
        if self.race {
            self.row["state"] = "new".into();
        }
        Ok(())
    }
    fn invoke(&mut self, call: &Call<'_>) -> Result<Receipt, Error> {
        assert_eq!(call.session()["id"], ACTOR);
        self.saved = true;
        self.row["status"] = "paused".into();
        Ok(Receipt::Saved(self.row.clone()))
    }
}

#[test]
fn only_paused_metadata_edits_can_survive_a_missing_saved_folder() {
    let actor = session();
    let allow = |status: &str, mut input: Value| {
        input["id"] = "aut_item".into();
        let mut saved = record();
        saved["status"] = status.into();
        saved["action"] = json!({"type":"prompt","prompt":"keep","to":{"session":"ses_creator"}});
        Call::bind(ACTOR, &actor, "automation.update", input, true, |_, _| {
            Ok(saved)
        })
        .unwrap()
        .allows_missing_directory()
    };
    assert!(allow("paused", json!({"name":"new","state":null})));
    assert!(allow(
        "paused",
        json!({"action":{"type":"prompt","prompt":"keep"}})
    ));
    assert!(!allow("active", json!({"name":"new"})));
    assert!(!allow("done", json!({"state":null})));
    assert!(!allow(
        "paused",
        json!({"trigger":{"type":"at","at":"in 1 hour"}})
    ));
    assert!(!allow(
        "paused",
        json!({"action":{"type":"prompt","prompt":"keep","to":{"session":ACTOR}}})
    ));
}

#[test]
fn review_does_not_authorize_a_competing_update() {
    for race in [true, false] {
        let mut host = Local {
            row: record(),
            race,
            saved: false,
        };
        let result = tools::run(
            &mut host,
            ACTOR,
            "automation.pause",
            json!({"id":"aut_item"}),
            |_, _| Ok(String::new()),
        );
        assert_eq!(host.saved, !race);
        if race {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap()["status"], "paused");
        }
    }
}
