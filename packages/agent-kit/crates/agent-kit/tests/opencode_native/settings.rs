use super::*;

pub(super) fn configure(config: &mut Value) {
    let models = &mut config["providers"]["offline"]["models"];
    let mut second = models["sample"].clone();
    second["name"] = "Alternate".into();
    second["variants"] = json!([{
        "id":"deep","headers":{"x-fixture-effort":"deep"},"body":{"fixture_variant":"deep"}
    }]);
    models["alternate"] = second;
}

pub(super) async fn pinned(agent: &mut Process, menu: &Menu) {
    use canonic_agent_kit::opencode::acp::options::Catalog;
    let agents =
        [json!({"id":"build","model":{"providerID":"offline","id":"alternate","variant":"deep"}})];
    let models = [
        json!({"id":"sample","providerID":"offline","enabled":true,"variants":[]}),
        json!({"id":"alternate","providerID":"offline","enabled":true,"variants":[{"id":"deep"}]}),
    ];
    let expected = Catalog::new(&agents, &models, Some(&models[0]))
        .unwrap()
        .menu(menu.session(), str::to_owned, str::to_owned)
        .unwrap();
    for key in ["model", "mode", "effort"] {
        assert_eq!(menu.current(key), expected.current(key));
    }
    blocks(
        agent,
        menu.session(),
        &[Content::Text("acp-model-deep")],
        "variant selected",
        false,
    )
    .await;
}

async fn select(agent: &mut Process, menu: &mut Menu, key: &str, value: &str) {
    let event = call(agent, |client| {
        menu.reviewed(client, key, value, |_, k, v| {
            matches!(
                (k, v),
                ("model", "offline/sample" | "offline/alternate") | ("effort", "deep")
            )
        })
    })
    .await;
    assert!(
        menu.confirm(&event).unwrap(),
        "selection did not take effect"
    );
}

pub(super) async fn compare(agent: &mut Process, project: &Path, mut menu: Menu) {
    let session = menu.session().to_owned();
    assert_eq!(menu.current("effort"), Some("default"));
    select(agent, &mut menu, "model", "offline/alternate").await;
    assert_eq!(menu.current("effort"), Some("default"));
    assert!(
        menu.options()
            .iter()
            .any(|option| option["id"] == "effort" && option["category"] == "thought_level")
    );
    select(agent, &mut menu, "effort", "deep").await;
    blocks(
        agent,
        &session,
        &[Content::Text("acp-model-deep")],
        "variant selected",
        false,
    )
    .await;
    call(agent, |client| client.close(&session)).await;
    let event = call(agent, |client| {
        client.open(
            Open::Load(&session),
            &Session {
                cwd: project,
                servers: &[],
                additional_directories: Some(&[]),
            },
        )
    })
    .await;
    let mut menu = Menu::opened(&event).unwrap();
    assert_eq!(menu.current("model"), Some("offline/alternate"));
    assert_eq!(menu.current("effort"), Some("deep"));
    select(agent, &mut menu, "model", "offline/sample").await;
    assert_eq!(menu.current("effort"), Some("default"));
    blocks(
        agent,
        &session,
        &[Content::Text("acp-model-reset")],
        "default restored",
        false,
    )
    .await;
}
