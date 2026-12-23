//! Exact bundle bytes, manifest digests and build-time source boundaries.

use super::*;
use canonic_mcp_kit::{Inbound, Session};
use clap::Parser as _;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;

#[path = "../../../../../build_skills.rs"]
mod build_skills;

fn copy_bundles(skills: &std::path::Path) {
    for (skill, path, bytes) in SKILL_FILES {
        let file = skills.join(skill).join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, bytes).unwrap();
    }
}

#[test]
fn manifest_and_reads_match_embedded_bytes_and_sources() {
    let skills = catalog().unwrap();
    let mut session = Session::try_new(
        std::sync::Arc::new(crate::interface::mcp::catalog::catalog().unwrap()),
        crate::interface::mcp::options("", crate::features::agents::ProjectSelection::Explicit)
            .unwrap()
            .session,
    )
    .unwrap();
    for (skill, path, bytes) in SKILL_FILES {
        let uri = format!("{NAMESPACE}/{skill}/{path}");
        assert_eq!(
            *bytes,
            std::fs::read(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../skills")
                    .join(skill)
                    .join(path)
            )
            .unwrap()
        );
        let request = json!({"jsonrpc":"2.0","id":1,"method":"skills/get","params":{"uri":uri,"_meta":{
            canonic_mcp_kit::modern::VERSION_KEY:canonic_mcp_kit::modern::PROTOCOL_VERSION,
            canonic_mcp_kit::modern::CAPABILITIES_KEY:{}}}});
        let Inbound::Reply(reply) = session.receive_value(request) else {
            panic!("static manifest")
        };
        let resources = reply["result"]["skill"]["resources"].as_array().unwrap();
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0]["uri"], uri);
        assert_eq!(resources[0]["size"], bytes.len());
        assert_eq!(
            resources[0]["digest"],
            format!(
                "sha256:{}",
                Sha256::digest(bytes)
                    .iter()
                    .fold(String::new(), |mut hex, byte| {
                        write!(hex, "{byte:02x}").unwrap();
                        hex
                    })
            )
        );
        assert!(skills.read(&uri).is_some());
    }
    assert!(
        skills
            .read("skill://hub/workspace-cleanup/unknown.md")
            .is_none()
    );
}

#[test]
fn skill_references_only_published_tools_fields_and_bundled_guides() {
    let tools = crate::interface::mcp::catalog::catalog().unwrap();
    for (_, _, bytes) in SKILL_FILES {
        for token in std::str::from_utf8(bytes)
            .unwrap()
            .split('`')
            .skip(1)
            .step_by(2)
        {
            if token.starts_with("hub ") {
                crate::interface::cli::Cli::try_parse_from(token.split_whitespace())
                    .unwrap_or_else(|error| panic!("{token}: {error}"));
            } else if std::path::Path::new(token)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            {
                assert!(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../docs")
                        .join(token)
                        .is_file(),
                    "{token}"
                );
            } else {
                let name = token.split_once(':').map_or(token, |(name, _)| name);
                let argument = tools
                    .tools()
                    .iter()
                    .any(|tool| tool.input_schema["properties"].get(name).is_some());
                // Read-only fields and codes in closure, preparation,
                // pagination, live log, kept-branch, removal review and
                // missing-project results.
                let result_field = matches!(
                    name,
                    "closing"
                        | "closure"
                        | "next_actions"
                        | "next_cursor"
                        | "invalid_cursor"
                        | "running"
                        | "branch_switched"
                        | "branch_unmerged"
                        | "kept_branches"
                        | "checkout_users"
                        | "project_missing"
                );
                assert!(
                    tools.get(name).is_some() || argument || result_field,
                    "{token}"
                );
            }
        }
    }
}

#[test]
fn packaging_refuses_unknown_files_and_links_outside_selected_bundle() {
    let temp = tempfile::tempdir().unwrap();
    let skills = temp.path().join("skills");
    let root = skills.join("workspace-cleanup");
    let out = temp.path().join("out");
    copy_bundles(&skills);
    std::fs::create_dir(&out).unwrap();
    build_skills::generate(&skills, &out).unwrap();
    std::fs::write(root.join("private.md"), "private").unwrap();
    assert!(build_skills::generate(&skills, &out).is_err());
    std::fs::remove_file(root.join("private.md")).unwrap();
    for link in ["../private.md", "private.md", "/private.md"] {
        for text in [
            format!("[reference]({link})"),
            format!("[reference][target]\n\n[target]: {link}"),
            format!("![reference][target]\n\n[target]: <{link}> \"title\""),
        ] {
            std::fs::write(root.join("SKILL.md"), text).unwrap();
            assert!(build_skills::generate(&skills, &out).is_err());
        }
    }
    std::fs::write(
        root.join("SKILL.md"),
        "[self][target]\n\n[target]: SKILL.md",
    )
    .unwrap();
    build_skills::generate(&skills, &out).unwrap();
    std::fs::write(root.join(".DS_Store"), b"metadata").unwrap();
    let error = build_skills::generate(&skills, &out).unwrap_err();
    assert!(error.to_string().contains(".DS_Store"));
}

#[cfg(unix)]
#[test]
fn packaging_refuses_symlinks() {
    let temp = tempfile::tempdir().unwrap();
    let skills = temp.path().join("skills");
    let root = skills.join("workspace-cleanup");
    copy_bundles(&skills);
    std::fs::remove_file(root.join("SKILL.md")).unwrap();
    std::os::unix::fs::symlink("/etc/passwd", root.join("SKILL.md")).unwrap();
    assert!(build_skills::generate(&skills, temp.path()).is_err());
}
