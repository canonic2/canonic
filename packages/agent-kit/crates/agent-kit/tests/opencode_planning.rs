#![cfg(feature = "opencode")]
//! Check the shape and ordering of declarations that reach a provider.
use canonic_agent_kit::opencode::models::{
    compatibility::ToolUpdate::{Add, Remove, Replace},
    updates::{Projection, flatten},
};
use serde_json::{Value, json};

fn tool(id: &str) -> Value {
    json!({"name":id,"inputSchema":{"type":"object"}})
}
fn marker(add: &[Value], remove: &[&str]) -> Value {
    json!({"role":"system","content":[],"tools":{"add":add,"remove":remove}})
}
fn transcript() -> Projection {
    Projection {
        tools: vec![tool("read"), tool("edit")],
        replayed: true,
        messages: vec![
            json!({"role":"system","content":"host","id":"policy","tools":{"add":[tool("find")]}}),
            json!({"role":"user","content":"request"}),
            marker(&[], &["edit", "unavailable"]),
            json!({"role":"assistant","content":"more"}),
            marker(&[tool("edit")], &[]),
            marker(&[tool("list")], &[]),
            marker(&[], &["absent"]),
        ],
    }
}

#[test]
fn route_cutoff_respects_prior_declarations_and_never_injects_text() {
    let request = transcript();
    let full = request
        .plan(&[Add, Remove, Replace], |item| {
            if item.index == 2 {
                assert_eq!(item.removed, [&tool("edit")]);
            }
            true
        })
        .unwrap();
    assert_eq!(full.tools, [tool("read"), tool("edit"), tool("find")]);
    assert_eq!(
        full.messages[0],
        json!({"role":"system","content":"host","id":"policy"})
    );
    assert_eq!(full.messages[2], marker(&[], &["edit"]));
    assert_eq!(full.messages.len(), 6);
    let limited = request.plan(&[Add, Remove], |_| true).unwrap();
    assert_eq!(limited.tools, [tool("read"), tool("find"), tool("edit")]);
    assert_eq!(limited.messages.len(), 4);
    assert_eq!(limited.messages[3], marker(&[tool("list")], &[]));
    let folded = request.plan(&[], |_| true).unwrap();
    assert_eq!(folded.messages.len(), 3);
    assert_eq!(
        folded.tools,
        [tool("read"), tool("find"), tool("edit"), tool("list")]
    );
    let denied = request
        .plan(&[Add, Remove, Replace], |item| item.index < 5)
        .unwrap();
    assert_eq!(denied.tools, folded.tools);
    assert_eq!(denied.messages, folded.messages);
    assert_eq!(request.messages.len(), 7);
}

#[test]
fn namespace_leaf_withdrawal_requires_removal_and_flattening_rejects_collisions() {
    let group = |tools: Vec<Value>| json!({"name":"repo","type":"namespace","tools":tools});
    let nested = json!({"name":"local","type":"namespace","tools":[tool("read")]});
    let tools = vec![group(vec![nested, tool("status")])];
    assert_eq!(
        flatten(&tools).unwrap(),
        [tool("repo_local_read"), tool("repo_status")]
    );
    assert!(flatten(&[tools[0].clone(), tool("repo_status")]).is_err());
    let replace = group(vec![tool("status")]);
    let proposal = Projection {
        tools,
        messages: vec![
            json!({"role":"user","content":"list"}),
            marker(std::slice::from_ref(&replace), &[]),
        ],
        replayed: true,
    };
    assert_eq!(
        proposal.plan(&[Replace], |_| true).unwrap().tools,
        [replace]
    );
    assert_eq!(
        proposal
            .plan(&[Remove, Replace], |_| true)
            .unwrap()
            .messages,
        proposal.messages
    );
}

#[test]
fn malformed_declarations_are_refused_even_for_a_route_that_folds_them() {
    let mut request = transcript();
    for invalid in [
        json!({"add":null}),
        json!({"remove":[null]}),
        json!({"add":[tool("a"),tool("a")]}),
        json!({"rename":["foo"]}),
    ] {
        request.messages[2]["tools"] = invalid;
        assert!(request.plan(&[], |_| true).is_err());
    }
}
