//! Signed-out Copilot with a local, scripted completions endpoint.
use super::{Duration, Limits, PathBuf, runtime};
use canonic_agent_kit::{
    copilot::SDK_MODULE,
    sandbox::{Outbound, Seatbelt, Writable},
    sessions::NativeProcess,
};
use std::{fs, net::TcpListener};

fn selected(key: &str) -> PathBuf {
    let file = PathBuf::from(std::env::var_os(key).expect("selected file"));
    assert!(file.is_absolute() && file.is_file());
    file.canonicalize().expect("selected path")
}

#[test]
#[ignore = "Requires a reviewed Copilot runtime and SDK with offline loopback permission"]
fn offline_copilot_child_follows_the_later_parent_turn() {
    let node = selected("AGENT_KIT_LIVE_RUNTIME");
    let sdk = selected("AGENT_KIT_COPILOT_SDK");
    let provider = selected("AGENT_KIT_LIVE_BINARY");
    let home = dirs::home_dir().unwrap().canonicalize().unwrap();
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for path in [&node, &sdk, &provider, &root] {
        assert!(!path.starts_with(&home));
    }
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    fs::write(root.join("bridge.mjs"), SDK_MODULE).unwrap();
    let runner = root.join("runner.mjs");
    fs::write(&runner, include_bytes!("../fixtures/copilot-offline.mjs")).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let guard = Seatbelt {
        writable: vec![Writable::Tree(&root)],
        outbound: Some(Outbound {
            loopback: &[port],
            ..Outbound::default()
        }),
        deny_services: &[
            "com.apple.SecurityServer",
            "com.apple.securityd",
            "com.apple.securityd.xpc",
        ],
        terminal: true,
        ..Seatbelt::default()
    };
    let mut command = guard.command_hiding(&node, &[&home], &[]).unwrap();
    command
        .current_dir(&project)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("TMPDIR", &root)
        .env("COPILOT_HOME", root.join("settings"))
        .env("DO_NOT_TRACK", "1")
        .arg(runner)
        .arg(sdk)
        .arg(provider)
        .arg(port.to_string());
    // The runner must successfully bind this port before starting the SDK.
    drop(listener);
    let result = runtime()
        .block_on(NativeProcess::capture_with_tail(
            command.into(),
            Vec::new(),
            Limits {
                timeout: Some(Duration::from_secs(50)),
                ..Limits::default()
            },
            4096,
        ))
        .unwrap();
    // Only fixture-defined progress markers, never native errors or prompts.
    let stdout = String::from_utf8(result.stdout).unwrap();
    let steps: Vec<_> = stdout
        .lines()
        .filter_map(|s| s.strip_prefix("QA "))
        .collect();
    assert!(result.status.success(), "offline stages: {steps:?}");
    assert_eq!(steps.last(), Some(&"reused child, two replies"));
}
