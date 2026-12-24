use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::automation::{
    Change, Filter,
    tools::{Call, Receipt},
};
use serde_json::Value;

pub(super) async fn change(
    host: &mut Host,
    filter: Filter<'_>,
    current: Value,
    action: Change,
) -> Value {
    let id = current["id"].as_str().unwrap().to_owned();
    let review = filter.snapshot(&id, current).unwrap();
    let key = json!({"automationID":id});
    let latest = read(host, "experimental.automation.get", &key).await;
    let (op, fields) = review.change(&latest, action).unwrap();
    let result = read(host, op, &fields).await;
    assert!(result["id"] == id && result["projectID"] == latest["projectID"]);
    assert!(filter.snapshot(&id, result.clone()).is_ok());
    result
}

pub(super) async fn compare(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
) {
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let create = json!({"title":"timer","location":{"directory":project}});
    let info = read(&mut host, "session.create", &create).await;
    let session = info["id"].as_str().unwrap();
    let scope = Filter {
        session: Some(session),
        directory: Some(project.to_str().unwrap()),
    };
    let plan = json!({
        "name":"sample",
        "trigger":{"type":"every","every":"2 hours","tz":"UTC"},
        "action":{"type":"prompt","prompt":"timer fixture question","to":{"session":session}},
        "state":{"marker":1}
    });
    let current = read(&mut host, "session.get", &json!({"sessionID":session})).await;
    let bound = Call::bind(
        session,
        &current,
        "automation_create",
        plan,
        true,
        |_, _| panic!(),
    )
    .unwrap();
    let fresh = read(&mut host, "session.get", &json!({"sessionID":session})).await;
    let (operation, input) = bound.sdk(&fresh, None, true).unwrap();
    let timer = read(&mut host, operation, &input).await;
    assert_eq!(timer["sessionID"], session);
    let id = timer["id"].as_str().unwrap().to_owned();
    assert!(timer["projectID"] == info["projectID"] && timer["runCount"] == 0);
    let paused = change(&mut host, scope, timer, Change::Pause).await;
    assert!(paused["status"] == "paused");
    let snapshot = scope.snapshot(&id, paused.clone()).unwrap();
    assert!(snapshot.change(&paused, Change::Run).is_err());
    let rename = Change::Edit(json!({"name":"reviewed"}));
    let edited = change(&mut host, scope, paused, rename).await;
    assert!(edited["name"] == "reviewed");
    let ready = change(&mut host, scope, edited, Change::Resume).await;
    assert!(ready["status"] == "active" && ready["nextDueAt"].is_number());
    let fired = change(&mut host, scope, ready, Change::Run).await;
    assert!(fired["runCount"] == 1 && fired["lastOutcome"] == "fired");
    let owner = json!({"sessionID":session});
    offline_call(&mut host, "experimental.session.wait", &owner).await;
    host.close().await.unwrap();

    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let rows = read(&mut host, "experimental.automation.list", &owner).await;
    assert!(rows.as_array().unwrap().len() == 1);
    let entry = scope.snapshot(&id, rows[0].clone()).unwrap();
    assert!(entry.info()["runCount"] == 1 && entry.info()["state"]["marker"] == 1);
    let page = read(&mut host, "session.message.list", &owner).await;
    let messages = page["data"].as_array().unwrap();
    let deliveries: Vec<_> = messages
        .iter()
        .filter(|item| item["metadata"]["automation"]["id"] == id)
        .collect();
    assert!(deliveries.len() == 1);
    let message = deliveries[0];
    assert!(message["type"] == "synthetic" && message["text"] == "timer fixture question");
    assert!(message["metadata"]["automation"]["trigger"] == "manual");
    assert!(messages.iter().any(|item| {
        item["type"] == "assistant"
            && item["content"]
                .as_array()
                .unwrap()
                .iter()
                .any(|p| p["text"] == "offline answer")
    }));
    let key = json!({"automationID":id});
    let current = read(&mut host, "experimental.automation.get", &key).await;
    let after = read(&mut host, "session.get", &owner).await;
    let delete = Call::bind(
        session,
        &after,
        "automation.delete",
        json!({"id":id}),
        true,
        |_, _| Ok(entry.info().clone()),
    )
    .unwrap();
    let latest = read(&mut host, "session.get", &owner).await;
    let (op, input) = delete.sdk(&latest, Some(&current), true).unwrap();
    assert!(offline_call(&mut host, op, &input).await == Output::Undefined);
    assert_eq!(
        delete.output(Receipt::Removed, |_, _| panic!()).unwrap(),
        json!({"id":id,"removed":true})
    );
    let remaining = read(&mut host, "experimental.automation.list", &owner).await;
    assert!(remaining == json!([]));
    host.close().await.unwrap();
}

async fn foreground(host: &mut Host, location: &Value) -> String {
    tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let shells = read(host, "shell.list", &json!({"location":location})).await;
            assert!(shells["location"] == *location);
            if let Some(row) = shells["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["command"] == "/bin/sleep 18" && row["status"] == "running")
            {
                return row["id"].as_str().unwrap().to_owned();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("blocking shell")
}

async fn interrupt(host: &mut Host, session: &str, location: &Value, shell: &str) {
    let args = json!({"sessionID":session,"resume":false});
    assert!(read(host, "session.interrupt", &args).await["interrupted"] == true);
    let key = json!({"sessionID":session});
    offline_call(host, "experimental.session.wait", &key).await;
    assert!(read(host, "session.get", &key).await["outcome"] == "interrupted");
    assert!(read(host, "session.interrupt", &args).await["interrupted"] == false);
    let shells = read(host, "shell.list", &json!({"location":location})).await;
    assert!(
        shells["location"] == *location
            && shells["data"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["id"] != shell || row["status"] != "running")
    );
}

pub(super) async fn jobs(host: &mut Host, location: &Value, work: Work) {
    use canonic_agent_kit::opencode::api::automation::Jobs;
    let init = json!({"location":location,"title":"job"});
    let info = read(host, "session.create", &init).await;
    let session = info["id"].as_str().unwrap();
    let jobs = Jobs {
        session: Some(session),
        kind: Some("shell"),
        status: Some("running"),
        descendants: false,
    };
    let (list, filter) = jobs.operation();
    let text = if matches!(work, Work::Detached) {
        "background fixture question"
    } else {
        "blocking background fixture question"
    };
    let prompt = json!({"sessionID":session,"text":text});
    offline_call(host, "session.prompt", &prompt).await;
    let original = if matches!(work, Work::Detached) {
        None
    } else {
        let shell = foreground(host, location).await;
        assert!(read(host, list, &filter).await == json!([]));
        if matches!(work, Work::Interrupt) {
            interrupt(host, session, location, &shell).await;
            return;
        }
        super::inventory::apply(
            host,
            session,
            canonic_agent_kit::opencode::api::session::Action::Background,
        )
        .await;
        Some(shell)
    };
    let page = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let current = read(host, list, &filter).await;
            jobs.check(&current).unwrap();
            if current[0].is_object() {
                break current;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("registered tool job");
    let row = &page[0];
    assert!(page.as_array().unwrap().len() == 1 && row["command"] == "/bin/sleep 18");
    let shell = row["shellID"].as_str().unwrap();
    if let Some(original) = original {
        assert!(shell == original);
    }
    let latest = read(host, list, &filter).await;
    let focus = canonic_agent_kit::opencode::api::automation::cancel::Snapshot {
        jobs: page.as_array().unwrap(),
        ..Default::default()
    };
    let plan = focus.decide(session, row["id"].as_str().unwrap()).unwrap();
    let (cancel, input) = plan.quiet_operation(session, &latest).unwrap();
    assert!(offline_call(host, cancel, &input).await == Output::Undefined);
    let idle = json!({"sessionID":session});
    offline_call(host, "experimental.session.wait", &idle).await;
    assert!(read(host, list, &filter).await == json!([]));
    let shells = read(host, "shell.list", &json!({"location":location})).await;
    assert!(shells["location"] == *location);
    assert!(
        shells["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["id"] != shell || s["status"] != "running")
    );
    let latest = read(host, "session.get", &idle).await;
    assert!(latest["outcome"] == "succeeded");
}
