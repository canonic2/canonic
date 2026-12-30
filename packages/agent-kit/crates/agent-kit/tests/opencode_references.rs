#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::{
    config::{Layer, Settings},
    definitions::Invalid,
    policy::Source,
    references::{
        Directory, Reference, Remote,
        cache::{Cache, DAILY},
    },
};
use serde_json::json;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

fn path(suffix: &str) -> PathBuf {
    Path::new(if cfg!(windows) { "C:/" } else { "/" }).join(suffix)
}

#[test]
fn alias_override_replaces_repository_settings_and_preserves_the_declaring_directory() {
    let base = Layer::parse(
        Source::Global,
        &json!({"references":{
            "guide":{"repository":"demo/docs","branch":"v1","hidden":true},
            "shared":"./shared","home":"~/docs","invalid name":"bad"
        }})
        .to_string(),
    )
    .unwrap();
    let project = Layer::parse(
        Source::Hidden(0),
        &json!({"references":{
            "guide":{"path":"dir","description":"read the guide","hidden":true}
        }})
        .to_string(),
    )
    .unwrap();
    let settings = Settings::resolve([project, base]).unwrap();
    let home = path("home");
    let mut refs: BTreeMap<_, _> = settings
        .references(Some(&home), |source| {
            Ok(if source == Source::Global {
                path("config")
            } else {
                path("work/.opencode")
            })
        })
        .collect();
    assert!(refs.remove("invalid name").unwrap().is_err());
    for (name, suffix) in [
        ("guide", "work/.opencode/dir"),
        ("shared", "config/shared"),
        ("home", "home/docs"),
    ] {
        let item = refs.remove(name).unwrap().unwrap();
        let Directory::Local(proposed) = &item.source else {
            panic!("expected local");
        };
        assert_eq!(proposed, &path(suffix));
        if name == "guide" {
            let record = item.record(proposed).unwrap();
            assert_eq!(record["description"], "read the guide");
            assert!(item.hidden);
            assert_eq!(record["source"], json!({"type":"local","path":proposed}));
            assert_eq!(
                item.attach(|_| Ok(vec!["b".into(), "a".into()])).unwrap(),
                ["a", "b"]
            );
            assert!(item.attach(|_| Ok(vec!["a/b".into()])).is_err());
            assert!(item.attach(|_| Err(Invalid)).is_err());
        }
    }
}

#[test]
fn git_shorthand_ssh_and_host_paths_share_one_identity_per_branch() {
    let default = Remote::parse("demo/docs", None).unwrap();
    assert_eq!(
        default.relative_checkout(),
        Path::new("repos/github.com/demo/docs")
    );
    for name in [
        "https://github.com/demo/docs.git",
        "git@github.com:demo/docs",
        "github.com/demo/docs",
        "ssh://git@github.com/demo/docs.git",
    ] {
        let remote = Remote::parse(name, None).unwrap();
        assert_eq!(remote.identity(), default.identity());
    }
    let input = json!({"repository":"demo/docs","branch":"release/v2","description":"Docs"});
    let item = Reference::parse("team", &input, &path("base"), None).unwrap();
    let Directory::Git(remote) = &item.source else {
        panic!("expected git");
    };
    assert_ne!(remote.identity(), default.identity());
    assert_eq!(
        remote.relative_checkout(),
        Path::new("repos/github.com/demo/docs@release%2Fv2")
    );
    let record = item.record(&path("snapshot")).unwrap();
    assert_eq!(record["source"]["branch"], "release/v2");
}

#[test]
fn refuse_ambiguous_alias_transport_credentials_and_checkout_paths() {
    for spec in [
        "file:///tmp/repo",
        "-opt",
        "@",
        "https://name:secret@example.com/repo",
        "foo/../bar",
        "host.example/%2E%2e/repo",
        "x/y%2fz",
        "ext::bad",
        "git@host:../repo",
    ] {
        assert!(Remote::parse(spec, None).is_err());
    }
    for branch in ["", "--opt", "a..b", "a b", "a//b", "trailing.lock"] {
        assert!(Remote::parse("a/b", Some(branch)).is_err());
    }
    for name in ["", "a,b", "a/b", "a\\b", "a`b", "a b"] {
        assert!(Reference::parse(name, &json!("./docs"), &path("base"), None).is_err());
    }
    assert!(
        Reference::parse(
            "x",
            &json!({"path":"one","repository":"a/b"}),
            &path("base"),
            None
        )
        .is_err()
    );
}

#[test]
fn refresh_admission_survives_failure_restart_and_contention_without_replacing_readers() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let cache = Cache::new(root.clone()).unwrap();
    let first = Remote::parse("org/repo", None).unwrap();
    let alias = Remote::parse("github.com/org/repo.git", None).unwrap();
    let task = cache.begin(&first, 20, DAILY).unwrap().unwrap();
    let other = Cache::new(root.clone()).unwrap();
    assert!(other.begin(&alias, 20, 0).is_err());
    assert!(other.current(&alias).unwrap().is_none());
    std::fs::create_dir(task.destination()).unwrap();
    let one = task.publish(|_, _| Ok("one".into())).unwrap();
    let failed = other.begin(&alias, 20 + DAILY, DAILY).unwrap().unwrap();
    std::fs::create_dir(failed.destination()).unwrap();
    assert_eq!(cache.current(&first).unwrap().unwrap().path, one.path);
    assert!(failed.publish(|_, _| Err(Invalid)).is_err());
    let reopened = Cache::new(root).unwrap();
    assert!(
        reopened
            .begin(&first, 20 + DAILY + 30, DAILY)
            .unwrap()
            .is_none()
    );
    assert_eq!(reopened.current(&first).unwrap().unwrap().revision, "one");
    let second = reopened
        .begin(&first, 20 + 2 * DAILY, DAILY)
        .unwrap()
        .unwrap();
    std::fs::create_dir(second.destination()).unwrap();
    let two = second.publish(|_, _| Ok("two".into())).unwrap();
    assert_ne!(one.path, two.path);
    assert!(one.path.is_dir());
    assert_eq!(other.current(&alias).unwrap().unwrap().revision, "two");
}
