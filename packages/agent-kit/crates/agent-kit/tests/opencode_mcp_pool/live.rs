use super::*;
use canonic_agent_kit::opencode::{
    config::{
        Layer, Settings,
        watch::{Inputs, Live, Match},
    },
    mcp::{Managed, Trigger},
    policy::Source,
};

fn update(live: &mut Live, policies: &Value) {
    let token = live.begin();
    let inputs = Inputs::plan(&[], &[], &[], Match::Exact, |_| panic!()).expect("empty inputs");
    let local = json!({"mcp":{"servers":{
        "docs":remote(),"hidden":{"type":"local","command":["fixture"]}
    }}});
    let rules = json!({"policies":policies});
    let settings = Settings::resolve([
        Layer::parse(Source::Project(0), &local.to_string()).expect("project"),
        Layer::parse(Source::Managed, &rules.to_string()).expect("managed"),
    ])
    .expect("configuration");
    live.publish(token, inputs, settings).expect("revision");
}

fn configured(live: &mut Live) -> Plan {
    update(live, &json!([]));
    Plan::from_live(live, "docs", |_| panic!()).expect("available")
}

#[test]
fn simultaneous_denial_precedes_resolution_and_fresh_revisions_cannot_reuse_channels() {
    let mut live = Live::default();
    update(
        &mut live,
        &json!([{"action":"mcp.use","resource":"*","effect":"deny"},
        {"action":"mcp.use","resource":"docs","effect":"allow"}]),
    );
    assert_eq!(Plan::visible(&live).collect::<Vec<_>>(), ["docs"]);
    assert!(matches!(
        Plan::from_live(&live, "hidden", |_| panic!("directory lookup")),
        Err(Error::Denied)
    ));
    let first = Plan::from_live(&live, "docs", |_| panic!()).unwrap();
    let fixture = Fixture::default();
    let mut hosts = pool();
    let one = fixture.connect(&mut hosts, &first, &scope("one")).unwrap();
    let two = fixture.connect(&mut hosts, &first, &scope("two")).unwrap();
    assert!(one.shared_with(&two));
    let mut other = Live::default();
    let separate = fixture
        .connect(&mut hosts, &configured(&mut other), &scope("one"))
        .unwrap();
    assert!(!one.shared_with(&separate));
    update(
        &mut live,
        &json!([{"action":"mcp.use","resource":"*","effect":"deny"}]),
    );
    assert!(Plan::visible(&live).next().is_none());
    assert!(one.is_closed() && two.is_closed());
    assert_eq!(two.refresh(), Err(Error::Closed));
    assert!(!separate.is_closed());
    assert!(matches!(
        hosts.acquire(&first, &scope("one"), |_| panic!(), |_| panic!()),
        Err(Error::Closed)
    ));
    let new = fixture
        .connect(&mut hosts, &configured(&mut live), &scope("two"))
        .unwrap();
    assert_eq!(fixture.trace.borrow().opened, 3);
    assert!(!new.shared_with(&one));
    drop(live);
    assert!(new.is_closed());
    assert!(!separate.is_closed());
}

#[test]
fn stale_approvals_catalog_calls_and_setup_results_cannot_reach_the_transport() {
    let mut live = Live::default();
    let initial = configured(&mut live);
    let mut hosts = pool();
    assert!(matches!(
        hosts.acquire(
            &initial,
            &scope("one"),
            |_| {
                let _ = live.begin();
                true
            },
            |_| panic!()
        ),
        Err(Error::Closed)
    ));
    let fixture = Fixture::default();
    let current = configured(&mut live);
    let mut owner = Managed::new(&current, scope("one"));
    let job = owner.start(Trigger::Startup, Instant::now()).unwrap();
    owner
        .publish(job.connect(&mut hosts, |_| true, |_| Ok(fixture.open())))
        .unwrap();
    let lease = fixture
        .connect(&mut hosts, &current, &scope("two"))
        .unwrap();
    let pending = owner.start(Trigger::Connect, Instant::now()).unwrap();
    assert!(owner.preview().is_some());
    let count = fixture.trace.borrow().frames.len();
    assert_eq!(
        lease.with_client(|client| {
            let _ = live.begin();
            assert!(client.relist(Catalog::Tools).is_err());
        }),
        Err(Error::Delivery)
    );
    assert_eq!(fixture.trace.borrow().frames.len(), count);
    assert!(owner.preview().is_none());
    assert!(owner.wait(Instant::now()).is_zero());
    let late = pending.connect(&mut hosts, |_| panic!(), |_| panic!());
    assert_eq!(owner.publish(late), Err(Error::Closed));
    assert!(matches!(
        owner.start(Trigger::Connect, Instant::now()),
        Err(Error::Closed)
    ));
}
