use super::super::{DefaultMode, IntegrationChoice, configure_fixture, tests::fixture};
use super::*;
use crate::review::integrations::agy_startup::{ADVISORY, SETTINGS, advisory_at};
use serde_json::json;
use std::fs;

#[test]
fn plain_launch_requires_installed_project_hooks() {
    let (root, context) = fixture();
    let status = || review::project::status(&context).unwrap();
    assert!(!installed(&status()));
    configure_fixture(
        root.path(),
        IntegrationChoice::agent("agy"),
        DefaultMode::DenyAsks,
    );
    let mut active = status();
    assert!(installed(&active), "{active}");
    // Unrelated checks or warnings that put status in `attention` do not hide
    // the startup preference while Antigravity's own hooks are installed.
    active["state"] = json!("attention");
    assert!(installed(&active), "{active}");
    active["policy_files"]["error"] = json!("broken policy");
    assert!(!installed(&active), "{active}");
    let path = root.path().join(".agents/hooks.json");
    let mut hooks: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    hooks["shield-project-enforcement"]["enabled"] = json!(false);
    fs::write(&path, hooks.to_string()).unwrap();
    assert!(!installed(&status()));
    fs::remove_file(path).unwrap();
    assert!(!installed(&status()));
}

#[test]
fn only_a_separate_acceptance_saves_the_two_startup_preferences() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join(SETTINGS);
    assert!(!configure(&path, || Ok(false)).unwrap());
    assert!(!path.parent().unwrap().exists());
    assert!(configure(&path, || Ok(true)).unwrap());
    let saved = fs::read_to_string(&path).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&saved).unwrap(),
        json!({"agentMode":"accept-edits","enableTerminalSandbox":true})
    );
    assert!(!configure(&path, || panic!("already configured")).unwrap());
    assert_eq!(fs::read_to_string(path).unwrap(), saved);
}

#[test]
fn personal_command_rules_and_unrelated_settings_survive() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("settings.json");
    let original = r#"{
        "agentMode":"auto","enableTerminalSandbox":false,
        "permissions":{"allow":["command(acme status)"],"ask":["command(acme push)"],"deny":["command(acme remove)"]},
        "toolPermission":"proceed-in-sandbox","other":{"number":12345678901234567890123456}
    }"#;
    fs::write(&path, original).unwrap();
    assert!(!configure(&path, || Ok(false)).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    assert!(configure(&path, || Ok(true)).unwrap());
    let saved = fs::read_to_string(&path).unwrap();
    let mut expected: Value = serde_json::from_str(original).unwrap();
    expected["agentMode"] = json!("accept-edits");
    expected["enableTerminalSandbox"] = json!(true);
    assert_eq!(serde_json::from_str::<Value>(&saved).unwrap(), expected);
    assert!(saved.contains("12345678901234567890123456"));
}

#[test]
fn explicit_mode_and_command_review_choices_stay_in_effect() {
    for original in [
        r#"{"agentMode":""}"#,
        r#"{"agentMode":"plan"}"#,
        r#"{"toolPermission":"strict"}"#,
        r#"{"toolPermission":"always-proceed"}"#,
    ] {
        assert!(preference(original).unwrap().is_none(), "{original}");
    }
}

#[test]
fn advisory_reports_auto_mode_and_clears_once_settled() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join(SETTINGS);
    let agy = [json!({"agent":"agy","surface":"native-hooks","status":"installed"})];
    let degraded = [json!({"agent":"agy","surface":"native-hooks","status":"degraded"})];
    let claude = [json!({"agent":"claude","surface":"native-hooks","status":"installed"})];

    assert_eq!(advisory_at(&path, &agy, true), Some(ADVISORY));
    assert_eq!(advisory_at(&path, &agy, false), None);
    assert_eq!(advisory_at(&path, &degraded, true), None);
    assert_eq!(advisory_at(&path, &claude, true), None);

    fs::create_dir_all(path.parent().unwrap()).unwrap();
    for needs_setup in [
        "{}",
        r#"{"agentMode":"auto"}"#,
        r#"{"agentMode":"auto","toolPermission":"proceed-in-sandbox"}"#,
        r#"{"agentMode":"accept-edits","enableTerminalSandbox":false}"#,
    ] {
        fs::write(&path, needs_setup).unwrap();
        assert_eq!(
            advisory_at(&path, &agy, true),
            Some(ADVISORY),
            "{needs_setup}"
        );
    }
    for settled in [
        r#"{"agentMode":"accept-edits","enableTerminalSandbox":true}"#,
        r#"{"agentMode":"accept-edits","enableTerminalSandbox":true,"toolPermission":"proceed-in-sandbox"}"#,
        r#"{"agentMode":""}"#,
        r#"{"agentMode":"plan"}"#,
        r#"{"toolPermission":"strict"}"#,
        r#"{"toolPermission":"always-proceed"}"#,
        "[",
    ] {
        fs::write(&path, settled).unwrap();
        assert_eq!(advisory_at(&path, &agy, true), None, "{settled}");
    }
}

#[test]
fn malformed_settings_and_intervening_edits_are_never_overwritten() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().canonicalize().unwrap().join("settings.json");
    for original in [
        "[",
        "[]",
        r#"{"agentMode":true}"#,
        r#"{"AGENTMODE":"plan"}"#,
        r#"{"enableTerminalSandbox":"true"}"#,
        r#"{"permissions":{"ask":[],"ask":[]}}"#,
    ] {
        fs::write(&path, original).unwrap();
        assert!(configure(&path, || panic!("invalid settings")).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
    fs::write(&path, "{}").unwrap();
    let changed = r#"{"toolPermission":"strict"}"#;
    let result = configure(&path, || {
        fs::write(&path, changed)?;
        Ok(true)
    });
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), changed);
}

#[cfg(unix)]
#[test]
fn linked_settings_do_not_trigger_review() {
    let home = tempfile::tempdir().unwrap();
    let base = home.path().canonicalize().unwrap();
    let path = base.join("settings.json");
    let target = base.join("elsewhere");
    fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    assert!(configure(&path, || panic!("linked settings")).is_err());
    assert_eq!(fs::read_to_string(target).unwrap(), "{}");
    let agy = [json!({"agent":"agy","surface":"native-hooks","status":"installed"})];
    assert_eq!(advisory_at(&path, &agy, true), None);
}
