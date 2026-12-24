//! Guard rendering and actual child enforcement on macOS.
use canonic_agent_kit::sandbox::{Outbound, Seatbelt, Writable, bubblewrap};
use std::path::Path;

#[test]
fn path_rules_and_network_grants_are_explicit_and_escaped() {
    let roots = [std::path::PathBuf::from("/work/quoted \"dir\"")];
    let guard = Seatbelt {
        writable: vec![
            Writable::Tree(&roots[0]),
            Writable::Prefix(Path::new("/data/.test+")),
            Writable::Exact(Path::new("/dev/null")),
        ],
        outbound: Some(Outbound {
            loopback: &[4010],
            socket_trees: &roots,
            sockets: &["/var/run/syslog"],
        }),
        deny_services: &["acme.service"],
        tag: Some("acme"),
        terminal: false,
    };
    let text = guard.profile().unwrap();
    assert!(text.contains(r#"(subpath "/work/quoted \"dir\"")"#));
    assert!(text.contains(r"^/data/\.test\+"));
    assert!(text.contains(r#"(remote ip "localhost:4010")"#));
    assert!(text.contains(r#"(remote unix-socket (path-literal "/var/run/syslog"))"#));
    assert!(text.contains("(deny mach-lookup"));
    assert!(!text.contains("no-sandbox"));
    for path in ["relative", "/work/../", "/work\nbad"] {
        assert!(
            Seatbelt {
                writable: vec![Writable::Tree(Path::new(path))],
                ..Seatbelt::default()
            }
            .profile()
            .is_err()
        );
        assert!(bubblewrap(&[path.into()], false).is_err());
    }
    let args = bubblewrap(&roots, true).unwrap();
    assert_eq!(
        &args[args.len() - 5..],
        &[
            "--unshare-net",
            "--bind",
            "/work/quoted \"dir\"",
            "/work/quoted \"dir\"",
            "--"
        ]
    );
    let restricted = Seatbelt {
        outbound: Some(Outbound::default()),
        ..Seatbelt::default()
    }
    .profile()
    .unwrap();
    assert!(restricted.contains("(deny network-outbound)"));
    assert!(!restricted.contains("(allow network-outbound"));
}

#[cfg(target_os = "macos")]
#[test]
fn guard_blocks_a_sibling_file_but_allows_the_selected_tree() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let area = root.join("allowed");
    std::fs::create_dir(&area).unwrap();
    let guard = Seatbelt {
        writable: vec![Writable::Tree(&area)],
        outbound: Some(Outbound::default()),
        terminal: true,
        ..Seatbelt::default()
    };
    let mut command = guard.command(Path::new("/usr/bin/touch")).unwrap();
    let ok = area.join("one");
    let denied = root.join("two");
    let result = command
        .current_dir(&root)
        .arg(&ok)
        .arg(&denied)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(ok.is_file());
    assert!(!denied.exists());
}

#[test]
fn optional_read_exceptions_are_literal_and_scoped_to_hidden_trees() {
    let guard = Seatbelt::default();
    let trees = [Path::new("/hidden")];
    let text = guard
        .profile_hiding(&trees, &[Path::new("/hidden/bin/tool")])
        .unwrap();
    assert!(text.contains(r#"(deny file-read* (subpath "/hidden"))"#));
    assert!(text.contains(r#"(allow file-read* (literal "/hidden/bin/tool"))"#));
    for name in ["/hidden", "/hidden/secrets/../bin", "/other", "relative"] {
        assert!(guard.profile_hiding(&trees, &[Path::new(name)]).is_err());
    }
    assert_eq!(
        guard.profile().unwrap(),
        guard.profile_hiding(&[], &[]).unwrap()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn guard_denies_a_profile_read_with_an_explicit_file_exception() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let visible = root.join("visible");
    let hidden = root.join("hidden");
    std::fs::write(&visible, "allowed").unwrap();
    std::fs::write(&hidden, "private").unwrap();
    let guard = Seatbelt {
        terminal: true,
        ..Seatbelt::default()
    };
    let out = guard
        .command_hiding(Path::new("/bin/cat"), &[&root], &[&visible])
        .unwrap()
        .current_dir("/")
        .arg(visible)
        .arg(hidden)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(out.stdout, b"allowed");
}
