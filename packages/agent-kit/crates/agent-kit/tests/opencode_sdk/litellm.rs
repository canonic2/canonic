use super::{integrations::credentials, inventory::read, *};
use canonic_agent_kit::opencode::{
    api::auth::{Change, Flow, Integration, Phase},
    policy::Policies,
};
use serde_json::Value;
use std::{collections::BTreeMap, fs};
use url::Url;

const ID: &str = "litellm";

pub(super) fn configure(config: &mut Value) {
    config["providers"][ID] = json!({"settings":{"baseURL":"https://gateway.invalid/team/v1"}});
}

fn callback(login: &Value) -> String {
    assert_eq!(login["mode"], "auto");
    assert_eq!(login["paste"], true);
    let url = Url::parse(login["url"].as_str().unwrap()).unwrap();
    assert_eq!(url.host_str(), Some("gateway.invalid"));
    assert_eq!(url.path(), "/team/authorize");
    let params: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    assert!(params["client_id"] == "synthetic-client");
    assert_eq!(params["resource"], "https://gateway.invalid/team/v1");
    assert_eq!(params["code_challenge_method"], "S256");
    let mut redirect = Url::parse(&params["redirect_uri"]).unwrap();
    assert_eq!(redirect.host_str(), Some("127.0.0.1"));
    assert_eq!(redirect.path(), "/callback");
    redirect
        .query_pairs_mut()
        .append_pair("state", &params["state"])
        .append_pair("code", &params["code_challenge"]);
    redirect.into()
}

async fn registration(host: &mut Host, location: &Value) {
    // The plugin registers its methods when the instance is activated.
    let query = json!({"location":location});
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let list = read(host, "integration.list", &query).await;
            if list["data"].as_array().unwrap().iter().any(|item| {
                item["id"] == ID
                    && item["methods"].as_array().is_some_and(|methods| {
                        methods
                            .iter()
                            .any(|m| m["id"] == "browser" && m["type"] == "oauth")
                    })
            }) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("LiteLLM browser registration");
    let config = read(
        host,
        "integration.get",
        &json!({"location":location,"integrationID":ID}),
    )
    .await;
    assert!(
        config["data"]["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "browser" && m["type"] == "oauth")
    );
}

pub(super) async fn compare(host: &mut Host, location: &Value, root: &Path) {
    registration(host, location).await;
    let log = || fs::read_to_string(root.join("gateway.log")).unwrap_or_default();
    let query = json!({"location":location});
    let policy = Policies::default();
    let scope = Integration {
        id: ID,
        directory: location["directory"].as_str(),
    };
    let start = scope
        .authorize(&policy, Flow::OAuth, json!({"methodID":"browser"}))
        .unwrap();
    let (op, args) = start.operation();
    let instructions = read(host, &op, args).await;
    let mut login = start.accept(instructions).unwrap();
    let input = callback(login.instructions());
    let submit = login.submit(&policy, input).unwrap();
    let (op, args) = submit.operation();
    assert!(offline_call(host, &op, &args).await == Output::Undefined);
    submit.confirm();
    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            let (op, args) = login.status();
            login.update(read(host, &op, &args).await).unwrap();
            if !matches!(login.phase(), Phase::Pending | Phase::Submitted) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("browser grant");
    assert_eq!(login.phase(), Phase::Complete);
    let accounts = credentials(host).await;
    assert_eq!(accounts.len(), 1);
    let account = &accounts[0];
    assert!(account.active && account.integration == ID);
    assert!(
        account.label.contains("sample") && account.label.contains("Acme"),
        "private team alias"
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let reply = read(host, "model.list", &query).await;
            if reply["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["providerID"] == ID && m["id"] == "local-route")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("gateway catalog stages {:?}", log()));
    // credential.remove consults the global configuration instance, even
    // when the project instance performed authorization.
    let global = root.join("XDG_CONFIG_HOME/opencode");
    fs::create_dir_all(&global).unwrap();
    registration(host, &json!({"directory":global})).await;
    let (op, input) = Change::Remove(&account.id).operation().unwrap();
    assert!(offline_call(host, op, &input).await == Output::Undefined);
    assert!(credentials(host).await.is_empty());
    let trace = log();
    let mut steps = trace.lines().collect::<Vec<_>>();
    for one in ["register", "exchange", "renew", "revoke"] {
        assert_eq!(
            steps.iter().filter(|&&v| v == one).count(),
            1,
            "{one}, stages {trace:?}"
        );
    }
    steps.dedup();
    assert_eq!(
        steps,
        [
            "discover", "register", "exchange", "team", "renew", "list", "revoke"
        ]
    );
}
