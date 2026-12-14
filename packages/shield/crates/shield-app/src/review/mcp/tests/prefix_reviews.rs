//! Full pack-add approval arguments, host forms and exact retained validation.
use super::*;

fn prefix_proposal(agent: &str, length: usize) -> (assert_fs::TempDir, Context, Connection, Value) {
    let bundle = Bundle::capture("schema_version: 2\npacks: []\n", &[], None).unwrap();
    let (root, mut context, connection) = fixture_with(&bundle);
    context.agent = Some(agent.into());
    let source = root.path().join("registry");
    std::fs::create_dir(&source).unwrap();
    // Registry identity covers the resolved path; temp folders can be symlinked.
    let source = source.canonicalize().unwrap();
    let prefixes = (0..256)
        .map(|n| {
            [format!(
                "tool-{n:03}{}",
                "x".repeat(length.saturating_sub(8))
            )]
        })
        .collect::<Vec<_>>();
    let pack = json!({"schema_version":1,"kind":"pack","id":"acme/tools","version":"1.0.0",
        "description":"Acme commands","license":"MIT","maintainers":["Acme"],"engines":{"shield":"*"},
        "capabilities":["structured-rules-v1","codex-executable-prefixes-v1","codex-executable-prefixes-v2"],
        "rules":[],"codex_executable_prefixes":prefixes}).to_string();
    std::fs::write(source.join("pack.yml"), &pack).unwrap();
    std::fs::write(source.join("catalog.json"), json!({"schema_version":1,"packs":[{
        "id":"acme/tools","version":"1.0.0","path":"pack.yml","sha256":crate::policy::fingerprint(pack.as_bytes())}]}).to_string()).unwrap();
    let setup = crate::review::integrations::setup::prepare_initial(
        root.path(),
        crate::review::integrations::IntegrationChoice::agent("codex"),
    )
    .unwrap()
    .unwrap();
    Store::open(root.path()).unwrap().update_checkpoint(&context, &|| Ok(()), |state| {
        state.operator["integration"] = json!(setup.desired);
        state.operator["sources"]["acme-tools"] = json!({"identity":crate::policy::fingerprint(source.to_str().unwrap().as_bytes()),"location":source,"key":null});
        Ok(Value::Null)
    }).unwrap();
    let result = invoke(
        &context,
        &connection,
        "policy_propose",
        json!({"change":{"kind":"pack_add","reference":"acme-tools/acme/tools","profile":"recommended"},"idempotency_key":"prefix-review"}),
    );
    (root, context, connection, result)
}

#[test]
fn prefix_reviews_pack_add_fits_claude_arguments_and_confirmation() {
    let (_root, context, connection, result) = prefix_proposal("claude", 16);
    assert!(result["error"].is_null(), "{result}");
    let args = &result["data"]["apply_arguments"];
    assert!(crate::json::fits(args, INLINE_POLICY_BYTES - 1024));
    let form = prepare_policy_confirmation(&context, &connection, args, ReviewRoute::Arguments)
        .unwrap()
        .unwrap();
    for n in 0..256 {
        assert!(form.message.contains(&format!("tool-{n:03}xxxxxxxx")));
    }
    let (_, id) = apply::validate(&context, args).unwrap();
    assert_eq!(id, result["data"]["proposal_id"].as_str().unwrap());
    let store = Store::open(Path::new(&context.project_root)).unwrap();
    let mut state = store.read_checkpoint().unwrap();
    let row = state.proposals.iter_mut().find(|row| row.id == id).unwrap();
    store.hydrate_proposal(row).unwrap();
    let codex = apply::arguments(crate::agents::review::resolve(Some("codex")), row);
    for n in 0..256 {
        assert!(
            codex["details"]
                .as_str()
                .unwrap()
                .contains(&format!("tool-{n:03}xxxxxxxx"))
        );
    }
    let mut legacy = args.clone();
    legacy["review"]["comparison"]["codex_prefixes"] = row.comparison["codex_prefixes"].clone();
    assert!(matches!(
        apply::validate(&context, &legacy),
        Err(Error::Invalid(apply::ARGUMENTS_MISMATCH))
    ));
    let mut altered = args.clone();
    altered["review"]["comparison"]["codex_prefixes"]["added"] = json!([]);
    assert!(matches!(
        apply::validate(&context, &altered),
        Err(Error::Invalid(apply::ARGUMENTS_MISMATCH))
    ));
}

#[test]
fn prefix_reviews_maximum_pack_add_opens_the_form_with_every_name() {
    let (_root, context, connection, result) = prefix_proposal("claude", 128);
    assert!(result["error"].is_null(), "{result}");
    let data = &result["data"];
    assert_eq!(data["review_action"]["tool"], "policy_review", "{result}");
    assert!(data.get("apply_arguments").is_none());
    let id = data["review_action"]["arguments"]["proposal_id"]
        .as_str()
        .unwrap();
    let args = review_arguments(&context, id).unwrap();
    let form = prepare_policy_confirmation(&context, &connection, &args, ReviewRoute::Proposal)
        .unwrap()
        .unwrap();
    for n in 0..256 {
        let name = format!("tool-{n:03}{}", "x".repeat(120));
        assert!(form.message.contains(&name), "{name}");
    }
}

#[test]
fn prefix_reviews_maximum_pack_add_reports_the_remaining_bound() {
    let (_root, _context, _connection, result) = prefix_proposal("codex", 128);
    assert_eq!(
        result["error"]["code"], "proposal_review_too_large",
        "{result}"
    );
    assert!(
        result["error"]["message"]
            .as_str()
            .unwrap()
            .contains("operator terminal")
    );
}

#[test]
fn prefix_reviews_pending_older_presentations_regenerate_before_validation() {
    let (root, mut context, connection) = fixture();
    context.agent = Some("claude".into());
    let result = proposal(&context, &connection, "older-presentation");
    let id = result["data"]["proposal_id"].as_str().unwrap();
    let store = Store::open(root.path()).unwrap();
    store
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state
                .proposals
                .iter_mut()
                .find(|row| row.id == id)
                .unwrap()
                .presentation["kind"] = json!("inline-presentation-v1");
            Ok(Value::Null)
        })
        .unwrap();
    let state = store.read_checkpoint().unwrap();
    let row = state.proposals.iter().find(|row| row.id == id).unwrap();
    assert!(crate::review::model::presentation::read(&state, row).is_none());
    *connection.views.lock().unwrap() = views::Views::new("after-upgrade".into());
    let shown = invoke(
        &context,
        &connection,
        "policy_show",
        json!({"proposal_id":id}),
    );
    assert!(shown["error"].is_null(), "{shown}");
    assert_eq!(shown["data"]["presentation_availability"], "rebuilt");
    assert_eq!(
        apply::validate(&context, &shown["data"]["apply_arguments"])
            .unwrap()
            .1,
        id
    );
    store
        .update_checkpoint(&context, &|| Ok(()), |state| {
            state
                .proposals
                .iter_mut()
                .find(|row| row.id == id)
                .unwrap()
                .presentation["kind"] = json!("unknown-future-format");
            Ok(Value::Null)
        })
        .unwrap();
    let unavailable = invoke(
        &context,
        &connection,
        "policy_show",
        json!({"proposal_id":id}),
    );
    assert_eq!(
        unavailable["data"]["presentation_availability"],
        "unavailable"
    );
    assert!(unavailable["data"].get("apply_arguments").is_none());
}
