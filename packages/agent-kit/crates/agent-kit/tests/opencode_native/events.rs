//! Restart a bounded publisher while the installed client holds its cursor.
use super::{oauth, prompt};
use canonic_agent_kit::{
    mcp::events::{EXTENSION, Replay},
    sessions::InputMode,
};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn definition() -> Value {
    json!({"name":"updated", "title":"Changes", "delivery":["poll"],
        "inputSchema":{"type":"object","required":["key"],"properties":{"key":{"type":"string"}}},
        "payloadSchema":{"type":"object","required":["change"],"properties":{"change":{"type":"integer"}}}})
}

fn new_log() -> Replay {
    Replay::new(&definition(), &json!({"key":"docs"}), 4, 4096).unwrap()
}

fn append(log: &mut Replay, now: Instant, change: u8) {
    let timestamp = format!("2026-01-01T00:00:00.{change:03}Z");
    assert!(
        log.append(
            &change.to_string(),
            &timestamp,
            now,
            json!({"change":change})
        )
        .unwrap()
    );
}

fn restart(mut log: Replay, now: Instant, before: u64, after: u64) -> Replay {
    let saved = log
        .checkpoint("docs", now, Duration::from_millis(before))
        .unwrap();
    drop(log);
    new_log()
        .restore("docs", now, Duration::from_millis(after), &saved)
        .unwrap()
}

fn line(message: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(message).unwrap();
    bytes.push(b'\n');
    bytes
}

#[test]
#[ignore = "requires a disposable loopback host with the installed MCP client"]
fn isolated_polling_resumes_after_publisher_recovery() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(run());
}

async fn run() {
    let now = Instant::now();
    let mut log = new_log();
    let params = json!({"name":"updated","arguments":{"key":"docs"}});
    let mut cursor = log.poll(&params, now, 4, 1000).unwrap()["cursor"].take();
    append(&mut log, now, 1);
    let (_temp, client) =
        oauth::launch_with("AGENT_KIT_LIVE_MCP_EVENTS", super::Network::ClientLoopback);
    let mut io = client
        .exchange(
            line(&json!({"cursor":cursor})),
            InputMode::Interactive,
            prompt::limits(),
        )
        .unwrap();
    let mut polls = 0;
    for _ in 0..16 {
        let message = io.next_record().await.expect("installed event client");
        if message["complete"] == true {
            assert_eq!(message["cursor"], cursor);
            assert_eq!(polls, 4);
            let child = io.finish().await.unwrap().unwrap();
            let (status, tail) = child.capture(vec![], prompt::limits()).await.unwrap();
            assert!(status.success());
            assert_eq!(tail, Vec::<u8>::new());
            return;
        }
        if let Some(stage) = message["stage"].as_str() {
            assert!(matches!(stage, "start" | "1" | "2" | "4"));
            panic!("polling failed at {stage}");
        }
        let frame = &message["request"];
        let mut result = match frame["method"].as_str().unwrap() {
            "server/discover" => json!({
                "supportedVersions":["2026-07-28"], "ttlMs":0, "cacheScope":"private",
                "capabilities":{"extensions":{EXTENSION:{}}},
                "_meta":{"io.modelcontextprotocol/serverInfo":{"name":"events","version":"1"}}
            }),
            "events/list" => json!({"events":[definition()]}),
            "events/poll" => {
                polls += 1;
                let input = &frame["params"];
                assert_eq!(input["cursor"], cursor);
                if polls == 4 {
                    assert!(input.get("maxAgeMs").is_none());
                } else {
                    assert_eq!(input["maxAgeMs"], 100);
                }
                let response = log.poll(input, now, 4, 1000).unwrap();
                cursor.clone_from(&response["cursor"]);
                if polls == 1 {
                    append(&mut log, now, 2);
                    log = restart(log, now, 0, 5);
                } else if polls == 2 {
                    append(&mut log, now, 3);
                    log = restart(log, now, 5, 106);
                    append(&mut log, now, 4);
                }
                response
            }
            _ => panic!("unexpected event client request"),
        };
        result["resultType"] = "complete".into();
        io.send(&line(
            &json!({"jsonrpc":"2.0","id":frame["id"],"result":result}),
        ))
        .await
        .unwrap();
    }
    panic!("event client did not finish")
}
