//! Behavioral fixtures for generic discovery, external ownership and safe selection.

use super::files::Files;
use super::*;
use crate::features::task;
use crate::features::task::model::{Change, Document, Input};
use serde_json::json;
use std::fs;

fn write(root: &Path, path: &str, value: &str) {
    fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
    fs::write(root.join(path), value).unwrap();
}

#[test]
fn detection_and_disabled_inspection_are_read_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let absent = service::inspect(root, root, &SPECKIT, None).unwrap();
    assert_eq!(absent["roots"][0]["detection"]["detected"], false);
    assert!(!root.join(".hub").exists());
    write(
        root,
        ".specify/feature.json",
        "{\"feature_directory\":\"specs/001-api\"}",
    );
    // Disabled inspection must not parse feature artifacts.
    write(root, "specs/001-api/spec.md", "# API");
    let detected = service::inspect(root, root, &SPECKIT, None).unwrap();
    assert_eq!(detected["selection"]["enabled"], false);
    assert_eq!(detected["roots"][0]["detection"]["detected"], true);
    assert_eq!(detected["roots"][0]["work"], json!([]));
    assert!(!root.join(".hub").exists());
}

#[test]
fn local_disable_and_reset_restore_shared_roots_without_running_tools() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let shared = configuration::Selection {
        schema_version: 1,
        plugin: "speckit".into(),
        enabled: true,
        roots: vec!["apps/api".into()],
        options: BTreeMap::new(),
    };
    configuration::write(root, &shared, false).unwrap();
    let local = configuration::Selection {
        enabled: false,
        ..shared
    };
    configuration::write(root, &local, true).unwrap();
    assert!(!configuration::load(root, "speckit").unwrap().0.enabled);
    configuration::reset(root, "speckit").unwrap();
    let (restored, origin) = configuration::load(root, "speckit").unwrap();
    assert!(restored.enabled);
    assert_eq!(restored.roots, ["apps/api"]);
    assert_eq!(origin, "shared");
    assert!(!root.join(".hub/local/state").exists());
}

#[test]
fn malformed_configuration_and_escaping_paths_are_refused() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for yaml in [
        "schema_version: 99\nplugin: speckit\nenabled: true\nroots: ['.']\n",
        "schema_version: 1\nplugin: speckit\nenabled: true\nenabled: false\nroots: ['.']\n",
        "schema_version: 1\nplugin: speckit\nenabled: true\nroots: ['../outside']\n",
        "schema_version: 1\nplugin: speckit\nenabled: true\nroots: ['.']\nscript: run-me\n",
    ] {
        write(root, ".hub/plugins/speckit.yml", yaml);
        assert!(configuration::load(root, "speckit").is_err());
    }
    assert!(Files::new(root, "../outside").is_err());
    assert!(super::adapter("../unknown").is_err());
}

#[test]
fn spec_kit_artifacts_keep_their_bytes_and_never_become_hub_tasks() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, ".specify/feature.json", "unchanged-pointer");
    write(root, "specs/001-api/spec.md", "# API\n");
    write(
        root,
        "specs/001-api/tasks.md",
        "- [x] T001 Done according to the tool\n",
    );
    let files = Files::new(root, ".").unwrap();
    let context = SPECKIT.context(&files, "specs/001-api").unwrap();
    assert_eq!(context.artifacts.len(), 2);
    assert_eq!(
        context.artifacts[1].text,
        "- [x] T001 Done according to the tool\n"
    );
    assert_eq!(SPECKIT.works(&files).unwrap()[0].id, "specs/001-api");
    assert_eq!(
        fs::read_to_string(root.join(".specify/feature.json")).unwrap(),
        "unchanged-pointer"
    );
    assert!(SPECKIT.context(&files, "specs/missing").is_err());
    write(root, "specs/001-api/spec.md", &"x".repeat(512 * 1024 + 1));
    assert!(SPECKIT.context(&files, "specs/001-api").is_err());
}

#[test]
fn binding_transactions_keep_cas_and_history_without_adding_steps() {
    let doc = Document {
        workspace_id: "a".repeat(32),
        ..Document::default()
    };
    let input = Input {
        if_revision: Some(0),
        changes: vec![Change {
            op: "plugin_binding_add".into(),
            fields: json!({"plugin":"speckit","root":".","work":"specs/001-api"}),
            key: Some("feature".into()),
        }],
        ..Input::default()
    };
    let (next, result) = task::apply_plugin(&doc, &input, "cli").unwrap();
    assert_eq!(next.workflow_bindings.len(), 1);
    assert!(next.steps.is_empty());
    assert_eq!(
        next.history[0].changed_ids,
        [result["created_ids"]["feature"].as_str().unwrap()]
    );
    assert_eq!(
        task::apply_plugin(&next, &input, "cli").unwrap_err().code,
        "task_conflict"
    );
    assert!(
        !task::exchange(&next, "json")
            .unwrap()
            .contains("workflow_bindings")
    );
    let old = serde_json::to_value(&doc).unwrap();
    assert!(
        old.get("workflow_bindings").is_none(),
        "tasks without bindings keep their digests"
    );
}

struct Other;
impl Plugin for Other {
    fn revision(&self) -> u32 {
        2
    }
    fn id(&self) -> &'static str {
        "other"
    }
}

impl Adapter for Other {
    fn discover(&self, files: &Files<'_>) -> Result<Detection> {
        Ok(Detection {
            detected: files.read("process.txt")?.is_some(),
            layout: "other-v1",
            launch: false,
            reason: "read only".into(),
        })
    }
    fn works(&self, _: &Files<'_>) -> Result<Vec<Work>> {
        Ok(vec![Work {
            id: "card-9".into(),
            title: "External card".into(),
        }])
    }
    fn context(&self, _: &Files<'_>, work: &str) -> Result<Context> {
        Ok(Context {
            work: work.into(),
            artifacts: vec![],
            warnings: vec![],
        })
    }
    fn environment(&self, _: &Path, _: &str) -> BTreeMap<String, String> {
        BTreeMap::new()
    }
}

#[test]
fn another_adapter_uses_the_same_registry_configuration_and_inspection() {
    let temp = tempfile::tempdir().unwrap();
    write(temp.path(), "process.txt", "foreign process");
    let other = Other;
    let entries: &[&dyn Adapter] = &[&other, &SPECKIT];
    let registry = Registry(entries);
    let adapter = registry.get("other").unwrap();
    configuration::write(
        temp.path(),
        &configuration::Selection {
            schema_version: 1,
            plugin: "other".into(),
            enabled: true,
            roots: vec![".".into()],
            options: BTreeMap::new(),
        },
        false,
    )
    .unwrap();
    let result = service::inspect(temp.path(), temp.path(), adapter, None).unwrap();
    assert_eq!(result["roots"][0]["work"][0]["id"], "card-9");
    assert_eq!(result["roots"][0]["detection"]["launch"], false);
    assert_eq!(result["capabilities"]["prepare_launch"], false);
    assert_eq!(result["adapter_version"], 2);
    assert!(registry.get("missing").is_none());
    assert!(!temp.path().join(".specify").exists());
}

#[test]
fn python_only_context_layout_detects_artifacts_without_admitting_launch() {
    let temp = tempfile::tempdir().unwrap();
    write(
        temp.path(),
        ".specify/scripts/python/common.py",
        "raise RuntimeError('discovery must not execute Python')\n",
    );
    write(temp.path(), "specs/001-api/spec.md", "# API\n");
    let files = Files::new(temp.path(), ".").unwrap();
    let detection = SPECKIT.discover(&files).unwrap();
    assert!(detection.detected);
    assert!(!detection.launch);
    assert_eq!(SPECKIT.works(&files).unwrap()[0].id, "specs/001-api");
    assert_eq!(
        SPECKIT.context(&files, "specs/001-api").unwrap().artifacts[0].text,
        "# API\n"
    );
    assert!(!temp.path().join(".hub").exists());
}

#[test]
fn explicit_context_detection_accepts_alternate_resolvers_without_executing_them() {
    for (path, code) in [
        (
            ".specify/scripts/python/common.py",
            "root = os.environ.get('SPECIFY_INIT_DIR'); feature = os.environ['SPECIFY_FEATURE_DIRECTORY']; flag = os.getenv('SPECIFY_FEATURE_NO_PERSIST')",
        ),
        (
            ".specify/scripts/powershell/common.ps1",
            "$root=$env:SPECIFY_INIT_DIR; $feature=$env:SPECIFY_FEATURE_DIRECTORY; $flag=$env:SPECIFY_FEATURE_NO_PERSIST",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        write(
            temp.path(),
            path,
            "# SPECIFY_INIT_DIR SPECIFY_FEATURE_DIRECTORY SPECIFY_FEATURE_NO_PERSIST\n",
        );
        let files = Files::new(temp.path(), ".").unwrap();
        assert!(!SPECKIT.discover(&files).unwrap().launch);
        write(
            temp.path(),
            path,
            &format!("{code}\nthis must never execute during discovery\n"),
        );
        assert!(SPECKIT.discover(&files).unwrap().launch);
        assert!(!temp.path().join(".hub").exists());
    }
}

#[test]
fn spec_kit_discovery_requires_the_bash_resolver_when_present() {
    let temp = tempfile::tempdir().unwrap();
    write(
        temp.path(),
        ".specify/scripts/python/common.py",
        "root=os.getenv('SPECIFY_INIT_DIR'); feature=os.getenv('SPECIFY_FEATURE_DIRECTORY'); flag=os.getenv('SPECIFY_FEATURE_NO_PERSIST')",
    );
    let files = Files::new(temp.path(), ".").unwrap();
    assert!(SPECKIT.discover(&files).unwrap().launch);
    write(
        temp.path(),
        ".specify/scripts/bash/common.sh",
        "echo legacy resolver\n",
    );
    assert!(!SPECKIT.discover(&files).unwrap().launch);
    write(
        temp.path(),
        ".specify/scripts/bash/common.sh",
        include_str!("../../../tests/fixtures/plugins/spec-kit-v1.3.1/common.sh"),
    );
    write(
        temp.path(),
        ".specify/scripts/python/common.py",
        &"x".repeat(128 * 1024 + 1),
    );
    assert!(SPECKIT.discover(&files).unwrap().launch);
}

#[test]
fn spec_kit_discovery_keeps_artifacts_when_optional_resolvers_are_unreadable() {
    let temp = tempfile::tempdir().unwrap();
    write(
        temp.path(),
        ".specify/scripts/python/common.py",
        &"x".repeat(128 * 1024 + 1),
    );
    write(temp.path(), "specs/001-api/spec.md", "# API\n");
    let files = Files::new(temp.path(), ".").unwrap();
    let detection = SPECKIT.discover(&files).unwrap();
    assert!(detection.detected && !detection.launch);
    assert_eq!(SPECKIT.works(&files).unwrap()[0].id, "specs/001-api");
    #[cfg(unix)]
    {
        let path = temp.path().join(".specify/scripts/python/common.py");
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(temp.path().join("specs/001-api/spec.md"), path).unwrap();
        assert!(!SPECKIT.discover(&files).unwrap().launch);
    }
}

#[test]
fn released_context_resolver_honors_member_feature_and_no_persist_bindings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let member = root.join("apps/api");
    write(
        &member,
        ".specify/feature.json",
        "{\"feature_directory\":\"specs/other\"}\n",
    );
    let script = include_str!("../../../tests/fixtures/plugins/spec-kit-v1.3.1/common.sh");
    write(&member, ".specify/scripts/bash/common.sh", script);
    let files = Files::new(&root, "apps/api").unwrap();
    assert!(SPECKIT.discover(&files).unwrap().launch);
    // Formatting, local additions and later publisher revisions do not disable launch.
    write(
        &member,
        ".specify/scripts/bash/common.sh",
        &format!("# Local integration notes\n{script}\n# Additional helpers may follow\n"),
    );
    assert!(SPECKIT.discover(&files).unwrap().launch);
    // Only Unix launches run the Bash resolver.
    #[cfg(unix)]
    {
        let output = std::process::Command::new("bash")
            .args([
                "-c",
                "source \"$1\"; get_feature_paths --no-persist",
                "fixture",
            ])
            .arg(member.join(".specify/scripts/bash/common.sh"))
            .current_dir(&root)
            .envs(SPECKIT.environment(&member, "specs/001-api"))
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .contains(member.join("specs/001-api").to_str().unwrap())
        );
        assert_eq!(
            fs::read_to_string(member.join(".specify/feature.json")).unwrap(),
            "{\"feature_directory\":\"specs/other\"}\n"
        );
    }
    write(
        &member,
        ".specify/scripts/bash/common.sh",
        &script.replace("printf '/speckit%s%s\\n'", "printf '$speckit%s%s\\n'"),
    );
    assert!(SPECKIT.discover(&files).unwrap().launch);
    write(
        &member,
        ".specify/scripts/bash/common.sh",
        "# unknown script\n",
    );
    assert!(!SPECKIT.discover(&files).unwrap().launch);
}

#[test]
fn changing_shared_selection_does_not_publish_private_roots() {
    let temp = tempfile::tempdir().unwrap();
    configuration::configure(
        temp.path(),
        "speckit",
        true,
        &["apps/api".into()],
        false,
        false,
        &[],
    )
    .unwrap();
    configuration::configure(
        temp.path(),
        "speckit",
        false,
        &["private-member".into()],
        true,
        false,
        &[],
    )
    .unwrap();
    configuration::configure(temp.path(), "speckit", true, &[], false, false, &[]).unwrap();
    let shared = fs::read_to_string(temp.path().join(".hub/plugins/speckit.yml")).unwrap();
    assert!(shared.contains("apps/api"));
    assert_eq!(
        crate::integrations::agent_config::discovery::classify(temp.path()).unwrap(),
        crate::integrations::agent_config::discovery::State::Absent
    );
    assert!(!shared.contains("private-member"));
    assert!(
        !configuration::load(temp.path(), "speckit")
            .unwrap()
            .0
            .enabled
    );
}

#[test]
fn disabled_git_branch_hooks_allow_artifacts_without_conflicting_launch_warnings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    write(root, "specs/001-api/spec.md", "# API");
    fs::create_dir_all(root.join(".specify/extensions/git")).unwrap();
    let files = Files::new(root, ".").unwrap();
    assert_ne!(
        SPECKIT.context(&files, "specs/001-api").unwrap().warnings,
        [] as [String; 0],
    );
    write(
        root,
        ".specify/extensions.yml",
        "hooks:\n  before_specify:\n    - extension: git\n      command: speckit.git.feature\n      enabled: false\n      condition: null\n",
    );
    assert_eq!(
        SPECKIT.context(&files, "specs/001-api").unwrap().warnings,
        [] as [String; 0],
    );
}

#[test]
fn cli_and_mcp_plugin_inputs_reach_equivalent_service_results() {
    use clap::Parser;
    let temp = tempfile::tempdir().unwrap();
    let mut cli = crate::interface::cli::Cli::try_parse_from([
        "hub",
        "plugin",
        "enable",
        "speckit",
        "--root",
        "apps/api",
        "--dry-run",
    ])
    .unwrap();
    cli.root = temp.path().to_owned();
    cli.root_explicit = true;
    let mapped = api::tool(
        "plugin_enable",
        &json!({"plugin":"speckit","roots":["apps/api"],"dry_run":true}),
    )
    .unwrap();
    let native = crate::envelope(&cli);
    let mcp = crate::envelope(&crate::interface::cli::Cli {
        command: mapped,
        ..cli
    });
    assert_eq!(native, mcp);
    assert_eq!(native["ok"], true);
    assert!(!temp.path().join(".hub").exists());
}

#[test]
fn single_result_calls_refuse_native_plugin_launch_instead_of_claiming_execution() {
    use clap::Parser;
    let cli = crate::interface::cli::Cli::try_parse_from([
        "hub", "plugin", "launch", "speckit", "--", "codex",
    ])
    .unwrap();
    let result = crate::envelope(&cli);
    assert_eq!(result["ok"], false);
    assert_eq!(result["error"]["code"], "invocation");
}

#[test]
#[cfg(unix)]
fn links_cannot_escape_the_selected_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "spec.md", "private external content");
    fs::create_dir_all(temp.path().join("specs")).unwrap();
    std::os::unix::fs::symlink(outside.path(), temp.path().join("specs/001-api")).unwrap();
    assert!(
        SPECKIT
            .context(&Files::new(temp.path(), ".").unwrap(), "specs/001-api")
            .is_err()
    );
}

#[test]
fn workflow_protocol_rejects_mismatched_runs_and_preserves_literal_inputs() {
    use super::model::{Invocation, Verb};
    let temp = tempfile::tempdir().unwrap();
    let files = Files::new(temp.path(), ".").unwrap();
    for id in ["--help", "-run", "_run"] {
        for verb in [Verb::Resume, Verb::Status] {
            let request = Invocation {
                verb,
                workflow: "review".into(),
                external_run: Some(id.into()),
                inputs: BTreeMap::new(),
            };
            assert!(
                SPECKIT
                    .workflow(&files, &request, &BTreeMap::new())
                    .is_err(),
                "{id}"
            );
        }
    }
    let request = Invocation {
        verb: Verb::Resume,
        workflow: "review".into(),
        external_run: Some("run-one".into()),
        inputs: BTreeMap::from([("verdict".into(), "@literal; $(untrusted)".into())]),
    };
    let argv = SPECKIT
        .workflow(&files, &request, &BTreeMap::new())
        .unwrap();
    assert_eq!(
        argv,
        [
            "specify",
            "workflow",
            "resume",
            "run-one",
            "--json",
            "--input",
            "verdict=@literal; $(untrusted)"
        ]
    );
    assert!(
        SPECKIT
            .outcome(
                br#"{"run_id":"run-other","workflow_id":"review","status":"completed"}"#,
                &request
            )
            .is_err()
    );
    assert!(
        SPECKIT
            .outcome(
                br#"{"run_id":"run-one","workflow_id":"other","status":"completed"}"#,
                &request
            )
            .is_err()
    );
    assert!(SPECKIT.outcome(b"incomplete output", &request).is_err());
    let paused = SPECKIT.outcome(br#"{"run_id":"run-one","workflow_id":"review","status":"paused","gate":{"message":"Decide","options":["approve","reject"]}}"#, &request).unwrap();
    assert_eq!(paused.status, "paused");
    assert_eq!(
        paused.gate.unwrap()["options"],
        json!(["approve", "reject"])
    );
    assert!(
        SPECKIT
            .validate_options(&BTreeMap::from([("script".into(), "run".into())]))
            .is_err()
    );
}

#[test]
fn human_plugin_output_escapes_del_and_c1_controls() {
    let rendered = render(&json!({"external":"x\u{7f}\u{9b}31m\u{85}y"}));
    assert!(!rendered.chars().any(|c| c.is_control() && c != '\n'));
    assert!(rendered.contains("\\u{9b}"));
}
