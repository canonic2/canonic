//! Cross-environment quota settings use private, revisioned targets.
use canonic_agent_kit::usage::quota::{
    Error,
    sources::{Change, Source, State, Target, group},
};

fn machines(endpoint: &str) -> [Source<'_>; 3] {
    ["a", "b", "c"].map(|environment| Source {
        target: Target {
            environment,
            id: "gateway",
            revision: 2,
        },
        endpoint: Some(endpoint),
        enabled: environment == "a",
        checked_ms: match environment {
            "a" => Some(10),
            "b" => Some(20),
            _ => None,
        },
    })
}

#[test]
fn local_services_never_propose_an_edit_for_another_machine() {
    for endpoint in [
        "http://127.0.0.1:9000/quota",
        "http://127.1/quota",
        "http://127.1../quota",
        "http://127.1.2.3:9000",
        "http://LOCALHOST.:80/quota",
        "https://app.localhost/quota",
        "http://[::1]/",
        "http://[0:0:0:0:0:0:0:1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://0.0.0.0/quota",
        "http://[::]/",
        &format!("https://localhost{}/quota", ".".repeat(240_000)),
    ] {
        let rows = group(machines(endpoint), |_| panic!("local")).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].state(), State::On);
        assert_eq!(rows[1].state(), State::Off);
        assert_eq!(rows[2].state(), State::Off);
        assert!(rows[2].latest().is_none());
        let change = rows[1].plan(&rows, Change::SetEnabled(true)).unwrap();
        assert_eq!(change.len(), 1);
        assert_eq!(change[0].environment, "b");
        let remove = rows[0].plan(&rows, Change::Remove).unwrap();
        assert_eq!(remove.len(), 1);
        assert_eq!(remove[0].environment, "a");
    }
}

#[test]
fn shared_endpoints_choose_the_freshest_observation_without_merging_settings() {
    for endpoint in [
        "http://100.64.0.1:8320/quota",
        "https://shared.example.com/api",
        "http://hub:8317",
        "http://192.168.0.1:9000",
    ] {
        let mut sources = machines(endpoint);
        sources[1].target.id = "quota";
        let private = group(sources, |_| false).unwrap();
        assert_eq!(private.len(), 3);
        let rows = group(sources, |_| true).unwrap();
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.state(), State::Mixed);
        assert_eq!(row.latest().unwrap().environment, "b");
        assert_eq!(row.members().len(), 3);
        assert!(row.plan(&private, Change::Remove).is_err());
        sources[0].checked_ms = Some(20);
        let refreshed = group(sources, |_| true).unwrap();
        assert_eq!(refreshed[0].latest().unwrap().environment, "a");
        let targets = row.plan(&refreshed, Change::SetEnabled(true)).unwrap();
        assert_eq!(
            targets
                .iter()
                .map(|t| (t.environment, t.id))
                .collect::<Vec<_>>(),
            [("b", "quota"), ("c", "gateway")]
        );
        assert_eq!(row.plan(&refreshed, Change::Remove).unwrap().len(), 3);
    }
}

#[test]
fn changed_membership_revision_and_settings_require_another_review() {
    let original = machines("https://example.com/a");
    let rows = group(original, |_| true).unwrap();
    let stale = |sources: [Source<'_>; 3]| {
        let current = group(sources, |_| true).unwrap();
        assert!(rows[0].plan(&current, Change::Remove).is_err());
        assert!(rows[0].plan(&current, Change::SetEnabled(false)).is_err());
    };
    let mut changed = original;
    changed[0].target.revision += 1;
    stale(changed);
    let mut changed = original;
    changed[0].endpoint = Some("https://example.com/b");
    stale(changed);
    let mut changed = original;
    changed[0].enabled = false;
    stale(changed);
    let mut changed = original;
    changed[2].endpoint = None;
    stale(changed);
    let mut changed = original;
    changed[0].target.environment = "x";
    stale(changed);
}

#[test]
fn incomplete_sources_stay_local_and_ambiguous_configuration_never_reaches_a_plan() {
    let mut sources = machines("http://shared");
    for source in &mut sources {
        source.endpoint = None;
    }
    assert_eq!(group(sources, |_| panic!("no endpoint")).unwrap().len(), 3);
    sources[0].target = sources[1].target;
    assert!(matches!(group(sources, |_| true), Err(Error::Duplicate)));
    for endpoint in [
        "https://user:secret@example.com",
        "file:///tmp/quota",
        "https:missing",
        "http:missing/path://other",
        "http:///missing",
        "http://bad host/",
        "https://example.com/#fragment",
        "http://example.com/\ngateway",
    ] {
        let result = group(machines(endpoint), |_| panic!("invalid source"));
        assert!(matches!(result, Err(Error::Invalid)));
    }
}
