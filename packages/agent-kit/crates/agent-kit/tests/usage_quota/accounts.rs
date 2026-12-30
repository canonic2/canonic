//! Group only host-approved observations and preserve each field's source.
use canonic_agent_kit::usage::quota::{
    Error,
    sources::{
        Source, Target,
        accounts::{Credits, Observation, Origin, Report, collect},
        group,
    },
};

fn target(environment: &str) -> Target<'_> {
    Target {
        environment,
        id: "quota",
        revision: 3,
    }
}

fn source<'a>(environment: &'a str, endpoint: &'a str) -> Source<'a> {
    Source {
        target: target(environment),
        endpoint: Some(endpoint),
        enabled: true,
        checked_ms: None,
    }
}

fn reading(checked_ms: i64, has_plan: bool, credits: Option<Credits>) -> Observation {
    Observation::Read {
        checked_ms,
        has_plan,
        credits,
    }
}

fn gateway(environment: &str) -> Report<'_> {
    Report {
        driver: "example",
        origin: Origin::Gateway {
            source: target(environment),
            account: "team.json",
        },
        email: None,
        fingerprint: None,
        workspace: None,
        observation: reading(10, false, None),
    }
}

fn native(environment: &str) -> Report<'_> {
    Report {
        origin: Origin::Native(target(environment)),
        email: Some("  ACME@example.com  "),
        workspace: Some("project"),
        ..gateway(environment)
    }
}

#[test]
fn one_confirmed_workspace_can_match_an_unscoped_login_but_a_second_failed_read_prevents_the_match()
{
    let rows = group([source("a", "http://localhost/")], |_| false).unwrap();
    let local = native("a");
    let mut hub = gateway("a");
    hub.email = Some("acme@example.com");
    let one = collect(&rows, &[local, hub]).unwrap();
    assert_eq!(one.accounts.len(), 1);
    assert_eq!(one.accounts[0].readings, [0, 1]);
    let mut failed = native("b");
    failed.workspace = Some("another");
    failed.observation = Observation::ProbeFailed;
    let both = collect(&rows, &[hub, local, failed]).unwrap();
    assert_eq!(both.accounts.len(), 2);
    assert_eq!(both.accounts[0].readings, [0]);
    assert_eq!(both.accounts[1].readings, [1]);
    hub.workspace = Some("project");
    assert_eq!(
        collect(&rows, &[local, failed, hub])
            .unwrap()
            .accounts
            .len(),
        1
    );
}

#[test]
fn independent_clocks_keep_a_gateway_route_while_a_native_read_wins_the_balance() {
    let rows = group([source("other", "https://example.com/")], |_| true).unwrap();
    let mut hub = gateway("other");
    hub.email = Some("acme@example.com");
    hub.observation = reading(5, true, Some(Credits::Available));
    let mut credit = native("laptop");
    credit.observation = reading(10, false, Some(Credits::BalanceOnly));
    let mut fresh = native("desktop");
    fresh.observation = reading(12, false, None);
    let view = collect(&rows, &[fresh, hub, credit]).unwrap();
    assert_eq!(view.accounts.len(), 1);
    let result = &view.accounts[0];
    assert_eq!(result.limits, 0);
    assert_eq!(result.plan, Some(1));
    assert_eq!(result.balance, Some(2));
    assert_eq!(result.route, Some(1));
    hub.observation = reading(13, true, Some(Credits::BalanceOnly));
    let newer = collect(&rows, &[fresh, hub, credit]).unwrap();
    assert_eq!(newer.accounts[0].balance, Some(1));
    assert_eq!(newer.accounts[0].route, None);
    hub.observation = reading(4, true, None);
    let older = collect(&rows, &[fresh, hub, credit]).unwrap();
    assert_eq!(older.accounts[0].route, Some(2));
}

#[test]
fn failed_gateway_probes_are_shown_once_only_when_no_visible_report_matches() {
    for (endpoint, expected) in [("http://localhost:8320", 2), ("http://hub:8317", 1)] {
        let rows = group([source("a", endpoint), source("b", endpoint)], |_| true).unwrap();
        let mut a = gateway("a");
        let mut b = gateway("b");
        a.observation = Observation::ProbeFailed;
        b.observation = Observation::ProbeFailed;
        let failed = collect(&rows, &[a, b]).unwrap();
        assert_eq!(failed.failed.len(), expected);
        assert_eq!(failed.failed[0], 0);
        b.observation = reading(12, false, None);
        let partial = collect(&rows, &[a, b]).unwrap();
        assert_eq!(partial.failed.len(), expected - 1);
        a.observation = reading(11, false, None);
        let visible = collect(&rows, &[a, b]).unwrap();
        assert_eq!(visible.accounts.len(), expected);
        assert_eq!(visible.failed, Vec::<usize>::new());
        b.workspace = Some("different");
        assert_eq!(collect(&rows, &[a, b]).unwrap().accounts.len(), 2);
    }
}

#[test]
fn identity_namespaces_and_driver_names_never_collide() {
    let mut login = native("a");
    login.email = Some("opaque");
    let mut other = native("b");
    other.email = None;
    other.fingerprint = Some("opaque");
    let mut third = native("c");
    third.fingerprint = Some("opaque");
    third.email = Some("  ");
    let mut fourth = native("d");
    fourth.email = Some("opaque");
    fourth.driver = "different";
    let view = collect(&[], &[login, other, third, fourth]).unwrap();
    assert_eq!(view.accounts.len(), 3);
    assert_eq!(view.accounts[1].readings, [1, 2]);
    assert!(matches!(
        collect(&[], &[login, login]),
        Err(Error::Duplicate)
    ));
}

#[test]
fn disabled_and_rebound_gateways_cannot_contribute_even_with_matching_identity() {
    let mut config = source("a", "http://localhost");
    let mut report = gateway("a");
    report.email = Some("acme@example.com");
    for _ in 0..2 {
        config.enabled = !config.enabled;
        let rows = group([config], |_| false).unwrap();
        assert!(matches!(
            collect(&rows, &[native("a"), report]),
            Err(Error::Invalid)
        ));
        config.target.revision += 1;
    }
}
