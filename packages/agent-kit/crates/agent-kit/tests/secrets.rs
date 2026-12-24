//! Only synthetic values. No credential manager or agent account is opened.
#![cfg(feature = "relay")]

#[path = "secrets/providers.rs"]
mod providers;

use canonic_agent_kit::dispatch::{
    runs::{Phase, Run, Source, restart},
    secrets::{Answer, Delivery, Error, Field, Files, Owner, Request, Secret, Status, Values},
};
use std::{collections::BTreeMap, fs};

fn owner() -> Owner {
    Owner {
        project: "acme".into(),
        thread: "thread".repeat(200),
        item: "request".into(),
        run: Run {
            ordinal: 7,
            session: 10,
            source: Source::Task(4),
            phase: Phase::Waiting,
        },
    }
}

fn value(s: &str) -> Secret {
    Secret::new(s.into()).expect("synthetic input")
}

fn save() -> Answer {
    Answer::Save(Values::Single(value("  example only\n")))
}

#[test]
fn one_authorized_run_can_consume_a_private_answer_once_and_never_as_a_file() {
    let binding = owner();
    let mut card = Request::open(binding.clone(), vec![], Delivery::Private, 60).unwrap();
    assert_eq!(card.restart(3), Some(restart::Secret::Pending { run: 7 }));
    let mut other = binding.clone();
    other.project = "foreign".into();
    let mut stopped = binding.clone();
    stopped.run.phase = Phase::Terminal;
    let mut changed = binding.clone();
    changed.run.session += 1;
    for wrong in [&other, &stopped, &changed] {
        assert_eq!(card.answer(wrong, 4, 100, save()), Err(Error::Unavailable));
    }
    assert_eq!(card.answer(&binding, 5, 100, save()), Ok(Status::Saved));
    assert_eq!(
        card.answer(&binding, 5, 100, Answer::Decline),
        Err(Error::Unavailable)
    );
    assert!(card.restart(6).is_none());
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    assert!(card.files(&binding, 7, &root).is_err());
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    assert!(card.consume(&other, 8).is_err());
    assert!(card.consume(&stopped, 8).is_err());
    let Values::Single(secret) = card.consume(&binding, 9).unwrap() else {
        panic!("wrong shape")
    };
    assert_eq!(secret.expose(), "  example only\n");
    assert!(card.consume(&binding, 9).is_err());
    assert_eq!(card.status(100), Status::Consumed);
}

#[test]
fn expiry_decline_and_cancellation_are_terminal() {
    let user = owner();
    let open =
        || Request::open(user.clone(), vec![], Delivery::Private, 60).expect("pending question");
    let mut late = open();
    assert_eq!(late.answer(&user, 60, 120, save()), Err(Error::Unavailable));
    assert_eq!(late.status(60), Status::Expired);
    let mut timed = open();
    timed.answer(&user, 3, 9, save()).unwrap();
    assert!(timed.consume(&user, 9).is_err());
    assert_eq!(timed.status(10), Status::Expired);
    let mut cancelled = open();
    cancelled.answer(&user, 5, 100, save()).unwrap();
    cancelled.cancel(20);
    assert_eq!(
        cancelled.restart(21),
        Some(restart::Secret::Cancelled { run: 7, at: 20 })
    );
    assert!(cancelled.consume(&user, 22).is_err());
    let mut declined = open();
    assert_eq!(
        declined.answer(&user, 4, 0, Answer::Decline),
        Ok(Status::Declined)
    );
    assert!(declined.answer(&user, 5, 100, save()).is_err());
    assert!(declined.consume(&user, 6).is_err());
}

#[test]
fn file_requests_check_the_whole_answer_and_retain_it_on_failed_delivery() {
    let binding = owner();
    let fields = vec![
        Field {
            name: "key".into(),
            optional: false,
        },
        Field {
            name: "account".into(),
            optional: true,
        },
        Field {
            name: "extra".into(),
            optional: true,
        },
    ];
    let mut card = Request::open(binding.clone(), fields, Delivery::Files, 60).unwrap();
    let answer = |names: &[&str]| {
        Answer::Save(Values::Fields(
            names
                .iter()
                .map(|k| ((*k).into(), value(&format!("test-{k}"))))
                .collect::<BTreeMap<_, _>>(),
        ))
    };
    for bad in [
        save(),
        answer(&[]),
        answer(&["extra"]),
        answer(&["key", "unknown"]),
    ] {
        assert_eq!(card.answer(&binding, 5, 120, bad), Err(Error::Fields));
        assert_eq!(card.status(5), Status::Pending);
    }
    card.answer(&binding, 7, 120, answer(&["account", "key"]))
        .unwrap();
    assert!(card.consume(&binding, 8).is_err());
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    assert!(card.files(&binding, 8, &root.join("missing")).is_err());
    assert_eq!(card.status(9), Status::Saved);
    let files = card.files(&binding, 10, &root).unwrap();
    let paths = files.paths().unwrap();
    assert_eq!(paths.len(), 2);
    for (key, path) in &paths {
        let name = key.as_deref().unwrap();
        assert_eq!(fs::read_to_string(path).unwrap(), format!("test-{name}"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
    }
    assert!(card.files(&binding, 11, &root).is_err());
    drop(files);
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn pasted_values_are_independent_and_private_cleanup_respects_a_new_writer() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let one = Files::pasted(&root, value("synthetic")).unwrap();
    let two = Files::pasted(&root, value("other")).unwrap();
    let path = one.paths().unwrap().remove(&None).unwrap();
    assert_ne!(path, two.paths().unwrap()[&None]);
    fs::write(&path, "replacement").unwrap();
    assert!(one.paths().is_err());
    drop(one);
    assert_eq!(fs::read_to_string(path).unwrap(), "replacement");
    assert!(Files::pasted(&root, value(&"🐋".repeat(2049))).is_err());
}
