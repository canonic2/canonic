#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::api::{Api, Error, Response, session::retention::Cache};
use serde_json::{Value, json};
use std::num::NonZeroUsize;

#[path = "fixtures/service.rs"]
mod service;

fn schema() -> Value {
    service::schema(&[(
        "session.message.list",
        "get",
        "/api/session/{sessionID}/message",
        "",
        false,
        200,
    )])
}

fn page(rows: &Value) -> Response {
    Response {
        status: 200,
        body: Some(json!({"data":rows,"cursor":{}})),
    }
}

fn fill(cache: &mut Cache<'_>, ids: &[&str]) -> Result<(), Error> {
    for id in ids {
        cache.newest(id, |_| Ok(page(&json!([{"id":"msg_a"}]))))?;
    }
    Ok(())
}

#[test]
fn the_host_can_keep_a_child_page_without_its_parent_and_refresh_the_parent() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut cache = Cache::new(&api, NonZeroUsize::MIN);
    fill(&mut cache, &["ses_parent", "ses_child"]).unwrap();
    cache.retain(|id, messages| id == "ses_child" && messages[0]["id"] == "msg_a");
    assert_eq!(
        cache.newest("ses_child", |_| panic!("cache miss")).unwrap()[0]["id"],
        "msg_a"
    );
    let fresh = cache
        .newest("ses_parent", |_| Ok(page(&json!([{"id":"msg_new"}]))))
        .unwrap();
    assert_eq!(fresh[0]["id"], "msg_new");
}

#[test]
fn invalid_replies_never_populate_the_cache() {
    let schema = schema();
    let api = Api::discover(&schema).unwrap();
    let mut cache = Cache::new(&api, NonZeroUsize::MIN);
    fill(&mut cache, &["ses_b"]).unwrap();
    assert_eq!(
        cache
            .newest("ses_b", |_| panic!("unexpected read"))
            .unwrap()
            .len(),
        1
    );
    cache.discard("ses_b");
    for rows in [
        json!([{"id":"msg_a","sessionID":"ses_a"}]),
        json!([{"id":"msg_a"},{"id":"msg_b"}]),
        json!([null]),
    ] {
        assert!(cache.newest("ses_b", |_| Ok(page(&rows))).is_err());
    }
    assert!(cache.newest("ses_b", |_| Err(Error::Transport)).is_err());
    assert_eq!(
        cache.newest("ses_b", |_| Ok(page(&json!([])))).unwrap(),
        &[] as &[Value]
    );
    assert_eq!(
        cache
            .newest("ses_b", |_| panic!("unexpected read"))
            .unwrap(),
        &[] as &[Value]
    );
}
