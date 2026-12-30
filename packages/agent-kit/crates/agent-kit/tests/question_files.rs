#![cfg(feature = "relay")]
use canonic_agent_kit::dispatch::{
    Binding,
    answers::{Answer, Error, Form, Image, Kind, Limits, Owner, Question, Upload, Verified},
    context::files::Bundle,
};

fn owner() -> Owner {
    Owner {
        binding: Binding {
            agent: "custom".into(),
            account: "local".into(),
            workspace: "acme".into(),
            environment: "remote".into(),
        },
        thread: "thread".into(),
        request: "session-7/form-1".into(),
    }
}

fn text(id: &str) -> Question {
    Question {
        id: id.into(),
        options: vec![],
        custom: true,
        required: true,
        multiple: false,
        minimum: None,
        maximum: None,
    }
}

fn upload(bytes: u64) -> Upload {
    Upload {
        name: "notes \"one\".txt".into(),
        kind: Kind::File,
        bytes,
    }
}

fn verify(_: &str, upload: &Upload, file: &Bundle) -> Option<Verified> {
    let path = &file.verify().ok()?.context;
    Some(Verified {
        path: path.to_str()?.to_owned(),
        bytes: path.metadata().ok()?.len(),
        kind: upload.kind,
        extracted: None,
    })
}

#[test]
fn separate_files_can_replace_text_and_are_retained_until_history_release() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().canonicalize().unwrap();
    let mut form = Form::new(
        owner(),
        vec![text("first"), text("second")],
        Limits::t3(false),
    )
    .unwrap();
    let a = form.begin("first", upload(3)).unwrap();
    let b = form.begin("second", upload(4)).unwrap();
    form.set("second", Answer::Text("see this".into())).unwrap();
    let file = |s: &str| Bundle::prepare(&dir, 1024, s, |_| Ok(None)).expect("staged file");
    form.finish(&b, file("beta")).unwrap();
    assert!(form.uploads("first").next().unwrap().2.is_none());
    assert!(form.uploads("second").next().unwrap().2.is_some());
    assert!(matches!(
        form.submit(|| Some(owner()), verify),
        Err(Error::Incomplete)
    ));
    form.finish(&a, file("one")).unwrap();
    assert!(matches!(form.draft("second"),Some(Answer::Text(s)) if s=="see this"));
    let receipt = form.submit(|| Some(owner()), verify).unwrap();
    assert!(form.submit(|| Some(owner()), verify).is_err());
    let files = receipt.files();
    assert_eq!(files[0].question, "first");
    let path = files[0].verified.path.clone();
    let other = &files[1].verified.path;
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "one");
    assert!(matches!(&receipt.answers()["first"],Answer::Text(s) if s.is_empty()));
    let rendered = receipt.t3().unwrap();
    assert!(
        matches!(&rendered["first"],Answer::Text(s) if s.starts_with("Attached file \"notes \\\"one\\\".txt\": ")
        && s.contains(&serde_json::to_string(&path).unwrap()) && !s.contains(&serde_json::to_string(other).unwrap()))
    );
    assert!(
        matches!(&rendered["second"],Answer::Text(s) if s.starts_with("see this\n\nAttached ") && s.contains(&serde_json::to_string(other).unwrap()))
    );
    assert!(matches!(&receipt.answers()["second"],Answer::Text(s) if s=="see this"));
    drop(receipt);
    assert!(!std::path::Path::new(&path).exists());
}

#[test]
fn changed_uploads_stale_owners_and_revocation_cannot_release_partial_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut form = Form::new(owner(), vec![text("q")], Limits::t3(false)).unwrap();
    let ticket = form.begin("q", upload(5)).unwrap();
    let bundle = Bundle::prepare(&root, 1024, "data", |_| Ok(None)).unwrap();
    let path = bundle.verify().unwrap().context.clone();
    form.finish(&ticket, bundle).unwrap();
    assert!(matches!(
        form.submit(|| Some(owner()), verify),
        Err(Error::Unavailable)
    ));
    assert!(form.remove(&ticket));
    assert!(!path.exists());
    let next = form.begin("q", upload(4)).unwrap();
    let create = || Bundle::prepare(&root, 1024, "data", |_| Ok(None)).expect("temporary file");
    assert_eq!(form.finish(&ticket, create()), Err(Error::Unavailable));
    let bundle = create();
    let current = bundle.verify().unwrap().context.clone();
    form.finish(&next, bundle).unwrap();
    assert_eq!(form.finish(&next, create()), Err(Error::Unavailable));
    let mut changed = owner();
    changed.binding.environment = "another".into();
    let mut evidence = [owner(), changed].into_iter();
    assert!(matches!(
        form.submit(|| evidence.next(), verify),
        Err(Error::Unavailable)
    ));
    std::fs::write(&current, "edit").unwrap();
    assert!(matches!(
        form.submit(|| Some(owner()), verify),
        Err(Error::Unavailable)
    ));
    form.withdraw();
    assert!(form.submit(|| Some(owner()), verify).is_err());
    assert_eq!(std::fs::read_to_string(current).unwrap(), "edit");
}

#[test]
fn incompatible_selection_bounds_are_rejected_before_collecting_drafts() {
    for (multiple, min, max) in [(true, 2, 1), (true, 1, 3), (false, 1, 1)] {
        let mut q = text("q");
        q.options = vec!["a".into(), "b".into()];
        q.multiple = multiple;
        q.minimum = Some(min);
        q.maximum = Some(max);
        assert!(Form::<()>::new(owner(), vec![q], Limits::t3(false)).is_err());
    }
}

#[test]
fn attachments_do_not_satisfy_fixed_or_minimum_choice_requirements() {
    let mut q = text("q");
    q.options = vec!["red".into(), "blue".into(), "gold".into()];
    q.multiple = true;
    q.minimum = Some(2);
    q.maximum = Some(2);
    let mut fixed = text("fixed");
    fixed.custom = false;
    fixed.options = vec!["ok".into()];
    let mut form = Form::new(owner(), vec![q, fixed], Limits::t3(false)).unwrap();
    assert!(form.begin("fixed", upload(4)).is_err());
    assert!(form.set("fixed", Answer::Text("ok".into())).is_err());
    form.set("fixed", Answer::Options(vec!["ok".into()]))
        .unwrap();
    let t = form.begin("q", upload(3)).unwrap();
    form.finish(&t, ()).unwrap();
    let inspect = |_: &str, _: &Upload, (): &()| {
        Some(Verified {
            path: r"C:\Acme\7.docx".into(),
            extracted: Some(r"C:\Acme\7.txt".into()),
            bytes: 3,
            kind: Kind::File,
        })
    };
    for answer in [
        Answer::Text("free".into()),
        Answer::Options(vec!["blue".into()]),
    ] {
        form.set("q", answer).unwrap();
        assert!(matches!(
            form.submit(|| Some(owner()), inspect),
            Err(Error::Incomplete)
        ));
    }
    assert!(
        form.set("q", Answer::Options(vec!["red".into(), "red".into()]))
            .is_err()
    );
    form.set("q", Answer::Options(vec!["blue".into(), "red".into()]))
        .unwrap();
    let too_many = Answer::Options(vec!["red".into(), "gold".into(), "blue".into()]);
    assert!(form.set("q", too_many).is_err());
    let receipt = form.submit(|| Some(owner()), inspect).unwrap();
    let result = receipt.t3().unwrap();
    let Answer::Options(values) = &result["q"] else {
        panic!("multi-select")
    };
    assert_eq!(values.len(), 3);
    assert_eq!(&values[..2], ["blue", "red"]);
    assert!(values[2].ends_with(r#""C:\\Acme\\7.docx" (text extracted to: "C:\\Acme\\7.txt")"#));
    assert!(matches!(&result["fixed"],Answer::Text(s) if s=="ok"));
}

#[test]
fn budgets_count_pending_uploads_across_questions_without_reading_file_data() {
    const MIB: u64 = 1024 * 1024;
    let new = |direct| {
        Form::<()>::new(owner(), vec![text("a"), text("b")], Limits::t3(direct)).expect("form")
    };
    let mut form = new(false);
    for i in 0..100 {
        form.begin(if i % 2 == 0 { "a" } else { "b" }, upload(1))
            .unwrap();
    }
    assert!(matches!(form.begin("a", upload(1)), Err(Error::Limit)));
    let mut other = new(false);
    assert!(other.begin("a", upload(50 * MIB + 1)).is_err());
    let token = other.begin("a", upload(50 * MIB)).unwrap();
    assert_eq!(form.finish(&token, ()), Err(Error::Unavailable));
    let image = |bytes| Upload {
        name: "shot.png".into(),
        kind: Kind::Image(Image::Png),
        bytes,
    };
    for _ in 0..8 {
        other.begin("b", image(10 * MIB)).unwrap();
    }
    assert!(matches!(other.begin("a", image(1)), Err(Error::Limit)));
    let mut local = new(true);
    assert!(local.begin("b", image(10 * MIB + 1)).is_err());
    assert!(local.begin("b", upload(2048 * MIB)).is_ok());
    assert!(local.begin("a", upload(2048 * MIB + 1)).is_err());
}
