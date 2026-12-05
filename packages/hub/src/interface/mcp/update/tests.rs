use super::*;

// MCP Kit's attach refuses a server whose lanes hold more than the frontend
// capacity; a hardcoded 40 refused every installed start once the drain lane
// made 44. This covers the derivation only; `Runtime::start` needs an
// installation receipt and lease, which unit tests don't have.
#[test]
fn frontend_capacity_admits_every_configured_lane() {
    let options =
        crate::interface::mcp::options("", crate::features::agents::ProjectSelection::Discovered)
            .unwrap();
    let lanes: usize = options.lanes.iter().map(|lane| lane.capacity).sum();
    assert!(options.lanes.len() > 1, "the server declares several lanes");
    assert_eq!(supervisor_options(&options).unwrap().capacity, lanes);
}

#[test]
fn unreadable_receipt_preserves_the_last_verified_reconnect_hint() {
    let temp = tempfile::tempdir().unwrap();
    let anchor = temp.path().join("hub");
    let receipt = temp.path().join("hub.mcp-update.json");
    let update = InstalledUpdate::default();
    update.record(Some(&ReconnectRequired("2.0.0".into())));
    let hint = || {
        update.recover(super::super::envelopes::result(json!({
            "ok":false,
            "error":{"code":"state_version","context":{"reason":"newer_format","supported_version":17,"observed_version":18}}
        }))).structured_content.unwrap()["error"]["context"]["installed_version"].clone()
    };
    write_receipt(&receipt, b"{");
    assert!(update.candidate(&anchor, "1.0.0").is_err());
    assert_eq!(hint(), "2.0.0");
    std::fs::remove_file(receipt).unwrap();
    assert!(update.candidate(&anchor, "1.0.0").unwrap().is_none());
    assert!(hint().is_null());
}

#[test]
fn update_receipt_refuses_foreign_images_and_unknown_schema() {
    let temp = tempfile::tempdir().unwrap();
    let anchor = temp.path().join("hub");
    let path = temp.path().join("hub.mcp-update.json");
    let checksum = "a".repeat(64);
    let image = installation::Image {
        format: 1,
        anchor: anchor.clone(),
        image: temp
            .path()
            .join(".hub-mcp")
            .join(&checksum)
            .join(if cfg!(windows) { "hub.exe" } else { "hub" }),
        digest: checksum,
        build: "1.0.0".into(),
        resident: RESIDENT.into(),
        wire: WIRE,
    };
    write_receipt(&path, &wire::encode(&image, 16384).unwrap());
    assert_eq!(installation::read(&anchor).unwrap(), Some(image.clone()));
    let mut foreign = image.clone();
    foreign.image = temp.path().join("arbitrary-program");
    write_receipt(&path, &wire::encode(&foreign, 16384).unwrap());
    assert!(installation::read(&anchor).is_err());
    let mut unknown = image;
    unknown.format = 99;
    write_receipt(&path, &wire::encode(&unknown, 16384).unwrap());
    assert!(installation::read(&anchor).is_err());
}

/// Writes a receipt owner-only, as the installer does, so MCP Kit's
/// permission check passes whatever the host umask is.
fn write_receipt(path: &std::path::Path, bytes: &[u8]) {
    crate::workspaces::storage::atomic(path, bytes).unwrap();
}
