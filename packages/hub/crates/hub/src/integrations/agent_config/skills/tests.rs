use super::*;
use crate::integrations::agent_config::layout::{Root, Scope};
use canonic_hub_skills::Adapter;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

fn abs(rel: &str) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\").join(rel)
    } else {
        PathBuf::from("/").join(rel)
    }
}

#[test]
fn core_six_and_cursor_adapters_resolve_package_destinations() {
    use crate::integrations::agent_config::model::Package;
    let project = Root::new(abs("workspace"), Scope::Project);
    let web = Package {
        name: "web".into(),
        path: "packages/web".into(),
    };
    let empty = BTreeMap::new();
    for (host, expected) in [
        ("claude", Some("workspace/packages/web/.claude/skills")),
        ("codex", Some("workspace/packages/web/.agents/skills")),
        ("opencode", Some("workspace/packages/web/.opencode/skills")),
        ("cursor", Some("workspace/packages/web/.cursor/skills")),
        ("gemini", None),
        ("agy", None),
        ("copilot-cli", None),
    ] {
        let adapter = Adapter::get(host).unwrap();
        assert_eq!(
            adapter.capabilities()["package_scope"],
            json!(expected.is_some()),
            "{host}"
        );
        let resolved = adapters::destination(adapter, &project, host, &empty, Some(&web));
        match expected {
            Some(path) => assert_eq!(resolved.unwrap(), abs(path), "{host}"),
            None => assert!(
                matches!(resolved, Err(Error::CapabilityUnavailable(_))),
                "{host}"
            ),
        }
    }
}

#[test]
fn core_six_and_cursor_adapters_resolve_user_destinations() {
    let user = Root::new(abs("home/acme"), Scope::User);
    let custom_homes = BTreeMap::from([
        ("gemini".into(), abs("custom/gemini")),
        ("copilot-cli".into(), abs("custom/copilot")),
        ("xdg".into(), abs("custom/xdg")),
    ]);
    assert_eq!(
        adapters::destination(
            Adapter::get("gemini").unwrap(),
            &user,
            "gemini",
            &custom_homes,
            None
        )
        .unwrap(),
        abs("custom/gemini/.agents/skills")
    );
    assert_eq!(
        adapters::destination(
            Adapter::get("agy").unwrap(),
            &user,
            "agy",
            &custom_homes,
            None
        )
        .unwrap(),
        abs("home/acme/.gemini/antigravity-cli/skills")
    );
    assert_eq!(
        adapters::destination(
            Adapter::get("copilot-cli").unwrap(),
            &user,
            "copilot-cli",
            &custom_homes,
            None
        )
        .unwrap(),
        abs("custom/copilot/skills")
    );
    assert_eq!(
        adapters::destination(
            Adapter::get("opencode").unwrap(),
            &user,
            "opencode",
            &custom_homes,
            None
        )
        .unwrap(),
        abs("custom/xdg/opencode/skills")
    );
    assert_eq!(
        adapters::destination(
            Adapter::get("cursor").unwrap(),
            &user,
            "cursor",
            &custom_homes,
            None
        )
        .unwrap(),
        abs("home/acme/.cursor/skills")
    );
    let relative = BTreeMap::from([("gemini".into(), PathBuf::from("relative/gemini"))]);
    assert!(
        adapters::destination(
            Adapter::get("gemini").unwrap(),
            &user,
            "gemini",
            &relative,
            None
        )
        .is_err()
    );
    assert!(adapters::readers(Adapter::get("gemini").unwrap(), &user, &relative).is_err());
}
