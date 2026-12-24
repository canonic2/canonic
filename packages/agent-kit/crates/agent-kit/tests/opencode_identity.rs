#![cfg(feature = "opencode-projects")]
//! Compare workspace origins independently of local storage.
use canonic_agent_kit::opencode::api::project::identity::Remote;

#[test]
fn remote_ids_ignore_display_credentials_and_url_syntax() {
    let current = Remote::parse("https://github.com/sample/project").unwrap();
    for value in [
        "https://demo:example@GitHub.com:8443/SAMPLE/project.GIT/?x=one#fragment",
        "ssh://git@GITHUB.COM/Sample/Project.git",
        "github.com:sample/project",
    ] {
        let remote = Remote::parse(value).unwrap();
        assert_eq!(remote.normalized(), "github.com/sample/project");
        assert_eq!(remote.id(), current.id());
    }
    let userless = Remote::parse("github.com:Sample/Project.git").unwrap();
    assert_eq!(userless.id(), current.id());
    let generic = Remote::parse("git.example.org:/group/App.GIT").unwrap();
    assert!(generic.userless_scp());
    assert_eq!(generic.normalized(), "git.example.org/group/App.GIT");
    assert_ne!(
        generic.id(),
        Remote::parse("git.example.org:/group/app.git")
            .unwrap()
            .id()
    );
    for input in [
        "",
        "/",
        "file:/repo",
        "file://machine/x",
        "C:/dir",
        r"C:\repo",
        "/path:x",
        "a:/b",
        "https://example.com/.git",
        "x:y\nz",
    ] {
        assert!(Remote::parse(input).is_none());
    }
}
