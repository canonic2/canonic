//! Recreating one member of a live group, at the Docker subprocess boundary.

use super::*;
use crate::execution::{
    compose::{GENERATION, Input, OWNER},
    process::model::Service,
};
use serde_json::Value;

/// Keeps one file per container. `up` creates the container saved in `next`.
const DOCKER: &str = r#"#!/bin/sh
objects="$FIXTURE/objects"
case "$3 $4" in
  'fixture ') printf '[{"Endpoints":{"docker":{"Host":"unix:///fixture"}}}]' ;;
  'info --format') printf '{"ID":"engine"}' ;;
  'image inspect')
    [ ! -e "$FIXTURE/no-image" ] || exit 1
    printf '[{"Id":"%s-image","Config":{}}]' "$5" ;;
  'container ls')
    for object in "$objects"/*; do printf '{"ID":"%s"}\n' "${object##*/}"; done ;;
  'network ls') ;;
  'volume ls') [ ! -e "$FIXTURE/volume" ] || printf '{"Name":"owned_data"}\n' ;;
  'volume inspect') cat "$FIXTURE/volume" ;;
  'container inspect')
    shift 4
    separator='['
    for id in "$@"; do
      printf '%s' "$separator"
      cat "$objects/$id" || exit 1
      separator=','
    done
    printf ']' ;;
  'container logs') printf 'cannot reach the database\n' ;;
  'container stop') echo "stop $5" >>"$FIXTURE/effects" ;;
  'container rm')
    echo "rm $5" >>"$FIXTURE/effects"
    [ ! -e "$FIXTURE/rm-fails" ] || exit 7
    rm "$objects/$5" ;;
  'compose --project-name')
    model="${11}"
    shift 11
    echo "$*" >>"$FIXTURE/effects"
    cp "$model" "$FIXTURE/created-from"
    if [ -e "$FIXTURE/up-fails" ]; then printf 'private daemon detail\n' >&2; exit 7; fi
    cp "$FIXTURE/next" "$objects/$(cat "$FIXTURE/next-id")" ;;
  *) exit 9 ;;
esac
"#;

/// A database, a completed migration, an application and the exporter under test.
struct Fixture {
    root: assert_fs::TempDir,
    command: Command,
    plan: Plan,
    operation: Maintenance,
    /// Private folders of the live group and of the operation.
    group: PathBuf,
    directory: PathBuf,
}

fn container(id: &str, service: &str, state: &Value) -> Value {
    json!({"Id":id,"Name":format!("/owned-{service}-1"),"Created":format!("created {id}"),
        "Config":{"Labels":{(OWNER):"owner",(GENERATION):GROUP,
            "com.docker.compose.project":"owned","com.docker.compose.service":service}},
        "State":state,"NetworkSettings":{"Ports":{},"Networks":{}}})
}

fn running(started: &str) -> Value {
    json!({"Running":true,"Status":"running","StartedAt":started})
}

impl Fixture {
    fn new() -> Self {
        Self::with(|_, _| {})
    }

    /// A group whose saved plan `change` edits, in the fixture's folder.
    fn with(change: impl FnOnce(&Path, &mut Value)) -> Self {
        let root = assert_fs::TempDir::new().unwrap();
        let tool = root.join("docker");
        std::fs::write(&tool, DOCKER).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::create_dir(root.join("objects")).unwrap();
        let healthy = json!({"Running":true,"Status":"running","StartedAt":"first","Health":{"Status":"healthy"}});
        for (id, service, state) in [
            ("database", "database", healthy),
            (
                "migrate",
                "migrate",
                json!({"Running":false,"Status":"exited","ExitCode":0}),
            ),
            ("api", "api", running("first")),
            ("old", "exporter", running("first")),
        ] {
            let object = container(id, service, &state).to_string();
            std::fs::write(root.join("objects").join(id), object).unwrap();
        }
        let checkout = root.join("checkout");
        storage::directory(&checkout).unwrap();
        let checkout = storage::binding(&checkout).unwrap();
        let command = Command {
            executable: crate::execution::process::plan::executable_receipt(&tool).unwrap(),
            arguments: Vec::new(),
            cwd: checkout.clone(),
            environment: [
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("FIXTURE".into(), root.to_string_lossy().into()),
            ]
            .into(),
            program: None,
            sandbox: None,
        };
        let needs = |service: &str, condition: &str| json!({(service):{"condition":condition,"required":true}});
        let mut plan = json!({
            "engine":"engine","endpoint":"unix:///fixture","context":"fixture","directory":checkout.path,
            "project":"owned","owner":"owner","generation":GROUP,"require_health":false,
            "model":{"services":{
                "database":{"image":"database"},
                "migrate":{"image":"api","depends_on":needs("database","service_healthy")},
                "api":{"image":"api","depends_on":needs("migrate","service_completed_successfully")},
                "exporter":{"image":"exporter","environment":{"DATABASE_URL":"first-password"},
                    "depends_on":needs("database","service_healthy")},
            }},
            "inputs":[],"volumes":{},
        });
        change(root.path(), &mut plan);
        let plan: Plan = serde_json::from_value(plan).unwrap();
        let operation = Maintenance {
            generation: GROUP.into(),
            target: "stack".into(),
            service: Some("exporter".into()),
            steps: vec![Step::Recreate { wait_ready: false }],
            recreation: None,
        };

        let mut receipt = resources::inventory(&plan, &command, recovery()).unwrap();
        receipt.sealed = true;
        receipt.creation_settled = true;
        let (group, directory) = save_group_and_operation(
            &root.join("state"),
            &checkout,
            (&command, &plan, &receipt),
            &operation,
        );
        Members::create(&group).unwrap();

        let fixture = Self {
            root,
            command,
            plan,
            operation,
            group,
            directory,
        };
        fixture.next("new", &running("second"));
        fixture
    }

    fn file(&self, name: &str, contents: &str) {
        std::fs::write(self.root.join(name), contents).unwrap();
    }

    fn remove(&self, name: &str) {
        std::fs::remove_file(self.root.join(name)).unwrap();
    }

    fn object(&self, id: &str, value: &Value) {
        self.file(&format!("objects/{id}"), &value.to_string());
    }

    /// The container Docker creates next for the exporter.
    fn next(&self, id: &str, state: &Value) {
        self.file("next-id", id);
        self.file("next", &container(id, "exporter", state).to_string());
    }

    /// The Docker changes since the last call.
    fn effects(&self) -> String {
        let effects = std::fs::read_to_string(self.root.join("effects")).unwrap_or_default();
        self.file("effects", "");
        effects
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.directory.join("stderr.log")).unwrap_or_default()
    }

    fn service(&self, plan: &Plan) -> Service {
        serde_json::from_value(json!({"command":self.command,"job":false,"dependencies":{},
            "deadline_ms":1000,"compose":plan}))
        .unwrap()
    }

    /// What the manager admits when `change` edits the group's configuration.
    fn change(&self, service: &str, change: impl FnOnce(&mut Value)) -> Result<Recreation> {
        let mut incoming = self.plan.clone();
        change(&mut incoming.model);
        Recreation::between(
            &self.service(&self.plan),
            &self.service(&incoming),
            service,
            &self.group,
        )
    }

    fn live(&self) -> Group {
        self.operation.group(&self.directory).unwrap()
    }

    fn recreate(&mut self, password: &str, wait_ready: bool) -> Result<String> {
        self.operation.recreation = Some(self.change("exporter", |model| {
            model["services"]["exporter"]["environment"]["DATABASE_URL"] = json!(password);
        })?);
        self.run(wait_ready)
    }

    /// Runs the operation with the change it already has.
    fn run(&self, wait_ready: bool) -> Result<String> {
        recreate::recreate(
            &self.live(),
            &self.operation,
            &self.directory,
            wait_ready,
            Instant::now() + Duration::from_secs(20),
            &|| false,
        )
    }

    fn containers(&self) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(self.root.join("objects"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    /// Nothing holds the group back once an operation settled.
    fn assert_released(&self) {
        pending(&self.group).unwrap();
        assert!(!self.directory.join(recreate::OPERATION).exists());
    }
}

#[test]
fn a_recreation_replaces_one_container_and_later_operations_follow_it() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.recreate("second-password", false).unwrap(),
        "second"
    );
    let up = "up --detach --no-deps --no-recreate --no-build --pull never exporter\n";
    assert_eq!(fixture.effects(), format!("stop old\nrm old\n{up}"));
    assert_eq!(fixture.containers(), ["api", "database", "migrate", "new"]);
    let model: Value =
        serde_json::from_slice(&std::fs::read(fixture.root.join("created-from")).unwrap()).unwrap();
    let exporter = &model["services"]["exporter"];
    assert_eq!(exporter["environment"]["DATABASE_URL"], "second-password");
    assert_eq!(exporter["image"], "exporter-image");
    let log = fixture.log();
    assert!(log.contains("Recreated exporter with new settings: environment."));
    assert!(!log.contains("password"), "{log}");
    fixture.assert_released();

    // The group's saved report still names the old container.
    let group = fixture.live();
    assert_eq!(group.container("exporter").unwrap().id, "new");
    assert_eq!(
        group.plan.model["services"]["exporter"]["environment"]["DATABASE_URL"],
        "second-password"
    );

    // Recreating with the settings it already has picks up a rebuilt image.
    fixture.next("newer", &running("third"));
    assert_eq!(fixture.recreate("second-password", false).unwrap(), "third");
    assert_eq!(fixture.effects(), format!("stop new\nrm new\n{up}"));
    assert!(fixture.log().contains("with unchanged settings"));
    assert_eq!(fixture.live().container("exporter").unwrap().id, "newer");
}

#[test]
fn a_refused_recreation_leaves_the_running_container_alone() {
    let mut fixture = Fixture::new();
    let refused = |fixture: &mut Fixture, wait_ready: bool, code: &str| {
        let error = fixture.recreate("second-password", wait_ready).unwrap_err();
        assert_eq!(error.code, code, "{error}");
        assert_eq!(fixture.effects(), "");
        assert_eq!(fixture.live().container("exporter").unwrap().id, "old");
        fixture.assert_released();
        error
    };
    // The image has no health check to wait for.
    refused(&mut fixture, true, "compose_healthcheck");

    fixture.file("no-image", "");
    refused(&mut fixture, false, "compose_pull_failed");
    fixture.remove("no-image");

    fixture.object(
        "database",
        &container("database", "database", &running("first")),
    );
    let error = refused(&mut fixture, false, "compose_dependency");
    assert!(error.message.contains("database is not healthy"), "{error}");
}

#[test]
fn a_dependency_is_judged_by_the_condition_the_member_declares() {
    // Another member only needs the database to have completed.
    let mut fixture = Fixture::with(|_, plan| {
        plan["model"]["services"]["api"]["depends_on"]["database"] =
            json!({"condition":"service_completed_successfully","required":true});
    });
    let exited = json!({"Running":false,"Status":"exited","ExitCode":0});
    fixture.object("database", &container("database", "database", &exited));
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_dependency", "{error}");
    assert!(error.message.contains("database is not healthy"), "{error}");
    assert_eq!(fixture.effects(), "");
}

#[test]
fn a_recreation_needs_the_volumes_and_file_copies_the_group_started_with() {
    let mut fixture = Fixture::with(|root, plan| {
        let volume = json!([{"Name":"owned_data","CreatedAt":"now","Driver":"local","Options":null,
            "Labels":{(OWNER):"owner",(GENERATION):GROUP,"com.docker.compose.project":"owned"}}]);
        std::fs::write(root.join("volume"), volume.to_string()).unwrap();
        plan["model"]["volumes"] = json!({"data":{"name":"owned_data"}});
    });
    fixture.remove("volume");
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_volume_changed", "{error}");
    assert_eq!(fixture.effects(), "");

    let mut fixture = Fixture::with(|root, plan| {
        use std::os::unix::fs::MetadataExt;
        let copies = root.join("copies");
        std::fs::create_dir(&copies).unwrap();
        let copy = copies.join("resource-1");
        std::fs::write(&copy, "token").unwrap();
        let metadata = copy.metadata().unwrap();
        plan["snapshots"] = json!({"path":copies});
        plan["inputs"] = json!([{"path":copy,"device":metadata.dev(),"inode":metadata.ino()}]);
    });
    fixture.file("copies/replacement", "other");
    std::fs::rename(
        fixture.root.join("copies/replacement"),
        fixture.root.join("copies/resource-1"),
    )
    .unwrap();
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_input_changed", "{error}");
    assert_eq!(fixture.effects(), "");
}

#[test]
fn a_recreation_planned_before_another_one_finished_is_refused() {
    let mut fixture = Fixture::new();
    let planned = fixture.change("exporter", |_| {}).unwrap();
    fixture.recreate("second-password", false).unwrap();
    fixture.effects();

    fixture.operation.recreation = Some(planned);
    assert_eq!(
        fixture.run(false).unwrap_err().code,
        "compose_recreate_stale"
    );
    assert_eq!(fixture.effects(), "");
    assert_eq!(fixture.live().container("exporter").unwrap().id, "new");
}

#[test]
fn a_failed_replacement_says_what_is_left_and_can_be_repeated() {
    let mut fixture = Fixture::new();
    fixture.file("rm-fails", "");
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_failed");
    assert!(error.message.contains("still in place"), "{error}");
    assert_eq!(fixture.live().container("exporter").unwrap().id, "old");
    assert_eq!(Members::load(&fixture.group).unwrap(), Members::default());
    fixture.assert_released();
    fixture.remove("rm-fails");

    fixture.file("up-fails", "");
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_failed");
    assert!(error.message.contains("no verified replacement"), "{error}");
    assert!(!error.message.contains("private daemon detail"), "{error}");
    assert!(fixture.log().contains("private daemon detail"));
    assert_eq!(fixture.containers(), ["api", "database", "migrate"]);
    fixture.assert_released();
    // The other members are still observed, and the missing one is reported.
    let group = fixture.live();
    let (receipt, ready) = resources::inspect(&group.plan, &group.command).unwrap();
    resources::consistent(&group.receipt, &receipt).unwrap();
    assert!(!ready);
    assert_eq!(receipt.pending["exporter"], "container not recreated");
    fixture.remove("up-fails");

    // Docker created a container with settings Hub didn't ask for.
    let mut exposed = container("exposed", "exporter", &running("second"));
    exposed["NetworkSettings"]["Ports"] =
        json!({"9187/tcp":[{"HostIp":"127.0.0.1","HostPort":"9187"}]});
    fixture.file("next-id", "exposed");
    fixture.file("next", &exposed.to_string());
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_port_mismatch", "{error}");
    assert!(error.message.contains("no verified replacement"), "{error}");
    fixture.assert_released();

    fixture.next(
        "stopped",
        &json!({"Running":false,"Status":"exited","ExitCode":3}),
    );
    let error = fixture.recreate("second-password", false).unwrap_err();
    assert_eq!(error.code, "compose_member_exited");
    assert!(error.message.contains("exit_code=3"), "{error}");
    let output = std::fs::read_to_string(fixture.directory.join("stdout.log")).unwrap();
    assert!(output.contains("cannot reach the database"), "{output}");
    fixture.assert_released();

    fixture.next("new", &running("second"));
    assert_eq!(fixture.recreate("third-password", false).unwrap(), "second");
    assert_eq!(fixture.containers(), ["api", "database", "migrate", "new"]);
}

#[test]
fn recovery_settles_an_interrupted_recreation_from_dockers_inventory() {
    let mut fixture = Fixture::new();
    fixture.operation.recreation = Some(
        fixture
            .change("exporter", |model| {
                model["services"]["exporter"]["environment"]["DATABASE_URL"] = json!("second");
            })
            .unwrap(),
    );
    let save_intent = |creating: bool| {
        let intent = json!({"previous":Members::default(),"creating":creating});
        storage::atomic(
            &fixture.directory.join(recreate::OPERATION),
            &storage::encode(&intent).unwrap(),
        )
        .unwrap();
    };
    let interrupt = |creating: bool| {
        let group = fixture.live();
        save_intent(creating);
        storage::atomic(&blocker(&group, &fixture.directory), b"pending").unwrap();
        group
    };

    // Before the group's record changed.
    interrupt(false);
    recover_maintenance(&fixture.operation, &fixture.directory).unwrap();
    assert_eq!(fixture.live().container("exporter").unwrap().id, "old");
    fixture.assert_released();

    // After Docker created the container, before Hub recorded it.
    let old = interrupt(true).container("exporter").unwrap();
    let mut members = Members::default();
    let spec = json!({"image":"exporter","environment":{"DATABASE_URL":"second"}});
    members.begin("exporter", &spec, &[], [old].into_iter(), None);
    members.save(&fixture.group).unwrap();
    std::fs::remove_file(fixture.root.join("objects/old")).unwrap();
    fixture.object("new", &container("new", "exporter", &running("second")));
    recover_maintenance(&fixture.operation, &fixture.directory).unwrap();
    assert_eq!(fixture.live().container("exporter").unwrap().id, "new");
    fixture.assert_released();

    // An interruption outside the blocker's lifetime left nothing to settle, and the
    // member record is newer than the intent.
    save_intent(false);
    let unfinished = blocker(&fixture.live(), &fixture.directory).with_extension("id.pending");
    std::fs::write(unfinished, "").unwrap();
    recover_maintenance(&fixture.operation, &fixture.directory).unwrap();
    assert_eq!(fixture.live().container("exporter").unwrap().id, "new");
    fixture.assert_released();
}

#[test]
fn a_replaced_mount_waits_only_until_its_member_is_recreated() {
    let mut fixture = Fixture::new();
    let rules = |inode| {
        vec![Input {
            path: "/rules".into(),
            device: 1,
            inode,
        }]
    };
    fixture.plan.model["services"]["exporter"]["volumes"] =
        json!([{"type":"bind","source":"/rules","target":"/rules"}]);
    fixture.plan.inputs = rules(1);
    let mut incoming = fixture.plan.clone();
    incoming.inputs = rules(2);
    let waiting = || {
        Recreation::between(
            &fixture.service(&fixture.plan),
            &fixture.service(&incoming),
            "api",
            &fixture.group,
        )
        .unwrap()
        .waiting
    };
    assert_eq!(waiting(), ["services/exporter".to_owned()].into());

    let mut members = Members::default();
    let exporter = &incoming.model["services"]["exporter"];
    members.begin(
        "exporter",
        exporter,
        &incoming.inputs,
        std::iter::empty(),
        None,
    );
    members.save(&fixture.group).unwrap();
    assert!(waiting().is_empty());
}

#[test]
fn a_recreation_takes_member_settings_and_names_everything_else() {
    let fixture = Fixture::new();
    let hostname = |model: &mut Value, service: &str| {
        model["services"][service]["hostname"] = json!("db.internal");
    };
    let change = fixture
        .change("exporter", |model| {
            hostname(model, "exporter");
            hostname(model, "api");
        })
        .unwrap();
    assert_eq!(change.waiting, ["services/api".to_owned()].into());

    for (setting, value) in [
        ("ports", json!([{"target":9187,"published":"9187"}])),
        ("networks", json!({"private":null})),
        (
            "volumes",
            json!([{"type":"volume","source":"data","target":"/data"}]),
        ),
        ("depends_on", json!({})),
    ] {
        let error = fixture
            .change("exporter", |model| {
                model["services"]["exporter"][setting] = value;
            })
            .unwrap_err();
        assert_eq!(error.code, "compose_recreate_scope", "{error}");
        assert!(
            error.context["changed"]
                .as_array()
                .unwrap()
                .contains(&json!(setting)),
            "{error}"
        );
    }

    for service in ["migrate", "absent"] {
        let error = fixture.change(service, |_| {}).unwrap_err();
        assert_eq!(error.code, "compose_service", "{error}");
    }
    let error = fixture
        .change("exporter", |model| {
            model["services"]["exporter"]["scale"] = json!(2);
        })
        .unwrap_err();
    assert_eq!(error.code, "compose_service", "{error}");

    // A guard from an earlier Hub keeps no record and can't follow the container.
    std::fs::remove_file(fixture.group.join("members.json")).unwrap();
    let error = fixture.change("exporter", |_| {}).unwrap_err();
    assert_eq!(error.code, "compose_recreate_unsupported");
}
