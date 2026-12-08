//! Session modes through the shipping stdio confirmation transport.
use super::*;

fn prepared(forms: bool) -> (Transport, assert_fs::TempDir, String) {
    let (root, context, reference) =
        crate::review::session_grants::native_fixture_for_agent("claude");
    let transport = Transport::with_options(Server::for_review(context).unwrap(), test_options());
    let capabilities = if forms {
        json!({"elicitation":{"form":{}}})
    } else {
        json!({})
    };
    for message in initialize(&capabilities, "claude") {
        transport.send(&message);
    }
    assert!(transport.receive()["result"].is_object());
    (transport, root, reference)
}

fn mode(transport: &Transport, id: u64, reference: &str) -> Value {
    let shown = transport.call(
        json!(id),
        "session_mode_show",
        &json!({"session_ref":reference}),
    );
    shown["result"]["structuredContent"]["data"]["mode"].clone()
}

#[test]
fn tightening_needs_no_form_and_loosening_needs_the_users_form() {
    let (transport, _root, reference) = prepared(true);
    assert_eq!(mode(&transport, 2, &reference), "default");
    let tightened = transport.call(
        json!(3),
        "session_mode_set",
        &json!({"session_ref":reference,"mode":"deny-asks"}),
    );
    assert!(tightened.get("method").is_none(), "{tightened}");
    assert_eq!(
        tightened["result"]["structuredContent"]["data"]["mode"], "deny-asks",
        "{tightened}"
    );
    let form = transport.call(
        json!(4),
        "session_mode_set",
        &json!({"session_ref":reference,"mode":"allow-all"}),
    );
    assert_eq!(form["method"], "elicitation/create", "{form}");
    assert!(
        form["params"]["message"]
            .as_str()
            .unwrap()
            .contains("allow-all"),
        "{form}"
    );
    // Until the person answers, the mode is unchanged.
    let accepted = transport.request(
        &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
    );
    assert_eq!(
        accepted["result"]["structuredContent"]["data"]["mode"], "allow-all",
        "{accepted}"
    );
    assert_eq!(mode(&transport, 5, &reference), "allow-all");
}

#[test]
fn a_declined_or_missing_form_leaves_the_mode_unchanged() {
    for forms in [false, true] {
        let (transport, _root, reference) = prepared(forms);
        let result = transport.call(
            json!(2),
            "session_mode_set",
            &json!({"session_ref":reference,"mode":"allow-asks"}),
        );
        let result = if forms {
            assert_eq!(result["method"], "elicitation/create", "{result}");
            transport
                .request(&json!({"jsonrpc":"2.0","id":result["id"],"result":{"action":"decline"}}))
        } else {
            result
        };
        assert_eq!(
            result["result"]["structuredContent"]["error"]["code"],
            if forms {
                "approval_declined"
            } else {
                "approval_unavailable"
            },
            "{result}"
        );
        assert_eq!(mode(&transport, 3, &reference), "default");
    }
}

#[test]
fn explicit_session_modes_bind_the_transport_form_to_the_previous_mode() {
    let (transport, root, reference) = prepared(true);
    std::fs::write(
        crate::layout::config_file(root.path()),
        "schema_version: 2\npacks: []\n",
    )
    .unwrap();
    let args = json!({"session_ref":reference,"mode":"allow-all"});
    let form = transport.call(json!(2), "session_mode_set", &args);
    assert_eq!(form["method"], "elicitation/create", "{form}");
    let competing = transport.call(
        json!(3),
        "session_mode_set",
        &json!({"session_ref":reference,"mode":"deny-asks"}),
    );
    assert_eq!(
        competing["result"]["structuredContent"]["data"]["mode"], "deny-asks",
        "{competing}"
    );
    let answer = transport.request(
        &json!({"jsonrpc":"2.0","id":form["id"],"result":{"action":"accept","content":{}}}),
    );
    assert!(answer["result"]["isError"] == true, "{answer}");
    assert_eq!(mode(&transport, 4, &reference), "deny-asks");
    let fresh = transport.call(json!(5), "session_mode_set", &args);
    assert_eq!(fresh["method"], "elicitation/create", "{fresh}");
    let decline =
        transport.request(&json!({"jsonrpc":"2.0","id":fresh["id"],"result":{"action":"decline"}}));
    assert!(decline["result"]["isError"] == true, "{decline}");
    assert_eq!(mode(&transport, 6, &reference), "deny-asks");
    let fresh = transport.call(json!(7), "session_mode_set", &args);
    assert_eq!(fresh["method"], "elicitation/create", "{fresh}");
    let answer = transport.request(
        &json!({"jsonrpc":"2.0","id":fresh["id"],"result":{"action":"accept","content":{}}}),
    );
    assert_eq!(
        answer["result"]["structuredContent"]["data"]["mode"], "allow-all",
        "{answer}"
    );
}
