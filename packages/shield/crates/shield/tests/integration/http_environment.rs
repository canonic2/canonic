//! Native client configuration must be observed even when tools omit environment metadata.
use assert_cmd::cargo::cargo_bin_cmd;
use serde_json::{Value, json};
use std::{fs, iter, path::Path};

const TEST_VARIABLES: &[&str] = &[
    "CURL_HOME",
    "XDG_CONFIG_HOME",
    "WGETRC",
    "SYSTEM_WGETRC",
    "WGET2RC",
    "SYSTEM_WGET2RC",
    "NETRC",
    "HTTPS_PROXY",
];
const OTHER_PROXY_VARIABLES: &[&str] = &[
    "http_proxy",
    "HTTP_PROXY",
    "https_proxy",
    "all_proxy",
    "ALL_PROXY",
    "no_proxy",
    "NO_PROXY",
];

const WGET: &str = "wget --no-hsts --no-netrc -qO- https://registry.example.com/";
const WGET_WITHOUT_CONFIG: &str =
    "wget --no-config --no-hsts --no-netrc -qO- https://registry.example.com/";

fn fetch_project() -> assert_fs::TempDir {
    let project = assert_fs::TempDir::new().unwrap();
    let home = project.path().join("home");
    fs::create_dir(&home).unwrap();
    fs::create_dir(project.path().join(".shield")).unwrap();
    fs::write(
        project.path().join(".shield/config.yml"),
        "schema_version: 1\npacks: []\nrules: rules.yml\n",
    )
    .unwrap();
    fs::write(
        project.path().join(".shield/rules.yml"),
        json!({
            "schema_version":1,"kind":"custom","capabilities":["structured-rules-v1"],
            "rules":[{"id":"fetch","decision":"allow","conditions":{"domain":"web","action":"fetch",
                "url":{"schemes":["https"],"hosts":["registry.example.com"]}}}]
        })
        .to_string(),
    )
    .unwrap();
    super::working_files::initialize(&project, &home);
    project
}

fn assert_fetch_decision(
    project: &Path,
    agent: &str,
    source: &str,
    variable: Option<&str>,
    review: bool,
) {
    let home = project.join("home");
    let mut command = cargo_bin_cmd!("shield");
    command
        .args([
            "--no-debug-log",
            "__internal",
            "native-hook",
            "--agent",
            agent,
            "--event",
            "PreToolUse",
            "--project",
        ])
        .arg(project)
        .env("HOME", &home)
        .env("USERPROFILE", &home);
    for name in TEST_VARIABLES.iter().chain(OTHER_PROXY_VARIABLES) {
        command.env_remove(name);
    }
    if let Some(name) = variable {
        command.env(name, "fixture");
    }
    let result = command
        .write_stdin(
            json!({
                "hook_event_name":"PreToolUse","tool_name":"Bash","tool_use_id":"acme-http-env",
                "session_id":"acme-http-env","cwd":project,"tool_input":{"command":source}
            })
            .to_string(),
        )
        .assert()
        .success();
    let response: Value = serde_json::from_slice(&result.get_output().stdout).unwrap();
    let expected = match (agent, review) {
        ("claude", false) => Some("allow"),
        ("claude", true) => Some("ask"),
        (_, false) => None,
        (_, true) => Some("deny"),
    };
    assert_eq!(
        response["hookSpecificOutput"]["permissionDecision"].as_str(),
        expected,
        "{agent}, {variable:?}, {source}: {response}"
    );
}

#[test]
fn native_http_configuration_environment_requires_command_review_for_both_agents() {
    let project = fetch_project();
    // Each source lists the configuration variables that can change it.
    // Proxies and NETRC can change every fetch.
    let any_client = ["NETRC", "HTTPS_PROXY"];
    for agent in ["claude", "codex"] {
        for (source, configuration) in [
            (
                "curl -fsS https://registry.example.com/",
                &["CURL_HOME", "XDG_CONFIG_HOME"][..],
            ),
            ("curl -q -fsS https://registry.example.com/", &[]),
            (
                WGET,
                &[
                    "XDG_CONFIG_HOME",
                    "WGETRC",
                    "SYSTEM_WGETRC",
                    "WGET2RC",
                    "SYSTEM_WGET2RC",
                ],
            ),
            (WGET_WITHOUT_CONFIG, &["SYSTEM_WGET2RC"]),
        ] {
            for variable in iter::once(None).chain(TEST_VARIABLES.iter().copied().map(Some)) {
                let changed = variable.is_some_and(|name| {
                    any_client.contains(&name) || configuration.contains(&name)
                });
                assert_fetch_decision(project.path(), agent, source, variable, changed);
            }
        }
    }
}

#[test]
fn native_http_configuration_wget2_startup_files_require_command_review_for_both_agents() {
    let project = fetch_project();
    let home = project.path().join("home");
    fs::create_dir_all(home.join(".config/wget")).unwrap();
    for name in [".config/wget/wget2rc", ".wget2rc"] {
        let rc = home.join(name);
        fs::write(&rc, "").unwrap();
        for agent in ["claude", "codex"] {
            assert_fetch_decision(project.path(), agent, WGET, None, true);
            assert_fetch_decision(project.path(), agent, WGET_WITHOUT_CONFIG, None, false);
        }
        fs::remove_file(rc).unwrap();
    }
}
