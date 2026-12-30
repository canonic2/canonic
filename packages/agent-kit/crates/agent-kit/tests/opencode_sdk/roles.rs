use super::{inventory::read, *};
use canonic_agent_kit::opencode::{
    config::{Layer, Release, Settings},
    policy::Source,
};
use serde_json::Value;

fn layer() -> Value {
    json!({
        "default_agent":"reviewer",
        "experimental":{"full_codemode":true},
        "permissions":[{"action":"subagent","resource":"reviewer","effect":"deny"}],
        "agents":{
            "reviewer":{"mode":"all","steps":3,"description":"Review a task","permissions":[{"action":"edit","resource":"*","effect":"ask"}]},
            "general":{"permissions":[{"action":"read","resource":"private.txt","effect":"deny"}]}
        }
    })
}

pub(super) fn configure(config: &mut Value) {
    let Value::Object(values) = layer() else {
        unreachable!()
    };
    config.as_object_mut().unwrap().extend(values);
}

pub(super) async fn compare(host: &mut Host, location: &Value, root: &Path) {
    let layer = Layer::parse(Source::Project(1), &layer().to_string()).unwrap();
    let settings =
        Settings::with_opencode_roles_for(Release::V2_7_0, [layer], "stable", "").unwrap();
    let catalog = settings.catalog();
    let input = json!({"location":location});
    let roles = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let page = read(host, "agent.list", &input).await;
            if page["data"][0]["id"] == "reviewer" {
                break page;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("configured primary role");
    let rows = roles["data"].as_array().unwrap();
    assert!(rows[0]["id"] == settings.primary().unwrap());
    for (id, entry) in catalog.ordered(settings.primary()) {
        let actual = rows
            .iter()
            .find(|v| v["id"] == id)
            .unwrap_or_else(|| panic!("missing {id}"));
        assert!(
            actual["name"] == entry["name"].as_str().unwrap_or(id),
            "name for {id}"
        );
        assert!(actual["mode"] == entry["mode"], "mode for {id}");
        assert!(
            actual["hidden"] == entry["hidden"].as_bool().unwrap_or(false),
            "visibility for {id}"
        );
        assert!(actual["steps"] == entry["steps"], "step limit for {id}");
        let mut expected = json!(catalog.rules_for(id).unwrap().collect::<Vec<_>>());
        for rule in expected.as_array_mut().unwrap() {
            if rule["resource"] == "~/.opencode/plan/*" {
                rule["resource"] = json!(root.join("HOME/.opencode/plan/*"));
            }
        }
        let native = actual["permissions"].as_array().unwrap();
        let checked = expected.as_array().unwrap();
        // Only report positions in the fixed fixture. Native rules may
        // contain expanded home paths, which stay out of CI logs.
        let positions = native
            .iter()
            .map(|rule| {
                let position = checked.iter().position(|expected| expected == rule);
                let action = rule["action"].as_str().filter(|s| {
                    matches!(
                        *s,
                        "*" | "read"
                            | "browser"
                            | "question"
                            | "edit"
                            | "execute"
                            | "subagent"
                            | "external_directory"
                            | "provider.use"
                            | "skill"
                            | "shell"
                            | "webfetch"
                            | "websearch"
                            | "grep"
                            | "glob"
                    )
                });
                (position, action)
            })
            .collect::<Vec<_>>();
        assert!(
            native == checked,
            "permission order for {id} (expected {}), actual indices {positions:?}",
            checked.len()
        );
    }
}
