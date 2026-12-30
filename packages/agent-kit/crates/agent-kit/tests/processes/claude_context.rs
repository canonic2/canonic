//! Local summary control messages against a signed-out Claude Code process.
use super::{PathBuf, Value, json, limits, offline_command, runtime};
use canonic_agent_kit::{
    claude::context::{Query, Window},
    sessions::{Exchange, InputMode, NativeProcess},
};

async fn control(child: &mut Exchange, frame: Value) -> Value {
    let mut line = serde_json::to_vec(&frame).unwrap();
    line.push(b'\n');
    child.send(&line).await.unwrap();
    loop {
        let next = child
            .next_record()
            .await
            .expect("provider control response");
        assert_ne!(next["type"], "control_request", "unsolicited input");
        if next["type"] == "control_response"
            && next["response"]["request_id"] == frame["request_id"]
        {
            assert_eq!(next["response"]["subtype"], "success");
            return next;
        }
    }
}

#[test]
#[ignore = "Requires the selected macOS Claude Code binary and host sandbox access"]
fn offline_claude_reports_the_effective_context_window_without_a_model_turn() {
    let program = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_BINARY").expect("provider"));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut command = offline_command(&root, &program);
    command
        .env("PATH", "/usr/bin:/bin")
        .env("CLAUDE_CONFIG_DIR", &root)
        .env("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "200000")
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .args([
            "-p",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--no-session-persistence",
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--tools",
            "",
            "--model",
            "claude-opus-4-6[1m]",
        ]);
    runtime().block_on(async {
        let mut child = NativeProcess::spawn(command.into())
            .unwrap()
            .exchange(Vec::new(), InputMode::Interactive, limits())
            .unwrap();
        control(
            &mut child,
            json!({"type":"control_request","request_id":"start",
            "request":{"subtype":"initialize"}}),
        )
        .await;
        let catalog = canonic_agent_kit::claude::models::Query::new("models").unwrap();
        let reply = control(&mut child, catalog.frame()).await;
        let choices = catalog.finish(&reply).expect("native model catalog");
        let model = choices.models().first().expect("native model entry");
        let selected = choices.select(&model.value, None).unwrap();
        assert_eq!(selected.arguments(), ["--model", model.value.as_str()]);
        println!(
            "Claude returned {} model selections",
            choices.models().len()
        );
        let query = Query::new("usage").unwrap();
        let reply = control(&mut child, query.frame()).await;
        let sample = query.finish(&reply).expect("native context summary");
        println!(
            "Claude window {:?}, threshold {:?}",
            sample.window.limit, sample.window.compact_at
        );
        assert!(sample.automatic);
        assert_eq!(
            sample.window,
            Window::estimate(Some(1_000_000), Some(200_000), 33_000)
        );
        let process = child.finish().await.unwrap().unwrap();
        assert!(
            process
                .capture(Vec::new(), limits())
                .await
                .unwrap()
                .0
                .success()
        );
    });
}
