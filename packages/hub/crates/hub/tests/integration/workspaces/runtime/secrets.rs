//! Exercise declared secret inputs through real manager admission and a native guard.

use super::targets::approve_command_hooks;
use super::*;
use crate::workspaces::git::git;
use std::collections::BTreeMap;

fn source(runtime: &Runtime, token: &str) {
    git(&runtime.manager.project, &["init", "--quiet"]);
    fs::write(runtime.manager.project.join(".gitignore"), ".env\n").unwrap();
    fs::write(
        runtime.manager.project.join(".env"),
        format!("TOKEN='{token}'\n"),
    )
    .unwrap();
}

fn ignore_workspace_env(runtime: &Runtime) {
    git(&runtime.manager.checkout, &["init", "--quiet"]);
    fs::write(runtime.manager.checkout.join(".gitignore"), ".env\n").unwrap();
}

#[test]
fn a_configured_project_dotenv_is_used_without_a_root_env_file() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "app":{"command":["/bin/sh","-c","test \"$TOKEN\" = fixture && touch observed"]}
    },"secrets":{"app":{"env":{"TOKEN":"dotenv:.hub/local/stack.env"}}}}));
    let project = &runtime.manager.project;
    git(project, &["init", "--quiet"]);
    fs::write(project.join(".gitignore"), ".hub/local/stack.env\n").unwrap();
    let directory = project.join(".hub/local");
    fs::create_dir_all(&directory).unwrap();
    fs::write(directory.join("stack.env"), "TOKEN=fixture\n").unwrap();
    let output = runtime.call(&["process", "run", "app", "-w", "acme"]);
    assert!(
        runtime.manager.checkout.join("observed").is_file(),
        "{output}"
    );
    assert!(!project.join(".env").exists());
}

#[test]
fn managed_native_files_live_through_launch_and_remove_only_owned_outputs() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "app":{"command":["/bin/sh","-c","test \"$(cat .env)\" = \"TOKEN='fixture'\" && test \"$(cat \"$KEY_FILE\")\" = fixture && touch observed"]}
    },"secrets":{"app":{"files":{
        "APP_ENV":{"path":".env","dotenv":{"TOKEN":"dotenv"}},"KEY_FILE":{"raw":{"TOKEN":"dotenv"}}
    }}}}));
    source(&runtime, "fixture");
    ignore_workspace_env(&runtime);
    let output = runtime.call(&["process", "run", "app", "-w", "acme"]);
    assert!(
        runtime.manager.checkout.join("observed").is_file(),
        "{output}"
    );
    let path = runtime.manager.checkout.join(".env");
    assert!(!path.exists());
    assert!(
        fs::read_dir(user_dir(&runtime.manager.root).join("state/process-secrets"))
            .unwrap()
            .next()
            .is_none()
    );
    fs::write(&path, "developer-owned").unwrap();
    let refused = command(&runtime.manager.root)
        .args(["process", "run", "app", "-w", "acme"])
        .output()
        .unwrap();
    assert!(
        !refused.status.success(),
        "{}",
        String::from_utf8_lossy(&refused.stdout)
    );
    assert_eq!(fs::read_to_string(path).unwrap(), "developer-owned");
}

#[test]
fn sync_refreshes_its_output_and_preserves_developer_edits() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "app":{"command":["/bin/sh","-c","touch started"]}
    },"secrets":{"app":{"files":{"APP_ENV":{"path":".env","dotenv":{"TOKEN":"dotenv"}}}}}}));
    source(&runtime, "first");
    ignore_workspace_env(&runtime);
    let path = runtime.manager.checkout.join(".env");
    let run = ["config", "secrets-sync", "app", "APP_ENV", "-w", "acme"];
    runtime.call(&run);
    assert_eq!(fs::read_to_string(&path).unwrap(), "TOKEN='first'\n");
    fs::write(runtime.manager.project.join(".env"), "TOKEN=second\n").unwrap();
    runtime.call(&run);
    assert_eq!(fs::read_to_string(&path).unwrap(), "TOKEN='second'\n");
    fs::write(&path, "TOKEN=developer\n").unwrap();
    let refused = command(&runtime.manager.root).args(run).output().unwrap();
    let result: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(result["error"]["code"], "secret_file_conflict", "{result}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "TOKEN=developer\n");
    assert!(!runtime.manager.checkout.join("started").exists());
}

#[test]
fn a_named_shell_gets_only_the_inputs_selected_for_that_shell() {
    let runtime = Runtime::new(json!({"version":2,"secret_shells":{"billing":{"TOKEN":"dotenv"}}}));
    source(&runtime, "shell-fixture");
    let ordinary = command(&runtime.manager.root)
        .env_remove("TOKEN")
        .args([
            "shell",
            "-w",
            "acme",
            "--",
            "/bin/sh",
            "-c",
            "test -z \"${TOKEN+x}\"",
        ])
        .output()
        .unwrap();
    assert!(
        ordinary.status.success(),
        "{}",
        String::from_utf8_lossy(&ordinary.stdout)
    );
    let configured = command(&runtime.manager.root)
        .env_remove("TOKEN")
        .args([
            "shell",
            "-w",
            "acme",
            "--secrets",
            "billing",
            "--",
            "/bin/sh",
            "-c",
            "test \"$TOKEN\" = shell-fixture && touch observed",
        ])
        .output()
        .unwrap();
    assert!(
        configured.status.success(),
        "{}",
        String::from_utf8_lossy(&configured.stdout)
    );
    assert!(runtime.manager.checkout.join("observed").is_file());
    assert!(!String::from_utf8_lossy(&configured.stdout).contains("shell-fixture"));
}

#[test]
fn process_run_injects_current_dotenv_only_into_the_named_consumer() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "controller":{"command":["/bin/sh","-c","printf '%s' \"$STRIPE_SECRET_KEY\" > result; test -z \"${UNDECLARED+x}\""]},
        "acceptance":{"command":["/bin/sh","-c","test -z \"${STRIPE_SECRET_KEY+x}\""],"depends_on":{"controller":"completed"}}
    }, "secrets":{"controller":{"env":{"STRIPE_SECRET_KEY":"dotenv"}}}}));
    git(&runtime.manager.project, &["init", "--quiet"]);
    fs::write(runtime.manager.project.join(".gitignore"), ".env\n").unwrap();
    let dotenv = runtime.manager.project.join(".env");
    let output = runtime.manager.checkout.join("result");

    for expected in ["fixture-$first", "fixture-$second"] {
        fs::write(
            &dotenv,
            format!("STRIPE_SECRET_KEY='{expected}'\nUNDECLARED=another\n"),
        )
        .unwrap();
        let result = runtime.call(&["process", "run", "acceptance", "-w", "acme"]);
        assert_eq!(fs::read_to_string(&output).unwrap(), expected);
        let instances = result["instances"].as_array().unwrap();
        let controller = instances
            .iter()
            .find(|node| node["target"] == "controller")
            .unwrap();
        assert_eq!(controller["secret_sources"]["STRIPE_SECRET_KEY"], "dotenv");
        let plan = runtime.saved_node(&result, "controller")["plan_path"]
            .as_str()
            .unwrap()
            .to_owned();
        let bytes = fs::read(&plan).unwrap();
        let snapshot: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(
            snapshot["secrets"]["digest"]
                .as_str()
                .unwrap()
                .starts_with("hmac-sha256:")
        );
        assert!(!String::from_utf8_lossy(&bytes).contains(expected));
        assert!(!result.to_string().contains(expected));
        let journal = runtime.manager.root.join("journal.jsonl");
        assert!(!fs::read_to_string(journal).unwrap().contains(expected));
        let generation = Path::new(&plan).parent().unwrap();
        for stream in ["stdout.log", "stderr.log"] {
            assert!(
                !fs::read_to_string(generation.join("controller").join(stream))
                    .unwrap()
                    .contains(expected)
            );
        }
        assert!(!runtime.manager.checkout.join(".env").exists());
        let staging = user_dir(&runtime.manager.root).join("state/process-secrets");
        assert!(fs::read_dir(staging).unwrap().next().is_none());
    }
}

fn fixture_aws_grant(runtime: &Runtime, environment: &str, revision: Option<&str>) {
    let arn = "arn:aws:secretsmanager:us-west-2:123456789012:secret:app/demo-123abc";
    let program = runtime.manager.root.join("fixture-aws");
    let response = json!({"ARN":arn,"SecretString":"{\"selected\":\"fixture-provider-value\"}"});
    fs::write(
        &program,
        format!(
            "#!/bin/sh\nset -eu\n[ \"$*\" = 'secretsmanager get-secret-value --secret-id {arn} --region us-west-2 --profile fixture --output json --no-cli-pager --no-cli-auto-prompt' ]\nprintf '%s' '{response}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = user_dir(&runtime.manager.root).join("process-secrets.yml");
    let grants = json!({"version":1,"grants":{
        "fixture-aws":{"project":runtime.manager.project.canonicalize().unwrap(),
            "target":"probe","variable":"TOKEN","environment":environment,
            "checkout":runtime.manager.checkout.canonicalize().unwrap(),"revision":revision,
            "provider":{"kind":"aws-secrets-manager","executable":program,"profile":"fixture",
                "region":"us-west-2","secret_arn":arn,"json_key":"selected"}}
    }});
    fs::write(&settings, serde_json::to_vec(&grants).unwrap()).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
}

fn assert_probe_refused(manager: &Manager, code: &str) -> Value {
    let output = command(&manager.root)
        .args(["process", "run", "probe", "-w", "acme"])
        .output()
        .unwrap();
    assert!(!output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["error"]["code"], code, "{result}");
    result
}

fn assert_grant_file_diagnosis(runtime: &Runtime, expected: &str) -> Value {
    let result = assert_probe_refused(&runtime.manager, "secret_grant");
    let message = result["error"]["context"]["message"].as_str().unwrap();
    assert!(!message.contains("fixture-private-value"), "{result}");
    assert!(!runtime.manager.checkout.join("observed").exists());
    let report = runtime.call(&["doctor"])["process_secrets"].clone();
    assert_eq!(report["ok"], report["state"] == "missing", "{report}");
    let diagnosis = report["message"].as_str().unwrap();
    assert!(diagnosis.contains(expected), "{report}");
    assert!(message.contains(diagnosis), "{result} / {report}");
    let checked = command(&runtime.manager.root)
        .args(["config", "check", "--secrets"])
        .output()
        .unwrap();
    assert!(!checked.status.success());
    let checked: Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(checked["error"]["context"]["message"], diagnosis);
    report
}

#[test]
fn process_grant_diagnostics_identify_the_failing_check() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "probe":{"command":["/usr/bin/touch","observed"]}
    }, "secrets":{"probe":{"env":{"TOKEN":"grant:fixture-aws"}}}}));
    let home = user_dir(&runtime.manager.root);
    let path = home.join("process-secrets.yml");
    let doctor = || runtime.call(&["doctor"])["process_secrets"].clone();
    let refused = |expected| assert_grant_file_diagnosis(&runtime, expected);

    let missing = refused("process-secrets.yml is missing");
    assert_eq!(missing["state"], "missing");
    let mut client = crate::workspaces::mcp::Client::start(
        &runtime.manager.root,
        &runtime.manager.checkout,
        json!({}),
    );
    assert_eq!(
        client.call("doctor", json!({}))["data"]["process_secrets"],
        missing
    );
    assert!(!path.exists());

    fixture_aws_grant(&runtime, "development", None);
    let valid = fs::read(&path).unwrap();
    for (entry, public, private, diagnosis) in [
        (&home, 0o755, 0o700, "mode 0700"),
        (&path, 0o644, 0o600, "mode 0600"),
    ] {
        fs::set_permissions(entry, fs::Permissions::from_mode(public)).unwrap();
        refused(diagnosis);
        assert_eq!(
            fs::metadata(entry).unwrap().permissions().mode() & 0o777,
            public
        );
        fs::set_permissions(entry, fs::Permissions::from_mode(private)).unwrap();
    }

    let linked_file = home.join("grant-copy.yml");
    fs::rename(&path, &linked_file).unwrap();
    symlink(&linked_file, &path).unwrap();
    refused("not a regular file");
    fs::remove_file(&path).unwrap();
    fs::rename(&linked_file, &path).unwrap();

    fs::write(&path, vec![b' '; 1024 * 1024 + 1]).unwrap();
    refused("1048576-byte size limit");

    fs::write(&path, "version: [fixture-private-value\n").unwrap();
    refused("YAML");
    fs::write(&path, "version: 2\ngrants: {}\n").unwrap();
    refused("version must be 1");
    fs::write(
        &path,
        "version: 1\ngrants: {}\n---\nversion: 2\ngrants: {}\n",
    )
    .unwrap();
    refused("YAML");

    let mut invalid: Value = serde_json::from_slice(&valid).unwrap();
    invalid["grants"]["fixture-aws"]["destinations"] = json!([]);
    fs::write(&path, invalid.to_string()).unwrap();
    refused("destinations");

    invalid = serde_json::from_slice(&valid).unwrap();
    invalid["grants"]["fixture-aws"]["provider"]["profile"] = json!(["fixture-private-value"]);
    fs::write(&path, invalid.to_string()).unwrap();
    refused("profile");

    let report = client.call("doctor", json!({}));
    assert_eq!(report["data"]["process_secrets"], doctor());
    let result = client.call(
        "process_run",
        json!({"targets":["probe"],"workspace":"acme"}),
    );
    assert_eq!(result["error"]["code"], "secret_grant", "{result}");
    assert!(
        result["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("profile")
    );
    assert!(!result.to_string().contains("fixture-private-value"));
    assert!(client.close().success());

    let human = scoped(&runtime.manager.root, &["doctor"]).output().unwrap();
    assert!(human.status.success());
    let human = String::from_utf8_lossy(&human.stdout);
    assert!(human.contains("check profile"));
    assert!(!human.contains("fixture-private-value"));

    fs::write(&path, valid).unwrap();
    assert_eq!(doctor()["ok"], true);
    runtime.call(&["process", "run", "probe", "-w", "acme"]);
    assert!(runtime.manager.checkout.join("observed").exists());
}

#[test]
fn suggested_grant_refuses_unattended_approval_and_replacement_projects() {
    let mut recipe = json!({"version":2,"commands":{
        "probe":{"command":["/usr/bin/touch","observed"]}
    },"secrets":{"probe":{"env":{"TOKEN":"grant:app-token"}}},
    "secret_grants":{"app-token":{"provider":{"kind":"doppler","project":"app","config":"dev","key":"TOKEN"},
        "destinations":[{"target":"probe","variable":"TOKEN"}]}}});
    let mut runtime = Runtime::new(recipe.clone());
    let manager = &mut runtime.manager;
    let checkout = manager.checkout.to_str().unwrap().to_owned();
    let approve = [
        "--project",
        checkout.as_str(),
        "secret",
        "approve",
        "app-token",
    ];
    let preview = || {
        let args = [approve.as_slice(), &["--dry-run"]].concat();
        let output = scoped(&manager.root, &args).arg("--json").output().unwrap();
        assert!(output.status.success(), "{output:?}");
        serde_json::from_slice::<Value>(&output.stdout).unwrap()["data"].clone()
    };
    let program = manager.temp().join("fixture-doppler");
    let observed = manager.checkout.join("provider-called");
    fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf called > '{}'\nprintf '%s' '{{\"token\":\"\"}}'\n",
            observed.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let auth_args = [
        approve.as_slice(),
        &["--doppler-cli", program.to_str().unwrap()],
    ]
    .concat();
    let first = preview();
    let alias = [
        "--project",
        checkout.as_str(),
        "secrets",
        "approve",
        "app-token",
        "--dry-run",
    ];
    assert_eq!(call(&manager.root, &alias)["data"], first);
    let approval_file = Path::new(first["approval_file"].as_str().unwrap());
    assert_eq!(first["approved"], false);
    assert_eq!(
        first["project"],
        json!(manager.project.canonicalize().unwrap())
    );
    let run = assert_probe_refused(manager, "secret_grant_approval");
    assert!(
        run["error"]["context"]["next"]["command"]
            .as_str()
            .unwrap()
            .contains("secret approve")
    );
    assert_unattended_approval_refused(manager, &auth_args, approval_file, &observed);

    let directory = approval_file.parent().unwrap();
    fs::create_dir(directory).unwrap();
    fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    let mut provider = first["provider"].clone();
    provider["auth"] = json!({"kind":"cli_login","executable":program});
    let host_record = json!({
        "project_id":first["project_id"],
        "provider":provider,
        "destinations":first["destinations"]
    });
    fs::write(approval_file, host_record.to_string()).unwrap();
    fs::set_permissions(approval_file, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(preview()["approved"], true);
    assert!(!observed.exists(), "approval must not run the provider");
    assert_probe_refused(manager, "secret_sign_in_required");
    assert!(observed.is_file());
    fs::remove_file(&observed).unwrap();

    assert_grant_drift_refused(manager, &mut recipe, &observed, preview);
    recipe["secrets"]["probe"]["environment"] = json!("development");
    fs::write(manager.checkout.join("hub.yml"), recipe.to_string()).unwrap();
    assert_replacement_grant_refused(manager, &approve, &first, approval_file, &observed);
}

fn assert_unattended_approval_refused(
    manager: &Manager,
    auth_args: &[&str],
    approval_file: &Path,
    observed: &Path,
) {
    let headless = scoped(&manager.root, auth_args)
        .arg("--json")
        .output()
        .unwrap();
    assert!(!headless.status.success());
    assert_eq!(
        serde_json::from_slice::<Value>(&headless.stdout).unwrap()["error"]["code"],
        "secret_grant_host_approval"
    );
    assert!(!approval_file.exists());
    assert!(!observed.exists());

    let pty = private_pty(None);
    let mut terminal = fs::File::from(pty.master);
    let slave = fs::File::from(pty.slave);
    terminal.write_all(b"approve\n").unwrap();
    let mut child = scoped(&manager.root, auth_args)
        .stdin(Stdio::from(slave.try_clone().unwrap()))
        .stdout(Stdio::from(slave))
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let until = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= until {
            child.kill().unwrap();
            child.wait().unwrap();
            panic!("unattended approval failed to exit");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let pty_approval = child.wait_with_output().unwrap();
    assert!(!pty_approval.status.success());
    assert!(String::from_utf8_lossy(&pty_approval.stderr).contains("trusted approval host"));
    assert!(!approval_file.exists());
    assert!(!observed.exists());
}

fn assert_grant_drift_refused(
    manager: &Manager,
    recipe: &mut Value,
    observed: &Path,
    preview: impl Fn() -> Value,
) {
    recipe["secret_grants"]["app-token"]["provider"]["config"] = json!("staging");
    fs::write(manager.checkout.join("hub.yml"), recipe.to_string()).unwrap();
    assert_probe_refused(manager, "secret_grant_approval");
    let changed = preview();
    assert_eq!(changed["previous_provider"]["config"], "dev");
    assert_eq!(changed["provider"]["config"], "staging");
    assert!(!observed.exists());

    recipe["secret_grants"]["app-token"]["provider"]["config"] = json!("dev");
    let destinations = recipe["secret_grants"]["app-token"]["destinations"]
        .as_array_mut()
        .unwrap();
    destinations.push(json!({"target":"worker","variable":"TOKEN"}));
    fs::write(manager.checkout.join("hub.yml"), recipe.to_string()).unwrap();
    assert_probe_refused(manager, "secret_grant_approval");
    assert_eq!(preview()["added_destinations"][0]["target"], "worker");
    assert!(!observed.exists());

    recipe["secret_grants"]["app-token"]["destinations"]
        .as_array_mut()
        .unwrap()
        .pop();
    recipe["secret_grants"]["app-token"]["destinations"][0]["variable"] = json!("OTHER");
    fs::write(manager.checkout.join("hub.yml"), recipe.to_string()).unwrap();
    assert_probe_refused(manager, "secret_grant_destination");
    assert!(!observed.exists());

    recipe["secret_grants"]["app-token"]["destinations"][0]["variable"] = json!("TOKEN");
    recipe["secrets"]["probe"]["environment"] = json!("sandbox");
    fs::write(manager.checkout.join("hub.yml"), recipe.to_string()).unwrap();
    git(&manager.checkout, &["init", "--quiet"]);
    fs::write(manager.checkout.join(".gitignore"), ".hub/\n").unwrap();
    git(
        &manager.checkout,
        &["add", ".gitignore", "hub.yml", "sentinel"],
    );
    git(&manager.checkout, &["commit", "-m", "Protected fixture"]);
    assert_probe_refused(manager, "secret_grant");
    assert!(!observed.exists());
    assert!(!manager.checkout.join("observed").exists());
}

fn assert_replacement_grant_refused(
    manager: &mut Manager,
    approve: &[&str],
    first: &Value,
    approval_file: &Path,
    observed: &Path,
) {
    let args = [approve, &["--dry-run"]].concat();
    manager.stop();
    fs::rename(&manager.project, manager.temp().join("retired-project")).unwrap();
    assert_eq!(project_dir(&manager.project), manager.root);
    fs::remove_file(manager.checkout.join(".hub/local/workspace.json")).unwrap();
    manager.start();
    manager.attach();
    let replacement = call(&manager.root, &args)["data"].clone();
    assert_eq!(replacement["project"], first["project"]);
    assert_ne!(replacement["project_id"], first["project_id"]);
    assert_ne!(replacement["approval_file"], first["approval_file"]);
    assert_eq!(replacement["approved"], false);
    assert_probe_refused(manager, "secret_grant_approval");
    fs::copy(
        approval_file,
        replacement["approval_file"].as_str().unwrap(),
    )
    .unwrap();
    let result = assert_probe_refused(manager, "secret_grant");
    assert!(
        result["error"]["context"]["message"]
            .as_str()
            .unwrap()
            .contains("different registered project"),
        "{result}"
    );
    assert!(!observed.exists());
    assert!(approval_file.exists());
}

#[test]
fn process_run_resolves_a_desktop_grant_without_returning_its_value() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "probe":{"command":["/bin/sh","-c","test \"$TOKEN\" = private-fixture && touch observed"]}
    }, "secrets":{"probe":{"env":{"TOKEN":"grant:desktop"}}}}));
    let program = runtime.manager.root.join("op");
    fs::write(&program, "#!/bin/sh\n[ \"$*\" = 'read --no-newline --account acme op://vault/item/token' ] || exit 1\nprintf private-fixture\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    let settings = user_dir(&runtime.manager.root).join("process-secrets.yml");
    let grants = json!({"version":1,"grants":{
        "desktop":{"project":runtime.manager.project.canonicalize().unwrap(),
            "target":"probe","variable":"TOKEN","environment":"development",
            "provider":{"kind":"1password-cli","executable":program,"account":"acme",
                "reference":"op://vault/item/token"}}
    }});
    fs::write(&settings, serde_json::to_vec(&grants).unwrap()).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    let result = runtime.call(&["process", "run", "probe", "-w", "acme"]);
    assert!(runtime.manager.checkout.join("observed").is_file());
    assert_eq!(
        result["instances"][0]["secret_sources"]["TOKEN"],
        "1password-cli:desktop"
    );
    assert!(!result.to_string().contains("private-fixture"));
}

#[test]
fn process_run_resolves_the_aws_plugin_through_a_host_grant() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "probe":{"command":["/bin/sh","-c","test \"$TOKEN\" = fixture-provider-value && touch observed"]}
    }, "secrets":{"probe":{"env":{"TOKEN":"grant:fixture-aws"}}}}));
    fixture_aws_grant(&runtime, "development", None);
    let result = runtime.call(&["process", "run", "probe", "-w", "acme"]);
    assert!(runtime.manager.checkout.join("observed").is_file());
    assert_eq!(
        result["instances"][0]["secret_sources"]["TOKEN"],
        "aws-secrets-manager:fixture-aws"
    );
    assert!(!result.to_string().contains("fixture-provider-value"));
}

#[test]
fn process_run_shares_a_grant_only_with_its_listed_destinations() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "probe":{"command":["/bin/sh","-c","test \"$TOKEN\" = fixture-provider-value && touch probe-observed"]},
        "worker":{"command":["/bin/sh","-c","test \"$WORKER_TOKEN\" = fixture-provider-value && touch worker-observed"]},
        "denied":{"command":["/usr/bin/touch","denied-observed"]}
    }, "secrets":{
        "probe":{"env":{"TOKEN":"grant:fixture-aws"}},
        "worker":{"env":{"WORKER_TOKEN":"grant:fixture-aws"}},
        "denied":{"env":{"TOKEN":"grant:fixture-aws"}}
    }}));
    fixture_aws_grant(&runtime, "development", None);
    let settings = user_dir(&runtime.manager.root).join("process-secrets.yml");
    let mut grants: Value = serde_json::from_slice(&fs::read(&settings).unwrap()).unwrap();
    let grant = grants["grants"]["fixture-aws"].as_object_mut().unwrap();
    grant.remove("target");
    grant.remove("variable");
    grant.insert(
        "destinations".into(),
        json!([
            {"target":"probe","variable":"TOKEN"},
            {"target":"worker","variable":"WORKER_TOKEN"}
        ]),
    );
    fs::write(settings, serde_json::to_vec(&grants).unwrap()).unwrap();
    for target in ["probe", "worker"] {
        let result = runtime.call(&["process", "run", target, "-w", "acme"]);
        assert_eq!(result["execution"]["phase"], "succeeded", "{result}");
        assert!(
            runtime
                .manager
                .checkout
                .join(format!("{target}-observed"))
                .is_file()
        );
        assert!(!result.to_string().contains("fixture-provider-value"));
    }
    let denied = command(&runtime.manager.root)
        .args(["process", "run", "denied", "-w", "acme", "--json"])
        .output()
        .unwrap();
    assert!(!denied.status.success());
    let result: Value = serde_json::from_slice(&denied.stdout).unwrap();
    assert_eq!(result["error"]["code"], "secret_grant", "{result}");
    assert!(!runtime.manager.checkout.join("denied-observed").exists());
}

#[test]
fn protected_input_refuses_a_checkout_changed_while_its_dependency_runs() {
    protected_dependency_case(true);
}

#[test]
fn protected_input_delivers_to_the_unchanged_approved_revision() {
    protected_dependency_case(false);
}

fn protected_dependency_case(change_checkout: bool) {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "prepare":{"command":["/bin/sh","-c","touch .fixture/started; while [ ! -f .fixture/release ]; do /bin/sleep 0.02; done"]},
        "probe":{"command":["/bin/sh","probe.sh"],"depends_on":{"prepare":"completed"}}
    }, "secrets":{"probe":{"environment":"billing-sandbox","env":{"TOKEN":"grant:fixture-aws"}}}}));
    let checkout = &runtime.manager.checkout;
    git(checkout, &["init", "--quiet"]);
    fs::write(checkout.join(".gitignore"), ".hub/\n.fixture/\n").unwrap();
    fs::create_dir(checkout.join(".fixture")).unwrap();
    fs::write(
        checkout.join("probe.sh"),
        "test \"$TOKEN\" = fixture-provider-value && touch .fixture/observed\n",
    )
    .unwrap();
    git(
        checkout,
        &["add", ".gitignore", "hub.yml", "sentinel", "probe.sh"],
    );
    git(checkout, &["commit", "-m", "Approved fixture"]);
    let revision = git(checkout, &["rev-parse", "HEAD"]);
    fixture_aws_grant(&runtime, "billing-sandbox", Some(revision.trim()));
    let pending = runtime.admit("acme", &["probe".into()], false, &BTreeMap::new());
    let started = checkout.join(".fixture/started");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !started.is_file() {
        assert!(
            Instant::now() < deadline,
            "dependency did not start: {pending}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let staging = user_dir(&runtime.manager.root).join("state/process-secrets");
    assert!(fs::read_dir(&staging).unwrap().next().is_some());
    if change_checkout {
        fs::write(checkout.join("probe.sh"), "touch .fixture/unapproved\n").unwrap();
    }
    fs::write(checkout.join(".fixture/release"), "").unwrap();

    let result = runtime.settled(pending);
    if change_checkout {
        assert_eq!(result["operation"]["phase"], "failed", "{result}");
        assert_eq!(
            result["execution"]["failure"], "probe: secret_grant",
            "{result}"
        );
    } else {
        assert_eq!(result["operation"]["phase"], "succeeded", "{result}");
    }
    assert_eq!(
        checkout.join(".fixture/observed").is_file(),
        !change_checkout
    );
    assert!(!checkout.join(".fixture/unapproved").exists());
    assert!(fs::read_dir(staging).unwrap().next().is_none());
}

#[test]
fn failed_before_launch_hook_retires_staged_secret_inputs() {
    let runtime = Runtime::new(json!({
        "version":2,
        "commands":{"probe":{"command":["/usr/bin/touch","unexpected-launch"]}},
        "secrets":{"probe":{"env":{"TOKEN":"dotenv"}}},
        "hooks":{"before_launch":[{
            "id":"precheck","action":"command","target":"probe","command":["/usr/bin/false"]
        }]}
    }));
    source(&runtime, "fixture");
    approve_command_hooks(&runtime);
    let stopped =
        runtime.settled(runtime.admit("acme", &["probe".into()], false, &BTreeMap::new()));
    assert_eq!(stopped["operation"]["phase"], "failed", "{stopped}");
    assert_eq!(
        stopped["instances"][0]["hooks"]["before_launch"][0]["code"], "hook_exit",
        "{stopped}"
    );
    assert!(!runtime.manager.checkout.join("unexpected-launch").exists());
    let staging = user_dir(&runtime.manager.root).join("state/process-secrets");
    assert!(fs::read_dir(staging).unwrap().next().is_none());
}

#[test]
fn missing_selected_input_refuses_the_execution_before_starting_dependencies() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "prepare":{"command":["/bin/sh","-c","touch started"]},
        "acceptance":{"command":["/bin/sh","-c","exit 0"],"depends_on":{"prepare":"completed"}}
    }, "secrets":{"acceptance":{"env":{"REQUIRED":"dotenv"}}}}));
    let refused = command(&runtime.manager.root)
        .args(["process", "run", "acceptance", "-w", "acme"])
        .output()
        .unwrap();
    assert!(!refused.status.success());
    let result: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(result["error"]["code"], "secret_missing", "{result}");
    assert!(!runtime.manager.checkout.join("started").exists());
}

#[test]
fn protected_grant_rejects_an_unapproved_revision_before_opening_keychain() {
    let runtime = Runtime::new(json!({"version":2,"commands":{
        "billing":{"command":["/bin/sh","-c","touch started"]}
    }, "secrets":{"billing":{"environment":"billing-sandbox","env":{"TOKEN":"grant:billing"}}}}));
    let checkout = &runtime.manager.checkout;
    git(checkout, &["init", "--quiet"]);
    fs::write(checkout.join(".gitignore"), ".hub/\n").unwrap();
    git(checkout, &["add", ".gitignore", "hub.yml", "sentinel"]);
    git(checkout, &["commit", "-m", "Fixture"]);
    let settings = user_dir(&runtime.manager.root).join("process-secrets.yml");
    fs::write(&settings, serde_json::to_vec(&json!({"version":1,"grants":{
        "billing":{"project":runtime.manager.project.canonicalize().unwrap(),"target":"billing",
            "variable":"TOKEN","environment":"billing-sandbox","checkout":checkout.canonicalize().unwrap(),
            "revision":"0".repeat(40),"provider":{"kind":"keychain","entry":"fixture"}}
    }})).unwrap()).unwrap();
    fs::set_permissions(&settings, fs::Permissions::from_mode(0o600)).unwrap();
    let refused = command(&runtime.manager.root)
        .args(["process", "run", "billing", "-w", "acme"])
        .output()
        .unwrap();
    let result: Value = serde_json::from_slice(&refused.stdout).unwrap();
    assert_eq!(result["error"]["code"], "secret_grant", "{result}");
    let message = result["error"]["context"]["message"].as_str().unwrap();
    assert!(
        message.contains("approved checkout and clean Git revision"),
        "{result}"
    );
    assert!(!checkout.join("started").exists());
}
