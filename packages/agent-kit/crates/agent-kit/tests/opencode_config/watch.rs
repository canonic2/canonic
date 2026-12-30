use super::{Settings, Source, json, layer};
use canonic_agent_kit::opencode::config::watch::{Inputs, Live, Match, Root, Watch};
use std::path::Path;

fn settings() -> Settings {
    Settings::resolve([layer(Source::Project(0), &json!({"model":"local"}))]).expect("settings")
}

fn direct(file: &Path) -> Inputs {
    Inputs::plan(&[], &[file.to_owned()], &[], Match::Exact, |_| panic!()).expect("file watch")
}

#[test]
fn watches_group_parent_names_and_only_notify_for_declared_inputs() {
    let project = std::env::temp_dir().join("repo");
    let hidden = project.join(".opencode");
    let file = project.join("AGENTS.md");
    let roots = [Root {
        directory: &hidden,
        present: false,
        replaceable: true,
    }];
    let folded = Inputs::plan(
        &roots,
        &[file.clone(), file.clone()],
        &[],
        Match::Folded,
        |_| panic!(),
    )
    .unwrap();
    assert_eq!(folded.watches().len(), 1);
    assert!(folded.watches().contains(&Watch::Entries {
        parent: project.clone(),
        names: [".opencode".into(), "AGENTS.md".into()].into()
    }));
    assert!(folded.contains(&hidden).unwrap());
    assert!(folded.contains(&hidden.join("OpenCode.JsonC")).unwrap());
    assert!(folded.contains(&project.join("agents.md")).unwrap());
    assert!(!direct(&file).contains(&project.join("agents.md")).unwrap());
    assert!(!folded.contains(&hidden.join("other.json")).unwrap());
    assert!(folded.contains(&hidden.join("../AGENTS.md")).is_err());
    assert!(
        Inputs::plan(&[], &[], &[file], Match::Exact, |_| Ok(Some(
            "relative".into()
        )))
        .is_err()
    );
}

#[test]
fn new_inputs_in_flight_prevent_late_publication_and_invalid_events_retire_settings() {
    let mut live = Live::default();
    let file = std::env::temp_dir().join("source");
    let next = std::env::temp_dir().join("other");
    let token = live.begin();
    let first = live.publish(token, direct(&file), settings()).unwrap();
    assert!(live.change(&next).unwrap().is_none());
    assert!(first.current());
    let late = live.change(&file).unwrap().unwrap();
    assert!(!first.current());
    assert!(live.settings().is_none());
    assert!(live.inputs().unwrap().contains(&file).unwrap());
    let current = live.change(&next).unwrap().unwrap();
    assert!(live.publish(late, direct(&file), settings()).is_err());
    let foreign = Live::default().begin();
    assert!(live.publish(foreign, direct(&file), settings()).is_err());
    let revision = live.publish(current, direct(&next), settings()).unwrap();
    assert!(!revision.same(&first));
    assert!(revision.same(&live.revision().unwrap()));
    assert!(live.change(&file).unwrap().is_none());
    assert!(live.change(Path::new("relative")).is_err());
    assert!(!revision.current());
    assert!(live.revision().is_none());
}

#[cfg(unix)]
#[test]
fn external_link_targets_refresh_on_replacement_without_watching_whole_parent() {
    use super::Invalid;
    use std::{fs, os::unix::fs::symlink};
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let source = root.join("config");
    fs::create_dir(&source).unwrap();
    let link = source.join("instructions");
    let old = root.join("first");
    let new = root.join("second");
    fs::write(&old, "a").unwrap();
    fs::write(&new, "b").unwrap();
    symlink(&old, &link).unwrap();
    let scan = || {
        let mut reads = 0;
        let sources = Inputs::plan(
            &[Root {
                directory: &source,
                present: true,
                replaceable: true,
            }],
            &[],
            &[link.clone(), link.clone()],
            Match::Exact,
            |path| {
                reads += 1;
                path.canonicalize().map(Some).map_err(|_| Invalid)
            },
        )
        .expect("real paths");
        assert_eq!(reads, 1);
        sources
    };
    let mut live = Live::default();
    let first = live.begin();
    live.publish(first, scan(), settings()).unwrap();
    let seen = live.inputs().unwrap();
    assert_eq!(seen.watches().len(), 2);
    assert!(seen.watches().contains(&Watch::Directory(source.clone())));
    assert!(seen.watches().contains(&Watch::Entries {
        parent: root.clone(),
        names: ["config".into(), "first".into()].into()
    }));
    assert!(seen.contains(&old).unwrap());
    assert!(!seen.contains(&new).unwrap());
    let replacement = source.join("replacement");
    symlink(&new, &replacement).unwrap();
    fs::rename(replacement, &link).unwrap();
    let reload = live.change(&link).unwrap().unwrap();
    live.publish(reload, scan(), settings()).unwrap();
    assert!(live.change(&old).unwrap().is_none());
    fs::write(&new, "updated").unwrap();
    assert!(live.change(&new).unwrap().is_some());
}

#[test]
fn readiness_rescan_keeps_only_the_final_subscription_and_settings() {
    use std::rc::Rc;
    let mut live = Live::default();
    let load = live.begin();
    let file = std::env::temp_dir().join("before");
    let next = std::env::temp_dir().join("after");
    let mut snapshots = [(&file, "old"), (&next, "stale"), (&next, "current")].into_iter();
    let held = Rc::new(());
    let (inputs, observed, active) = load
        .settle(
            2,
            || {
                let (path, value) = snapshots.next().expect("rescan");
                Ok((
                    direct(path),
                    Settings::resolve([layer(Source::Global, &json!({"model":value}))])?,
                ))
            },
            |_| {
                assert_eq!(Rc::strong_count(&held), 1);
                Ok(Rc::clone(&held))
            },
        )
        .unwrap();
    assert_eq!(observed.values()["model"], "current");
    assert!(inputs.contains(&next).unwrap());
    live.publish(load, inputs, observed).unwrap();
    drop(active);
    assert_eq!(Rc::strong_count(&held), 1);
    let stale = live.begin();
    let _ = live.begin();
    assert!(stale.settle::<()>(1, || panic!(), |_| panic!()).is_err());
    let token = live.begin();
    let mut files = [&file, &next].into_iter();
    assert!(
        token
            .settle(
                1,
                || Ok((direct(files.next().expect("file")), settings())),
                |_| Ok(())
            )
            .is_err()
    );
    assert!(live.settings().is_none());
}
