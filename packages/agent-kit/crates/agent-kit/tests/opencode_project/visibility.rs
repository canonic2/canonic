use super::{Api, Error, ROUTES, json, response, service};
use canonic_agent_kit::opencode::api::project::Visibility;
use std::collections::BTreeSet;

fn key(directory: &str) -> Option<String> {
    let path = directory.trim_end_matches('/');
    (!path.is_empty()).then(|| path.to_owned())
}

#[test]
fn adopting_a_closed_project_respects_explicit_reopening_and_global_state() {
    let mut state = Visibility {
        closed: ["a", "b", "global", "c"].map(str::to_owned).into(),
        used: BTreeSet::from(["open".into()]),
    };
    assert!(!state.adopt("global", ["a"]));
    assert!(state.adopt("new", ["a", "b", "global", "a"]));
    assert!(!state.adopt("new", ["a", "new"]));
    assert!(state.adopt("open", ["c"]));
    assert_eq!(
        state.closed,
        BTreeSet::from(["global", "new"].map(str::to_owned))
    );
    assert!(state.used.contains("open"));
}

#[test]
fn reconnect_matches_only_archived_roots_and_discards_inferred_usage() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let current = json!([
        {"id":"first","canonical":"/a","directory":"/path"},
        {"id":"explicit","canonical":"/b","directory":"/path"},
        {"id":"last","canonical":"/c"},
        {"id":"global","canonical":"/path"}
    ]);
    let live = api.projects(false, |_| Ok(response(current))).unwrap();
    let mut state = Visibility {
        closed: ["old", "missing", "still-live", "last"]
            .map(str::to_owned)
            .into(),
        used: ["first", "explicit"].map(str::to_owned).into(),
    };
    let saved = BTreeSet::from(["explicit".into()]);
    let original = state.clone();
    assert!(
        !state
            .recover(&[], &saved, key, |_| panic!("no live projects"))
            .unwrap()
    );
    assert!(
        state
            .recover(&live, &saved, key, |_| Err(Error::Transport))
            .is_err()
    );
    assert!(state == original);
    assert!(
        state
            .recover(&live, &saved, key, |req| {
                assert_eq!(req.query, [("archived".into(), "true".into())]);
                Ok(response(json!([
                    {"id":"old","canonical":"/alias","directory":"/path/","time":{"archived":7}},
                    {"id":"missing","canonical":"/absent","time":{"archived":1}},
                    {"id":"still-live","canonical":"/path"},
                    {"id":"last","canonical":"/path","time":{"archived":6}}
                ])))
            })
            .unwrap()
    );
    assert_eq!(
        state.closed,
        BTreeSet::from(["first", "last", "missing", "still-live"].map(str::to_owned))
    );
    assert_eq!(state.used, saved);
    state
        .closed
        .retain(|id| matches!(id.as_str(), "first" | "last"));
    assert!(
        !state
            .recover(&live, &saved, key, |_| panic!("already resolved"))
            .unwrap()
    );
}

#[test]
fn replacement_listings_require_the_same_server_and_a_known_directory() {
    let doc = service::schema(ROUTES);
    let api = Api::discover(&doc).unwrap();
    let other = Api::discover(&doc).unwrap();
    let prior = json!([{"id":"old","canonical":"/disk"}]);
    let live = api
        .projects(false, |_| {
            Ok(response(json!([{"id":"new","canonical":"/disk"}])))
        })
        .unwrap();
    let old = api
        .projects(false, |_| Ok(response(prior.clone())))
        .unwrap();
    let foreign = other.projects(false, |_| Ok(response(prior))).unwrap();
    let mut state = Visibility::default();
    state.closed.insert("old".into());
    assert!(state.reconcile(&live, &foreign, None, key).is_err());
    assert!(!state.reconcile(&live, &old, None, |_| None).unwrap());
    assert!(state.reconcile(&live, &old, None, key).unwrap());
    assert!(state.closed.contains("new"));
    assert!(!state.closed.contains("old"));
}
