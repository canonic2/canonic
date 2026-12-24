use super::oauth;
use canonic_agent_kit::opencode::claude::{
    connection::Connection,
    instructions,
    sync::{Capture, Prompt, Record},
};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path};

const MEDIA: &str = "Attached media from tool result:";

#[test]
#[ignore = "requires the installed OpenCode Claude Agent session registry"]
fn isolated_claude_registry_refuses_missing_directory_and_forgets_profiles() {
    use canonic_agent_kit::opencode::claude::{pool::Policy, sync::Keys};
    let policy = Policy::opencode(2);
    let session = "private";
    let profile = "/example/test";
    let keys = Keys::new(session).unwrap();
    let key = keys.key(Some(profile)).unwrap();
    let input = json!({"session":session,"profile":profile,"profileKey":key,
        "idle":policy.idle.as_millis(),"handover":policy.handover.as_millis(),
        "events":[["get",key],["directory","missing"],["remove",keys.key(None).unwrap()],
            ["scan",keys.profile_prefix()],["remove",key]]});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_CLAUDE_REGISTRY",
        serde_json::to_vec(&input).unwrap(),
    );
}

fn build(messages: &[Value], previous: Option<&Record>, capture: &Capture<'_>) -> (Record, Value) {
    let prompt = Prompt {
        messages,
        media_marker: Some(MEDIA),
    };
    let record = Record::capture("native", prompt, previous, capture).expect("capture");
    let pairs = capture.tool_messages.iter().collect::<Vec<_>>();
    let data = json!({"prompt":messages,"previous":previous.map(Record::snapshot),
        "reply":capture.reply,"userID":capture.user_id,"messageID":capture.message_id,
        "toolMessages":pairs,"record":record.snapshot()});
    (record, data)
}

fn case(messages: &[Value], record: &Record) -> Value {
    let prompt = Prompt {
        messages,
        media_marker: Some(MEDIA),
    };
    json!({"record":record.snapshot(),"prompt":messages,
        "decision":prompt.decide(Some(record)).expect("decision"),
        "groups":prompt.groups(record.history()).expect("groups"),
        "boundary":prompt.boundary(record).expect("boundary")})
}

#[test]
#[ignore = "requires isolated OpenCode Claude Agent sync and instruction modules"]
fn isolated_claude_checkpoint_and_launch_readers_agree() {
    let system = [
        json!({"text":"identity"}),
        json!({"text":"raw"}),
        json!({"text":"fallback","metadata":{"experimental":{"instructions":[
            {"key":"core/date","text":"clock"},{"key":"app/task","text":"local"},
            {"key":"core/environment","text":"workspace"}]}}}),
        json!({"text":"malformed","metadata":{"experimental":{"instructions":[{"key":"other"}]}}}),
    ];
    let provider = json!({"settings":{"configDir":["/work/a","/work/b"],"baseURL":"https://example.invalid",
        "headerTimeout":500,"chunkTimeout":3000,"apiKey":"synthetic"},
        "headers":{"x-example":"example","x-order":"second"},"body":{"stream":true}});
    let conn = Connection::read(&provider, Path::new("/work"), Path::new("/home/example")).unwrap();
    let text =
        |role: &str, value: &str| json!({"role":role,"content":[{"type":"text","text":value}]});
    let mut messages = vec![
        json!({"role":"system","content":"first"}),
        text("user", "one"),
        text("user", "two"),
    ];
    let reply = [
        json!({"type":"text","text":"answer"}),
        json!({"type":"reasoning","text":"hidden"}),
        json!({"type":"tool-call","toolCallId":"q","toolName":"lookup","input":{"z":[3.5,1],"a":"ok"}}),
    ];
    let (first, initial) = build(
        &messages,
        None,
        &Capture {
            user_id: Some("user"),
            reply: &reply,
            message_id: Some("assistant"),
            ..Capture::default()
        },
    );
    messages.push(json!({"role":"assistant","content":reply}));
    messages.push(
        json!({"role":"tool","content":[{"type":"tool-result","toolCallId":"q",
        "toolName":"lookup","output":{"type":"content","providerOptions":{"app":true},
        "value":[{"type":"text","text":"yes","providerOptions":{"app":false}}]}}]}),
    );
    messages.push(
        json!({"role":"user","content":[{"type":"text","text":MEDIA},
        {"type":"file","mediaType":"image/png","data":"YQ=="}]}),
    );
    let (second, tools) = build(
        &messages,
        Some(&first),
        &Capture {
            tool_messages: BTreeMap::from([("q", "tool")]),
            ..Capture::default()
        },
    );
    messages.push(text("user", "follow up"));
    let (third, last) = build(
        &messages,
        Some(&second),
        &Capture {
            user_id: Some("last"),
            interrupted: true,
            ..Capture::default()
        },
    );
    let mut cases = vec![
        case(&messages, &first),
        case(&messages, &second),
        case(&messages, &third),
    ];
    messages.swap(1, 2);
    messages.push(text("user", "appended"));
    cases.push(case(&messages, &third));
    messages.pop();
    messages.push(text("assistant", "interrupted"));
    messages.push(text("user", "resume"));
    cases.push(case(&messages, &third));
    messages[3] = text("assistant", "edited");
    cases.push(case(&messages, &third));
    messages[1] = text("user", "other");
    cases.push(case(&messages, &third));
    let input = json!({"system":system,"instructions":instructions::from_system(&system).unwrap().join("\n\n"),
        "provider":provider,"environment":conn.environment,"builds":[initial,tools,last],"cases":cases,
        "prompt":messages,"utility":instructions::utility(&messages).unwrap()});
    oauth::exercise_input(
        "AGENT_KIT_LIVE_CLAUDE_SYNC",
        serde_json::to_vec(&input).unwrap(),
    );
}
