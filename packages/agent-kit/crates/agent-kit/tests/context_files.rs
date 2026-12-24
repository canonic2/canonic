#![cfg(feature = "relay")]
use canonic_agent_kit::{
    detection::{Choice, Unavailable, choose},
    dispatch::context::files::Bundle,
    relay::Error,
};
use std::{fs, path::Path};

fn read(path: &Path) -> String {
    fs::read_to_string(path).expect("read the private handoff document")
}

#[test]
fn simultaneous_handoffs_preserve_the_exact_host_text_and_separate_lifetimes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let facts = "client=editor\nserver=stale\nsource=fetching\n";
    let first = Bundle::prepare(&root, 8192, facts, |path| {
        assert_eq!(read(path), facts);
        Ok(Some(format!("Review 🦀\n{}\r\n", path.display())))
    })
    .unwrap();
    let other = Bundle::prepare(&root, 2, "é", |_| Ok(None)).unwrap();
    let paths = first.verify().unwrap().clone();
    let prompt = paths.prompt.as_ref().unwrap();
    let folder = paths.context.parent().unwrap();
    assert_eq!(
        read(prompt),
        format!("Review 🦀\n{}\r\n", paths.context.display())
    );
    assert_eq!(read(&paths.context), facts);
    assert_ne!(folder, other.verify().unwrap().context.parent().unwrap());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(folder), 0o700);
        assert_eq!(mode(&paths.context), 0o600);
        assert_eq!(mode(prompt), 0o600);
    }
    drop(first);
    assert!(!folder.exists());
    let context_only = other.verify().unwrap();
    assert_eq!(read(&context_only.context), "é");
    assert!(context_only.prompt.is_none());
    assert_eq!(
        fs::read_dir(context_only.context.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
}

#[test]
fn a_manual_reader_can_keep_both_files_without_a_provider() {
    let absent: Result<(), _> = Err(Unavailable::Missing);
    assert!(matches!(choose([("local", &absent)], None), Choice::None));
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let files = Bundle::prepare(&root, 12, "cli:1", |_| Ok(Some("offline".into())))
        .unwrap()
        .keep()
        .unwrap();
    assert_eq!(read(&files.context), "cli:1");
    assert_eq!(read(&files.prompt.unwrap()), "offline");
}

#[test]
fn size_and_renderer_failures_leave_no_partial_context() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let too_long = Bundle::prepare(&root, 1, "é", |_| panic!("unexpected render"));
    assert_eq!(too_long.err().unwrap().code, "context_budget");
    let combined = Bundle::prepare(&root, 3, "é", |_| Ok(Some("🦀".into())));
    assert_eq!(combined.err().unwrap().code, "context_budget");
    let denied = Bundle::prepare(&root, 10, "private", |_| {
        Err(Error {
            code: "declined".into(),
            message: "declined".into(),
        })
    });
    assert_eq!(denied.err().unwrap().code, "declined");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn a_changed_document_blocks_transfer_without_deleting_replacements_or_reader_output() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for context in [false, true] {
        let files = Bundle::prepare(&root, 10, "facts", |_| Ok(Some("start".into()))).unwrap();
        let paths = files.verify().unwrap().clone();
        let prompt = paths.prompt.unwrap();
        let (edited, unchanged) = if context {
            (paths.context, prompt)
        } else {
            (prompt, paths.context)
        };
        let note = edited.with_file_name("note");
        fs::write(&note, "reader").unwrap();
        fs::write(&edited, "other").unwrap();
        let failure = files.verify().err().unwrap();
        assert_eq!(failure.code, "context_files");
        assert!(!failure.message.contains("other"));
        assert!(!failure.message.contains(root.to_str().unwrap()));
        assert!(files.keep().is_err());
        assert_eq!(read(&edited), "other");
        assert_eq!(read(&note), "reader");
        assert!(!unchanged.exists());
    }
}

#[cfg(unix)]
#[test]
fn reject_links_widened_access_and_replaced_directories_even_with_identical_text() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let link = root.join("alias");
    symlink(&root, &link).unwrap();
    let create = |path: &Path| Bundle::prepare(path, 5, "facts", |_| Ok(None));
    assert!(create(&link).is_err());
    assert!(create(Path::new(".")).is_err());
    assert!(create(&root.join("alias/..")).is_err());
    let files = create(&root).unwrap();
    let path = files.verify().unwrap().context.clone();
    let folder = path.parent().unwrap();
    let alias = root.join("second-name");
    fs::hard_link(&path, &alias).unwrap();
    assert!(files.verify().is_err());
    fs::remove_file(&alias).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(files.verify().is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    files.verify().unwrap();
    fs::rename(&path, &alias).unwrap();
    symlink(&alias, &path).unwrap();
    assert!(files.verify().is_err());
    fs::remove_file(&path).unwrap();
    fs::rename(&alias, &path).unwrap();
    let moved = root.join("previous");
    fs::rename(folder, &moved).unwrap();
    fs::create_dir(folder).unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    fs::rename(moved.join("context.md"), &path).unwrap();
    assert!(files.verify().is_err());
    drop(files);
    assert_eq!(read(&path), "facts");
}
