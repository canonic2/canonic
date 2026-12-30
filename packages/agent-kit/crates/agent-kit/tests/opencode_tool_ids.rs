#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::models::tool_ids;
use serde_json::{Value, json};

fn row(key: &str, hosted: bool) -> Value {
    json!({"type":"assistant","model":{"providerID":"local","id":"one"},
        "content":[{"type":"tool","id":key,"executed":hosted}]})
}

#[test]
fn calls_retain_their_owner_and_use_utf16_limits_across_providers() {
    let limit = "💡".repeat(20);
    let long = format!("{limit}x");
    let rows = [row(&long, true), row(&long, false), row(&limit, false)];
    let same = json!({"providerID":"local","id":"one","variant":"large"});
    assert_eq!(tool_ids::project(&rows, &same).unwrap(), rows);
    let next = json!({"providerID":"local","id":"two"});
    let within = tool_ids::project(&rows, &next).unwrap();
    assert_eq!(within[0], rows[0]);
    assert_eq!(within[2], rows[2]);
    let alias = within[1]["content"][0]["id"].as_str().unwrap();
    assert_eq!(alias.len(), 37);
    assert!(alias.starts_with("call_"));
    let other = json!({"providerID":"remote","id":"one"});
    let across = tool_ids::project(&rows, &other).unwrap();
    assert_eq!(across[0]["content"][0]["id"], alias);
    assert_eq!(across[1], within[1]);
    assert_eq!(rows[1]["content"][0]["id"], long);
}

#[test]
fn reserve_later_aliases_and_completed_native_results_before_assigning_names() {
    let key = "x".repeat(55);
    let target = json!({"providerID":"remote","id":"next"});
    let mut rows = vec![row(&key, false)];
    let first = tool_ids::project(&rows, &target).unwrap();
    let alias = first[0]["content"][0]["id"].as_str().unwrap();
    rows.push(row(alias, false));
    let second = tool_ids::project(&rows, &target).unwrap();
    let retry = &second[0]["content"][0]["id"];
    assert_ne!(retry, alias);
    assert_eq!(second[1], rows[1]);
    rows.push(
        json!({"type":"compaction","status":"completed","native":{"messages":[
            {"role":"tool","content":[{"type":"tool-result","id":retry}]}
        ]}}),
    );
    rows.push(row(&key, false));
    let replay = tool_ids::project(&rows, &target).unwrap();
    assert_ne!(replay[0], second[0]);
    assert_ne!(replay[0], first[0]);
    assert_eq!(replay[0], replay[3]);
    assert_eq!(replay[2], rows[2]);
    rows[2]["status"] = json!("error");
    assert_eq!(tool_ids::project(&rows, &target).unwrap()[0], second[0]);
    rows[1]["content"][0]["id"] = Value::Null;
    assert!(tool_ids::project(&rows, &target).is_err());
}

#[cfg(feature = "sessions")]
#[test]
fn proxy_routes_pair_calls_with_results_and_preserve_app_instructions() {
    use canonic_agent_kit::sessions::{inference::Format, proxy::Route};
    let long = "z".repeat(91);
    let source = json!({"providerID":"vendor","id":"one"});
    let next = json!({"providerID":"vendor","id":"two"});
    let body = json!({"model":"visible","system":"host prompt","max_tokens":50,
    "tools":[{"name":"lookup","description":"lookup","input_schema":{"type":"object"}}],
    "messages":[
        {"role":"user","content":"question"},
        {"role":"assistant","content":[{"type":"tool_use","name":"lookup","id":long,"input":{"id":long}}]},
        {"role":"user","content":[{"type":"tool_result","tool_use_id":long,"content":"answer"}]}
    ]});
    assert_eq!(
        tool_ids::for_messages(&body, &source, &source).unwrap(),
        body
    );
    let projected = tool_ids::for_messages(&body, &source, &next).unwrap();
    let call = &projected["messages"][1]["content"][0];
    assert_eq!(call["input"]["id"], long);
    let alias = &call["id"];
    assert_ne!(alias, &long);
    let bytes = projected.to_string();
    let route = |format| {
        Route {
            format,
            alias: "visible",
            model: "private",
            max_output: 100,
        }
        .prepare(bytes.as_bytes())
    };
    let chat = route(Format::ChatCompletions).unwrap();
    let messages = &chat.body()["messages"];
    assert_eq!(messages[0]["content"], "host prompt");
    assert_eq!(&messages[2]["tool_calls"][0]["id"], alias);
    assert_eq!(&messages[3]["tool_call_id"], alias);
    let responses = route(Format::Responses).unwrap();
    assert_eq!(&responses.body()["input"][1]["call_id"], alias);
    assert_eq!(&responses.body()["input"][2]["call_id"], alias);
    assert_eq!(body["messages"][1]["content"][0]["id"], long);
}
