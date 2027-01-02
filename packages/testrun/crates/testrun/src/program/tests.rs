use super::*;

#[test]
fn a_goal_run_leaves_its_new_data_root_private_for_the_manager() {
    let temporary = tempfile::tempdir().unwrap();
    let data = temporary.path().join("data");
    let base = runs_root_at(&data).unwrap();
    let _run = RunRoot::create(&base, "acme").unwrap();
    crate::artifacts::check_private_directory(&data).unwrap();
    assert_eq!(runs_root_at(&data).unwrap(), base);
}

/// A minimal stdio MCP server: answers initialize, tools/list and
/// tools/call by method, echoing the request id.
#[cfg(unix)]
const MCP_SERVER: &str = r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"acme","version":"1.0.0"}}}\n' "$id";;
    *'"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"greet","inputSchema":{"type":"object"},"outputSchema":{"type":"object","properties":{"greeting":{"type":"string"}},"required":["greeting"]}},{"name":"fail","inputSchema":{"type":"object"}}]}}\n' "$id";;
    *'"name":"greet"'*)
      printf '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}\n'
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"hi"}],"structuredContent":{"greeting":"hi"}}}\n' "$id";;
    *'"name":"fail"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"isError":true,"content":[{"type":"text","text":"no such user"}]}}\n' "$id";;
    *'"id"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id";;
  esac
done
"#;

#[cfg(unix)]
fn root() -> tempfile::TempDir {
    tempfile::tempdir().unwrap()
}

#[cfg(unix)]
async fn connect(owners: &Owners, args: Value) -> Value {
    owners.call("program_connect", args).await.unwrap()
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_sessions_report_exit_and_output() {
    let dir = root();
    let owners = Owners::default();
    let connected = connect(
        &owners,
        json!({"kind":"command","program":"/bin/sh","args":["-c","echo out; echo err >&2; pwd; exit 3"],"root":dir.path(),"waitMs":10000}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    assert!(id.starts_with("command:"));
    assert_eq!(connected["exit"]["code"], 3, "{connected}");
    let output = connected["output"]["entries"].as_array().unwrap();
    for (source, text) in [("stdout", "out"), ("stderr", "err")] {
        assert!(
            output
                .iter()
                .any(|row| row["source"] == source && row["text"].as_str().unwrap().contains(text))
        );
    }
    assert_eq!(connected["environment"]["TZ"], "UTC");
    // The inherited PATH never shows the host user's home.
    let home = dirs::home_dir().unwrap();
    assert!(
        !connected
            .to_string()
            .contains(home.to_string_lossy().as_ref()),
        "{connected}"
    );
    let waited = owners
        .call(
            "program_wait",
            json!({"targetId":id,"exit":3,"timeoutMs":20000}),
        )
        .await
        .unwrap();
    assert_eq!(waited["outcome"], "settled", "{waited}");
    assert_eq!(
        waited["noOutput"], true,
        "connect returned the output: {waited}"
    );
    let observed = owners
        .call("program_observe", json!({"targetId":id}))
        .await
        .unwrap();
    let text = observed["output"]["text"].as_str().unwrap();
    assert!(text.contains("out") && text.contains("err"), "{text}");
    assert!(
        text.contains("/work"),
        "the program starts in the run's work directory: {text}"
    );
    assert_eq!(observed["exit"]["code"], 3);
    let cursor = observed["nextCursor"].as_str().unwrap();
    let again = owners
        .call("program_observe", json!({"targetId":id,"cursor":cursor}))
        .await
        .unwrap();
    assert_eq!(again["noOutput"], true);
    // A wait with a cursor returns only the output after it.
    let waited = owners
        .call(
            "program_wait",
            json!({"targetId":id,"exit":3,"cursor":cursor,"timeoutMs":1000}),
        )
        .await
        .unwrap();
    assert_eq!(waited["outcome"], "settled", "{waited}");
    assert_eq!(waited["noOutput"], true, "{waited}");
    let closed = owners
        .call("program_disconnect", json!({"targetId":id}))
        .await
        .unwrap();
    assert_eq!(closed["closed"], true);
    assert!(!owners.active());
    let missing = owners
        .call("program_status", json!({"targetId":id}))
        .await
        .unwrap_err();
    assert_eq!(missing.code, "NOT_CONNECTED");
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_sessions_drive_a_prompt_and_save_a_goal() {
    let dir = root();
    let owners = Owners::default();
    let connected = connect(
        &owners,
        json!({"kind":"terminal","program":"/bin/sh","args":["-c","printf 'Name: '; read name; printf '\\033[1mHello %s\\033[0m\\n' \"$name\"; sleep 1"],"root":dir.path(),"size":{"cols":60,"rows":10}}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let waited = owners
        .call(
            "program_wait",
            json!({"targetId":id,"text":"Name:","timeoutMs":20000}),
        )
        .await
        .unwrap();
    assert_eq!(waited["outcome"], "settled", "{waited}");
    assert_eq!(waited["screen"]["cols"], 60);
    owners
        .call("program_act", json!({"targetId":id,"actions":[{"action":"type","text":"Ada"},{"action":"press","keys":["Enter"]}]}))
        .await
        .unwrap();
    let waited = owners
        .call(
            "program_wait",
            json!({"targetId":id,"text":"Hello Ada","timeoutMs":20000}),
        )
        .await
        .unwrap();
    assert_eq!(waited["outcome"], "settled", "{waited}");
    let styles = waited["screen"]["styles"].as_array().unwrap();
    assert!(
        styles.iter().any(|s| s["style"]["bold"] == true),
        "{styles:?}"
    );
    let refused = owners
        .call(
            "program_act",
            json!({"targetId":id,"actions":[{"action":"mcp_call","tool":"x"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "INVALID_ARGUMENT");
    assert_eq!(refused.details.unwrap()["dispatched"], false);
    // The program never enabled mouse reporting, so the click sends nothing.
    let refused = owners
        .call(
            "program_act",
            json!({"targetId":id,"actions":[{"action":"click","text":"Hello"}]}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "MOUSE_DISABLED");
    assert_eq!(refused.details.unwrap()["dispatched"], false);
    let goal = dir.path().join("goals/recorded.yaml");
    let closed = owners
        .call(
            "program_disconnect",
            json!({"targetId":id,"saveGoal":goal.to_string_lossy()}),
        )
        .await
        .unwrap();
    assert_eq!(closed["savedGoal"]["path"], json!(goal));
    let text = std::fs::read_to_string(&goal).unwrap();
    let doc: Value = serde_saphyr::from_str(&text).unwrap();
    let steps = &doc["steps"];
    assert_eq!(steps[0]["with"]["cols"], 60);
    assert_eq!(steps[1]["with"]["text"], "Name:");
    assert_eq!(steps[2]["with"]["text"], "Ada");
    assert_eq!(steps[3]["with"]["keys"], json!(["Enter"]));
}

/// Waits without a cursor return each output once, a compact wait on a
/// redrawing terminal stays the size of its screen, and neither hides output
/// from `observe` or an earlier cursor.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn terminal_waits_do_not_repeat_output() {
    let dir = root();
    let owners = Owners::default();
    // Each line redraws the screen many times, then shows the line it read.
    let script = r#"stty -echo; echo ready; while read -r line; do
  i=0; while [ $i -lt 400 ]; do printf '\033[H\033[2J\033[1mframe %s\033[0m of a redrawing screen\n' $i; i=$((i+1)); done
  echo "done $line"; done"#;
    let connected = connect(
        &owners,
        json!({"kind":"terminal","program":"/bin/sh","args":["-c",script],"root":dir.path()}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let wait = |mut args: Value| {
        args["targetId"] = json!(id);
        args["timeoutMs"] = json!(20000);
        owners.call("program_wait", args)
    };
    // The screen shows output just before the transcript records it.
    let session = owners.get(&json!({"targetId":id})).unwrap();
    let recorded = async |line: &str| {
        let line = format!("{line}\r\n");
        let deadline = Instant::now() + Duration::from_secs(20);
        session
            .shared
            .until(deadline, |state| {
                String::from_utf8_lossy(&state.transcript.stdout)
                    .contains(&line)
                    .then_some(())
            })
            .await
            .expect("the transcript records the line");
    };
    let redraw = |line: &str| {
        owners.call(
            "program_act",
            json!({"targetId":id,"actions":[{"action":"type","text":format!("{line}\n")}]}),
        )
    };
    recorded("ready").await;
    let ready = wait(json!({"text":"ready"})).await.unwrap();
    assert!(
        ready["output"]["text"].as_str().unwrap().contains("ready"),
        "{ready}"
    );
    let again = wait(json!({"text":"ready"})).await.unwrap();
    assert_eq!(again["outcome"], "settled", "{again}");
    assert_eq!(again["noOutput"], true, "{again}");

    redraw("one").await.unwrap();
    recorded("done one").await;
    let limited = wait(json!({"text":"done one","limit":1000})).await.unwrap();
    assert_eq!(limited["outcome"], "settled", "{limited}");
    assert_eq!(limited["output"]["truncatedBefore"], true, "{limited}");
    let text = limited["output"]["text"].as_str().unwrap();
    assert!(text.contains("done one"), "{text}");
    assert!(text.len() <= 1000, "{text}");
    let earlier = again["nextCursor"].as_str().unwrap();
    let reread = wait(json!({"text":"done one","cursor":earlier}))
        .await
        .unwrap();
    assert!(
        reread["output"]["text"]
            .as_str()
            .unwrap()
            .contains("frame 0"),
        "{reread}"
    );

    redraw("two").await.unwrap();
    let compact = wait(json!({"text":"done two","compact":true}))
        .await
        .unwrap();
    assert_eq!(compact["matched"], true, "{compact}");
    assert!(compact["nextCursor"].is_string(), "{compact}");
    assert!(
        compact["screen"]["lines"].to_string().contains("done two"),
        "{compact}"
    );
    assert!(compact.get("output").is_none(), "{compact}");
    assert!(compact["screen"].get("styles").is_none(), "{compact}");
    recorded("done two").await;
    let newest = owners
        .call("program_observe", json!({"targetId":id}))
        .await
        .unwrap();
    assert!(
        newest["output"]["text"]
            .as_str()
            .unwrap()
            .contains("done two"),
        "{newest}"
    );
    assert_eq!(newest["output"]["truncatedBefore"], true, "{newest}");
    owners
        .call("program_disconnect", json!({"targetId":id}))
        .await
        .unwrap();
}

/// A command's text wait still matches output an earlier result returned,
/// and its compact form keeps the text once.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn command_waits_match_returned_output_without_repeating_it() {
    let dir = root();
    let owners = Owners::default();
    let connected = connect(
        &owners,
        json!({"kind":"command","program":"/bin/sh","args":["-c","echo first; read line; echo second; read line"],"root":dir.path(),"waitMs":0}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let wait = |text: &str| {
        owners.call(
            "program_wait",
            json!({"targetId":id,"text":text,"compact":true,"timeoutMs":20000}),
        )
    };
    let first = wait("first").await.unwrap();
    assert_eq!(first["output"]["text"], "first\n", "{first}");
    assert!(first["output"].get("entries").is_none(), "{first}");
    assert!(first.get("screen").is_none(), "{first}");
    let again = wait("first").await.unwrap();
    assert_eq!(again["matched"], true, "{again}");
    assert_eq!(again["output"]["text"], "", "{again}");
    owners
        .call(
            "program_act",
            json!({"targetId":id,"actions":[{"action":"type","text":"next\n"}]}),
        )
        .await
        .unwrap();
    let second = wait("second").await.unwrap();
    assert_eq!(second["output"]["text"], "second\n", "{second}");
    owners
        .call("program_disconnect", json!({"targetId":id}))
        .await
        .unwrap();
}

/// A refused `saveGoal` leaves the target connected and its run root in
/// place, so a retry can save elsewhere and still stop the program.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_refused_save_goal_keeps_the_session() {
    let dir = root();
    let owners = Owners::default();
    let connected = connect(
        &owners,
        json!({"kind":"command","program":"/bin/sh","args":["-c","sleep 30"],"root":dir.path()}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let run_root = PathBuf::from(connected["runRoot"].as_str().unwrap());
    for file in ["goals/old.md", "goals/old.goal"] {
        let refused = owners
            .call("program_disconnect", json!({"targetId":id,"saveGoal":file}))
            .await
            .unwrap_err();
        assert_eq!(refused.code, "INVALID_ARGUMENT");
        assert!(!dir.path().join(file).exists());
    }
    let existing = dir.path().join("goals/explored.yaml");
    std::fs::create_dir_all(existing.parent().unwrap()).unwrap();
    std::fs::write(&existing, "# kept\n").unwrap();
    let refused = owners
        .call(
            "program_disconnect",
            json!({"targetId":id,"saveGoal":existing.to_string_lossy()}),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "GOAL_EXISTS");
    assert_eq!(std::fs::read_to_string(&existing).unwrap(), "# kept\n");
    let status = owners
        .call("program_status", json!({"targetId":id}))
        .await
        .unwrap();
    assert_eq!(status["state"], "running", "{status}");
    assert!(
        run_root.exists(),
        "the run root stays while the program runs"
    );
    let other = dir.path().join("goals/other.yaml");
    let closed = owners
        .call(
            "program_disconnect",
            json!({"targetId":id,"saveGoal":other.to_string_lossy()}),
        )
        .await
        .unwrap();
    assert_eq!(closed["savedGoal"]["path"], json!(other));
    assert_eq!(closed["exit"]["killed"], true, "{closed}");
    assert!(!run_root.exists());
    assert!(!owners.active());
}

/// `status` reports guard findings while the program still runs.
#[cfg(target_os = "macos")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_reports_live_violations() {
    let dir = root();
    let outside = dir.path().canonicalize().unwrap().join("outside.txt");
    let owners = Owners::default();
    let script = format!("echo out > '{}'; sleep 30", outside.display());
    let connected = connect(
        &owners,
        json!({"kind":"command","program":"/bin/sh","args":["-c",script],"root":dir.path()}),
    )
    .await;
    assert_eq!(
        connected["isolation"]["violationReporting"], true,
        "{connected}"
    );
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(15);
    let status = loop {
        let status = owners
            .call("program_status", json!({"targetId":id}))
            .await
            .unwrap();
        if !status["violations"].as_array().unwrap().is_empty() || Instant::now() > deadline {
            break status;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(status["state"], "running", "{status}");
    let violations = status["violations"].as_array().unwrap();
    assert!(
        violations
            .iter()
            .any(|v| v["operation"] == "write"
                && v["target"].as_str().unwrap().ends_with("outside.txt")),
        "{status}"
    );
    assert!(!outside.exists());
    owners
        .call("program_disconnect", json!({"targetId":id}))
        .await
        .unwrap();
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mcp_sessions_classify_results() {
    let dir = root();
    let server = dir.path().join("acme-mcp");
    std::fs::write(&server, MCP_SERVER).unwrap();
    std::fs::set_permissions(&server, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    let owners = Owners::default();
    let connected = connect(
        &owners,
        json!({"kind":"mcp","program":server,"root":dir.path()}),
    )
    .await;
    let id = connected["targetId"].as_str().unwrap().to_owned();
    let status = owners
        .call("program_status", json!({"targetId":id}))
        .await
        .unwrap();
    assert_eq!(status["mcp"]["server"]["name"], "acme");
    assert_eq!(status["mcp"]["negotiation"], "initialize");
    let acted = owners
        .call(
            "program_act",
            json!({"targetId":id,"actions":[
                {"action":"mcp_call","tool":"greet","arguments":{}},
                {"action":"mcp_call","tool":"fail"},
                {"action":"mcp_request","method":"acme/unknown"},
            ]}),
        )
        .await
        .unwrap();
    let results = acted["results"].as_array().unwrap();
    assert_eq!(results[0]["result"]["ok"], true, "{acted}");
    assert_eq!(results[1]["result"]["errorClass"], "tool");
    assert_eq!(results[2]["result"]["errorClass"], "protocol");
    let waited = owners
        .call(
            "program_wait",
            json!({"targetId":id,"message":"notifications/progress","timeoutMs":5000}),
        )
        .await
        .unwrap();
    assert_eq!(waited["outcome"], "settled");
    assert_eq!(waited["message"]["params"]["progress"], 1);
    owners
        .call("program_disconnect", json!({"targetId":id}))
        .await
        .unwrap();
}

#[test]
fn selects_program_calls() {
    assert!(selected("connect", &json!({"kind":"terminal"})));
    assert!(!selected("connect", &json!({"engine":"chromium"})));
    assert!(selected("wait", &json!({"targetId":"mcp:1"})));
    assert!(!selected("wait", &json!({"targetId":"browser:1"})));
    assert!(handles("program_act"));
    assert_eq!(
        signal_number("sigint").unwrap(),
        signal_number("INT").unwrap()
    );
    assert!(signal_number("NOPE").is_err());
}

#[test]
fn wait_conditions_need_exactly_one() {
    assert!(matches!(
        WaitFor::from_args(&json!({"exit":true})).unwrap(),
        WaitFor::Exit(None)
    ));
    assert!(matches!(
        WaitFor::from_args(&json!({"exit":2})).unwrap(),
        WaitFor::Exit(Some(2))
    ));
    assert!(WaitFor::from_args(&json!({})).is_err());
    assert!(WaitFor::from_args(&json!({"text":"a","regex":"b"})).is_err());
    assert!(WaitFor::from_args(&json!({"regex":"("})).is_err());
}
