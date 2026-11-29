use super::*;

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
    std::fs::write(&receipt, b"{").unwrap();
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
    std::fs::write(&path, wire::encode(&image, 16384).unwrap()).unwrap();
    assert_eq!(installation::read(&anchor).unwrap(), Some(image.clone()));
    let mut foreign = image.clone();
    foreign.image = temp.path().join("arbitrary-program");
    std::fs::write(&path, wire::encode(&foreign, 16384).unwrap()).unwrap();
    assert!(installation::read(&anchor).is_err());
    let mut unknown = image;
    unknown.format = 99;
    std::fs::write(&path, wire::encode(&unknown, 16384).unwrap()).unwrap();
    assert!(installation::read(&anchor).is_err());
}
