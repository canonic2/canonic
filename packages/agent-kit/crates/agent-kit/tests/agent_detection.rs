//! Selection is explicit. Discovery never starts a process.
use canonic_agent_kit::detection::{Choice, Unavailable, choose, locate};

#[test]
fn explicit_requests_never_substitute_an_available_provider() {
    let installed = Ok("chosen launch");
    for reason in [
        Unavailable::Missing,
        Unavailable::NotExecutable,
        Unavailable::Unverified,
        Unavailable::Incompatible,
        Unavailable::NoCommand,
    ] {
        let unavailable: Result<&str, _> = Err(reason);
        let all = [("a", &installed), ("b", &unavailable)];
        assert!(matches!(choose(all,Some("b")),Choice::Unavailable(actual) if actual==reason));
        assert!(matches!(choose(all, Some("unknown")), Choice::Unknown));
        assert!(
            matches!(choose(all,None),Choice::Selected{id:"a", launch} if *launch=="chosen launch")
        );
        assert!(matches!(choose([("b", &unavailable)], None), Choice::None));
    }
}

#[test]
fn multiple_eligible_agents_require_a_choice_in_host_order() {
    let a = Ok(8);
    let b = Ok(4);
    let rows = [("third-party", &a), ("local", &b)];
    assert!(matches!(choose(rows,None),Choice::Required(ids) if ids==["third-party","local"]));
    assert!(matches!(
        choose(rows, Some("local")),
        Choice::Selected { launch: &4, .. }
    ));
    for ambiguous in [
        [("a", &a), ("a", &b)],
        [("a", &a), ("", &b)],
        [("a", &a), ("b\n", &b)],
    ] {
        assert!(matches!(
            choose(ambiguous, Some("a")),
            Choice::InvalidCatalog
        ));
    }
}

#[test]
fn empty_and_invalid_names_cannot_escape_the_path_snapshot() {
    assert_eq!(
        locate(Vec::<String>::new(), &[]),
        Err(Unavailable::NoCommand)
    );
    for name in [".", "..", "../acme", "/bin/sh", "a:b", "x\\a", "a\0b", "  "] {
        assert_eq!(locate([name], &["/".into()]), Err(Unavailable::NoCommand));
    }
    assert_eq!(locate(["acme"], &[".".into()]), Err(Unavailable::Missing));
}

#[cfg(unix)]
#[test]
fn aliases_keep_their_priority_without_running_any_candidate() {
    use canonic_agent_kit::{
        Format,
        registration::{Catalog, Destination, Host},
    };
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };
    let temp = tempfile::tempdir().unwrap();
    let one = temp.path().join("one");
    let two = temp.path().join("two");
    fs::create_dir(&one).unwrap();
    fs::create_dir(&two).unwrap();
    let paths = [one.clone(), two.clone()];
    let bad = one.join("acme");
    let program = one.join("second");
    fs::write(&bad, "private").unwrap();
    fs::set_permissions(&bad, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(&program, "#!/bin/sh\ntouch \"$0-ran\"\n").unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
    symlink("missing", one.join("broken")).unwrap();
    symlink("cycle", one.join("cycle")).unwrap();
    assert_eq!(locate(["cycle"], &paths), Err(Unavailable::Unverified));
    for name in ["acme", "broken"] {
        assert_eq!(locate([name], &paths), Err(Unavailable::NotExecutable));
    }
    assert_eq!(locate(["acme", "second"], &paths), Ok(program.clone()));
    let preferred = two.join("acme");
    symlink(&program, &preferred).unwrap();
    assert_eq!(locate(["acme", "second"], &paths), Ok(preferred.clone()));
    let custom = Host {
        id: "acme".into(),
        label: "Acme".into(),
        executables: vec!["acme".into(), "second".into()],
        project: Ok(Destination {
            file: one.join("servers.json"),
            format: Format::Json,
            keys: vec!["tools".into()],
        }),
        user: Err("Project only".into()),
    };
    let catalog = Catalog::new("revision", [custom]).unwrap();
    assert_eq!(catalog.probes(&paths).next().unwrap().1, Ok(preferred));
    assert!(catalog.discover(&paths).next().unwrap().1);
    assert!(!one.join("second-ran").exists());
    assert!(!two.join("acme-ran").exists());
}
