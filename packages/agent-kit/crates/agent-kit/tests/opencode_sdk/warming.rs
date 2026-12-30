use super::{checkpoint::ask, inventory::read, *};
use canonic_agent_kit::opencode::{
    config::{Layer, Release, Settings},
    models::Resolved,
    policy::Source,
    warming::{self, Next, Outcome, Session},
};
use serde_json::Value;
use std::fs;
use tokio::time::{sleep, timeout};

pub(super) fn timings(cases: &mut Vec<Value>, expected: &mut Vec<Option<u64>>) {
    let layer = Layer::parse(Source::Global, r#"{"warming":true}"#).unwrap();
    let settings = Settings::resolve([layer]).unwrap();
    let explicit = json!({"cache":{"explicit":{"ttl":["1h","1.5m","5m"]}}});
    for (cache, capabilities) in [
        (json!({}), json!({"cache":false})),
        (json!({}), json!({"cache":{"explicit":true}})),
        (json!({}), explicit.clone()),
        (json!({"ttl":"3m"}), explicit),
        (
            json!({"warming":{"interval":"6 minutes"},"ttl":"5m"}),
            json!({}),
        ),
    ] {
        let model = Resolved {
            provider: &Value::Null,
            model: &json!({"settings":{"cache":cache}}),
            variant: None,
            request: Value::Null,
        };
        let choice = warming::resolve_for(
            Release::V2_7_0,
            &settings,
            &model,
            &capabilities,
            Some("fixture"),
        )
        .unwrap();
        expected.push(
            choice
                .plan
                .map(|p| p.interval().as_millis().try_into().unwrap()),
        );
        cases.push(json!({"warming":{"cache":cache,"capabilities":capabilities}}));
    }
    let location = json!({"directory":"/project","workspaceID":"wrk_live"});
    let moved = |path, workspace| {
        json!({"type":"session.moved","data":{"sessionID":"ses_one",
        "location":{"directory":path,"workspaceID":workspace},"projectID":"global"}})
    };
    let capabilities = json!({"cache":{"explicit":true}});
    let model = Resolved {
        provider: &Value::Null,
        model: &json!({"settings":{"cache":{}}}),
        variant: None,
        request: Value::Null,
    };
    for event in [
        moved("/project/child/../", "wrk_live"),
        moved("/project", "wrk_else"),
        moved("/new", "wrk_live"),
        json!({"type":"session.archived","data":{"sessionID":"ses_one"}}),
        json!({"type":"session.deleted","data":{"sessionID":"ses_else"}}),
        json!({"type":"session.execution.failed","data":{"sessionID":"ses_one"}}),
        json!({"type":"session.execution.interrupted","data":{"sessionID":"ses_one"}}),
    ] {
        let plan = warming::resolve_for(
            Release::V2_7_0,
            &settings,
            &model,
            &capabilities,
            Some("fixture"),
        )
        .unwrap()
        .plan
        .unwrap();
        let due = plan.interval();
        let mut schedule = plan.schedule();
        schedule.sent(Duration::ZERO, Session::Primary);
        schedule.event("ses_one", &location, &event).unwrap();
        expected.push(
            schedule
                .begin(due, false)
                .map(|_| due.as_millis().try_into().unwrap()),
        );
        cases.push(json!({"warming":{"cache":{},"capabilities":capabilities,"location":location,"event":event}}));
    }
}

pub(super) fn configure(config: &mut Value) {
    config["warming"] =
        json!({"prompt":"warm this fixture","interval":"1 minute","duration":"2 minutes"});
    config["permissions"] = json!([{"action":"edit","resource":"*","effect":"allow"}]);
    config["experimental"] = json!({"full_codemode":false});
    let provider = &mut config["providers"]["offline"];
    provider["package"] = "@opencode/ai/providers/anthropic".into();
    let model = &mut provider["models"]["sample"];
    model["capabilities"] = json!({"tools":true});
    model["settings"] = json!({"cache":{"warming":{"interval":"500 millis"}}});
}

pub(super) async fn compare(
    host: &mut Host,
    location: &Value,
    project: &Path,
    root: &Path,
    options: &Value,
) {
    let layer = Layer::parse(
        Source::Global,
        options["config"]["content"].as_str().unwrap(),
    )
    .unwrap();
    let settings = Settings::resolve([layer]).unwrap();
    let provider = &settings.values()["providers"]["offline"];
    let model = Resolved {
        provider,
        model: &provider["models"]["sample"],
        variant: None,
        request: Value::Null,
    };
    let plan = warming::resolve_for(Release::V2_7_0, &settings, &model, &Value::Null, None)
        .unwrap()
        .plan
        .unwrap();
    let interval = plan.interval();
    assert_eq!(interval, Duration::from_millis(500));
    assert_eq!(plan.prompt(), "warm this fixture");
    let mut schedule = plan.schedule();
    let session = read(
        host,
        "session.create",
        &json!({"location":location,"title":"warming"}),
    )
    .await;
    let id = session["id"].as_str().unwrap();
    schedule.sent(Duration::ZERO, Session::Primary);
    assert_eq!(schedule.next(interval, true), Next::Busy);
    ask(host, id, "ordinary warming fixture", "ordinary result").await;
    let log = root.join("warming.log");
    timeout(Duration::from_secs(10), async {
        while fs::read_to_string(&log).unwrap().matches('\n').count() < 4 {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        let count = fs::read_to_string(&log).unwrap().lines().count();
        panic!("expected two private keep-alives, observed {count} transport events")
    });
    // A miss must end an otherwise active two-minute schedule.
    sleep(interval * 3).await;
    let calls: Vec<Value> = fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|row| serde_json::from_str(row).expect("complete observation"))
        .collect();
    let phases: Vec<_> = calls.iter().map(|v| v["phase"].as_str().unwrap()).collect();
    assert_eq!(phases, ["start", "answer", "hit", "miss"]);
    let mut now = Duration::from_millis(750);
    for (row, read) in calls[2..].iter().zip([20, 0]) {
        let ticket = schedule.begin(now, false).expect("same scheduled attempt");
        let outcome = Outcome::usage(&row["usage"]);
        assert_eq!(outcome, Outcome::Usage { read, written: 4 });
        schedule.finish(ticket, outcome).unwrap();
        now += interval;
    }
    assert_eq!(schedule.next(now, false), Next::Inactive);
    let history = read(host, "session.context", &json!({"sessionID":id})).await;
    let encoded = history.to_string();
    assert!(encoded.contains("ordinary result"));
    for forbidden in [
        "warm this fixture",
        "transient result",
        "tool_warm",
        "discard.txt",
    ] {
        assert!(!encoded.contains(forbidden));
    }
    assert!(!project.join("discard.txt").exists());
}
