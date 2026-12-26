//! Isolated health checks through retained stdio and the CLI inspection owners.
use super::*;
use crate::{configuration::Bundle, diagnostics::Log, mcp};
use std::{fmt::Write as _, sync::Arc, time::Instant};

const TOOLS: [&str; 2] = ["status", "doctor"];

fn registered_project(count: usize) -> (assert_fs::TempDir, Context, PathBuf) {
    let project = assert_fs::TempDir::new().unwrap();
    let root = project.path();
    let connections: serde_json::Map<String, Value> = (0..count)
        .map(|index| {
            let name = format!("acme-{index}");
            (name.clone(), json!({"transport":{"type":"stdio","command":"acme-server","args":[name]},"agents":{"claude":name,"codex":name}}))
        })
        .collect();
    let bundle = Bundle::capture(
        &json!({"schema_version":1,"packs":[],"mcp":connections}).to_string(),
        &[],
        None,
    )
    .unwrap();
    let context = review::mcp::initialize_fixture(root, &bundle);
    let cache = root.join("compiled-cache");
    review::files::relocate_cache(&context, &cache).unwrap();
    let path = root.join(".codex/config.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let settings = format!("[acme_project_settings]\n{}", filler(256));
    fs::write(&path, settings).unwrap();
    let meta = review::project::metadata(&review::project::checkpoint(&context).unwrap());
    let plan = setup::prepare(
        root,
        &meta,
        IntegrationChoice::Agents(IntegrationChoice::bits(&["claude", "codex"]).unwrap()),
    )
    .unwrap()
    .unwrap();
    apply(&context, &meta, &plan).unwrap();
    let policy = review::files::load(root).unwrap();
    let plan = review::files::plans(&cache).join(format!("{}.bin", policy.digest));
    assert!(plan.is_file());
    println!(
        "fixture bindings_per_agent={count} binary_bytes={} project_codex_bytes={} project_claude_mcp_bytes={} plan_bytes={}",
        fs::metadata(std::env::current_exe().unwrap())
            .unwrap()
            .len(),
        fs::metadata(path).unwrap().len(),
        fs::metadata(root.join(".mcp.json")).unwrap().len(),
        fs::metadata(&plan).unwrap().len()
    );
    (project, context, plan)
}

fn filler(rows: usize) -> String {
    let mut settings = String::new();
    let value = "a".repeat(486);
    for index in 0..rows {
        writeln!(settings, "setting_{index} = \"{value}\"").unwrap();
    }
    settings
}

fn transport(context: &Context, log: Option<&Arc<Log>>) -> mcp::tests::Transport {
    let mut server = mcp::Server::for_review(context.clone()).unwrap();
    if let Some(log) = log {
        server = server.with_log(log.clone());
    }
    let transport = mcp::tests::Transport::start(server);
    for frame in mcp::tests::initialize(&json!({}), "acme-fixture") {
        transport.send(&frame);
    }
    assert!(transport.receive()["result"].is_object());
    transport
}

fn coverage(response: &Value) -> &Value {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    &result["structuredContent"]["data"]["coverage"]
}

fn assert_healthy(coverage: &Value, count: usize) {
    assert_eq!(coverage["repair_needed"], false, "{coverage}");
    assert_eq!(
        coverage["binary_inspection"]["payload_integrity"],
        "unchecked"
    );
    for agent in ["claude", "codex"] {
        assert_agent(coverage, agent, "installed", "registered");
    }
    let rows = coverage["mcp_connections"].as_array().unwrap();
    assert_eq!(rows.len(), 2 * count, "{coverage}");
    assert!(
        rows.iter()
            .all(|row| row["configuration"] == "matches reviewed settings")
    );
}

fn sample(context: &Context, count: usize) {
    let transport = transport(context, None);
    let mut samples = [Vec::new(), Vec::new()];
    for round in 0..10 {
        for index in [round % 2, 1 - round % 2] {
            let tool = TOOLS[index];
            let started = Instant::now();
            let response = transport.call(json!(2 + round * 2 + index), tool, &json!({}));
            let elapsed = started.elapsed().as_micros();
            assert_healthy(coverage(&response), count);
            if round != 0 {
                samples[index].push(elapsed);
            }
        }
    }
    assert!(transport.close().1.is_ok());
    for (tool, samples) in TOOLS.into_iter().zip(samples) {
        println!("mcp bindings_per_agent={count} {tool} round_trips_us={samples:?}");
    }
}

fn profile(context: &Context, count: usize) {
    let directory = assert_fs::TempDir::new().unwrap();
    let log = Arc::new(Log::create(directory.path()).unwrap());
    let transport = transport(context, Some(&log));
    for (index, tool) in TOOLS.into_iter().enumerate() {
        let id = 2 + index;
        assert_healthy(
            coverage(&transport.call(json!(id), tool, &json!({}))),
            count,
        );
        let trace = log
            .request("cli_owner", tool, Some(&json!(id + 2)), None)
            .unwrap();
        let reply = {
            let _scope = trace.enter();
            match tool {
                "status" => review::project::status(context),
                _ => review::project::doctor(context),
            }
            .unwrap()
        };
        trace.finish("success");
        assert_healthy(&reply["coverage"], count);
    }
    assert!(transport.close().1.is_ok());
    let records = log.records();
    for row in records.iter().filter(|row| row["event"] == "request_start") {
        let start = &row["fields"];
        let belongs = |record: &&Value| record["fields"]["trace_id"] == start["trace_id"];
        let end = &records
            .iter()
            .filter(belongs)
            .find(|row| row["event"] == "request_end")
            .unwrap()["fields"];
        assert_eq!(end["dropped_spans"], 0);
        assert_eq!(end["counts"]["integration.mcp_binding_checks"], count * 2);
        assert_eq!(
            end["counts"]["integration.binary_hashes"]
                .as_u64()
                .unwrap_or(0),
            0
        );
        let spans = records
            .iter()
            .filter(belongs)
            .filter(|row| row["event"] == "request_span");
        let mut totals = std::collections::BTreeMap::new();
        for span in spans {
            let stage = span["fields"]["stage"].as_str().unwrap();
            if stage.starts_with("integration.") || stage == "cache.load" {
                let (calls, micros) = totals.entry(stage).or_insert((0, 0));
                *calls += 1;
                *micros += span["fields"]["inclusive_us"].as_u64().unwrap();
            }
        }
        println!(
            "trace bindings_per_agent={count} {} {} duration_us={} counts={} stages={totals:?}",
            start["surface"], start["operation"], end["duration_us"], end["counts"]
        );
    }
}

#[test]
fn registered_status_and_doctor_profile() {
    if !crate::test_support::isolated_home_with(
        concat!(module_path!(), "::registered_status_and_doctor_profile"),
        true,
        |home| {
            let running = std::env::current_exe().unwrap();
            let executable = home.join(running.file_name().unwrap());
            fs::copy(running, &executable).unwrap();
            let mut command = std::process::Command::new(executable);
            command
                .env("CODEX_HOME", home.join(".codex"))
                .env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .env_remove("CLAUDE_PROJECT_DIR");
            command
        },
    ) {
        return;
    }
    let home = std::env::home_dir().unwrap();
    for directory in [".claude", ".codex"] {
        fs::create_dir(home.join(directory)).unwrap();
    }
    let claude = home.join(".claude/.claude.json");
    let unrelated: serde_json::Map<String, Value> = (0..1024)
        .map(|index| (format!("setting_{index}"), json!("a".repeat(486))))
        .collect();
    let mut claude_profile = json!({"acme_profile":unrelated});
    fs::write(&claude, claude_profile.to_string()).unwrap();
    let codex = home.join(".codex/config.toml");
    fs::write(&codex, format!("[acme_user_settings]\n{}", filler(192))).unwrap();
    println!(
        "scope sizes claude_bytes={} codex_bytes={}",
        fs::metadata(&claude).unwrap().len(),
        fs::metadata(&codex).unwrap().len()
    );

    for count in [1, 8] {
        let (_project, context, plan) = registered_project(count);
        sample(&context, count);
        profile(&context, count);
        if count == 8 {
            claude_profile["mcpServers"] = json!({"acme-0":{"command":"conflicting-server"}});
            fs::write(&claude, claude_profile.to_string()).unwrap();
            let transport = transport(&context, None);
            for tool in TOOLS {
                let reply = transport.call(json!(33), tool, &json!({}));
                let coverage = coverage(&reply);
                assert_eq!(coverage["repair_needed"], true);
                let rows = coverage["mcp_connections"].as_array().unwrap();
                assert_eq!(rows.len(), 2 * count);
                for row in rows {
                    let conflict = row["agent"] == "claude" && row["alias"] == "acme-0";
                    let expected = if conflict {
                        "shadowed by another scope"
                    } else {
                        "matches reviewed settings"
                    };
                    assert_eq!(row["configuration"], expected, "{row}");
                }
            }
            fs::remove_file(&plan).unwrap();
            // Only doctor compiles a missing plan, in memory.
            for (tool, availability) in TOOLS.into_iter().zip(["unchecked", "current"]) {
                let reply = transport.call(json!(34), tool, &json!({}));
                assert_eq!(
                    coverage(&reply)["policy_inspection"]["availability"],
                    availability
                );
                assert!(!plan.exists(), "inspection must not publish a plan");
            }
            assert!(transport.close().1.is_ok());
        }
    }
}
