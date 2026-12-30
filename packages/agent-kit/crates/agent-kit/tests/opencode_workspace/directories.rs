use super::{Error, Resource};
use canonic_agent_kit::opencode::api::session::workspace::Directories;
use std::fs;

#[test]
fn only_registered_roots_skip_external_review_and_refusal_precedes_lookup() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = root.join("project");
    let other = root.join("peer");
    let nested = other.join("nested");
    fs::create_dir(&project).unwrap();
    fs::create_dir_all(&nested).unwrap();
    let scope = Directories {
        location: &project,
        home: Some(&root),
        worktrees: std::slice::from_ref(&other),
    };
    for input in [
        "../peer/nested",
        " ~/peer/./nested ",
        "~/peer/unused/../nested",
    ] {
        assert_eq!(
            scope
                .resolve(&project, input, |_| panic!("registered"))
                .unwrap(),
            nested.to_str().unwrap()
        );
    }
    for input in ["../peer-copy", "../peer/../../other", "~", "../missing"] {
        let mut asked = false;
        let denied = scope.resolve_with(
            &project,
            input,
            |check| {
                assert_eq!(check.action, "external_directory");
                assert!(matches!(
                    check.resource,
                    Resource::Path(_) | Resource::WindowsPath(_)
                ));
                asked = true;
                false
            },
            |_| panic!("looked up a denied path"),
        );
        assert!(asked);
        assert!(matches!(denied, Err(Error::Parameters)));
    }
    fs::write(project.join("file"), b"").unwrap();
    for invalid in ["", "file", "missing", "x\0y"] {
        assert!(scope.resolve(&project, invalid, |_| true).is_err());
    }
    let mut reviewed = Vec::new();
    let result = scope
        .resolve_with(
            &project,
            "../from",
            |check| {
                reviewed.push(check.remember.unwrap().to_owned());
                true
            },
            |_| Ok(root.join("to")),
        )
        .unwrap();
    assert_eq!(result, root.join("to"));
    assert_eq!(reviewed.len(), 2);
    assert!(reviewed[0].ends_with("from/*"));
    assert!(reviewed[1].ends_with("to/*"));
}

#[cfg(unix)]
#[test]
fn a_link_inside_the_project_does_not_hide_an_external_destination() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = root.join("work");
    let outside = root.join("outside");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, project.join("alias")).unwrap();
    let scope = Directories {
        location: &project,
        home: None,
        worktrees: &[],
    };
    assert!(scope.resolve(&project, "alias", |_| false).is_err());
    let resolved = scope
        .resolve(&project, "alias", |check| {
            check.remember == Some(format!("{}/*", outside.display()).as_str())
        })
        .unwrap();
    assert_eq!(resolved, outside.to_str().unwrap());
}
