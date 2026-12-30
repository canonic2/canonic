use super::{
    Catalog, Duration, Error, Failure, Fixture, Instant, Probe, Remote, json, plan, pool, remote,
    scope,
};
use canonic_agent_kit::opencode::{
    api::mcp::Status,
    mcp::{Managed, Trigger},
};

#[test]
fn cached_preview_cannot_dispatch_while_the_new_list_is_pending() {
    let settings = plan("docs", &remote());
    let mut app = Managed::new(&settings, scope("directory"));
    let fixture = Fixture::default();
    let mut hosts = pool();
    let start = Instant::now();
    let first = app.start(Trigger::Startup, start).unwrap();
    assert_eq!(
        app.wait(start + Duration::from_millis(425)),
        Duration::from_millis(1575)
    );
    assert_eq!(app.wait(start + Duration::from_secs(3)), Duration::ZERO);
    assert!(app.preview().is_none());
    app.publish(first.connect(&mut hosts, |_| true, |_| Ok(fixture.open())))
        .unwrap();
    assert_eq!(app.server().status, Status::Connected);
    let replacement = app.start(Trigger::Connect, start).unwrap();
    assert!(app.lease().is_none());
    assert_eq!(app.wait(start), Duration::ZERO);
    assert!(app.preview().unwrap().contains_key("lookup"));
    assert_eq!(fixture.trace.borrow().closed, 1);
    assert!(matches!(
        app.start(Trigger::Retry, start),
        Err(Error::Denied)
    ));
    let outcome = replacement.connect(&mut hosts, |_| false, |_| panic!());
    assert_eq!(app.publish(outcome), Err(Error::Denied));
    assert!(app.preview().is_none());
    assert_eq!(app.server().status, Status::Failed);
    let retry = app.start(Trigger::Retry, start).unwrap();
    assert_eq!(app.wait(start), Duration::ZERO);
    app.publish(retry.connect(&mut hosts, |_| true, |_| Ok(fixture.open())))
        .unwrap();
    app.lease()
        .unwrap()
        .with_client(|client| {
            client.call("lookup", json!({})).unwrap();
        })
        .unwrap();
    assert_eq!(fixture.trace.borrow().opened, 2);
}

#[test]
fn disconnect_or_supersession_disposes_only_the_matching_directory() {
    let settings = plan("docs", &remote());
    let mut one = Managed::new(&settings, scope("one"));
    let mut two = Managed::new(&settings, scope("two"));
    let fixture = Fixture::default();
    let mut hosts = pool();
    let start = Instant::now();
    let old = one.start(Trigger::Startup, start).unwrap().connect(
        &mut hosts,
        |_| true,
        |_| Ok(fixture.open()),
    );
    let latest = one.start(Trigger::Connect, start).unwrap().connect(
        &mut hosts,
        |attempt| attempt.reuse,
        |_| panic!(),
    );
    one.publish(latest).unwrap();
    assert_eq!(one.publish(old), Err(Error::Closed));
    let other = two.start(Trigger::Startup, start).unwrap().connect(
        &mut hosts,
        |attempt| attempt.reuse,
        |_| panic!(),
    );
    two.publish(other).unwrap();
    assert!(one.lease().unwrap().shared_with(two.lease().unwrap()));
    let lists = fixture
        .trace
        .borrow()
        .frames
        .iter()
        .filter(|v| v["frame"]["method"] == "tools/list")
        .count();
    assert_eq!(lists, 2);
    one.disconnect();
    assert_eq!(one.server().status, Status::Disabled);
    assert!(matches!(
        one.start(Trigger::Retry, start),
        Err(Error::Denied)
    ));
    assert_eq!(fixture.trace.borrow().closed, 0);
    let lost = two
        .lease()
        .unwrap()
        .with_client(|client| client.call("lookup", json!({"lost":true})).is_ok());
    assert_eq!(lost, Err(Error::Delivery));
    assert_eq!(two.server().status, Status::Failed);
    assert!(two.lease().is_none());
    let retry = two.start(Trigger::Retry, start).unwrap();
    assert!(two.preview().is_none());
    two.publish(retry.connect(&mut hosts, |_| true, |_| Ok(fixture.open())))
        .unwrap();
    two.disconnect();
    let trace = fixture.trace.borrow();
    assert_eq!(
        trace
            .frames
            .iter()
            .filter(|v| v["frame"]["method"] == "tools/call")
            .count(),
        1
    );
    assert_eq!(trace.closed, 2);
}

#[test]
fn discarded_jobs_and_foreign_results_never_reopen_the_server() {
    let settings = plan("docs", &remote());
    let mut one = Managed::new(&settings, scope("one"));
    let mut two = Managed::<Remote>::new(&settings, scope("two"));
    let now = Instant::now();
    let current = one.start(Trigger::Startup, now).unwrap();
    let abandoned = two.start(Trigger::Startup, now).unwrap();
    assert_eq!(two.publish(current.needs_auth()), Err(Error::Closed));
    assert_eq!(two.server().status, Status::Pending);
    assert_eq!(one.server().status, Status::Failed);
    drop(abandoned);
    assert_eq!(two.wait(now), Duration::ZERO);
    assert_eq!(two.server().status, Status::Failed);
    let queued = one.start(Trigger::Retry, now).unwrap();
    one.disconnect();
    let result = queued.connect(&mut pool(), |_| panic!(), |_| panic!());
    assert_eq!(one.publish(result), Err(Error::Closed));
    let requested = one.start(Trigger::Connect, now).unwrap();
    let result = requested.connect(
        &mut pool(),
        |_| {
            one.disconnect();
            true
        },
        |_| panic!(),
    );
    assert_eq!(one.publish(result), Err(Error::Closed));
    assert_eq!(one.server().status, Status::Disabled);
}

#[test]
fn disabled_sign_in_and_fallback_are_explicit() {
    let mut config = remote();
    config["disabled"] = true.into();
    let settings = plan("docs", &config);
    let mut app = Managed::new(&settings, scope("one"));
    let now = Instant::now();
    assert_eq!(app.server().status, Status::Disabled);
    assert!(matches!(
        app.start(Trigger::Startup, now),
        Err(Error::Denied)
    ));
    assert!(matches!(app.start(Trigger::Retry, now), Err(Error::Denied)));
    let login = app.start(Trigger::Connect, now).unwrap();
    app.publish(login.needs_auth()).unwrap();
    assert_eq!(app.server().status, Status::NeedsAuth);
    assert!(matches!(app.start(Trigger::Retry, now), Err(Error::Denied)));
    let fixture = Fixture {
        probe: Probe::Failure(Failure::Http(502)),
        ..Fixture::default()
    };
    let mut approvals = 0;
    let result = app.start(Trigger::Connect, now).unwrap().connect(
        &mut pool(),
        |_| {
            approvals += 1;
            true
        },
        |_| Ok(fixture.open()),
    );
    app.publish(result).unwrap();
    assert_eq!(approvals, 2);
    app.lease()
        .unwrap()
        .with_client(|client| {
            assert!(
                client
                    .catalog(Catalog::Tools)
                    .unwrap()
                    .contains_key("lookup")
            );
        })
        .unwrap();
}
