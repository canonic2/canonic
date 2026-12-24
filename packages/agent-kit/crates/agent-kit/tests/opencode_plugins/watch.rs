use canonic_agent_kit::opencode::{
    config::watch::Watch,
    definitions::Invalid,
    plugins::{
        Parts,
        watch::{DEBOUNCE, Directory, Plan, Reload, Target, ordered},
    },
    policy::Source,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

fn base() -> &'static Path {
    Path::new(if cfg!(windows) {
        "C:/project"
    } else {
        "/project"
    })
}

#[test]
fn a_nested_checkout_shadows_only_matching_relative_targets_after_filtering() {
    let outer = base();
    let checkout = outer.join("branches/topic");
    let root = outer.join(".opencode");
    let inner = checkout.join(".opencode");
    let a = root.join("plugin/script.js");
    let b = root.join("plugins/script.js");
    let c = root.join("plugins/tools");
    let inner_a = inner.join("plugin/script.js");
    let rejected = inner.join("plugins/tools");
    let dirs = [
        Directory {
            origin: Source::Hidden(0),
            config: &root,
            entries: &[(&c, true), (&b, false), (&a, false)],
        },
        Directory {
            origin: Source::Hidden(1),
            config: &inner,
            entries: &[(&inner_a, false), (&rejected, false)],
        },
    ];
    let names = |git| {
        ordered(&dirs, git)
            .into_iter()
            .map(|(_, file)| file)
            .collect::<Vec<_>>()
    };
    assert_eq!(names(Some((outer, &checkout))), [b.as_path(), &c, &inner_a]);
    assert_eq!(names(None), [a.as_path(), &b, &c, &inner_a]);
    assert_eq!(names(Some((&checkout, outer))), names(None));
}

#[test]
fn watch_only_relevant_directories_and_missing_targets() {
    let config = base().join(".opencode");
    let inside = config.join("plugin/tools");
    let external = base().join("team/plugin");
    let missing = base().join("team/next");
    let plan = Plan::new(
        &[&config],
        &[
            Target::Directory(&inside),
            Target::Directory(&external),
            Target::Missing(&missing),
            Target::Directory(&external),
        ],
    )
    .unwrap();
    assert_eq!(plan.subscriptions().len(), 2);
    assert!(
        plan.subscriptions()
            .contains(&Watch::Directory(external.clone()))
    );
    for path in [
        inside.join("server.ts"),
        config.join("plugins/new"),
        external.join("src/module.ts"),
        missing,
    ] {
        assert!(plan.contains(&path));
    }
    assert!(!plan.contains(&config.join("opencode.json")));
    assert!(!plan.contains(&external.join("../other")));
    assert!(!plan.contains(&base().join("team/next.js")));
    assert!(Plan::new(&[], &[Target::Missing(Path::new("relative"))]).is_err());
}

#[test]
fn superseded_or_unrelated_scans_cannot_resume_dispatch() {
    let at = Duration::from_millis;
    let mut reload = Reload::default();
    let mut other = Reload::default();
    assert!(reload.deadline().is_none());
    for t in [5, 14, 10] {
        reload.notify(at(t), DEBOUNCE);
    }
    assert!(reload.scan(at(113)).is_none());
    let scan = reload.scan(at(114)).unwrap();
    other.notify(at(14), DEBOUNCE);
    assert!(!other.accept(&scan));
    let last = reload.scan(at(115)).unwrap();
    reload.notify(at(116), DEBOUNCE);
    assert!(!reload.accept(&last));
    assert_eq!(reload.deadline(), Some(at(216)));
    let next = reload.scan(at(216)).unwrap();
    let duplicate = reload.scan(at(216)).unwrap();
    assert!(reload.accept(&next));
    assert!(!reload.accept(&duplicate));
    assert!(reload.deadline().is_none());
}

#[test]
fn server_hint_checks_boundaries_before_metadata() {
    let package = base().join("panel");
    let mut parts = Parts {
        server: Some(package.join("index.js")),
        rpc: Some(package.join("rpc.ts")),
    };
    let mut visited = Vec::new();
    let latest = parts
        .modified(&package, |path| {
            visited.push(path.to_owned());
            Ok(match path.file_name().unwrap().to_str().unwrap() {
                "index.js" => Some(10),
                "rpc.ts" => Some(17),
                "package.json" => Some(13),
                _ => panic!("unexpected metadata read"),
            })
        })
        .unwrap();
    assert_eq!(latest, 17);
    assert_eq!(visited.len(), 3);
    assert!(parts.modified(&package, |_| Err(Invalid)).is_err());
    for path in [
        PathBuf::from("relative"),
        package.join("../outside"),
        base().join("outside"),
    ] {
        parts.server = Some(path);
        assert!(
            parts
                .modified(&package, |_| panic!("unapproved access"))
                .is_err()
        );
    }
}
