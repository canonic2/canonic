//! Verifies project ownership, file safety and writer serialization.

use super::*;
use assert_fs::TempDir;

#[test]
fn bounded_publication_refuses_unreadable_outputs_before_replacement() {
    let root = TempDir::new().unwrap();
    let path = Path::new("ledger.json");
    publish_bounded(root.path(), path, b"original", true, 8).unwrap();
    assert!(publish_bounded(root.path(), path, b"too large", true, 8).is_err());
    assert_eq!(
        read_bounded(root.path(), path, 8).unwrap().unwrap(),
        b"original"
    );
    assert!(publish_bounded(root.path(), Path::new("absent"), b"too large", true, 8).is_err());
    assert!(!root.path().join("absent").exists());
}

#[test]
fn publication_keeps_a_write_made_after_the_caller_read_the_file() {
    let root = TempDir::new().unwrap();
    let path = Path::new("state.json");
    fs::write(root.path().join(path), "read").unwrap();
    // Another writer replaces the file between the caller's read and publish.
    fs::write(root.path().join(path), "concurrent").unwrap();
    assert!(publish_replacing(root.path(), path, b"mine", Some(b"read"), 16).is_err());
    assert_eq!(
        fs::read_to_string(root.path().join(path)).unwrap(),
        "concurrent"
    );
    publish_replacing(root.path(), path, b"mine", Some(b"concurrent"), 16).unwrap();
    assert_eq!(fs::read_to_string(root.path().join(path)).unwrap(), "mine");
    assert!(publish_replacing(root.path(), Path::new("absent"), b"new", Some(b"x"), 16).is_err());
    publish_replacing(root.path(), Path::new("absent"), b"new", None, 16).unwrap();
}

#[test]
fn the_project_view_uses_the_chosen_native_clients_and_rejects_later_edits() {
    let root = TempDir::new().unwrap();
    fs::create_dir(root.path().join(".hub")).unwrap();
    let path = root.path().join(".hub/config.yml");
    fs::write(&path, "schema_version: 1\n").unwrap();
    crate::integrations::agent_config::resolve::tests::choose(
        &crate::integrations::agent_config::layout::Root::new(
            root.path().canonicalize().unwrap(),
            crate::integrations::agent_config::layout::Scope::Project,
        ),
        &["claude", "cursor"],
    );
    let project = Project::discover(root.path(), true, None).unwrap();
    assert_eq!(
        project.clients,
        [crate::integrations::native_client::Client::Claude]
    );
    project.revalidate().unwrap();
    fs::write(&path, "schema_version: 1\npermissions:\n  authority: hub\n").unwrap();
    assert!(project.revalidate().is_err());
}

#[test]
fn failed_publication_keeps_an_existing_staging_file() {
    let root = TempDir::new().unwrap();
    let staging = root
        .path()
        .join(format!("output.hub-{}.tmp", std::process::id()));
    fs::write(&staging, "preserve").unwrap();
    assert!(publish(root.path(), Path::new("output"), b"new", true).is_err());
    assert_eq!(fs::read_to_string(staging).unwrap(), "preserve");
}

#[cfg(unix)]
#[test]
fn linked_sources_and_output_parents_are_refused_without_touching_the_target() {
    use std::os::unix::fs::symlink;
    let root = TempDir::new().unwrap();
    let outside = TempDir::new().unwrap();
    symlink(outside.path(), root.path().join(".hub")).unwrap();
    assert!(publish(root.path(), Path::new(".hub/output"), b"new", true).is_err());
    assert!(!outside.path().join("output").exists());
}

#[test]
fn project_lease_serializes_writers_and_releases_on_drop() {
    let root = TempDir::new().unwrap();
    let project = Project {
        root: root.path().to_owned(),
        clients: vec![crate::integrations::native_client::Client::Claude],
        sources: crate::integrations::agent_config::layout::Root::new(
            root.path().to_owned(),
            crate::integrations::agent_config::layout::Scope::Project,
        ),
        configuration: Vec::new(),
    };
    let lease = project.lease().unwrap();
    assert!(project.lease().is_err());
    drop(lease);
    assert!(project.lease().is_ok());
}

#[cfg(unix)]
#[test]
fn the_mcp_entries_lock_refuses_a_second_writer_and_creates_no_file() {
    let root = TempDir::new().unwrap();
    let entries = super::lock_entries(root.path()).unwrap();
    let error = super::lock_entries(root.path()).err().unwrap();
    assert!(error.to_string().contains("MCP entries"), "{error}");
    drop(entries);
    assert!(super::lock_entries(root.path()).is_ok());
    assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
}
