use super::{
    integrations::{credentials, login_command},
    inventory::read,
    *,
};
use canonic_agent_kit::opencode::{
    api::auth::{Change, Integration},
    config::{Settings, origin::Endpoint},
};
use serde_json::Value;

async fn delivered(host: &mut Host, location: &Value, active: bool) {
    let args = json!({"location":location});
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let layers = read(host, "config.get", &args).await;
            let commands: Vec<_> = layers
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|entry| entry["info"]["commands"]["origin-test"]["template"].as_str())
                .collect();
            let list = read(host, "command.list", &args).await;
            assert!(list["location"] == *location);
            let visible: Vec<_> = list["data"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|c| c["name"] == "origin-test")
                .collect();
            let settled = if active {
                commands == ["inline", "remote"]
                    && visible.len() == 1
                    && visible[0]["description"] == "remote"
            } else {
                commands.is_empty() && visible.is_empty()
            };
            if settled {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect(if active {
        "remote command not delivered"
    } else {
        "command visible without login"
    });
}

pub(super) async fn restart(
    command: impl Fn() -> Command,
    module: &Path,
    mode: Mode<'_>,
    project: &Path,
    transport: &Path,
) {
    std::fs::write(transport, include_bytes!("../fixtures/opencode-origin.mjs")).unwrap();
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let origin = Endpoint::new("https://config.invalid").unwrap();
    let location = json!({"directory":project});
    let scope = Integration {
        id: origin.id(),
        directory: project.to_str(),
    };
    let settings = Settings::resolve([]).unwrap();
    let directory = json!({"location":location});
    let before = read(&mut host, "integration.list", &directory).await;
    assert!(before["location"] == location);
    assert!(
        !before["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == origin.id())
    );
    let (op, input) = scope
        .register_source(settings.policies(), |review| {
            review.id == "https://config.invalid"
                && review.directory == location["directory"].as_str()
        })
        .unwrap();
    assert!(offline_call(&mut host, op, &input).await == Output::Undefined);
    // Registration publishes a global update. Wait for the location's
    // integration transform to see it before selecting the method.
    let advertised = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let list = read(&mut host, "integration.list", &directory).await;
            assert!(list["location"] == location);
            if let Some(item) = list["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["id"] == origin.id())
            {
                break item.clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("configuration origin missing from integration list");
    let args = json!({"integrationID":origin.id(),"location":location});
    let integration = read(&mut host, "integration.get", &args).await;
    assert!(integration["location"] == location && integration["data"] == advertised);
    let methods = integration["data"]["methods"].as_array().unwrap();
    assert!(
        matches!(methods.as_slice(),[m] if m["id"]=="login" && m["type"]=="command"
        && m["command"]==json!(["/bin/echo","synthetic"]))
    );
    delivered(&mut host, &location, false).await;
    login_command(&mut host, scope, "login").await;
    delivered(&mut host, &location, true).await;
    host.close().await.unwrap();

    // No remote endpoint is available to the new process. Verify both
    // private caches and remove the credential that enables delivery.
    std::fs::write(
        transport,
        include_bytes!("../fixtures/opencode-offline.mjs"),
    )
    .unwrap();
    let mut reopened = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    delivered(&mut reopened, &location, true).await;
    let accounts = credentials(&mut reopened).await;
    let [account] = accounts.as_slice() else {
        panic!("expected a single account")
    };
    assert!(account.active && account.integration == scope.id && account.label == "login");
    let (op, input) = Change::Remove(&account.id).operation().unwrap();
    assert!(offline_call(&mut reopened, op, &input).await == Output::Undefined);
    assert!(credentials(&mut reopened).await.is_empty());
    delivered(&mut reopened, &location, false).await;
    reopened.close().await.unwrap();
}
