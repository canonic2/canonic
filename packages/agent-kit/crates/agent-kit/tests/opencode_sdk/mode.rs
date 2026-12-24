use super::{
    checkpoint::ask,
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{
    api::session::{
        Action,
        persistent::{self, KEY, NATIVE, State, Step},
    },
    config::Settings,
    models::{Binding, Selection},
};
use serde_json::Value;

pub(super) fn configure(config: &mut Value) {
    let provider = &mut config["providers"]["offline"];
    provider["package"] = "@opencode/ai/providers/openai".into();
    provider["settings"]["transport"] = "http".into();
    provider["models"]["sample"]["variants"] = json!([
        {"id":"persistent","settings":{"reasoningEffort":"disabled"}}
    ]);
}

async fn reference(host: &mut Host, location: &Value) -> Value {
    let input = json!({"location":location});
    let model = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = read(host, "model.list", &input).await;
            assert!(list["location"] == *location);
            if let Some(model) = list["data"].as_array().unwrap().iter().find(|m| {
                m["providerID"] == "offline" && m["id"] == "sample" && m["enabled"] == true
            }) {
                break model.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("configured model");
    let item = read(
        host,
        "provider.get",
        &json!({"location":location,"providerID":"offline"}),
    )
    .await;
    assert!(item["location"] == *location);
    let catalog =
        json!({"active":["offline"],"models":[model],"providers":[{"info":item["data"]}]});
    let selection = Selection {
        provider: "offline",
        model: "sample",
        binding: Binding::Environment("FIXTURE_PROVIDER_TOKEN"),
        variant: Some("persistent"),
    };
    let settings = Settings::resolve([]).unwrap();
    let resolved = selection.resolve(&catalog, settings.policies()).unwrap();
    assert!(persistent::selected(&resolved));
    resolved.reference().unwrap()
}

async fn entries(host: &mut Host, key: &Value, expected: bool) {
    let list = read(host, "experimental.session.instructions.entry.list", key).await;
    let rows = list.as_array().unwrap();
    assert_eq!(rows.iter().any(|entry| entry["key"] == KEY), expected);
    assert!(
        persistent::instruction(rows, expected, "")
            .unwrap()
            .is_none()
    );
}

async fn reminders(host: &mut Host, key: &Value) -> Vec<State> {
    let history = read(host, "session.context", key).await;
    history
        .as_array()
        .unwrap()
        .iter()
        .filter_map(State::read)
        .collect()
}

pub(super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
) {
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let location = json!({"directory":project});
    let model = reference(&mut host, &location).await;
    assert_eq!(model["variant"], "persistent");
    let session = read(&mut host, "session.create", &json!({"location":location})).await;
    let id = session["id"].as_str().unwrap();
    let key = json!({"sessionID":id});
    apply(&mut host, id, Action::SwitchModel(model.clone())).await;
    assert!(
        read(&mut host, "session.get", &key).await["model"] == model,
        "unexpected selected model"
    );
    // The plugin also observes model selection asynchronously. Finish
    // that transition before checking the first generated reminder.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let list = read(
                &mut host,
                "experimental.session.instructions.entry.list",
                &key,
            )
            .await;
            if list.as_array().unwrap().iter().any(|e| e["key"] == KEY) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("mode selection missing");
    ask(&mut host, id, "active mode probe", "mode started").await;
    entries(&mut host, &key, true).await;
    let observed = reminders(&mut host, &key).await;
    let now = observed.first().expect("active budget").clock;
    let plan = NATIVE
        .plan(
            Step {
                enabled: true,
                child: false,
                first: true,
                now,
                window: &[],
            },
            [],
        )
        .unwrap()
        .unwrap();
    assert_eq!(observed, vec![plan.state; plan.notices.len()]);
    host.close().await.unwrap();

    let mut reopened = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    entries(&mut reopened, &key, true).await;
    assert_eq!(reminders(&mut reopened, &key).await, observed);
    apply(
        &mut reopened,
        id,
        Action::SwitchModel(json!({"providerID":"offline","id":"sample"})),
    )
    .await;
    ask(&mut reopened, id, "ordinary mode probe", "mode cleared").await;
    entries(&mut reopened, &key, false).await;
    let mut expected = observed;
    expected.push(State {
        clock: now,
        budget: None,
    });
    assert_eq!(reminders(&mut reopened, &key).await, expected);
    reopened.close().await.unwrap();
}
