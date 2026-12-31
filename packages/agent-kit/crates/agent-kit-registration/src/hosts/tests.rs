//! The catalog's inventory and entry encodings, including refusals.

use super::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn every_surface_is_listed_once_with_a_destination_or_a_reason() {
    let ids: Vec<_> = ids().collect();
    let shared_ids: Vec<_> = crate::SURFACES.iter().map(|surface| surface.id).collect();
    assert_eq!(ids, shared_ids);
    let unique: BTreeSet<_> = ids.iter().collect();
    assert_eq!(ids.len(), unique.len());
    assert_eq!(
        get("amp").unwrap().user.unwrap().path,
        ".config/amp/settings.json"
    );
    for id in [
        "claude",
        "codex",
        "copilot-vscode",
        "copilot-cli",
        "cursor",
        "gemini",
        "agy",
        "windsurf",
        "cline",
        "cline-cli",
        "kilo",
        "kiro",
        "augment",
        "augment-cli",
        "kimi",
        "opencode",
        "qwen",
        "goose",
        "amp",
        "droid",
    ] {
        let surface = get(id).unwrap_or_else(|| panic!("{id} missing"));
        for scope in [Scope::Project, Scope::User] {
            match surface.file(scope) {
                Ok(file) => assert!(!file.path.is_empty() && !file.key.is_empty()),
                Err(reason) => assert_ne!(reason, ""),
            }
        }
    }
    // Shared physical files are declared on both sides.
    for surface in SURFACES {
        for other in surface.shares_project_file_with {
            let other = get(other).unwrap();
            assert!(other.shares_project_file_with.contains(&surface.id));
            assert_eq!(other.project.unwrap().path, surface.project.unwrap().path);
        }
    }
}

#[test]
fn claims_without_evidence_are_unknown_rather_than_supported() {
    assert!(matches!(
        get("agy").unwrap().support(Feature::NativeOAuth),
        Support::Unknown { .. }
    ));
    for partial in ["copilot-vscode", "cursor", "opencode", "droid", "goose"] {
        assert!(
            matches!(
                get(partial).unwrap().support(Feature::NativeOAuth),
                Support::Unavailable { .. }
            ),
            "{partial}"
        );
    }
    // Documented claims carry their source and retrieval date.
    let Support::Supported { evidence } = get("gemini").unwrap().support(Feature::Http) else {
        panic!("documented")
    };
    assert!(evidence.iter().any(|e| matches!(
        e,
        Evidence::VendorDocumented { source, retrieved } if source.starts_with("https://") && !retrieved.is_empty()
    )));
    assert!(
        get("windsurf")
            .unwrap()
            .file(super::Scope::Project)
            .is_err()
    );
    assert!(
        get("claude")
            .unwrap()
            .support(Feature::Http)
            .reason()
            .is_none()
    );
}

#[test]
fn entries_refuse_settings_the_host_cannot_represent() {
    let headers = BTreeMap::new();
    let remote = NativeConnection::Http {
        url: "https://mcp.example.com/mcp",
        headers: &headers,
        oauth: None,
    };
    let error = entry("windsurf", "acme", &remote).unwrap_err();
    assert_eq!(error.feature, Feature::Http);
    // Each host's documented remote shape.
    for (host, expected) in [
        (
            "claude",
            json!({"type":"http","url":"https://mcp.example.com/mcp"}),
        ),
        ("codex", json!({"url":"https://mcp.example.com/mcp"})),
        ("gemini", json!({"httpUrl":"https://mcp.example.com/mcp"})),
        ("agy", json!({"serverUrl":"https://mcp.example.com/mcp"})),
        (
            "opencode",
            json!({"type":"remote","url":"https://mcp.example.com/mcp","enabled":true}),
        ),
    ] {
        assert_eq!(entry(host, "acme", &remote).unwrap(), expected, "{host}");
    }
    let env: BTreeMap<_, _> = [(
        "ACME_TOKEN".to_owned(),
        NativeEnv::Reference("ACME_SOURCE".into()),
    )]
    .into();
    let args = vec!["serve".to_owned()];
    let local = NativeConnection::Stdio {
        command: "acme-mcp",
        args: &args,
        cwd: None,
        env: &env,
    };
    // Launch-time references need reviewed evidence for each host, and use
    // its own syntax.
    assert_eq!(
        entry("kimi", "acme", &local).unwrap_err().feature,
        Feature::EnvReference
    );
    for (host, field, value) in [
        ("claude", "env", "${ACME_SOURCE}"),
        ("cursor", "env", "${env:ACME_SOURCE}"),
        ("opencode", "environment", "{env:ACME_SOURCE}"),
    ] {
        assert_eq!(
            entry(host, "acme", &local).unwrap()[field]["ACME_TOKEN"],
            value,
            "{host}"
        );
    }
    // Codex forwards variables only under their own names.
    assert_eq!(
        entry("codex", "acme", &local).unwrap_err().feature,
        Feature::EnvReference
    );
    let empty = BTreeMap::new();
    let plain = NativeConnection::Stdio {
        command: "acme-mcp",
        args: &args,
        cwd: None,
        env: &empty,
    };
    assert_eq!(
        entry("claude", "acme", &plain).unwrap(),
        json!({"type":"stdio","command":"acme-mcp","args":["serve"]})
    );
    assert_eq!(
        entry("opencode", "acme", &plain).unwrap(),
        json!({"type":"local","command":["acme-mcp","serve"],"enabled":true})
    );
}

#[test]
fn native_oauth_uses_each_hosts_field_names() {
    let headers = BTreeMap::new();
    let remote = NativeConnection::Http {
        url: "https://mcp.example.com/mcp",
        headers: &headers,
        oauth: Some(NativeOAuth {
            client_id: "acme-public-client",
            callback_url: "http://localhost:3118/callback",
            callback_port: 3118,
        }),
    };
    assert_eq!(
        entry("claude", "acme", &remote).unwrap()["oauth"],
        json!({"clientId":"acme-public-client","callbackUrl":"http://localhost:3118/callback","callbackPort":3118})
    );
    assert_eq!(
        entry("codex", "acme", &remote).unwrap()["oauth"],
        json!({"client_id":"acme-public-client","callback_url":"http://localhost:3118/callback","callback_port":3118})
    );
    for host in ["gemini", "qwen"] {
        assert_eq!(
            entry(host, "acme", &remote).unwrap()["oauth"],
            json!({"enabled":true,"clientId":"acme-public-client","redirectUri":"http://localhost:3118/callback"}),
            "{host}"
        );
    }
    for host in ["kiro", "kilo"] {
        assert_eq!(
            entry(host, "acme", &remote).unwrap()["oauth"],
            json!({"clientId":"acme-public-client","redirectUri":"http://localhost:3118/callback"}),
            "{host}"
        );
    }
    assert_eq!(
        entry("agy", "acme", &remote).unwrap_err().feature,
        Feature::NativeOAuth
    );
}

#[test]
fn explicit_destinations_respect_home_overrides_and_refuse_ambiguity() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let config = home.join("xdg");
    let homes = BTreeMap::from([("xdg".into(), config.clone())]);
    let opencode = get("opencode").unwrap();
    let target = config.join("opencode/opencode.json");
    std::fs::create_dir_all(target.parent().unwrap()).unwrap();
    let alternate = target.with_extension("jsonc");
    std::fs::write(&alternate, "{}").unwrap();
    assert_eq!(
        opencode
            .destination_file(home, home, &homes, Scope::User)
            .unwrap(),
        (alternate, "mcp", Format::Jsonc)
    );
    std::fs::write(&target, "{}").unwrap();
    assert!(
        opencode
            .destination_file(home, home, &homes, Scope::User)
            .is_err()
    );
}

#[test]
fn native_home_overrides_preserve_their_own_path_rules() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let mut homes = BTreeMap::new();
    for (id, expected) in [
        ("claude", ".claude.json"),
        ("gemini", ".gemini/settings.json"),
        ("codex", "config.toml"),
    ] {
        let host = get(id).unwrap();
        let base = home.join(id);
        homes.insert(id.into(), base.clone());
        assert_eq!(
            host.destination_file(home, home, &homes, Scope::User)
                .unwrap()
                .0,
            base.join(expected)
        );
        homes.insert(id.into(), "relative".into());
        assert!(
            host.destination_file(home, home, &homes, Scope::User)
                .is_err()
        );
    }
    homes.insert("roaming".into(), home.join("roaming"));
    homes.insert("xdg".into(), home.join("xdg"));
    let goose = get("goose")
        .unwrap()
        .destination_file(home, home, &homes, Scope::User)
        .unwrap();
    let relative = if cfg!(windows) {
        "roaming/Block/goose/config/config.yaml"
    } else {
        "xdg/goose/config.yaml"
    };
    assert_eq!(goose.0, home.join(relative));
}

#[test]
fn cline_uses_the_most_specific_override() {
    let root = tempfile::tempdir().unwrap();
    let home = root.path();
    let cline = get("cline-cli").unwrap();
    let mut homes = BTreeMap::from([("cline-dir".into(), home.join("dir"))]);
    assert_eq!(
        cline
            .destination_file(home, home, &homes, Scope::User)
            .unwrap()
            .0,
        home.join("dir/data/settings/cline_mcp_settings.json")
    );
    homes.insert("cline-data".into(), home.join("data"));
    assert_eq!(
        cline
            .destination_file(home, home, &homes, Scope::User)
            .unwrap()
            .0,
        home.join("data/settings/cline_mcp_settings.json")
    );
    homes.insert("cline-cli".into(), home.join("selected.json"));
    assert_eq!(
        cline
            .destination_file(home, home, &homes, Scope::User)
            .unwrap()
            .0,
        home.join("selected.json")
    );
    assert!(
        cline
            .destination_file(home, home, &homes, Scope::Project)
            .is_err()
    );
}

#[test]
fn registration_does_not_imply_working_directory_support() {
    let env = BTreeMap::new();
    let server = NativeConnection::Stdio {
        command: "acme",
        args: &[],
        cwd: Some("/work"),
        env: &env,
    };
    for host in SURFACES {
        let result = host.entry("acme", &server);
        match host.id {
            "codex" | "copilot-vscode" | "gemini" | "qwen" | "kimi" | "opencode" | "kilo" => {
                assert_eq!(result.unwrap()["cwd"], "/work", "{}", host.id);
            }
            _ => assert!(result.is_err(), "{}", host.id),
        }
    }
    let err = entry("missing", "acme", &server).unwrap_err();
    assert_eq!((err.feature, err.reason), (Feature::Stdio, "unknown host"));
}
