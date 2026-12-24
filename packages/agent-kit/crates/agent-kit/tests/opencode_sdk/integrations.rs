use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    api::auth::{Change, Credential, Direct, Flow, Integration, Login, Phase},
    config::Settings,
};
use serde_json::Value;

const ID: &str = "example";

pub(super) async fn credentials(host: &mut Host) -> Vec<Credential> {
    let Output::Json(list) = offline_request(host, "credential.list", Input::Omitted).await else {
        panic!("credential list")
    };
    Credential::from_entries(&list).unwrap()
}

async fn forget(host: &mut Host, label: &str) {
    let accounts = credentials(host).await;
    assert_eq!(accounts.len(), 1);
    let account = &accounts[0];
    assert!(account.active && account.integration == ID && account.label == label);
    let (op, input) = Change::Remove(&account.id).operation().unwrap();
    assert!(offline_call(host, op, &input).await == Output::Undefined);
    assert!(credentials(host).await.is_empty());
}

async fn begin<'a>(host: &mut Host, scope: Integration<'a>, flow: Flow, method: &str) -> Login<'a> {
    let input = json!({"methodID":method,"label":method});
    let settings = Settings::resolve([]).unwrap();
    let plan = scope.authorize(settings.policies(), flow, input).unwrap();
    let (name, args) = plan.operation();
    let reply = read(host, &name, args).await;
    plan.accept(reply).unwrap()
}

async fn poll(host: &mut Host, login: &mut Login<'_>) -> Phase {
    let (name, args) = login.status();
    login.update(read(host, &name, &args).await).unwrap();
    login.phase()
}

async fn cancel(host: &mut Host, mut login: Login<'_>) {
    assert_eq!(poll(host, &mut login).await, Phase::Pending);
    let pending = login.cancel().unwrap();
    let (name, args) = pending.operation();
    assert!(offline_call(host, &name, &args).await == Output::Undefined);
    pending.confirm();
    assert_eq!(login.phase(), Phase::Cancelled);
    let (name, args) = login.status();
    let ticket = host
        .start(
            Target::Operation(&name),
            Input::Json(&args),
            &Headers::new(),
        )
        .await
        .unwrap();
    assert!(matches!(result(host, &ticket).await, Poll::Failed));
    assert!(credentials(host).await.is_empty());
}

async fn issue(host: &mut Host, scope: Integration<'_>, location: &Value, definition: &Path) {
    let settings = Settings::resolve([]).unwrap();
    let mut login = begin(host, scope, Flow::OAuth, "interactive").await;
    assert!(login.instructions()["url"] == "https://example.invalid/login");
    assert_eq!(poll(host, &mut login).await, Phase::Pending);
    let pending = login.submit(settings.policies(), "example".into()).unwrap();
    let (name, args) = pending.operation();
    assert!(offline_call(host, &name, &args).await == Output::Undefined);
    pending.confirm();
    assert_eq!(poll(host, &mut login).await, Phase::Complete);
    // The synthetic callback returns an expired credential. Resolve via
    // the plugin and assert a refresh without reading its private values.
    let target = Target::Rpc {
        definition,
        method: "lookup",
        location: Some(location),
    };
    let input = json!({"name":"renew"});
    let ticket = host
        .start(target, Input::Json(&input), &Headers::new())
        .await
        .unwrap();
    assert!(result(host, &ticket).await == Poll::Complete(Output::Json(json!({"name":"renewed"}))));
    forget(host, "interactive").await;
}

async fn methods(host: &mut Host, location: &Value) {
    let reply = read(host, "integration.list", &json!({"location":location})).await;
    let expected = reply["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == ID)
        .expect("installed integration");
    let item = read(
        host,
        "integration.get",
        &json!({"location":location,"integrationID":ID}),
    )
    .await;
    assert!(item["location"] == *location && item["data"] == *expected);
    let methods = expected["methods"].as_array().unwrap();
    assert!(methods.iter().any(|m| m["type"] == "key"));
    assert!(
        methods
            .iter()
            .any(|m| m["type"] == "external" && m["id"] == "outside")
    );
    assert!(
        methods
            .iter()
            .any(|m| m["type"] == "oauth" && m["id"] == "interactive")
    );
    for (id, command) in [
        ("fast", json!(["/bin/echo", "synthetic"])),
        ("slow", json!(["/bin/sleep", "15"])),
    ] {
        assert!(
            methods
                .iter()
                .any(|m| m["type"] == "command" && m["id"] == id && m["command"] == command)
        );
    }
}

pub(super) async fn compare(host: &mut Host, location: &Value, plugin: &Path, definition: &Path) {
    host.plugin(plugin).await.unwrap();
    active_plugin(host, location, "notes").await;
    methods(host, location).await;
    let scope = Integration {
        id: ID,
        directory: location["directory"].as_str(),
    };
    let settings = Settings::resolve([]).unwrap();
    for (method, input, label) in [
        (Direct::Key, json!({"key":"synthetic","label":"key"}), "key"),
        (
            Direct::External,
            json!({"methodID":"outside","label":"external"}),
            "external",
        ),
    ] {
        let (op, args) = scope.direct(settings.policies(), method, input).unwrap();
        assert!(offline_call(host, op, &args).await == Output::Undefined);
        forget(host, label).await;
    }
    for (flow, method) in [(Flow::OAuth, "interactive"), (Flow::Command, "slow")] {
        let login = begin(host, scope, flow, method).await;
        cancel(host, login).await;
    }
    login_command(host, scope, "fast").await;
    forget(host, "fast").await;
    issue(host, scope, location, definition).await;
}

pub(super) async fn login_command(host: &mut Host, scope: Integration<'_>, method: &str) {
    let mut login = begin(host, scope, Flow::Command, method).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while poll(host, &mut login).await == Phase::Pending {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("command completion");
    assert_eq!(login.phase(), Phase::Complete);
}
