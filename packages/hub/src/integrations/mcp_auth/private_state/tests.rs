use super::*;
use serde_json::json;

#[test]
fn publication_faults_preserve_the_correct_side_of_rename_without_temp_files() {
    for stage in [
        "publication_opening",
        "publication_writing",
        "publication_file_syncing",
        "publication_file_synced",
        "publication_renaming",
        "publication_renamed",
        "publication_directory_syncing",
        "publication_directory_synced",
    ] {
        let directory = assert_fs::TempDir::new().unwrap();
        let home = Home::locate(&super::super::home::Overrides {
            user_dir: Some(directory.path().join(".hub")),
            ..Default::default()
        })
        .unwrap();
        let path = home.run().join("metadata.json");
        write(&home, &path, &json!({"owner":"source"})).unwrap();
        let mut reached = false;
        let result = write_observed(&home, &path, &json!({"owner":"successor"}), |at| {
            if at == stage {
                reached = true;
                anyhow::bail!("injected publication failure");
            }
            Ok(())
        });
        assert!(reached && result.is_err());
        let published: serde_json::Value = read(&home, &path).unwrap();
        let after = matches!(
            stage,
            "publication_renamed"
                | "publication_directory_syncing"
                | "publication_directory_synced"
        );
        assert_eq!(
            published["owner"],
            if after { "successor" } else { "source" }
        );
        assert_eq!(fs::read_dir(home.run()).unwrap().count(), 1);
    }
}
