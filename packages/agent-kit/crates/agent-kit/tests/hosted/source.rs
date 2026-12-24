use super::{Definition, Outcome, Trigger, Value, json, open};
use canonic_agent_kit::dispatch::workflow::SOURCE_MODULE;
use std::{fs, path::PathBuf, process::Command};

#[test]
#[ignore = "requires a trusted Node 26 executable in AGENT_KIT_LIVE_RUNTIME"]
fn a_reloaded_helper_changes_new_deliveries_without_replacing_a_saved_definition() {
    let runtime = PathBuf::from(std::env::var_os("AGENT_KIT_LIVE_RUNTIME").unwrap());
    assert!(runtime.is_absolute());
    let host = tempfile::tempdir().unwrap();
    let root = host.path().canonicalize().unwrap();
    fs::write(root.join("agent-kit.mjs"), SOURCE_MODULE).unwrap();
    fs::write(root.join("host.mjs"), include_str!("source.mjs")).unwrap();
    let output = Command::new(runtime)
        .env_clear()
        .current_dir(root)
        .arg("host.mjs")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", output.status);
    let [first, second]: [Definition; 2] = serde_json::from_slice(&output.stdout).unwrap();

    let data = tempfile::tempdir().unwrap();
    let original = open(data.path())
        .start(first, "first", Trigger::Manual, Value::Null, 1)
        .unwrap();
    let reopened = open(data.path());
    let saved = reopened
        .start_or_resume(second.clone(), "first", Trigger::Manual, Value::Null, 2)
        .unwrap();
    assert_eq!(saved.id(), original.id());
    let new = reopened
        .start(second, "second", Trigger::Manual, Value::Null, 3)
        .unwrap();
    for (run, expected) in [(saved, "1"), (new, "2")] {
        let done = reopened
            .execute(&run, |claim| {
                let step = claim.current().expect("claimed version step");
                Ok((Outcome::Complete(step.arguments.clone()), 4))
            })
            .unwrap();
        assert_eq!(done.outputs(), [json!({"version": expected})]);
    }
}
