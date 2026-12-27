//! Container operation effects at the Docker subprocess boundary, without a daemon.
#![cfg(test)]

mod recreation;

use super::Step as ComposeStep;
use super::*;
use serde_json::json;
use std::os::unix::fs::PermissionsExt;

fn fixture(root: &Path) -> (Group, Object, PathBuf) {
    let tool = root.join("docker");
    std::fs::write(&tool, r#"#!/bin/sh
if [ "$1 $2 $3" = 'context inspect fixture' ]; then
  printf '[{"Endpoints":{"docker":{"Host":"unix:///fixture"}}}]\n'
  exit 0
fi
case "$3 $4" in
 'info --format')
   if test -e "$FIXTURE/wrong-engine"; then printf '{"ID":"wrong"}'; else printf '{"ID":"engine"}'; fi ;;
 'container ls') printf '{"ID":"container-id"}' ;;
 'network ls'|'volume ls') : ;;
 'container inspect')
   if test -e "$FIXTURE/slow"; then exec sleep 30; fi
   if test -e "$FIXTURE/restarted"; then time=after; else time=before; fi
   if test -e "$FIXTURE/no-health"; then health='{}'; else health='{"Status":"healthy"}'; fi
   if test -e "$FIXTURE/paused"; then paused=true; else paused=false; fi
   if test -e "$FIXTURE/stopped"; then running=false; else running=true; fi
   printf '[{"Id":"container-id","Name":"/owned-api-1","Created":"birth","Config":{"Labels":{"io.canonic.hub.owner":"owner","io.canonic.hub.generation":"generation","com.docker.compose.project":"owned","com.docker.compose.service":"api"}},"State":{"Running":%s,"Paused":%s,"Status":"running","StartedAt":"%s","Health":%s},"NetworkSettings":{"Ports":{},"Networks":{}}}]' "$running" "$paused" "$time" "$health" ;;
 'container pause')
   if test -e "$FIXTURE/crash-on-pause"; then touch "$FIXTURE/stopped"; exit 1; fi
   touch "$FIXTURE/paused"; test ! -e "$FIXTURE/lost-reply" ;;
 'container unpause') rm "$FIXTURE/paused"; test ! -e "$FIXTURE/lost-reply" ;;
 'container restart') printf '%s' "$*" >"$FIXTURE/restart-argv"; touch "$FIXTURE/restarted" ;;
 'container exec')
   shift 4
   if test "$1" = --detach; then
     shift
     if test -e "$FIXTURE/launch-fails"; then printf 'private detail: Input/output error\n' >&2; exit 1; fi
     printf '%s\000' "$@" >"$FIXTURE/argv"
     touch "$FIXTURE/launched"
   else
     shift
     if test "$1" = cat; then printf 'container output\n';
     else
       case "$3" in
         *group_alive=false*) echo >>"$FIXTURE/polls"
           if test -f "$FIXTURE/running"; then printf 'running\n';
           elif test -f "$FIXTURE/pending"; then printf 'unknown\n'; else printf 'done '; cat "$FIXTURE/code"; fi ;;
         *'command -v'*)
           if test -e "$FIXTURE/no-shell"; then
             printf 'OCI runtime exec failed: exec: "/bin/sh": stat /bin/sh: no such file or directory\n' >&2
             exit 127
           fi
           if test -e "$FIXTURE/no-tools"; then printf setsid; elif test -e "$FIXTURE/no-tmp"; then printf 'a writable /tmp'; fi ;;
       esac
     fi
   fi ;;
 *) exit 9 ;;
esac
"#).expect("write Docker fixture");
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700))
        .expect("make Docker fixture executable");
    let command = Command {
        executable: crate::execution::process::plan::executable_receipt(&tool)
            .expect("Docker fixture receipt"),
        arguments: Vec::new(),
        cwd: storage::binding(root).expect("fixture directory binding"),
        environment: [
            ("PATH".into(), "/usr/bin:/bin".into()),
            ("FIXTURE".into(), root.to_string_lossy().into()),
        ]
        .into(),
        program: None,
        sandbox: None,
    };
    let plan: Plan = serde_json::from_value(json!({"engine":"engine","endpoint":"unix:///fixture","context":"fixture","directory":root,"project":"owned","owner":"owner","generation":"generation","model":{"services":{"api":{}}},"inputs":[],"volumes":{}})).expect("fixture plan");
    let container = Object {
        id: "container-id".into(),
        name: "owned-api-1".into(),
        created: "birth".into(),
        volume_driver: None,
        labels: [
            (super::super::OWNER.into(), "owner".into()),
            (super::super::GENERATION.into(), "generation".into()),
            ("com.docker.compose.project".into(), "owned".into()),
            ("com.docker.compose.service".into(), "api".into()),
        ]
        .into(),
    };
    let directory = root.join("11111111111111111111111111111111/command");
    std::fs::create_dir_all(&directory).expect("fixture operation directory");
    std::fs::write(root.join("code"), "0\n").expect("fixture command status");
    (
        Group {
            plan,
            command,
            checkout: root.into(),
            directory: root.into(),
            receipt: Receipt {
                engine: "engine".into(),
                sealed: true,
                creation_settled: true,
                containers: [(container.id.clone(), container.clone())].into(),
                ..Receipt::default()
            },
            probe: None,
        },
        container,
        directory,
    )
}

fn save_recovery_generation(
    store: &storage::Store,
    plan: crate::execution::process::model::Plan,
    name: &str,
) -> PathBuf {
    use crate::execution::process::{model::GenerationReceipt, plan as process_plan};

    let data = store.root.join("workspaces").join(&plan.workspace_id);
    let generations = data.join("generations");
    let generation = generations.join(&plan.generation_id);
    let service = generation.join(name);
    for directory in [
        store.root.join("workspaces"),
        data.clone(),
        data.join("config"),
        data.join("data"),
        data.join("cache"),
        generations,
        generation.clone(),
        service.clone(),
    ] {
        storage::directory(&directory).unwrap();
    }
    let path = generation.join("plan.json");
    let digest = process_plan::digest(&plan, &process_plan::project_of(&path).unwrap()).unwrap();
    process_plan::write(&path, &plan, &digest).unwrap();
    let receipt = GenerationReceipt {
        root_id: plan.root_id,
        workspace_id: plan.workspace_id,
        generation_id: plan.generation_id,
        plan_digest: digest,
        root: storage::binding(&store.root).unwrap(),
        data: storage::binding(&data).unwrap(),
        directory: storage::binding(&generation).unwrap(),
        services: [(name.into(), storage::binding(&service).unwrap())].into(),
        paths: process_plan::owned_paths(&data).unwrap(),
    };
    process_plan::write_receipt(&path, &receipt).unwrap();
    service
}

const GROUP: &str = "11111111111111111111111111111111";
const OPERATION: &str = "22222222222222222222222222222222";

/// Saves a live group and one of its operations, as recovery finds them. Returns
/// the private folder of each.
fn save_group_and_operation(
    state: &Path,
    checkout: &crate::workspaces::model::Binding,
    group: (&Command, &Plan, &Receipt),
    operation: &Maintenance,
) -> (PathBuf, PathBuf) {
    let (command, plan, receipt) = group;
    let store = storage::Store::open(state).unwrap();
    let save = |generation: &str, name: &str, compose, maintenance| {
        let plan = serde_json::from_value(json!({
            "version":3,"root_id":store.root_id,"workspace_id":"workspace",
            "generation_id":generation,"checkout":checkout,"services":{(name):{
                "command":command,"job":false,"dependencies":{},"deadline_ms":1000,
                "compose":compose,"maintenance":maintenance,
            }},
        }))
        .unwrap();
        save_recovery_generation(&store, plan, name)
    };
    let source = save(GROUP, "stack", Some(plan), None);
    let directory = save(OPERATION, "command", None, Some(operation));
    let report = json!({"generation_id":GROUP,"service":"stack","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},
        "phase":"running","members":[],"cleaned":false,"issues":[],"compose":receipt});
    storage::atomic(
        &source.join("report.json"),
        &storage::encode(&report).unwrap(),
    )
    .unwrap();
    (source, directory)
}

#[test]
fn compose_restart_recovery_revalidates_replaced_docker_before_releasing_the_group() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, _) = fixture(root.path());
    let checkout = root.join("checkout");
    storage::directory(&checkout).unwrap();
    let checkout = storage::binding(&checkout).unwrap();
    let operation = Maintenance {
        generation: GROUP.into(),
        target: "stack".into(),
        service: Some("api".into()),
        steps: vec![Step::Restart { wait_ready: false }],
        recreation: None,
    };
    let (source, directory) = save_group_and_operation(
        &root.join("state"),
        &checkout,
        (&group.command, &group.plan, &group.receipt),
        &operation,
    );
    let restart = directory.join("restart-operation.json");
    let intent = Restart {
        container,
        started_at: json!("before"),
    };
    storage::atomic(&restart, &storage::encode(&intent).unwrap()).unwrap();
    let marker = blocker(&operation.group(&directory).unwrap(), &directory);
    storage::atomic(&marker, b"pending").unwrap();
    std::fs::write(root.join("restarted"), "").unwrap();

    let tool = &group.command.executable.path;
    let previous = root.join("old-docker");
    std::fs::rename(tool, &previous).unwrap();
    std::fs::copy(&previous, tool).unwrap();
    std::fs::write(root.join("wrong-engine"), "").unwrap();
    let error = recover_maintenance(&operation, &directory).unwrap_err();
    assert_eq!(error.code, "compose_engine_changed", "{error}");
    assert!(restart.exists());
    assert_eq!(
        pending(&source).unwrap_err().code,
        "compose_maintenance_pending"
    );

    std::fs::remove_file(root.join("wrong-engine")).unwrap();
    recover_maintenance(&operation, &directory).unwrap();
    assert!(!restart.exists());
    pending(&source).unwrap();
}

#[test]
fn compose_pause_resume_are_idempotent_and_lost_replies_retain_exact_intents() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, _, directory) = fixture(root.path());
    let mut operation = Maintenance {
        generation: "g".into(),
        target: "stack".into(),
        service: None,
        steps: vec![Step::Pause],
        recreation: None,
    };
    let run = |operation: &Maintenance| {
        control(
            &group,
            operation,
            &directory,
            Instant::now() + Duration::from_secs(10),
            &|| false,
        )
    };
    assert_eq!(run(&operation).unwrap(), 0);
    assert!(root.join("paused").exists());
    assert_eq!(run(&operation).unwrap(), 0);
    assert!(!directory.join("pause-operation.json").exists());
    pending(root.path()).unwrap();
    operation.service = Some("api".into());
    operation.steps = vec![Step::Resume { wait_ready: true }];
    assert_eq!(run(&operation).unwrap(), 0);
    assert!(!root.join("paused").exists());
    std::fs::write(root.join("lost-reply"), "").unwrap();
    operation.steps = vec![Step::Pause];
    assert!(run(&operation).is_err());
    let intent: PauseIntent =
        storage::decode(&storage::read(&directory.join("pause-operation.json")).unwrap()).unwrap();
    assert!(intent.paused);
    assert_eq!(intent.container.id, "container-id");
    assert!(pending(root.path()).is_err());
}

/// Saves the group monitor's report with one observed `api` member.
fn save_observation(root: &Path, paused: bool) {
    save_status(root, paused, "healthy", None);
}

fn save_status(root: &Path, paused: bool, health: &str, started_at: Option<&str>) {
    let report: Report = serde_json::from_value(json!({"generation_id":"generation","service":"stack","guard":{"pid":0,"birth_seconds":0,"birth_micros":0},"phase":"running","application":null,"members":[],"exit_code":null,"signal":null,"healthy":true,"cleaned":false,"issues":[],"compose":{"engine":"engine","sealed":true,"creation_settled":true,"containers":{},"networks":{},"volumes":{},"statuses":{"api":{"id":"container-id","state":if paused {"paused"} else {"running"},"paused":paused,"health":health,"restart_count":0,"started_at":started_at,"finished_at":null}}}})).unwrap();
    storage::atomic(
        &root.join("report.json"),
        &storage::encode(&report).unwrap(),
    )
    .unwrap();
}

#[test]
fn compose_pause_result_waits_for_the_monitor_to_save_the_confirmed_state() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, _, _) = fixture(root.path());
    let request = root.join(super::super::OBSERVE_REQUEST);
    let operation = Maintenance {
        generation: "g".into(),
        target: "stack".into(),
        service: None,
        steps: vec![Step::Pause],
        recreation: None,
    };
    // An unreadable saved report cannot fail a settled pause either.
    storage::atomic(&root.join("report.json"), b"not a report").unwrap();
    await_observation(
        &group,
        &operation,
        None,
        Instant::now() + Duration::from_millis(200),
        &|| false,
    );
    save_observation(root.path(), false);
    // A monitor that never answers keeps its earlier receipt; the settled
    // pause still succeeds.
    await_observation(
        &group,
        &operation,
        None,
        Instant::now() + Duration::from_millis(200),
        &|| false,
    );
    assert!(request.exists());
    std::fs::remove_file(&request).unwrap();

    let monitor = {
        let root = root.path().to_path_buf();
        let request = request.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !request.exists() {
                assert!(Instant::now() < deadline, "no observation request");
                std::thread::sleep(Duration::from_millis(10));
            }
            std::fs::remove_file(&request).unwrap();
            save_observation(&root, true);
        })
    };
    await_observation(
        &group,
        &operation,
        None,
        Instant::now() + Duration::from_secs(10),
        &|| false,
    );
    let saved: Report =
        storage::decode(&storage::read(&root.join("report.json")).unwrap()).unwrap();
    assert!(saved.compose.unwrap().statuses["api"].paused);
    monitor.join().unwrap();
    assert!(!request.exists());
}

#[test]
fn compose_restart_result_waits_for_the_monitor_to_save_the_passing_check() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, _, _) = fixture(root.path());
    let request = root.join(super::super::OBSERVE_REQUEST);
    // The monitor last saved an earlier restart of the same sequence.
    save_status(root.path(), false, "healthy", Some("first"));
    let operation = |steps| Maintenance {
        generation: "g".into(),
        target: "stack".into(),
        service: Some("api".into()),
        steps,
        recreation: None,
    };
    // A sequence that changed no container state has nothing to wait for.
    let soon = Instant::now() + Duration::from_secs(10);
    let exec = operation(vec![Step::Exec(vec!["true".into()])]);
    await_observation(&group, &exec, None, soon, &|| false);
    assert!(!request.exists());

    let monitor = {
        let root = root.path().to_path_buf();
        let request = request.clone();
        std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !request.exists() {
                assert!(Instant::now() < deadline, "no observation request");
                std::thread::sleep(Duration::from_millis(10));
            }
            save_status(&root, false, "starting", Some("after"));
            std::thread::sleep(Duration::from_millis(200));
            save_status(&root, false, "healthy", Some("after"));
        })
    };
    let restart = || Step::Restart { wait_ready: true };
    let restart = operation(vec![restart(), restart()]);
    let soon = Instant::now() + Duration::from_secs(10);
    await_observation(&group, &restart, Some("after"), soon, &|| false);
    let saved: Report =
        storage::decode(&storage::read(&root.join("report.json")).unwrap()).unwrap();
    let status = &saved.compose.unwrap().statuses["api"];
    assert_eq!(status.started_at.as_deref(), Some("after"));
    assert_eq!(status.health.as_deref(), Some("healthy"));
    monitor.join().unwrap();
}

#[test]
fn compose_pause_crash_refusal_and_stopped_recovery_release_cleanup() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    std::fs::write(root.join("crash-on-pause"), "").unwrap();
    let operation = Maintenance {
        generation: "g".into(),
        target: "stack".into(),
        service: None,
        steps: vec![Step::Pause],
        recreation: None,
    };
    assert!(
        control(
            &group,
            &operation,
            &directory,
            Instant::now() + Duration::from_secs(10),
            &|| false,
        )
        .is_err()
    );
    assert!(!root.join("paused").exists());
    assert!(!directory.join("pause-operation.json").exists());
    pending(root.path()).unwrap();

    for paused in [true, false] {
        storage::atomic(
            &directory.join("pause-operation.json"),
            &storage::encode(&PauseIntent {
                container: container.clone(),
                paused,
            })
            .unwrap(),
        )
        .unwrap();
        storage::atomic(&blocker(&group, &directory), b"pending").unwrap();
        recover_pause(&group, &directory).unwrap();
        assert!(!directory.join("pause-operation.json").exists());
        pending(root.path()).unwrap();
    }
}

#[test]
fn compose_resume_checks_health_before_unpausing_and_controls_validate_selection() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, _, directory) = fixture(root.path());
    for file in ["paused", "no-health"] {
        std::fs::write(root.join(file), "").unwrap();
    }
    let operation = Maintenance {
        generation: "g".into(),
        target: "stack".into(),
        service: Some("api".into()),
        steps: vec![Step::Resume { wait_ready: true }],
        recreation: None,
    };
    assert_eq!(
        control(
            &group,
            &operation,
            &directory,
            Instant::now() + Duration::from_secs(10),
            &|| false
        )
        .unwrap_err()
        .code,
        "compose_healthcheck"
    );
    assert!(root.join("paused").exists());
    assert!(!directory.join("pause-operation.json").exists());
    let request = |service, steps| Request {
        target: "stack".into(),
        service,
        steps,
    };
    let recreate = || Step::Recreate { wait_ready: false };
    assert!(request(None, vec![Step::Pause]).validate().is_ok());
    assert!(
        request(Some("api".into()), vec![recreate()])
            .validate()
            .is_ok()
    );
    for step in [Step::Exec(vec!["true".into()]), recreate()] {
        assert!(request(None, vec![step]).validate().is_err());
    }
    assert!(
        request(
            Some("api".into()),
            vec![recreate(), Step::Exec(vec!["true".into()])]
        )
        .validate()
        .is_err()
    );
    assert!(
        request(
            Some("api".into()),
            vec![Step::Pause, Step::Exec(vec!["true".into()])]
        )
        .validate()
        .is_err()
    );
}

#[test]
fn compose_sequence_preserves_arguments_logs_exit_and_restart_order() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    let argv: Vec<String> = [
        "yarn",
        "workspace",
        "@acme/api",
        "build",
        "a b",
        "$(touch /outside)",
        "${hub.ports.API_PORT}",
        "",
    ]
    .into_iter()
    .map(Into::into)
    .collect();
    let steps = [
        ComposeStep::Exec(argv.clone()),
        ComposeStep::Restart { wait_ready: true },
    ];
    assert_eq!(
        perform_steps(
            &group,
            &container,
            &directory,
            &steps,
            Instant::now() + Duration::from_secs(10),
            &|| false,
            || panic!("supervised exec must not fall back"),
        )
        .unwrap(),
        (0, Some("after".into()))
    );
    let bytes = std::fs::read(root.join("argv")).unwrap();
    let received: Vec<_> = bytes
        .split(|b| *b == 0)
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect();
    assert_eq!(
        &received[received.len() - argv.len() - 1..received.len() - 1],
        argv
    );
    assert!(root.join("restarted").exists());
    // No `--time`: Docker applies the container's own stop grace period.
    assert_eq!(
        std::fs::read_to_string(root.join("restart-argv")).unwrap(),
        "--host unix:///fixture container restart container-id"
    );
    assert_eq!(
        std::fs::read_to_string(directory.join("stdout.log")).unwrap(),
        "container output\n"
    );
    assert!(!directory.join("container-operation.json").exists());
    assert!(!directory.join("restart-operation.json").exists());
    pending(root.path()).unwrap();
    // Reconciliation can resume after the cleanup blocker was removed but
    // before the local intent deletion committed.
    let remote = Remote {
        container: container.clone(),
        directory: "/tmp/.hub-fixture".into(),
    };
    storage::atomic(
        &directory.join("container-operation.json"),
        &storage::encode(&remote).unwrap(),
    )
    .unwrap();
    retire(&group, &remote, &directory).unwrap();
    retire(&group, &remote, &directory).unwrap();
    std::fs::remove_file(root.join("restarted")).unwrap();
    std::fs::write(root.join("code"), "7\n").unwrap();
    assert_eq!(
        perform_steps(
            &group,
            &container,
            &directory,
            &steps,
            Instant::now() + Duration::from_secs(10),
            &|| false,
            || panic!("supervised exec must not fall back"),
        )
        .unwrap(),
        (7, None)
    );
    assert!(!root.join("restarted").exists());
}

#[test]
fn compose_refuses_missing_health_and_tools_before_effects_and_retains_unknown_exec() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    std::fs::write(root.join("no-health"), "").unwrap();
    assert_eq!(
        restart(
            &group,
            &container,
            &directory,
            true,
            Instant::now() + Duration::from_secs(10),
            &|| false
        )
        .unwrap_err()
        .code,
        "compose_healthcheck"
    );
    assert!(!root.join("restarted").exists());
    std::fs::write(root.join("no-tools"), "").unwrap();
    let argv = vec!["build".into()];
    let missing = execute(
        &group,
        &container,
        &directory,
        0,
        &argv,
        Instant::now() + Duration::from_secs(10),
        &|| false,
    )
    .unwrap_err();
    assert_eq!(missing.code, "exec_prerequisite_missing");
    assert!(missing.message.contains("setsid"));
    assert!(!root.join("launched").exists());
    assert!(!directory.join("container-operation.json").exists());
    std::fs::remove_file(root.join("no-tools")).unwrap();
    let run = || {
        let deadline = Instant::now() + Duration::from_secs(10);
        execute(&group, &container, &directory, 0, &argv, deadline, &|| {
            false
        })
        .unwrap_err()
    };
    std::fs::write(root.join("no-tmp"), "").unwrap();
    let missing = run();
    assert_eq!(missing.code, "exec_prerequisite_missing");
    assert!(missing.message.contains("a writable /tmp"), "{missing}");
    assert!(!directory.join("container-operation.json").exists());
    pending(root.path()).unwrap();
    std::fs::remove_file(root.join("no-tmp")).unwrap();
    // Docker's own words stay in the private log the public error points to.
    std::fs::write(root.join("launch-fails"), "").unwrap();
    let failed = run();
    assert_eq!(failed.code, "compose_failed");
    assert!(failed.message.contains("container exec"), "{failed}");
    assert!(!failed.message.contains("private detail"), "{failed}");
    assert!(
        std::fs::read_to_string(directory.join("stderr.log"))
            .unwrap()
            .contains("private detail")
    );
    std::fs::remove_file(root.join("launch-fails")).unwrap();
    std::fs::write(root.join("pending"), "").unwrap();
    assert_eq!(
        execute(
            &group,
            &container,
            &directory,
            0,
            &argv,
            Instant::now() + Duration::from_secs(10),
            &|| false
        )
        .unwrap_err()
        .code,
        "compose_exec_cleanup"
    );
    assert!(directory.join("container-operation.json").exists());
    assert_eq!(
        pending(root.path()).unwrap_err().code,
        "compose_maintenance_pending"
    );
}

#[test]
fn compose_exec_direct_runs_exact_argv_in_a_shellless_container() {
    let root = assert_fs::TempDir::new_in("/private/tmp").unwrap();
    let (mut group, container, directory) = fixture(root.path());
    std::fs::write(root.join("no-shell"), "").unwrap();
    let argv = vec!["postgrest".into(), "--ready".into()];
    let deadline = Instant::now() + Duration::from_secs(10);
    let missing = execute(&group, &container, &directory, 0, &argv, deadline, &|| {
        false
    })
    .unwrap_err();
    assert_eq!(missing.code, "exec_prerequisite_missing");
    assert!(missing.message.contains("/bin/sh"));
    for step in [Step::ExecDirect(argv.clone()), Step::ExecAuto(argv)] {
        let (endpoint, engine) = direct_engine(root.path(), false);
        group.plan.endpoint = endpoint;
        let automatic = matches!(step, Step::ExecAuto(_));
        let mut fallback = false;
        for stream in ["stdout", "stderr"] {
            storage::atomic(&directory.join(format!("{stream}.log")), b"").unwrap();
        }
        assert_eq!(
            perform_steps(
                &group,
                &container,
                &directory,
                &[step],
                deadline,
                &|| false,
                || {
                    fallback = true;
                    Ok(())
                }
            )
            .unwrap(),
            (1, None)
        );
        assert_eq!(fallback, automatic);
        assert_eq!(
            std::fs::read_to_string(directory.join("stdout.log")).unwrap(),
            "ready\n"
        );
        let stderr = std::fs::read_to_string(directory.join("stderr.log")).unwrap();
        assert_eq!(stderr.contains("missing /bin/sh"), automatic, "{stderr}");
        assert!(stderr.ends_with("warn\n"));
        assert!(!directory.join(CONTAINER_OPERATION).exists());
        pending(&group.directory).unwrap();
        engine.join().unwrap();
        std::fs::remove_file(root.join("daemon.sock")).unwrap();
    }
}

#[test]
fn compose_direct_exec_attachment_loss_keeps_the_exact_running_exec_for_recovery() {
    let root = assert_fs::TempDir::new_in("/private/tmp").unwrap();
    let (mut group, container, directory) = fixture(root.path());
    let (endpoint, engine) = direct_engine(root.path(), true);
    group.plan.endpoint = endpoint;
    let error = perform_steps(
        &group,
        &container,
        &directory,
        &[
            Step::ExecDirect(vec!["postgrest".into(), "--ready".into()]),
            Step::Restart { wait_ready: false },
        ],
        recovery(),
        &|| false,
        || panic!("explicit direct exec must not record a fallback"),
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_direct_exec_unverified");
    assert!(!root.join("restarted").exists());
    let path = directory.join(CONTAINER_OPERATION);
    assert!(path.is_file());
    assert_eq!(
        pending(&group.directory).unwrap_err().code,
        "compose_maintenance_pending"
    );
    let bytes = storage::read(&path).unwrap();
    assert!(
        storage::decode::<Remote>(&bytes).is_err(),
        "older readers must refuse direct exec recovery"
    );
    let ContainerOperation::Direct(direct) = storage::decode(&bytes).unwrap() else {
        panic!("direct exec receipt");
    };
    recover_direct(&group, &directory, &path, &direct).unwrap();
    assert!(!path.exists());
    pending(&group.directory).unwrap();
    engine.join().unwrap();
}

fn direct_engine(root: &Path, connection_loss: bool) -> (String, std::thread::JoinHandle<()>) {
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        os::unix::net::UnixListener,
    };

    let path = root.join("daemon.sock");
    let listener = UnixListener::bind(&path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let handle = std::thread::spawn(move || {
        let exec = "a".repeat(64);
        let finish_by = recovery();
        for phase in 0..if connection_loss { 4 } else { 3 } {
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < finish_by =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("Docker fixture did not receive phase {phase}: {error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut reader = BufReader::new(&mut socket);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            match phase {
                0 => assert_eq!(line, "POST /containers/container-id/exec HTTP/1.1\r\n"),
                1 => assert_eq!(line, format!("POST /exec/{exec}/start HTTP/1.1\r\n")),
                _ => assert_eq!(line, format!("GET /exec/{exec}/json HTTP/1.1\r\n")),
            }
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.strip_prefix("Content-Length: ") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut bytes = vec![0; length];
            reader.read_exact(&mut bytes).unwrap();
            let (status, reply) = match phase {
                0 => {
                    let args: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(
                        args,
                        json!({"AttachStdout":true,"AttachStderr":true,"Cmd":["postgrest","--ready"]})
                    );
                    ("201 Created", json!({"Id":exec}))
                }
                1 => {
                    let args: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(args, json!({"Detach":false,"Tty":false}));
                    socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/vnd.docker.raw-stream\r\n\r\n").unwrap();
                    if !connection_loss {
                        socket
                            .write_all(b"\x01\0\0\0\0\0\0\x06ready\n\x02\0\0\0\0\0\0\x05warn\n")
                            .unwrap();
                    }
                    continue;
                }
                _ => {
                    let running = connection_loss && phase == 2;
                    (
                        "200 OK",
                        json!({"ID":exec,"ContainerID":"container-id","Running":running,"ExitCode":(!running).then_some(1)}),
                    )
                }
            };
            let reply = reply.to_string();
            write!(socket, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });
    (format!("unix://{}", path.display()), handle)
}

#[test]
fn compose_restart_refused_before_launch_retires_its_intent_and_blocker() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    assert_eq!(
        restart(
            &group,
            &container,
            &directory,
            false,
            Instant::now() + Duration::from_secs(10),
            &|| true
        )
        .unwrap_err()
        .code,
        "compose_cancelled"
    );
    assert!(!root.join("restarted").exists());
    assert!(!directory.join("restart-operation.json").exists());
    pending(root.path()).unwrap();
}

#[test]
fn compose_docker_calls_stop_at_the_operation_deadline() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    std::fs::write(root.join("slow"), "").unwrap();
    let started = Instant::now();
    let error = perform_steps(
        &group,
        &container,
        &directory,
        &[ComposeStep::Exec(vec!["build".into()])],
        started + Duration::from_secs(1),
        &|| false,
        || panic!("supervised exec must not fall back"),
    )
    .unwrap_err();
    assert_eq!(error.code, "compose_timeout", "{error}");
    // Each Docker call used to keep its own ten-second timeout.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    assert!(!root.join("launched").exists());
    assert!(!directory.join("container-operation.json").exists());
}

#[test]
fn compose_command_polling_backs_off_while_the_status_is_unchanged() {
    let root = assert_fs::TempDir::new().unwrap();
    let (group, container, directory) = fixture(root.path());
    std::fs::write(root.join("running"), "").unwrap();
    let error = execute(
        &group,
        &container,
        &directory,
        0,
        &["build".into()],
        Instant::now() + Duration::from_secs(3),
        &|| false,
    )
    .unwrap_err();
    // The run's own deadline is a timeout, not a cancellation.
    assert_eq!(error.code, "compose_timeout", "{error}");
    let polls = std::fs::read_to_string(root.join("polls"))
        .unwrap()
        .lines()
        .count();
    // Polling every 250 ms would observe about twelve times in three seconds.
    assert!((1..=6).contains(&polls), "{polls} status polls");
}

#[test]
fn compose_shell_helpers_parse_and_group_lock_honors_cancellation() {
    for script in [
        include_str!("../maintenance-launch.sh"),
        include_str!("../maintenance-status.sh"),
        PREREQUISITES,
    ] {
        let status = std::process::Command::new("/bin/sh")
            .args(["-n", "-c", script])
            .status()
            .unwrap();
        assert!(status.success());
    }
    let root = assert_fs::TempDir::new().unwrap();
    let held = lock_group(root.path(), &|| false).unwrap();
    assert_eq!(
        lock_group(root.path(), &|| true).unwrap_err().code,
        "compose_cancelled"
    );
    drop(held);
    lock_group(root.path(), &|| false).unwrap();
}

#[test]
fn compose_cancel_fences_a_late_launch_before_it_can_execute_user_argv() {
    let root = assert_fs::TempDir::new().unwrap();
    let remote = root.join("remote");
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", include_str!("../maintenance-status.sh"), "hub"])
        .arg(&remote)
        .arg("cancel")
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(output.stdout, b"done 130\n");
    let forbidden = root.join("must-not-create");
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", include_str!("../maintenance-launch.sh"), "hub"])
        .arg(&remote)
        .args(["1s", "touch"])
        .arg(&forbidden)
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(125));
    assert!(!forbidden.exists());
    assert!(remote.join("cancel").exists());
}

#[test]
fn an_operation_without_a_deadline_disables_the_remote_timeout() {
    let started = Instant::now();
    let unbounded = operation_deadline(started, crate::execution::coordination::NO_DEADLINE_MS);
    assert_eq!(remote_budget(unbounded), "0");
    assert!(call(unbounded).is_ok());
    let bounded = operation_deadline(started, 60_000);
    assert_ne!(remote_budget(bounded), "0");
    assert!(remote_budget(bounded).ends_with('s'));
}

#[test]
fn compose_cancel_finds_a_running_command_whose_operation_folder_was_deleted() {
    use std::os::unix::process::{CommandExt, ExitStatusExt};

    let root = assert_fs::TempDir::new().unwrap();
    let remote = root.join("remote");
    let proc = root.join("proc");
    let mut command = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = command.id();
    let entry = |pid: u32, group: u32, arguments: &[&str]| {
        let entry = proc.join(pid.to_string());
        std::fs::create_dir_all(&entry).unwrap();
        std::fs::write(entry.join("cmdline"), arguments.join("\0") + "\0").unwrap();
        // The process birth is field 22, the 20th after the command name.
        std::fs::write(
            entry.join("stat"),
            format!("{pid} (name) S 1 {group}{} 4242 0\n", " 0".repeat(16)),
        )
        .unwrap();
    };
    let folder = remote.to_str().unwrap();
    let supervisor = |folder| {
        [
            "timeout",
            "--kill-after=5s",
            "0",
            "/bin/sh",
            "-c",
            "script\n",
            "hub",
            folder,
            "touch",
        ]
    };
    // Another operation's supervisor and this operation's launch wrapper.
    entry(1, 1, &supervisor("/tmp/other"));
    entry(
        2,
        2,
        &["/bin/sh", "-c", "script\n", "hub", folder, "0", "touch"],
    );
    entry(pid, pid, &supervisor(folder));
    let script = include_str!("../maintenance-status.sh").replace("/proc", proc.to_str().unwrap());
    let status = |mode: &str| {
        let output = std::process::Command::new("/bin/sh")
            .args(["-c", &script, "hub"])
            .arg(&remote)
            .arg(mode)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout).unwrap()
    };
    let cancelled = status("cancel");
    let ended = command.wait().unwrap();
    assert_eq!(cancelled, "running\n");
    assert_eq!(ended.signal(), Some(nix::libc::SIGTERM));
    assert_eq!(
        std::fs::read_to_string(remote.join("anchor")).unwrap(),
        format!("{pid} 4242\n")
    );
    // The surviving wrapper records the result once the group is gone.
    std::fs::remove_dir_all(proc.join(pid.to_string())).unwrap();
    assert_eq!(status("cancel"), "pending\n");
    std::fs::write(remote.join("done"), "143\n").unwrap();
    assert_eq!(status("cancel"), "done 143\n");
}
