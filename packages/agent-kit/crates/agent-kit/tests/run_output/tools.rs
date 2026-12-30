use super::{Error, Phase, Request, Wait, binding, contract, endpoint::Endpoint, first, open};
use canonic_agent_kit::dispatch::{
    runs::context::{Context, Contract, Turn},
    t3::tools::turn::{Caller, MESSAGE, output},
};
use canonic_mcp_kit::{LATEST_PROTOCOL_VERSION, rpc};
use serde_json::{Value, json};

fn call(host: &mut Endpoint, name: &str, args: &Value) -> Value {
    host.receive(rpc::request(
        json!(2),
        "tools/call",
        json!({"name":name,"arguments":args}),
    ))
    .expect("tool reply")
}

#[test]
fn an_invalid_result_can_be_corrected_only_until_the_first_commit() {
    let state = tempfile::tempdir().unwrap();
    let mut host = Endpoint::new(&state);
    let hello = rpc::request(
        json!(1),
        "initialize",
        json!({"protocolVersion":LATEST_PROTOCOL_VERSION,
        "clientInfo":{"name":"acme","version":"1"},"capabilities":{}}),
    );
    assert!(host.receive(hello).unwrap()["result"].is_object());
    assert!(
        host.receive(rpc::notification("notifications/initialized", json!({})))
            .is_none()
    );
    let shown = call(&mut host, MESSAGE, &json!({"message":"  **Draft**\n "}));
    assert_eq!(
        shown["result"]["structuredContent"]["message"],
        "Draft shown"
    );
    assert_eq!(host.shown, ["  **Draft**\n "]);
    for bad in ["invalid", r#"{"color":7}"#] {
        let reply = call(&mut host, output::SUBMIT, &json!({"json":bad}));
        assert_eq!(reply["result"]["isError"], true);
    }
    let value = json!({"color":"red","note":"keep this"});
    let args = json!({"json":value.to_string()});
    assert_eq!(
        call(&mut host, output::SUBMIT, &args)["result"]["structuredContent"]["runId"],
        "accepted-run"
    );
    assert_eq!(
        call(&mut host, output::SUBMIT, &args)["result"]["isError"],
        true
    );
    assert_eq!(host.accepted(), value);
    assert_eq!(host.shown.len(), 1);
}

#[test]
fn commands_and_unbounded_schemas_never_register_a_request() {
    let root = tempfile::tempdir().unwrap();
    let request = Request::new(&binding(), first()).unwrap();
    let mut db = open(&root);
    for command in ["  /COMPACT ", "/logout", "/goal edit", "/goal\nship it"] {
        assert!(
            db.transaction(|db| output::register(db, &request, &contract(), command, false))
                .is_err()
        );
    }
    for schema in [
        json!({"$ref":"#"}),
        json!({"$defs":{"node":{"anyOf":[{"type":"number"},{"$ref":"#/$defs/node"}]}},"$ref":"#/$defs/node"}),
        json!({"$defs":{"a":{"$ref":"#/$defs/b"},"b":{"$ref":"#/$defs/a"}},"$ref":"#/$defs/a"}),
        json!({"type":"object","properties":{"nested":{"$ref":"#/$defs/n"}},"$defs":{"n":{"$ref":"#/$defs/n"}}}),
        json!({"type":"object","description":"💧".repeat(16_000)}),
    ] {
        assert!(
            db.transaction(|db| output::register(db, &request, &schema, "check", false))
                .is_err()
        );
    }
    let schema =
        json!({"type":"object","properties":{"children":{"type":"array","items":{"$ref":"#"}}}});
    db.transaction(|db| output::register(db, &request, &schema, "/compact", true))
        .unwrap();
    assert!(!output::provider_command("please /compact", false));
    assert!(!output::provider_command("/goals", false));
}

#[test]
fn a_closed_contract_rejects_foreign_fields_without_echoing_their_values_or_names() {
    let root = tempfile::tempdir().unwrap();
    let run = super::Run {
        phase: Phase::Active,
        ..first()
    };
    let context = Context::new(
        run.session,
        [Turn {
            run,
            fresh: false,
            message: 3,
            contract: Contract::Pending,
        }],
    )
    .unwrap();
    let request = Request::new(&binding(), run).unwrap();
    let mut db = open(&root);
    let mut schema = contract();
    schema["additionalProperties"] = json!(false);
    db.transaction(|db| output::register(db, &request, &schema, "result", false))
        .unwrap();
    let caller = Caller {
        thread: "one",
        provider: "local",
        owner: "local",
        active: true,
    };
    let submit = output::Submission {
        request: &request,
        context: &context,
        run,
        caller: &caller,
    };
    let secret = json!({"color":"red","private-field":"private-value"});
    let reply = submit
        .submit(
            &mut db,
            &json!({"json":secret.to_string()}),
            |_| Ok(vec![]),
            |_, _| panic!("invalid"),
        )
        .unwrap_err();
    assert!(!reply.to_string().contains("private"));
    let args = json!({"json":json!({"color":"blue"}).to_string()});
    let stale = Caller {
        provider: "old",
        ..caller
    };
    let past = output::Submission {
        caller: &stale,
        ..submit
    };
    assert!(
        past.submit(&mut db, &args, |_| Ok(vec![]), |_, _| panic!("stale"))
            .is_err()
    );
    assert!(
        submit
            .submit(
                &mut db,
                &args,
                |_| Ok(vec![]),
                |_, _| Err(Error::invalid("missing run"))
            )
            .is_err()
    );
    assert!(
        submit
            .submit(&mut db, &args, |_| Ok(vec![]), |_, _| Ok("chosen".into()))
            .is_ok()
    );
    assert!(matches!(
        open(&root).transaction(|db| request.wait(db)).unwrap(),
        Wait::Submitted { .. }
    ));
}
