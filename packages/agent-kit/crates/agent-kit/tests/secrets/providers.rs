use super::{Delivery, Error, Request, Secret, Status, owner, value};
use canonic_agent_kit::dispatch::secrets::{
    onepassword::{Response, read, valid},
    provider::{Cache, Driver, Mode, Reference},
};
use std::{
    fs,
    time::{Duration, Instant},
};

struct Provider {
    revision: Option<u64>,
    locked: bool,
    reads: Vec<Vec<String>>,
}

impl Driver for Provider {
    fn revision(&self, key: &Reference) -> Option<u64> {
        if key.provider() == "disabled" {
            None
        } else {
            self.revision
        }
    }

    fn read(&mut self, provider: &str, revision: u64, paths: &[&str]) -> Vec<Option<Secret>> {
        self.reads
            .push(paths.iter().map(|p| (*p).to_owned()).collect());
        paths
            .iter()
            .map(|path| (!self.locked).then(|| value(&format!("{provider}-{revision}-{path}"))))
            .collect()
    }
}

fn provider() -> Provider {
    Provider {
        revision: Some(1),
        locked: false,
        reads: vec![],
    }
}

#[test]
fn distinct_reads_are_grouped_and_reassembled_and_reconfiguration_drops_old_answers() {
    let mut backend = provider();
    let mut cache = Cache::default();
    let a = Reference::new("1st", "first").unwrap();
    let b = Reference::new("1st", "second").unwrap();
    let other = Reference::new("2nd", "first").unwrap();
    let denied = Reference::new("disabled", "hidden").unwrap();
    let keys = [b.clone(), other, a.clone(), b, denied];
    assert!(matches!(
        cache.read(&mut backend, &keys, Mode::Reuse, 3),
        Err(Error::Limit)
    ));
    assert_eq!(backend.reads.len(), 0);
    for _ in 0..2 {
        let results = cache.read(&mut backend, &keys, Mode::Reuse, 4).unwrap();
        assert_eq!(
            results
                .into_iter()
                .map(|s| s.map(Secret::expose))
                .collect::<Vec<_>>(),
            [
                Some("1st-1-second"),
                Some("2nd-1-first"),
                Some("1st-1-first"),
                Some("1st-1-second"),
                None
            ]
        );
    }
    assert_eq!(backend.reads, [vec!["second", "first"], vec!["first"]]);
    backend.revision = Some(2);
    let latest = cache.read(&mut backend, &keys, Mode::Reuse, 4).unwrap();
    assert_eq!(latest[2].unwrap().expose(), "1st-2-first");
    assert_eq!(backend.reads.len(), 4);
    backend.revision = None;
    assert!(
        cache
            .read(&mut backend, &keys, Mode::Reuse, 4)
            .unwrap()
            .iter()
            .all(Option::is_none)
    );
    assert_eq!(backend.reads.len(), 4);
}

#[test]
fn failed_probes_do_not_erase_a_valid_config_and_answers_bypass_stale_failures() {
    let mut cache = Cache::default();
    let mut backend = provider();
    let key = Reference::new("demo", "placeholder").unwrap();
    let keys = std::slice::from_ref(&key);
    assert!(cache.read(&mut backend, keys, Mode::Reuse, 1).unwrap()[0].is_some());
    backend.locked = true;
    assert!(cache.read(&mut backend, keys, Mode::Probe, 1).unwrap()[0].is_none());
    assert!(cache.read(&mut backend, keys, Mode::Reuse, 1).unwrap()[0].is_some());
    cache.invalidate(keys);
    assert!(cache.read(&mut backend, keys, Mode::Reuse, 1).unwrap()[0].is_none());
    let user = owner();
    let mut card = Request::open(user.clone(), vec![], Delivery::Private, 100).unwrap();
    assert_eq!(
        card.answer_reference(&key, &mut backend, 50, || (user.clone(), 1)),
        Err(Error::Provider)
    );
    assert_eq!(card.status(1), Status::Pending);
    backend.locked = false;
    assert!(cache.read(&mut backend, keys, Mode::Reuse, 1).unwrap()[0].is_none());
    card.answer_reference(&key, &mut backend, 50, || (user.clone(), 3))
        .unwrap();
    assert_eq!(
        card.answer_reference(&key, &mut backend, 50, || (user.clone(), 4)),
        Err(Error::Unavailable)
    );
    assert_eq!(backend.reads.len(), 5);
    cache.clear();
    assert!(cache.read(&mut backend, keys, Mode::Reuse, 1).unwrap()[0].is_some());
    assert_eq!(backend.reads.len(), 6);
}

const PATHS: [&str; 2] = [
    "op://Examples/Demo/Name",
    "op://Examples/Other/Fields/Value?attribute=value",
];

#[test]
fn a_run_that_stops_during_unlock_receives_nothing() {
    let mut backend = provider();
    let key = Reference::new("demo", "placeholder").unwrap();
    let mut card = Request::open(owner(), vec![], Delivery::Private, 90).unwrap();
    let mut calls = 0;
    let reply = card.answer_reference(&key, &mut backend, 60, || {
        let mut user = owner();
        calls += 1;
        if calls > 1 {
            user.run.phase = super::Phase::Terminal;
        }
        (user, calls)
    });
    assert_eq!(reply, Err(Error::Unavailable));
    assert_eq!(backend.reads.len(), 1);
    assert_eq!(card.status(3), Status::Pending);
    assert!(card.consume(&owner(), 3).is_err());
}

#[test]
fn injection_templates_are_private_and_a_malformed_batch_never_shifts_values() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let mut calls = 0;
    let answers = read("work.example.com", &PATHS, &root, until, |call| {
        calls += 1;
        assert_eq!(call.deadline, until);
        assert_eq!(call.args[0], "--cache=false");
        assert_eq!(call.args[2], "--account=work.example.com");
        if calls == 1 {
            assert_eq!(call.args[1], "inject");
            let template = fs::read_to_string(&call.args[4]).expect("private template");
            for path in PATHS {
                assert!(template.contains(path));
            }
            return Response::Success("incorrect framing".into());
        }
        assert_eq!(call.args[1], "read");
        assert_eq!(call.args[4], PATHS[calls - 2]);
        if calls == 2 {
            Response::Failed
        } else {
            Response::Success("  Example \n".into())
        }
    })
    .unwrap();
    assert_eq!(calls, 3);
    assert!(answers[0].is_none());
    assert_eq!(answers[1].as_ref().unwrap().expose(), "  Example \n");
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn a_complete_batch_preserves_line_breaks_and_a_timeout_never_retries() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let until = Instant::now() + Duration::from_secs(30);
    let answers = read("demo", &PATHS, &root, until, |call| {
        assert_eq!(call.args[1], "inject");
        let template = fs::read_to_string(&call.args[4]).expect("private template");
        let mut output = template;
        for (path, text) in PATHS.iter().zip([" \n", "test\nvalue "]) {
            output = output.replace(&format!("{{{{ {path} }}}}"), text);
        }
        Response::Success(output)
    })
    .unwrap();
    assert!(answers[0].is_none());
    assert_eq!(answers[1].as_ref().unwrap().expose(), "test\nvalue ");
    let mut calls = 0;
    assert!(matches!(
        read("demo", &PATHS, &root, until, |_| {
            calls += 1;
            Response::Timeout
        }),
        Err(Error::Provider)
    ));
    assert_eq!(calls, 1);
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
}

#[test]
fn invalid_vault_metadata_never_invokes_the_host() {
    for text in [
        "op://a/b",
        "op://a/b/c\n",
        "op://v/item/{{name}}",
        "op://a/b/c?bad=a b",
        "op://not/a/path/with/extra",
        "op://a/ b/c",
        "op://a/b/c?x=a&z=b",
    ] {
        assert!(!valid(text));
    }
    assert!(valid("op://Work vault/Test Item/Example"));
    assert!(Reference::new("x", "a\nb").is_err());
    assert!(Reference::new("-driver", "example").is_err());
    let dir = tempfile::tempdir().unwrap();
    for (account, path) in [("--account=a", PATHS[0]), ("example", "op://a/b/{{user}}")] {
        assert!(matches!(
            read(account, &[path], dir.path(), Instant::now(), |_| panic!(
                "invalid read"
            )),
            Err(Error::Invalid)
        ));
    }
}
