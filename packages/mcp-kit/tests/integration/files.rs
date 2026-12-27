use canonic_mcp_kit::{
    files::{FileError, FileRoot},
    resource,
};
use std::{
    error::Error,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

struct Tree(PathBuf);

impl Tree {
    fn new() -> std::io::Result<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "acme-resources-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path)?;
        let tree = Self(path);
        fs::create_dir_all(tree.0.join("status/notes"))?;
        fs::write(
            tree.0.join("status/SKILL.md"),
            "---\nname: status\ndescription: Read service status.\n---\nRead the guide.\n",
        )?;
        fs::write(tree.0.join("status/notes/start here.md"), "Ready")?;
        fs::write(tree.0.join("status/icon.bin"), [0, 255])?;
        Ok(tree)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn snapshot_preserves_nested_paths_and_bytes_and_rejects_invalid_manifests()
-> Result<(), Box<dyn Error>> {
    let tree = Tree::new()?;
    let root = FileRoot::open(&tree.0)?;
    let catalog = root.skills("skill://acme")?;
    fs::write(tree.0.join("status/notes/start here.md"), "Changed")?;
    let read = catalog
        .read("skill://acme/status/notes/start%20here.md")
        .expect("guide");
    assert_eq!(
        serde_json::to_value(read.result())?["contents"][0]["text"],
        "Ready"
    );
    let icon = catalog.read("skill://acme/status/icon.bin").expect("icon");
    assert_eq!(
        serde_json::to_value(icon.result())?["contents"][0]["blob"],
        "AP8="
    );
    fs::write(tree.0.join("status/SKILL.md"), "missing header")?;
    assert!(matches!(
        root.skills("skill://acme"),
        Err(FileError::Skill(_))
    ));
    Ok(())
}

#[test]
fn reads_use_decoded_relative_names_and_do_not_truncate() -> Result<(), Box<dyn Error>> {
    let tree = Tree::new()?;
    let root = FileRoot::open(&tree.0)?;
    let uri = "acme://status/notes";
    let value = root.text(uri, "status/notes/start here.md", None)?;
    assert_eq!(serde_json::to_value(value)?["contents"][0]["text"], "Ready");
    assert!(matches!(
        root.text(uri, "status/icon.bin", None),
        Err(FileError::Encoding)
    ));
    assert!(root.blob(uri, "status/icon.bin", None).is_ok());
    for path in [
        "../outside",
        "status/../status/SKILL.md",
        "/status/SKILL.md",
        "C:/file",
        "a\\b",
        "status//SKILL.md",
        "status/.env",
    ] {
        assert!(root.text(uri, path, None).is_err(), "{path}");
    }
    fs::write(
        tree.0.join("status/large"),
        vec![0; resource::MAX_BYTES + 1],
    )?;
    assert!(matches!(
        root.blob(uri, "status/large", None),
        Err(FileError::Limit(_))
    ));
    assert!(matches!(
        root.skills("skill://acme"),
        Err(FileError::Limit(_))
    ));
    Ok(())
}

#[cfg(unix)]
#[test]
fn file_and_directory_links_are_never_published() -> Result<(), Box<dyn Error>> {
    use std::os::unix::fs::symlink;
    let tree = Tree::new()?;
    let other = Tree::new()?;
    let root = FileRoot::open(&tree.0)?;
    let link = tree.0.join("status/link");
    symlink(other.0.join("status/SKILL.md"), &link)?;
    assert!(root.text("acme://test", "status/link", None).is_err());
    assert!(root.skills("skill://acme").is_err());
    fs::remove_file(&link)?;
    symlink(other.0.join("status"), &link)?;
    assert!(
        root.text("acme://test", "status/link/SKILL.md", None)
            .is_err()
    );
    assert!(root.skills("skill://acme").is_err());
    Ok(())
}
