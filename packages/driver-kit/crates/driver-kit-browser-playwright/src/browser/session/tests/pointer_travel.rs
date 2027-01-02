//! Natural mouse movement happens only in contexts that ask for it.
use super::*;
use crate::browser::{contract::ContextOptions, page::Action};
use crate::control::Owner;
use canonic_driver_kit_core::motion::Motion;

fn set_motion(session: &Session, context: Reference, pointer_motion: Motion) {
    let options = ContextOptions {
        pointer_motion,
        ..ContextOptions::default()
    };
    let mut state = session.0.host.state.lock().unwrap();
    state.context_options.insert(context, options);
}

fn hover(session: &Session, page: Reference) -> Uuid {
    let mut request = compound_request(page, Action::Hover {});
    if let Request::PageAction { force, .. } = &mut request {
        *force = true;
    }
    session.submit(Uuid::new_v4(), request, 5000).unwrap()
}

/// Answers the lookup and measurement of an element centered on 400, 300, and
/// returns the first command after them.
async fn measured(peer: &mut Fixture) -> Value {
    let call = peer.request().await;
    assert_eq!(call["method"], "querySelector");
    let mut element = created(
        "Acme-button",
        "ElementHandle",
        json!({"preview":"JSHandle@button"}),
    );
    element["guid"] = json!("frame");
    peer.send(&element).await;
    peer.send(&json!({"id":call["id"],"result":{"element":{"guid":"Acme-button"}}}))
        .await;
    let size = json!({"value":{"x":380,"y":290,"width":40,"height":20}});
    // A forced action doesn't wait for the element to hold still.
    for (method, result) in [("boundingBox", size), ("dispose", json!({}))] {
        let call = peer.request().await;
        assert_eq!(call["guid"], "Acme-button");
        assert_eq!(call["method"], method);
        peer.send(&json!({"id":call["id"],"result":result})).await;
    }
    peer.request().await
}

#[tokio::test]
async fn an_element_action_sends_no_movement_by_default() {
    let (session, mut peer, _directory, context, page) = harness().await;
    set_motion(&session, context, Motion::Direct);
    let operation = hover(&session, page);
    let call = peer.request().await;
    assert_eq!(call["method"], "hover");
    peer.send(&json!({"id":call["id"],"result":{}})).await;
    let done = complete(&session, operation).await;
    assert_eq!(done.outcome, Outcome::Succeeded, "{done:?}");
    close(&session).await;
}

#[tokio::test]
async fn natural_movement_reaches_the_element_before_its_action() {
    let (session, mut peer, _directory, context, page) = harness().await;
    set_motion(&session, context, Motion::Natural);
    let operation = hover(&session, page);
    let mut call = measured(&mut peer).await;
    let (mut last, mut count) = (Value::Null, 0);
    while call["method"] == "mouseMove" {
        last = call["params"].clone();
        count += 1;
        peer.send(&json!({"id":call["id"],"result":{}})).await;
        call = peer.request().await;
    }
    assert!(count > 1, "{count}");
    assert_eq!(last["x"].as_f64(), Some(400.));
    assert_eq!(last["y"].as_f64(), Some(300.));
    assert_eq!(call["method"], "hover");
    peer.send(&json!({"id":call["id"],"result":{}})).await;
    let done = complete(&session, operation).await;
    assert_eq!(done.outcome, Outcome::Succeeded, "{done:?}");
    close(&session).await;
}

#[tokio::test]
async fn a_release_request_stops_the_movement_and_its_action() {
    let (session, mut peer, _directory, context, page) = harness().await;
    set_motion(&session, context, Motion::Natural);
    let operation = hover(&session, page);
    let first = measured(&mut peer).await;
    assert_eq!(first["method"], "mouseMove");
    let release = session
        .submit(Uuid::new_v4(), Request::InputRelease {}, 5000)
        .unwrap();
    peer.send(&json!({"id":first["id"],"result":{}})).await;
    let stopped = complete(&session, operation).await;
    assert_eq!(stopped.code.as_deref(), Some("INPUT_CANCELLED"));
    assert_eq!(
        complete(&session, release).await.outcome,
        Outcome::Succeeded
    );
    close(&session).await;
}

#[tokio::test]
async fn a_person_who_controls_the_browser_moves_the_mouse_themselves() {
    let (session, _peer, _directory, context, page) = harness().await;
    let host = &session.0.host;
    assert!(!host.natural(page));
    set_motion(&session, context, Motion::Natural);
    assert!(host.natural(page));
    let now = std::time::Instant::now();
    let agent = host.authority.credential(now);
    let viewer = Some(Owner::Viewer("acme-viewer".into()));
    host.authority.plan(&agent, viewer.clone(), now).unwrap();
    host.authority.apply(&agent, viewer, now).unwrap();
    assert!(!host.natural(page));
}
