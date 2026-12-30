//! Offline Claude control tests run the same private Node peer.
use canonic_agent_kit::sessions::NativeProcess;
use std::{env, fs, path::Path, process::Command};

pub(super) fn launch(root: &Path, scenario: &str, args: &[&str]) -> NativeProcess {
    let node = env::split_paths(&env::var_os("PATH").expect("test PATH"))
        .map(|dir| dir.join(format!("node{}", env::consts::EXE_SUFFIX)))
        .find(|path| path.is_absolute() && path.is_file())
        .expect("Node for the Claude control fixture");
    let script = root.join("claude-control.mjs");
    fs::write(&script, include_bytes!("../fixtures/claude-control.mjs"))
        .expect("stage control peer");
    let mut command = Command::new(node);
    command
        .current_dir(root)
        .env_clear()
        .arg(script)
        .arg(scenario)
        .args(args);
    for key in ["HOME", "USERPROFILE", "TMPDIR", "TEMP", "TMP"] {
        command.env(key, root);
    }
    // Keep Windows runtime paths available without inheriting the
    // parent profile, credential variables, PATH or Node options.
    for key in ["SystemRoot", "SystemDrive"] {
        if let Some(value) = env::var_os(key) {
            command.env(key, value);
        }
    }
    NativeProcess::spawn(command.into()).expect("launch control peer")
}
