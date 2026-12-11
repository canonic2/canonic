//! The catalog's inventory and entry encodings, including refusals.

use super::*;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

#[test]
fn every_surface_is_listed_once_with_a_destination_or_a_reason() {
    let ids: Vec<_> = ids().collect();
    let shared_ids: Vec<_> = canonic_agent_kit::SURFACES
        .iter()
        .map(|surface| surface.id)
        .collect();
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
