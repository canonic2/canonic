use super::*;

#[test]
fn inventory_reader_refuses_unknown_truncated_and_oversized_frames_before_activation() {
    let directory = assert_fs::TempDir::new().unwrap();
    let home = Home::locate(&super::super::super::home::Overrides {
        user_dir: Some(directory.path().join(".hub")),
        ..Default::default()
    })
    .unwrap();
    home.private_dir(&home.run()).unwrap();
    let mut valid = Vec::new();
    canonic_supervisor_kit::frame::write_json(
        &mut valid,
        &json!({"sessions":[],"challenges":{}}),
        private_state::LIMIT,
    )
    .unwrap();
    assert!(read_inventory(&home, &mut valid.as_slice()).is_ok());
    for input in [
        json!({"reader":"unknown","sessions":[],"challenges":{}}),
        json!({"sessions":[],"challenges":{},"extra":true}),
    ] {
        let mut frame = Vec::new();
        canonic_supervisor_kit::frame::write_json(&mut frame, &input, private_state::LIMIT)
            .unwrap();
        assert!(read_inventory(&home, &mut frame.as_slice()).is_err());
    }
    for length in [0, 1, valid.len() - 1] {
        assert!(read_inventory(&home, &mut &valid[..length]).is_err());
    }
    let oversized = (u32::try_from(private_state::LIMIT).unwrap() + 1).to_be_bytes();
    assert!(read_inventory(&home, &mut oversized.as_slice()).is_err());
    assert!(!home.run().join("auth-handover.json").exists());
}
