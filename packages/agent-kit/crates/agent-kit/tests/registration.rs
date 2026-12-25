//! Native configuration fixtures use only private temporary roots.
use canonic_agent_kit::{
    Format, Scope,
    entries::{self, Connection, EnvValue},
    registration::{Action, Catalog, Destination, Host, Receipt},
};
use serde_json::{Value, json};
use std::{fs, path::Path};

fn host(file: &Path, format: Format) -> Host {
    Host {
        id: "custom".into(),
        label: "Custom".into(),
        executables: vec!["acme".into()],
        user: Err("Project only".into()),
        project: Ok(Destination {
            file: file.into(),
            format,
            keys: if format == Format::Jsonc {
                vec!["nested".into(), "mcp.servers".into()]
            } else {
                vec!["servers".into()]
            },
        }),
    }
}

#[test]
fn nested_registration_requires_current_profile_and_unchanged_review() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("settings.jsonc");
    let state = root.join("state");
    let catalog =
        |rev: &str| Catalog::new(rev, [host(&file, Format::Jsonc)]).expect("valid profile");
    let initial = catalog("one");
    let desired = json!({"command":"private-tool"});
    let original = "{\n // retained\n \"theme\":\"light\"\n}";
    fs::write(&file, original).unwrap();
    let plan = || {
        initial
            .prepare("custom", Scope::Project, "app", Some(&desired), None)
            .expect("plan")
    };
    assert!(
        initial
            .prepare("custom", Scope::User, "app", Some(&desired), None)
            .is_err()
    );
    assert!(plan().apply(&catalog("two"), &state).is_err());
    let outdated = plan();
    fs::write(&file, original.replace("light", "dark")).unwrap();
    assert!(outdated.apply(&initial, &state).is_err());
    let install = plan();
    assert_eq!(install.action(), Action::Install);
    let reviewed = install.documents().1.unwrap().to_owned();
    let receipt = serde_json::to_string(install.proposed().unwrap()).unwrap();
    assert!(!receipt.contains("private-tool"));
    assert!(serde_json::from_str::<Receipt>(&receipt.replace("V1", "V2")).is_err());
    install.apply(&initial, &state).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), reviewed);
    assert!(
        reviewed.contains("// retained")
            && reviewed.contains("dark")
            && reviewed.contains("mcp.servers")
    );
    let saved: Receipt = serde_json::from_str(&receipt).unwrap();
    let shared = plan();
    assert_eq!(shared.action(), Action::Shared);
    assert!(shared.apply(&initial, &state).unwrap().is_none());
    assert!(
        initial
            .prepare("custom", Scope::Project, "app", None, None)
            .is_err()
    );
    fs::write(&file, reviewed.replace("private-tool", "changed")).unwrap();
    assert!(
        initial
            .prepare("custom", Scope::Project, "app", None, Some(&saved))
            .is_err()
    );
    assert!(fs::read_to_string(file).unwrap().contains("changed"));
}

#[test]
fn owned_updates_and_removals_survive_reopening_each_native_format() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for format in [Format::Json, Format::Jsonc, Format::Yaml, Format::Toml] {
        let file = root.join(format!("{format:?}"));
        let state = root.join("state");
        let profiles = Catalog::new("rev", [host(&file, format)]).unwrap();
        let mut receipt = None;
        for (action, command) in [
            (Action::Install, Some("one")),
            (Action::Keep, Some("one")),
            (Action::Update, Some("two")),
            (Action::Remove, None),
        ] {
            let entry = command.map(|value| json!({"command":value,"args":["serve"]}));
            let plan = profiles
                .prepare(
                    "custom",
                    Scope::Project,
                    "app",
                    entry.as_ref(),
                    receipt.as_ref(),
                )
                .unwrap();
            assert_eq!(plan.action(), action);
            receipt = plan.apply(&profiles, &state).unwrap();
            assert_eq!(receipt.is_some(), command.is_some());
        }
        assert!(!fs::read_to_string(file).unwrap().contains("two"));
    }
}

#[test]
fn t3_encodes_references_and_only_publishes_to_the_selected_environment() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let file = root.join("userdata/settings.json");
    let catalog = Catalog::new("acme", [Host::t3(file.clone())]).unwrap();
    let env = [("KEY".into(), EnvValue::Reference("ACME_KEY".into()))].into();
    let local = Connection::Stdio {
        command: "acme",
        args: &[],
        cwd: None,
        env: &env,
    };
    for name in ["Other", "t3-code", "t3-code-direct", ""] {
        assert!(entries::t3(name, &local).is_err());
    }
    let entry = entries::t3("acme", &local).unwrap();
    assert_eq!(entry["env"]["KEY"], "${ACME_KEY}");
    let remote = Connection::Http {
        url: "https://example.com/mcp",
        headers: &std::collections::BTreeMap::new(),
        oauth: None,
    };
    assert_eq!(
        entries::t3("app", &remote).unwrap(),
        json!({"url":"https://example.com/mcp"})
    );
    assert!(
        catalog
            .prepare("t3", Scope::Project, "acme", Some(&entry), None)
            .is_err()
    );
    catalog
        .prepare("t3", Scope::User, "acme", Some(&entry), None)
        .unwrap()
        .apply(&catalog, &root.join("state"))
        .unwrap();
    let settings: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(settings, json!({"mcpServers":{"acme":entry}}));
    let scoped = Catalog::new(
        "acme",
        [Host::t3_project(file.clone(), "project.one").unwrap()],
    )
    .unwrap();
    let receipt = scoped
        .prepare(
            "t3",
            Scope::Project,
            "acme",
            Some(&json!({"enabled":false})),
            None,
        )
        .unwrap()
        .apply(&scoped, &root.join("state"))
        .unwrap()
        .unwrap();
    let after: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    assert_eq!(after["mcpServers"], settings["mcpServers"]);
    assert_eq!(
        after["projectSettingsOverrides"]["project.one"]["mcpServers"]["acme"]["enabled"],
        false
    );
    assert!(
        entries::T3Settings::resolve(&after, Some("project.one"))
            .unwrap()
            .enabled_servers
            .is_empty()
    );
    let layered = json!({
        "mcpServers":{"acme":{"url":"https://example.com/mcp","headers":{"X-Key":"private"}}},
        "disabledSkills":["old"],
        "projectSettingsOverrides":{"two":{"mcpServers":{"acme":entry},"disabledSkills":{"old":false,"new":true}}}
    });
    let view = entries::T3Settings::resolve(&layered, Some("two")).unwrap();
    assert_eq!(view.enabled_servers["acme"], entry);
    assert_eq!(
        view.disabled_skills,
        std::collections::BTreeSet::from(["new".to_owned()])
    );
    assert!(
        scoped
            .prepare("t3", Scope::User, "acme", None, Some(&receipt))
            .is_err()
    );
    let other = Catalog::new("acme", [Host::t3_project(file, "two").unwrap()]).unwrap();
    assert!(
        other
            .prepare("t3", Scope::Project, "acme", None, Some(&receipt))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn probe_validates_only_success_and_keeps_raw_diagnostics_opt_in() {
    use canonic_agent_kit::{Probe, ProbeError};
    use std::process::Command;
    let probe = Probe {
        stdout_bytes: 8,
        stderr_bytes: 3,
        ..Probe::default()
    };
    let run = |script: &str| {
        probe.execute(
            Command::new("/bin/sh")
                .current_dir("/")
                .env_clear()
                .args(["-c", script]),
        )
    };
    assert!(matches!(
        probe.execute(Command::new("acme").current_dir("/")),
        Err(ProbeError::Configuration)
    ));
    let out = run("printf '[true]'; printf detail >&2").unwrap();
    assert_eq!(out.stderr, b"det");
    assert!(out.truncated);
    assert_eq!(out.validate(|data| data[0] == true).unwrap(), json!([true]));
    assert!(matches!(out.validate(|_| false), Err(ProbeError::Rejected)));
    assert!(matches!(
        run("printf '[]'; exit 1")
            .unwrap()
            .validate(|_| panic!("failed exit")),
        Err(ProbeError::Exit)
    ));
    assert!(matches!(run("printf '123456789'"), Err(ProbeError::Limit)));
}
