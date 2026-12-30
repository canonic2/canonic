#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    definitions::Invalid,
    plugins::{
        Parts,
        manager::{Lookup, Packages, Release},
        package::{Range, Reference, Target, Updates},
    },
};
use serde_json::json;
use std::{collections::BTreeSet, path::Path};

#[test]
fn exports_resolve_each_part_inside_approved_files_and_honor_host_conditions() {
    let root = Path::new(if cfg!(windows) {
        "C:/plugin"
    } else {
        "/plugin"
    });
    let files = BTreeSet::from(["module.js", "rpc.ts", "index.ts"].map(|name| root.join(name)));
    let mut package = json!({"name":"@example/pkg","exports":{
        ".":"./index.ts","./server":{"types":"./types.d.ts","import":"./module.js","default":"./index.ts"},
        "./rpc":"./rpc.ts"
    }});
    let parts = Parts::exported(root, &package, &files, &["import"]).unwrap();
    assert_eq!(parts.server, Some(root.join("module.js")));
    assert_eq!(parts.rpc, Some(root.join("rpc.ts")));
    let default = Parts::exported(root, &package, &files, &[]).unwrap();
    assert_eq!(default.server, Some(root.join("index.ts")));
    for path in [
        "../outside.js",
        "./missing.ts",
        "./sub/../index.ts",
        "./node_modules/file.ts",
        "./%2e%2e/secret.js",
    ] {
        package["exports"]["./server"] = json!(path);
        assert!(Parts::exported(root, &package, &files, &[]).is_err());
    }
    package["exports"] = json!({"./rpc":"./rpc.ts"});
    assert!(
        Parts::exported(root, &package, &files, &[])
            .unwrap()
            .server
            .is_none()
    );
}

#[test]
fn git_install_names_remain_distinct_from_repository_authority() {
    let (name, source) =
        Target::named_git("@org/notes@git+https://example.com/a/repo.git#main").unwrap();
    assert_eq!(name, "@org/notes");
    let Target::Git { repository, .. } = source else {
        panic!("expected Git")
    };
    assert_eq!(repository.url(), "https://example.com/a/repo.git");
    assert_eq!(repository.branch(), Some("main"));
    for spec in [
        "@git+https://example.com/notes",
        "notes@latest@git+https://example.com/notes",
        "notes@git+file:///local",
        "other/name@git+https://example.com/notes",
        "notes@git+https://token@example.com/notes",
        "notes@git+https://example.com/notes#main::path:../dir",
    ] {
        assert!(Target::named_git(spec).is_err());
    }
}

#[test]
fn selectors_distinguish_exact_pins_from_channels_branches_and_ranges() {
    let hash = "abcde".repeat(8);
    for target in [
        "acme@1.2.3",
        "@org/plugin@2.1.1-rc.3",
        &format!("github:org/plugin#{hash}"),
    ] {
        assert!(Target::parse(target).unwrap().pinned());
    }
    for target in [
        "acme",
        "@org/plugin",
        "acme@latest",
        "plugin@^1.4.0",
        "acme@next",
        "org/plug",
        "github:org/plug#v1.0.0",
        "git+ssh://git@example.com/org/plugin.git#main",
    ] {
        assert!(!Target::parse(target).unwrap().pinned());
    }
    let Target::Git {
        repository,
        directory,
    } = Target::parse("github:org/plugins#main::path:packages/review").unwrap()
    else {
        panic!("Git expected")
    };
    assert_eq!(repository.url(), "https://github.com/org/plugins");
    assert_eq!(repository.branch(), Some("main"));
    assert_eq!(directory, Some("packages/review"));
    for raw in [
        "-pkg",
        "@org/",
        "foo@",
        "../local",
        "file:///local",
        "pkg@npm:other",
        "https://example.com/team/pkg.tgz",
        "github:org/plugin#main::path:../other",
        "git+https://token@example.com/private",
    ] {
        assert!(Target::parse(raw).is_err(), "{raw}");
    }
}

fn release(revision: &str, byte: &str) -> Release {
    Release {
        source: "demo".into(),
        revision: revision.into(),
        digest: byte.repeat(64),
    }
}

#[test]
fn updates_distinguish_explicit_checks_from_startup_and_daily_refresh() {
    use std::time::Duration;
    for (name, expected) in [
        ("demo", Updates::Manual),
        ("demo@next", Updates::Manual),
        ("demo@latest", Updates::Automatic),
        ("demo@^1.4.0", Updates::Automatic),
        ("demo@>=1.4.0 <2", Updates::Automatic),
        ("demo@1.4.0", Updates::Pinned),
        ("github:org/plugin", Updates::Manual),
        ("github:org/plugin#semver:~1.2", Updates::Automatic),
    ] {
        let target = Target::parse(name).expect("target");
        assert_eq!(
            target
                .updates(|_| panic!("unexpected lookup"))
                .expect("tracking"),
            expected
        );
    }
    let name = Target::parse("github:org/plugin#stable").expect("repository");
    assert_eq!(
        name.updates(|_| Ok(Reference::Tag)).expect("tag"),
        Updates::Manual
    );
    let branch = name
        .updates(|repo| {
            assert_eq!(repo.branch(), Some("stable"));
            Ok(Reference::Branch)
        })
        .expect("branch");
    assert!(branch.due(None));
    assert!(!branch.due(Some(Duration::from_secs(86_399))));
    assert!(branch.due(Some(Duration::from_hours(24))));
    assert!(!Updates::Manual.due(None));
    assert!(!Updates::Pinned.due(Some(Duration::MAX)));
    assert!(name.updates(|_| Err(Invalid)).is_err());
}

#[test]
fn npm_comparator_sets_filter_candidates_before_proposals_or_restore() {
    for (range, expected) in [
        ("^1.2.0", "1.9.0"),
        ("1.x", "1.9.0"),
        ("1.2", "1.2.7"),
        ("~1.2.0", "1.2.7"),
        (">=1.2.0 <2", "1.9.0"),
        ("1.2.0 - 1.2", "1.2.7"),
        ("^0.2.1", "0.2.4"),
        ("0.2.x || 2.0.0", "v2.0.0"),
        (">=2.0.0-rc.1 <2.0.0", "2.0.0-rc.2"),
    ] {
        let versions = [
            "0.2.4",
            "0.3.0",
            "1.9.0",
            "v2.0.0",
            "1.2.7",
            "2.0.0-rc.2",
            "bad",
        ];
        let versions = Range::parse(range).expect("range").latest(versions);
        assert_eq!(versions, Some(expected), "{range}");
    }
    for bad in ["", "1 || ", "1.2.3 | 2", "1.x.2", ">=1, <2", "next"] {
        assert!(Range::parse(bad).is_err(), "{bad}");
    }
    let mut packages = Packages::new("profile".into()).expect("catalog");
    let name = "demo@>=1.2.0 <2";
    for bad in ["1.0.0", "1.9.0-rc.1", "2.0.0"] {
        assert!(packages.consider(name, release(bad, "a")).is_err());
    }
    let update = packages
        .consider(name, release("1.2.9", "a"))
        .expect("candidate")
        .expect("install");
    packages.publish(update, |_| Ok(())).expect("publish");
    let mut snapshot = packages.snapshot().expect("snapshot");
    snapshot["packages"][name]["active"]["revision"] = json!("2.0.0");
    assert!(Packages::restore("profile", snapshot).is_err());
}

#[test]
fn git_semver_uses_a_verified_tag_and_keeps_the_subdirectory() {
    let name = "github:org/plugins#semver:^1.2.0::path:packages/reader";
    let Target::GitRange {
        repository,
        selector,
        directory,
    } = Target::parse(name).expect("range target")
    else {
        panic!("missing range");
    };
    assert_eq!(repository.branch(), None);
    assert_eq!(directory, Some("packages/reader"));
    assert_eq!(selector, "^1.2.0");
    let candidate = Release {
        source: repository.url().to_owned(),
        revision: "a".repeat(40),
        digest: "b".repeat(64),
    };
    let mut packages = Packages::new("profile".into()).expect("catalog");
    assert!(packages.consider(name, candidate.clone()).is_err());
    assert!(
        packages
            .consider_tag(name, "v2.0.0", candidate.clone())
            .is_err()
    );
    let proposal = packages
        .consider_tag(name, "v1.5.0", candidate)
        .expect("tag")
        .expect("change");
    packages.publish(proposal, |_| Ok(())).expect("commit");
    assert!(matches!(packages.lookup(name), Ok(Lookup::Check(_))));
}

#[test]
fn checking_and_failed_updates_leave_the_last_known_release_usable() {
    let mut packages = Packages::new("profile".into()).unwrap();
    let name = "demo@next";
    assert!(matches!(packages.lookup(name).unwrap(), Lookup::Install));
    let install = packages
        .consider(name, release("1.0.0", "a"))
        .unwrap()
        .unwrap();
    assert_eq!(install.target(), name);
    assert_eq!(install.replacement().unwrap().revision, "1.0.0");
    packages.publish(install, |_| Ok(())).unwrap();
    let stale = packages.remove(name).unwrap();
    let plan = packages
        .consider(name, release("2.0.0", "b"))
        .unwrap()
        .unwrap();
    let snapshot = packages.snapshot().unwrap();
    assert!(
        matches!(packages.lookup(name).unwrap(),Lookup::Check(current) if current.revision=="1.0.0")
    );
    assert!(packages.publish(plan, |_| Err(Invalid)).is_err());
    assert_eq!(snapshot, packages.snapshot().unwrap());
    assert!(packages.consider(name, release("1.0.0", "b")).is_err());
    let plan = packages
        .consider(name, release("2.0.0", "b"))
        .unwrap()
        .unwrap();
    packages.publish(plan, |_| Ok(())).unwrap();
    assert!(
        packages
            .publish(stale, |_| panic!("stale proposal"))
            .is_err()
    );
    let snapshot = packages.snapshot().unwrap();
    assert!(Packages::restore("other", snapshot.clone()).is_err());
    let mut restored = Packages::restore("profile", snapshot).unwrap();
    let rollback = restored.rollback(name).unwrap();
    restored.publish(rollback, |_| Ok(())).unwrap();
    assert_eq!(restored.list().next().unwrap().1.revision, "1.0.0");
    let remove = restored.remove(name).unwrap();
    restored.publish(remove, |_| Ok(())).unwrap();
    assert_eq!(restored.list().count(), 0);
    let pinned = "demo@1.2.3";
    assert!(restored.consider(pinned, release("2.0.0", "b")).is_err());
    let install = restored
        .consider(pinned, release("1.2.3", "c"))
        .unwrap()
        .unwrap();
    restored.publish(install, |_| Ok(())).unwrap();
    assert!(matches!(
        restored.lookup(pinned).unwrap(),
        Lookup::Pinned(_)
    ));
}
