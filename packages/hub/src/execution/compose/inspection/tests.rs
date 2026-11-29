//! Deterministic pagination and projection tests without a Docker daemon.
use super::*;

#[test]
#[cfg(target_os = "macos")]
#[expect(
    clippy::too_many_lines,
    reason = "One fake-Docker lifecycle covers tailed timestamp buckets, byte pages, live appends and actual rotation on both streams"
)]
fn initial_log_tails_keep_cursors_valid_when_timestamps_repeat() {
    use crate::workspaces::{base64, storage};
    use std::{io::Write, os::unix::fs::PermissionsExt};
    let root = assert_fs::TempDir::new().unwrap();
    let tool = root.join("docker");
    std::fs::write(&tool, r#"#!/bin/sh
test "$1" = --host && test "$3" = container && test "$4" = logs && test "${10}" = owned-id || exit 9
case "$9" in
  1) tail -n 1 "$FIXTURE/stdout"; tail -n 1 "$FIXTURE/stderr" >&2 ;;
  all) awk -v at="$7" '$1 >= at' "$FIXTURE/stdout"; awk -v at="$7" '$1 >= at' "$FIXTURE/stderr" >&2 ;;
  *) exit 9 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
    let command = Command {
        executable: crate::execution::process::plan::executable_receipt(&tool).unwrap(),
        arguments: Vec::new(),
        cwd: storage::binding(root.path()).unwrap(),
        environment: [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("FIXTURE".into(), root.path().to_string_lossy().into()),
        ]
        .into(),
        program: None,
        sandbox: None,
    };
    let plan: Plan = serde_json::from_value(json!({"engine":"engine","endpoint":"unix:///fixture","context":"fixture","directory":root.path(),"project":"owned","owner":"owner","generation":"generation","model":{"services":{"api":{}}},"inputs":[],"volumes":{}})).unwrap();
    let receipt = Receipt {
        engine: "engine".into(),
        ..Receipt::default()
    };
    let container = Object {
        id: "owned-id".into(),
        name: "owned-api-1".into(),
        created: "birth".into(),
        volume_driver: None,
        labels: [("com.docker.compose.service".into(), "api".into())].into(),
    };
    for stream in ["stdout", "stderr"] {
        for limit in [None, Some(7)] {
            for output in ["stdout", "stderr"] {
                std::fs::write(root.join(output), format!("2026-11-18T12:00:00.123456789Z older {output}\n2026-11-18T12:00:00.123456789Z kept {output}\n")).unwrap();
            }
            let read = |cursor: Option<&str>| {
                logs(
                    &plan,
                    &command,
                    &receipt,
                    &container,
                    LogRequest {
                        since: None,
                        tail: Some(1),
                        stream,
                        cursor,
                        limit,
                    },
                    Instant::now() + Duration::from_secs(10),
                )
            };
            let first = read(None).unwrap();
            let kept = format!("2026-11-18T12:00:00.123456789Z kept {stream}\n");
            let mut returned = base64::decode(first["bytes"].as_str().unwrap()).unwrap();
            assert_eq!(returned, kept.as_bytes()[..returned.len()]);
            let mut cursor = first["next_cursor"].as_str().unwrap().to_owned();
            let mut drained = false;
            for _ in 0..32 {
                let page = read(Some(&cursor)).unwrap();
                let bytes = base64::decode(page["bytes"].as_str().unwrap()).unwrap();
                cursor = page["next_cursor"].as_str().unwrap().into();
                assert_eq!(page["running"], true);
                if bytes.is_empty() {
                    drained = true;
                    break;
                }
                returned.extend(bytes);
            }
            assert!(drained);
            assert_eq!(
                returned,
                kept.as_bytes(),
                "earlier lines outside the tail must stay omitted"
            );
            let live = format!("2026-11-18T12:00:00.123456789Z live {stream}\n");
            std::fs::OpenOptions::new()
                .append(true)
                .open(root.join(stream))
                .unwrap()
                .write_all(live.as_bytes())
                .unwrap();
            let mut returned = Vec::new();
            let mut drained = false;
            for _ in 0..32 {
                let page = read(Some(&cursor)).unwrap();
                let bytes = base64::decode(page["bytes"].as_str().unwrap()).unwrap();
                cursor = page["next_cursor"].as_str().unwrap().into();
                if bytes.is_empty() {
                    drained = true;
                    break;
                }
                returned.extend(bytes);
            }
            assert!(drained);
            assert_eq!(
                returned,
                live.as_bytes(),
                "follow must neither replay nor skip same-timestamp appends"
            );
            std::fs::write(root.join(stream), format!("{kept}{live}")).unwrap();
            assert_eq!(
                read(Some(&cursor)).unwrap_err().code,
                "invalid_cursor",
                "real removal of the timestamp prefix must still refuse"
            );
        }
    }
}

#[test]
#[cfg(unix)]
#[expect(
    clippy::too_many_lines,
    reason = "A receipt-backed manager fixture proves selection without launching a Docker process"
)]
fn compose_selection_deduplicates_roots_and_checks_workspace_before_docker() {
    use crate::execution::process::{model::GenerationReceipt, plan};
    use crate::workspaces::{
        engine::{Engine, lock},
        model::id,
        storage,
    };
    let temp = assert_fs::TempDir::new().unwrap();
    let checkout = temp.path().join("checkout");
    storage::directory(&checkout).unwrap();
    let engine = Engine::open(&temp.path().join("state")).unwrap();
    let operation = engine
        .reserve("main".into(), &checkout, &checkout, &id().unwrap())
        .unwrap()
        .0;
    let generation = id().unwrap();
    let execution = id().unwrap();
    let mut store = lock(&engine.store).unwrap();
    let data = store.root.join("workspaces").join(&operation.workspace_id);
    for dir in [
        data.clone(),
        data.join("generations"),
        data.join("generations").join(&generation),
        data.join("generations").join(&generation).join("stack"),
    ] {
        storage::directory(&dir).unwrap();
    }
    let directory = data.join("generations").join(&generation);
    let receipt = GenerationReceipt {
        root_id: store.root_id.clone(),
        workspace_id: operation.workspace_id.clone(),
        generation_id: generation.clone(),
        plan_digest: "d".into(),
        root: storage::binding(&store.root).unwrap(),
        data: storage::binding(&data).unwrap(),
        directory: storage::binding(&directory).unwrap(),
        services: [(
            "stack".into(),
            storage::binding(&directory.join("stack")).unwrap(),
        )]
        .into(),
        paths: std::collections::BTreeMap::default(),
    };
    let path = directory.join("plan.json");
    plan::write_receipt(&path, &receipt).unwrap();
    let node: crate::execution::process::model::Plan = serde_json::from_value(json!({"version":2,"root_id":store.root_id,"workspace_id":operation.workspace_id,"generation_id":generation,"checkout":storage::binding(&checkout).unwrap(),"services":{"stack":{"command":{"executable":plan::executable_receipt(std::path::Path::new("/usr/bin/true")).unwrap(),"arguments":[],"cwd":storage::binding(&checkout).unwrap(),"environment":{}},"job":false,"dependencies":{},"deadline_ms":1000,"compose":{"engine":"engine","endpoint":"unix:///fixture","context":"fixture","directory":checkout,"project":"owned","owner":"owner","generation":generation,"model":{"services":{"api":{}}},"inputs":[],"volumes":{}}}},"ports":{}})).unwrap();
    store
        .state
        .node_plans
        .insert(generation.clone(), std::sync::Arc::new(node));
    let report = json!({"generation_id":generation,"service":"stack","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},"phase":"running","application":null,"members":[],"exit_code":null,"signal":null,"healthy":true,"cleaned":false,"issues":[],"compose":{"engine":"engine","sealed":true,"creation_settled":true,"containers":{},"networks":{},"volumes":{}}});
    store.state.runs.insert(generation.clone(), serde_json::from_value(json!({"id":generation,"workspace_id":operation.workspace_id,"operation_id":operation.id,"manager_id":engine.manager_id,"plan_path":path,"plan_digest":"d","inputs_digest":"d","environment_digest":"d","environment_keys":[],"state":"running","stop_requested":false,"services":{"stack":{"phase":"ready","guard":null,"report":report}},"failure":null,"cleanup_errors":[],"storage":receipt})).unwrap());
    store.state.executions.instances.insert(generation.clone(), serde_json::from_value(json!({"id":generation,"creator_execution":execution,"workspace_id":operation.workspace_id,"manager_id":engine.manager_id,"target":"stack","kind":"service","fingerprint":"d","dependencies":{},"service_references":[],"phase":"ready","exit_code":null,"failure":null,"cleanup_errors":[]})).unwrap());
    store.state.executions.executions.insert(execution.clone(), serde_json::from_value(json!({"id":execution,"operation_id":operation.id,"workspace_id":operation.workspace_id,"manager_id":engine.manager_id,"request_digest":"d","detached":true,"phase":"running","roots":{"stack":generation},"nodes":[generation],"service_references":[generation],"references_released":false,"reason":null,"failure":null})).unwrap());
    drop(store);
    let mut selection = Selection {
        workspace: operation.workspace_id.clone(),
        execution: execution.clone(),
        target: None,
        service: None,
    };
    assert_eq!(
        engine.compose_read(&selection, &Query::Select).unwrap()["target"],
        "stack"
    );
    selection.target = Some("foreign".into());
    assert_eq!(
        engine
            .compose_read(&selection, &Query::Stats)
            .unwrap_err()
            .code,
        "compose_target"
    );
    selection.target = None;
    selection.service = Some("foreign".into());
    assert_eq!(
        engine
            .compose_read(&selection, &Query::Stats)
            .unwrap_err()
            .code,
        "compose_service"
    );
    selection.service = None;
    // An exited manager must not prevent immutable target resolution before
    // request-id admission. External reads remain live-manager-only.
    {
        use crate::workspaces::{inspection, model::Action};
        let mut state = lock(&engine.store).unwrap().state.clone();
        let stopped = state.executions.executions.get_mut(&execution).unwrap();
        stopped.phase = crate::execution::graph::ExecutionPhase::Cancelled;
        stopped.references_released = true;
        let action = Action::ComposeRead {
            selection: selection.clone(),
            query: Query::Select,
        };
        assert!(inspection::supports(&action));
        assert_eq!(
            inspection::inspect_state(temp.path(), &state, &action).unwrap()["target"],
            "stack"
        );
        for query in [
            Query::Stats,
            Query::Logs {
                since: None,
                tail: None,
                stream: "stdout".into(),
                cursor: None,
                limit: None,
            },
        ] {
            let action = Action::ComposeRead {
                selection: selection.clone(),
                query,
            };
            assert!(!inspection::supports(&action));
            assert!(inspection::inspect_state(temp.path(), &state, &action).is_err());
        }
        let mut foreign = selection.clone();
        foreign.workspace = id().unwrap();
        let action = Action::ComposeRead {
            selection: foreign,
            query: Query::Select,
        };
        assert!(inspection::inspect_state(temp.path(), &state, &action).is_err());
    }
    lock(&engine.store)
        .unwrap()
        .state
        .executions
        .executions
        .get_mut(&execution)
        .unwrap()
        .workspace_id = id().unwrap();
    assert_eq!(
        engine
            .compose_read(&selection, &Query::Select)
            .unwrap_err()
            .code,
        "execution_missing"
    );
}

#[test]
fn log_pages_split_bytes_preserve_repeated_timestamps_and_resume_at_live_end() {
    let first = b"2026-11-18T12:00:00.123456789Z one\n2026-11-18T12:00:00.123456789Z two\n";
    let later = b"2026-11-18T12:00:01.000000000Z three\n";
    let mut position = None;
    let mut delivered = Vec::new();
    for _ in 0..first.len().div_ceil(7) {
        let (page, next) = log_page(first, position.as_ref(), "0", 7).unwrap();
        delivered.extend(page);
        let key = next.key();
        let scope = canonic_mcp_kit::page::Scope::new("logs", [0; 32]);
        let cursor = scope
            .encode(&canonic_mcp_kit::page::Position::Keyset(key.clone()))
            .unwrap();
        assert!(cursor.len() <= 256);
        position = Some(LogPosition::decode(&key).unwrap());
    }
    assert_eq!(delivered, first);
    let position = position.unwrap();
    let (empty, next) = log_page(first, Some(&position), &position.at, 100).unwrap();
    assert_eq!(empty, [] as [u8; 0]);
    let all = [first.as_slice(), later.as_slice()].concat();
    let (page, next) = log_page(&all, Some(&next), &next.at, 100).unwrap();
    assert_eq!(page, later);
    assert_eq!(next.at, "2026-11-18T12:00:01.000000000Z");
    assert_eq!(
        log_page(later, Some(&next), &next.at, 100).unwrap().0,
        [] as [u8; 0],
    );
    assert_eq!(
        log_page(later, Some(&position), &position.at, 100)
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
}

#[test]
fn stats_reject_foreign_and_duplicate_ids_and_never_return_tool_extras() {
    let object = Object {
        id: "owned".into(),
        name: "private".into(),
        created: "birth".into(),
        volume_driver: None,
        labels: [("com.docker.compose.service".into(), "api".into())].into(),
    };
    let row = br#"{"ID":"owned","CPUPerc":"255.00%","MemUsage":"12MiB / 8GiB","MemPerc":"0.1%","PIDs":"5","private":"secret"}"#;
    let result = stats_rows(row, &[&object]).unwrap();
    assert_eq!(result["containers"]["api"]["cpu_percent"], "255.00%");
    assert!(!result.to_string().contains("secret"));
    assert_eq!(
        stats_rows(br#"{"ID":"foreign"}"#, &[&object])
            .unwrap_err()
            .code,
        "compose_receipt_mismatch"
    );
    assert!(
        stats_rows(
            &[row.as_slice(), b"\n", row.as_slice()].concat(),
            &[&object]
        )
        .is_err()
    );
    assert_eq!(
        stats_rows(b"", &[&object]).unwrap()["missing"],
        json!(["owned"])
    );
}

#[test]
fn log_lookbacks_and_cursor_keys_are_bounded() {
    assert!(lookback(Some("5m")).is_ok());
    for value in ["", "-5m", "999999999999999h", "1w", "garbage", "5µ"] {
        assert!(lookback(Some(value)).is_err());
    }
    assert!(LogPosition::decode(&[0; 110]).is_err());
    assert!(LogPosition::decode(&[0; 40]).is_err());
}

#[test]
fn docker_start_times_compute_uptime_without_treating_stopped_time_as_uptime() {
    assert_eq!(utc_time("1970-01-01T00:00:00Z"), Some(Duration::ZERO));
    assert_eq!(
        utc_time("1970-01-02T00:00:00.123456789Z"),
        Some(Duration::new(86400, 123_456_789))
    );
    assert_eq!(
        utc_time("2000-03-01T00:00:00Z").unwrap().as_secs(),
        951_868_800
    );
    for value in [
        "0001-01-01T00:00:00Z",
        "2026-02-29T00:00:00Z",
        "2026-11-18T25:00:00Z",
    ] {
        assert!(utc_time(value).is_none());
    }
    let status = super::super::ContainerStatus {
        id: "c".into(),
        state: "exited".into(),
        paused: false,
        health: None,
        restart_count: 0,
        started_at: Some("1970-01-01T00:00:00Z".into()),
        finished_at: None,
    };
    assert!(status.view()["uptime_seconds"].is_null());
}
