//! Native input targets the owned page session without raising its window.
use super::investigation::owned_page;
use super::navigation::{isolated_frame_scope, isolated_scope};
use super::*;

pub(super) async fn reply_to(peer: &mut Peer, method: &str, result: Value) {
    let request = command(peer, method).await;
    reply(peer, &request, result).await;
}

#[tokio::test]
async fn locator_actions_and_reads_reuse_only_the_current_isolated_world() {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let action = tokio::spawn(async move {
        let first = worker
            .action_scope(Uuid::new_v4(), page, None, deadline())
            .await
            .unwrap();
        let second = worker
            .action_scope(Uuid::new_v4(), page, None, deadline())
            .await
            .unwrap();
        assert_eq!(first.world, second.world);
        let read = serde_json::from_value(json!({
            "operation":"page_read","page":page,"read":"text",
            "locator":{"kind":"css","selector":"#name"}
        }))
        .unwrap();
        let observed = worker
            .page_read(Uuid::new_v4(), read, deadline())
            .await
            .unwrap();
        assert_eq!(observed["result"]["value"], "Acme");

        worker
            .apply(EventItem::Event(Event {
                method: "Runtime.executionContextDestroyed".into(),
                session_id: Some("session-acme".into()),
                params: json!({"executionContextId":first.numeric,"executionContextUniqueId":first.unique}),
            }))
            .unwrap();
        let replacement = worker
            .action_scope(Uuid::new_v4(), page, None, deadline())
            .await
            .unwrap();
        assert_ne!(first.world, replacement.world);
    });

    isolated_scope(&mut peer, true).await;
    let read = command(&mut peer, "Runtime.evaluate").await;
    assert_eq!(read["params"]["uniqueContextId"], "isolated-acme");
    reply(
        &mut peer,
        &read,
        json!({"result":{"type":"object","value":{"value":"Acme"}}}),
    )
    .await;
    let create = command(&mut peer, "Page.createIsolatedWorld").await;
    send(&mut peer, json!({"method":"Runtime.executionContextCreated","sessionId":"session-acme","params":{"context":{"id":2,"uniqueId":"isolated-replacement","origin":"://","name":page::WORLD,"auxData":{"frameId":"frame-acme","isDefault":false}}}})).await;
    reply(&mut peer, &create, json!({"executionContextId":2})).await;
    let initialize = command(&mut peer, "Runtime.evaluate").await;
    assert_eq!(
        initialize["params"]["uniqueContextId"],
        "isolated-replacement"
    );
    let expression = initialize["params"]["expression"].as_str().unwrap();
    assert!(expression.contains(crate::browser::reading::CACHED_SELECTOR));
    assert!(expression.contains("module.exports.InjectedScript"));
    reply(
        &mut peer,
        &initialize,
        json!({"result":{"type":"object","value":null}}),
    )
    .await;
    action.await.unwrap();
}

/// Runs a click that never finds a usable target, answering its explanation
/// query with `details`, and returns the error.
async fn refused_click(lookup: Option<Value>, details: Value, expires: Instant) -> Error {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let request = serde_json::from_value(json!({
        "operation":"page_action","page":page,"action":{"kind":"click"},
        "locator":{"kind":"within","parent":{"kind":"role","role":"dialog"},
            "child":{"kind":"role","role":"button","name":"Create"}}
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, expires)
            .await
            .unwrap_err()
    });
    isolated_scope(&mut peer, true).await;
    let pending = command(&mut peer, "Runtime.evaluate").await;
    if let Some(lookup) = lookup {
        reply(&mut peer, &pending, lookup).await;
    }
    let explain = command(&mut peer, "Runtime.evaluate").await;
    let expression = explain["params"]["expression"].as_str().unwrap();
    for sent in [r#""read":"explain""#, r#""action":{"kind":"click"}"#] {
        assert!(expression.contains(sent), "{sent}");
    }
    reply(
        &mut peer,
        &explain,
        json!({"result":{"type":"object","value":details}}),
    )
    .await;
    reply_to(
        &mut peer,
        "Runtime.evaluate",
        json!({"result":{"type":"boolean","value":true}}),
    )
    .await;
    reply_to(&mut peer, "Runtime.releaseObjectGroup", json!({})).await;
    action.await.unwrap()
}

#[tokio::test]
async fn ambiguous_locator_action_names_its_matches_and_sent_no_input() {
    let thrown = json!({"result":{"type":"undefined"},"exceptionDetails":{
        "exceptionId":1,"lineNumber":0,"columnNumber":0,"text":"Uncaught",
        "exception":{"type":"object","subtype":"error","description":"Error: canonic:AMBIGUOUS_LOCATOR"}}});
    let details = json!({"matchCount":2,"scopeMatchCount":1,"matches":[
        {"role":"button","name":"Create"},{"role":"button","name":"Create and add another"}]});
    let error = refused_click(Some(thrown), details, deadline()).await;
    assert_eq!(error.code, "AMBIGUOUS_LOCATOR");
    let partial = error.partial.unwrap();
    assert_eq!(partial["matches"][1]["name"], "Create and add another");
    assert_eq!(partial["scopeMatchCount"], 1);
    assert_eq!(partial["dispatchCompleted"], false);
}

#[tokio::test]
async fn action_timeout_before_input_reports_the_wait_instead_of_a_possible_dispatch() {
    let details = json!({"matchCount":1,"waitingFor":"enabled"});
    let expires = Instant::now() + Duration::from_millis(500);
    let error = refused_click(None, details, expires).await;
    assert_eq!(error.code, "CONDITION_TIMEOUT");
    assert_eq!(
        error.partial.unwrap(),
        json!({"dispatchCompleted":false,"replayed":false,"matchCount":1,"waitingFor":"enabled"})
    );
}

#[tokio::test]
async fn locator_fill_inserts_text_without_raising_the_window() {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let request = serde_json::from_value(json!({
        "operation":"page_action","page":page,"locator":{"kind":"css","selector":"#name"},
        "action":{"kind":"fill","value":"Acme"}
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await
            .expect("locator fill")
    });

    isolated_scope(&mut peer, true).await;
    let lookup = command(&mut peer, "Runtime.evaluate").await;
    let expression = lookup["params"]["expression"].as_str().unwrap();
    assert!(expression.contains(crate::browser::reading::CACHED_SELECTOR));
    assert!(expression.contains("prepared.retry"));
    assert!(expression.len() < 32 * 1024);
    reply(
        &mut peer,
        &lookup,
        json!({"result":{"type":"object","subtype":"null","value":null}}),
    )
    .await;
    let lookup = command(&mut peer, "Runtime.evaluate").await;
    reply(
        &mut peer,
        &lookup,
        json!({"result":{"type":"object","subtype":"node","objectId":"Acme-field"}}),
    )
    .await;
    let commit = command(&mut peer, "Runtime.callFunctionOn").await;
    assert_eq!(commit["params"]["arguments"][0]["value"]["stage"], "commit");
    reply(
        &mut peer,
        &commit,
        json!({"result":{"type":"object","value":{"needsInput":true}}}),
    )
    .await;
    let insert = command(&mut peer, "Input.insertText").await;
    assert_eq!(insert["sessionId"], "session-acme");
    assert_eq!(insert["params"]["text"], "Acme");
    reply(&mut peer, &insert, json!({})).await;
    reply_to(
        &mut peer,
        "Runtime.evaluate",
        json!({"result":{"type":"boolean","value":true}}),
    )
    .await;
    reply_to(&mut peer, "Runtime.releaseObjectGroup", json!({})).await;

    let result = action.await.unwrap();
    assert_eq!(result["dispatchCompleted"], true);
}

#[tokio::test]
async fn coordinate_click_dispatches_without_raising_the_window() {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let frame = worker.index.page_frame(page, None).unwrap();
    let geometry = json!({"viewport":{"width":1280,"height":720},"visualViewport":{"scale":1}});
    let observation =
        worker
            .inputs
            .observe(page, frame, geometry.clone(), std::time::Instant::now(), 0);
    let request = serde_json::from_value(json!({
        "operation":"page_input","page":page,"observation":observation,
        "actions":[{"kind":"mouse_click","x":40,"y":60,"button":"left"}]
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await
            .expect("coordinate click")
    });

    isolated_scope(&mut peer, true).await;
    reply_to(
        &mut peer,
        "Runtime.evaluate",
        json!({"result":{"type":"object","value":geometry}}),
    )
    .await;
    for phase in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let mouse = command(&mut peer, "Input.dispatchMouseEvent").await;
        assert_eq!(mouse["sessionId"], "session-acme");
        assert_eq!(mouse["params"]["type"], phase);
        assert_eq!(mouse["params"]["x"].as_f64(), Some(40.));
        assert_eq!(mouse["params"]["y"].as_f64(), Some(60.));
        reply(&mut peer, &mouse, json!({})).await;
    }

    let result = action.await.unwrap();
    assert_eq!(result["completedActions"], 1);
}

#[tokio::test]
async fn locator_click_reports_navigation_of_the_explicit_frame() {
    expect_frame_after_click("frame-acme", false).await;
    expect_frame_after_click("frame-child", false).await;
    expect_frame_after_click("frame-child", true).await;
}

#[tokio::test]
async fn a_click_that_navigates_while_it_is_verified_succeeds() {
    let (result, _) = click_then_fail_verification(true).await;
    let result = result.unwrap();
    assert_eq!(result["dispatchCompleted"], true);
    assert_eq!(result["documentReplaced"], true);
}

#[tokio::test]
async fn a_click_whose_verification_fails_in_its_own_document_is_reported() {
    let (result, mut peer) = click_then_fail_verification(false).await;
    let error = result.unwrap_err();
    assert_eq!(error.code, "BROWSER_METHOD_FAILED");
    assert_eq!(error.partial.unwrap()["dispatchCompleted"], true);
    peer.close(None).await.ok();
}

/// Clicks, then fails the check that follows, after a navigation when
/// `navigates`.
async fn click_then_fail_verification(navigates: bool) -> (Result<Value, Error>, Peer) {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let request = serde_json::from_value(json!({
        "operation":"page_action","page":page,
        "locator":{"kind":"css","selector":"#continue"},"action":{"kind":"click"}
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await
    });

    isolated_scope(&mut peer, true).await;
    expect_pointer_target(&mut peer).await;
    for _ in ["mouseMoved", "mousePressed", "mouseReleased"] {
        reply_to(&mut peer, "Input.dispatchMouseEvent", json!({})).await;
    }
    let verify = command(&mut peer, "Runtime.callFunctionOn").await;
    assert_eq!(verify["params"]["arguments"][0]["value"]["stage"], "verify");
    if navigates {
        send(&mut peer, navigated("frame-acme", None)).await;
    }
    send(
        &mut peer,
        json!({"id":verify["id"],"sessionId":"session-acme",
            "error":{"code":-32000,"message":"Cannot find context with specified id"}}),
    )
    .await;
    if !navigates {
        reply_to(
            &mut peer,
            "Runtime.evaluate",
            json!({"result":{"type":"boolean","value":true}}),
        )
        .await;
        reply_to(&mut peer, "Runtime.releaseObjectGroup", json!({})).await;
    }
    (action.await.unwrap(), peer)
}

pub(super) fn navigated(frame: &str, parent: Option<&str>) -> Value {
    let mut document = json!({"id":frame,"loaderId":"loader-next",
        "url":"https://example.com/next","domainAndRegistry":"example.com",
        "securityOrigin":"https://example.com","mimeType":"text/html",
        "secureContextType":"Secure","crossOriginIsolatedContextType":"NotIsolated",
        "gatedAPIFeatures":[]});
    if let Some(parent) = parent {
        document["parentId"] = json!(parent);
    }
    json!({"method":"Page.frameNavigated","sessionId":"session-acme",
        "params":{"type":"Navigation","frame":document}})
}

/// Answers the lookups that find where to click.
pub(super) async fn expect_pointer_target(peer: &mut Peer) {
    reply_to(
        peer,
        "Runtime.evaluate",
        json!({"result":{"type":"object","subtype":"node","objectId":"Acme-link"}}),
    )
    .await;
    expect_pointer_point(peer, 40).await;
}

/// Answers the checks and measurements of a found element centered on `x`.
pub(super) async fn expect_pointer_point(peer: &mut Peer, x: i32) {
    let (left, right) = (x - 10, x + 10);
    reply_to(peer, "DOM.scrollIntoViewIfNeeded", json!({})).await;
    reply_to(
        peer,
        "Runtime.callFunctionOn",
        json!({"result":{"type":"object","value":{"pointer":true,"x":x,"y":60}}}),
    )
    .await;
    reply_to(
        peer,
        "DOM.getContentQuads",
        json!({"quads":[[left,50,right,50,right,70,left,70]]}),
    )
    .await;
    let layout = json!({"pageX":0,"pageY":0,"clientWidth":1280,"clientHeight":720});
    let visual = json!({"offsetX":0,"offsetY":0,"pageX":0,"pageY":0,"clientWidth":1280,
        "clientHeight":720,"scale":1});
    let content = json!({"x":0,"y":0,"width":1280,"height":720});
    reply_to(
        peer,
        "Page.getLayoutMetrics",
        json!({
            "layoutViewport":layout,"visualViewport":visual,"contentSize":content,
            "cssLayoutViewport":layout,"cssVisualViewport":visual,"cssContentSize":content,
        }),
    )
    .await;
}

async fn expect_frame_after_click(native_frame: &str, detached: bool) {
    let (mut worker, mut peer, _root, _context, page) = owned_page().await;
    let iframe = native_frame == "frame-child";
    if iframe {
        worker
            .apply(EventItem::Event(Event {
                method: "Page.frameAttached".into(),
                session_id: Some("session-acme".into()),
                params: json!({"frameId":native_frame,"parentFrameId":"frame-acme"}),
            }))
            .unwrap();
    }
    let frame = worker
        .index
        .event_frame("session-acme", native_frame)
        .unwrap();
    let request = serde_json::from_value(json!({
        "operation":"page_action","page":page,"frame":frame,"force":iframe,
        "locator":{"kind":"css","selector":"#continue"},"action":{"kind":"click"}
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await
            .unwrap()
    });

    isolated_frame_scope(&mut peer, native_frame, true).await;
    expect_pointer_target(&mut peer).await;
    for phase in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let mouse = command(&mut peer, "Input.dispatchMouseEvent").await;
        assert_eq!(mouse["sessionId"], "session-acme");
        assert_eq!(mouse["params"]["type"], phase);
        if phase == "mouseReleased" {
            let event = if detached {
                json!({"method":"Page.frameDetached","sessionId":"session-acme",
                    "params":{"frameId":native_frame,"reason":"remove"}})
            } else {
                navigated(native_frame, iframe.then_some("frame-acme"))
            };
            send(&mut peer, event).await;
        }
        reply(&mut peer, &mouse, json!({})).await;
    }

    let result = action.await.unwrap();
    assert_eq!(result["dispatchCompleted"], true);
    if detached {
        assert_eq!(result.get("frame"), Some(&Value::Null));
        assert_eq!(result.get("documentReplaced"), Some(&Value::Null));
        return;
    }
    assert_eq!(result["documentReplaced"], true);
    let current: Reference = serde_json::from_value(result["frame"].clone()).unwrap();
    assert_eq!(current.id, frame.id);
    assert_ne!(current.generation, frame.generation);
}
