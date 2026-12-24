use super::{Client, Event, Value, connected, json};
use canonic_agent_kit::{
    acp::permission::{Call, Kind, Scope},
    dispatch::t3::policy::{
        Mode,
        acp::{Approval, Disposition, Policy, Sandbox},
    },
};
use std::path::Path;

fn proposal() -> Value {
    json!({"sessionId":"s","toolCall":{"toolCallId":"t","kind":"edit","locations":[{"path":"a"}]},
        "options":[{"kind":"allow_always","optionId":"save"},{"kind":"allow_once","optionId":"once"},
        {"kind":"reject_once","optionId":"deny"}]})
}

fn request(client: &mut Client, params: &Value) -> u128 {
    let Event::Request { key, .. } = client
        .receive(json!({"jsonrpc":"2.0","id":"p",
        "method":"session/request_permission","params":params}))
        .expect("request")
    else {
        panic!("expected a permission request")
    };
    key
}

fn call(params: &Value) -> Call {
    let mut client = connected(json!({}));
    let key = request(&mut client, params);
    client
        .permission(key, "s")
        .expect("bound permission")
        .call()
        .clone()
}

fn prior(session: &str, tool: &Value) -> Call {
    let mut data = tool.clone();
    data["sessionUpdate"] = json!("tool_call_update");
    let mut client = connected(json!({}));
    let Event::Update(update) = client
        .receive(json!({"jsonrpc":"2.0","method":"session/update",
        "params":{"sessionId":session,"update":data}}))
        .expect("update")
    else {
        panic!("expected a tool event")
    };
    Call::from_update(&update).expect("tool evidence")
}

fn policy(root: &Path) -> Policy<'_> {
    Policy {
        mode: Mode::AutoAcceptEdits,
        sandbox: Sandbox::Inherit,
        approval: Approval::Inherit,
        cwd: Some(root),
        roots: &[],
    }
}

#[test]
fn decisions_bind_the_native_scope_to_the_live_connection_session_and_request() {
    let mut client = connected(json!({}));
    let mut params = proposal();
    let key = request(&mut client, &params);
    let scopes = [Scope::AllowAlways, Scope::AllowOnce];
    let once = (Scope::AllowOnce, "once");
    assert_eq!(
        client
            .permission(key, "s")
            .unwrap()
            .preferred_allow(&scopes),
        Some(once)
    );
    assert!(
        connected(json!({}))
            .decide_permission(key, "s", Some(once))
            .is_err()
    );
    assert!(
        client
            .decide_permission(key, "elsewhere", Some(once))
            .is_err()
    );
    assert!(
        client
            .decide_permission(key, "s", Some((Scope::AllowOnce, "save")))
            .is_err()
    );
    assert_eq!(
        client.decide_permission(key, "s", Some(once)).unwrap(),
        json!({"jsonrpc":"2.0","id":"p","result":{"outcome":{"outcome":"selected","optionId":"once"}}})
    );
    assert!(client.decide_permission(key, "s", Some(once)).is_err());
    params["options"] = json!([{"kind":"allow_always","optionId":"persistent"}]);
    let key = request(&mut client, &params);
    let view = client.permission(key, "s").unwrap();
    assert_eq!(view.preferred_allow(&[Scope::AllowOnce]), None);
    assert_eq!(
        view.preferred_allow(&scopes),
        Some((Scope::AllowAlways, "persistent"))
    );
    client.receive(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"p","sessionId":"another"}})).unwrap();
    assert!(client.permission(key, "s").is_ok());
    client
        .receive(json!({"jsonrpc":"2.0","method":"$/cancel_request","params":{"requestId":"p"}}))
        .unwrap();
    assert!(client.decide_permission(key, "s", None).is_err());
    let key = request(&mut client, &params);
    assert_eq!(
        client.decide_permission(key, "s", None).unwrap()["result"],
        json!({"outcome":{"outcome":"cancelled"}})
    );
}

#[test]
fn questions_and_ambiguous_options_remain_raw_requests() {
    for (path, value) in [
        ("/options/0/optionId", json!("once")),
        ("/options/2/kind", json!("allow_once")),
        ("/options/2/optionId", json!(" ")),
        ("/toolCall/toolCallId", json!("interaction_q")),
        ("/toolCall/toolCallId", Value::Null),
    ] {
        let mut client = connected(json!({}));
        let mut params = proposal();
        *params.pointer_mut(path).unwrap() = value;
        let key = request(&mut client, &params);
        assert!(client.permission(key, "s").is_err());
        assert!(
            client
                .decide_permission(key, "s", Some((Scope::AllowOnce, "once")))
                .is_err()
        );
        assert!(
            client
                .reply(key, Err(json!({"code":-32602,"message":"Unsupported"})))
                .is_ok()
        );
    }
}

#[test]
fn explicit_sandboxes_approval_overrides_and_command_subjects_change_the_suggestion() {
    let dir = tempfile::tempdir().unwrap();
    let mut rules = policy(dir.path());
    let mut params = proposal();
    params["toolCall"]["kind"] = json!("read");
    let read = call(&params);
    rules.mode = Mode::ApprovalRequired;
    assert_eq!(rules.assess(&read, Kind::Read), Disposition::Allow);
    assert_eq!(rules.assess(&read, Kind::Execute), Disposition::Deny);
    assert_eq!(rules.hosted_mcp_tool(), Disposition::Ask);
    params["subject"] = json!({"type":"command","command":"acme"});
    let command = call(&params);
    assert_eq!(rules.assess(&command, Kind::Read), Disposition::Deny);
    assert_eq!(rules.assess(&command, Kind::Execute), Disposition::Ask);
    for (mode, expected) in [
        (Mode::ApprovalRequired, Disposition::Ask),
        (Mode::AutoAcceptEdits, Disposition::Ask),
        (Mode::Auto, Disposition::Allow),
        (Mode::FullAccess, Disposition::Allow),
    ] {
        rules.mode = mode;
        assert_eq!(rules.command(), expected);
        assert_eq!(rules.assess(&command, Kind::Execute), expected);
    }
    rules.sandbox = Sandbox::WorkspaceWrite;
    assert_eq!(rules.command(), Disposition::Deny);
    assert_eq!(
        rules.assess(&call(&proposal()), Kind::Edit),
        Disposition::Allow
    );
    rules.sandbox = Sandbox::ReadOnly;
    assert_eq!(
        rules.assess(&call(&proposal()), Kind::Edit),
        Disposition::Deny
    );
    rules.sandbox = Sandbox::Unsupported;
    assert_eq!(rules.assess(&read, Kind::Read), Disposition::Deny);
    rules.sandbox = Sandbox::External;
    rules.approval = Approval::Ask;
    assert_eq!(rules.command(), Disposition::Ask);
    rules.approval = Approval::Never;
    assert_eq!(rules.command(), Disposition::Allow);
    assert_eq!(rules.hosted_mcp_tool(), Disposition::Allow);
}

#[test]
fn edit_folders_include_prior_paths_moves_and_new_descendants_but_only_copy_destinations() {
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("work");
    let other = root.path().join("work-extra");
    std::fs::create_dir(&workspace).unwrap();
    std::fs::create_dir(&other).unwrap();
    let extra = [other.clone()];
    let mut rules = policy(&workspace);
    let mut params = proposal();
    params["toolCall"] = json!({"toolCallId":"t","rawInput":{"filePath":"folder/new.txt"}});
    let mut merged = call(&params);
    assert_eq!(merged.identity(), ("s", "t"));
    let earlier = json!({"toolCallId":"t","kind":"edit","locations":[{"path":"other"}],
        "content":[{"type":"diff","changes":[{"operation":"copy","oldPath":other.join("source"),"path":"inside"}]}]});
    assert!(merged.include(&prior("different", &earlier)).is_err());
    assert!(
        merged
            .include(&prior("s", &json!({"toolCallId":"elsewhere"})))
            .is_err()
    );
    merged.include(&prior("s", &earlier)).unwrap();
    assert_eq!(merged.paths().unwrap().len(), 3);
    assert_eq!(rules.assess(&merged, Kind::Edit), Disposition::Allow);
    let movement = json!({"toolCallId":"t","content":[{"type":"diff","changes":[
        {"operation":"move","oldPath":other.join("source"),"path":"inside"}]}]});
    merged.include(&prior("s", &movement)).unwrap();
    assert_eq!(rules.assess(&merged, Kind::Edit), Disposition::Ask);
    rules.sandbox = Sandbox::WorkspaceWrite;
    assert_eq!(rules.assess(&merged, Kind::Edit), Disposition::Deny);
    rules.roots = &extra;
    assert_eq!(rules.assess(&merged, Kind::Edit), Disposition::Allow);
    let malformed = json!({"toolCallId":"t","content":[{"type":"diff","changes":[
        {"operation":"move","path":"inside"}]}]});
    merged.include(&prior("s", &malformed)).unwrap();
    merged.include(&prior("s", &earlier)).unwrap();
    assert!(merged.paths().is_none());
    assert_eq!(rules.assess(&merged, Kind::Edit), Disposition::Deny);
    assert!(
        merged
            .include(&prior("s", &json!({"toolCallId":"t","kind":"execute"})))
            .is_err()
    );
}

#[test]
fn unknown_incomplete_and_excessive_targets_do_not_pass_folder_review() {
    let root = tempfile::tempdir().unwrap();
    let rules = policy(root.path());
    let mut params = proposal();
    for input in [
        "file:///work/a",
        "~/a",
        "C:temp",
        "../a",
        "new/../a",
        "",
        "a\0b",
    ] {
        params["toolCall"]["rawInput"] = json!({"file_path":input});
        assert_eq!(rules.assess(&call(&params), Kind::Edit), Disposition::Ask);
    }
    params["toolCall"]["rawInput"] = Value::Null;
    for content in [
        json!([{"type":"diff","changes":[{"operation":"custom","path":"x"}]}]),
        json!([{"type":"extension"}]),
        json!([{"type":"diff"}]),
        json!({}),
    ] {
        params["toolCall"]["content"] = content;
        assert_eq!(rules.assess(&call(&params), Kind::Edit), Disposition::Ask);
    }
    let mut locations = (0..256)
        .map(|n| json!({"path":n.to_string()}))
        .collect::<Vec<_>>();
    params["toolCall"]["content"] = Value::Null;
    params["toolCall"]["locations"] = json!(locations);
    let mut evidence = call(&params);
    assert_eq!(evidence.paths().unwrap().len(), 256);
    locations.push(json!({"path":"extra"}));
    params["toolCall"]["locations"] = json!(locations);
    assert!(call(&params).paths().is_none());
    evidence
        .include(&prior(
            "s",
            &json!({"toolCallId":"t","rawInput":{"path":"extra"}}),
        ))
        .unwrap();
    assert!(evidence.paths().is_none());
}

#[cfg(unix)]
#[test]
fn folder_checks_resolve_existing_ancestors_before_evaluating_new_files() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path().join("work");
    let external = root.path().join("external");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir_all(external.join("nested")).unwrap();
    std::os::unix::fs::symlink(external.join("nested"), work.join("outside")).unwrap();
    std::os::unix::fs::symlink(external.join("missing"), work.join("broken")).unwrap();
    let rules = policy(&work);
    for path in ["outside/new", "outside/../new", "broken/new", "dir\\file"] {
        let mut params = proposal();
        params["toolCall"]["rawInput"] = json!({"path":path});
        assert_eq!(rules.assess(&call(&params), Kind::Edit), Disposition::Ask);
    }
}
