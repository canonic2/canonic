//! Natural mouse movement happens only in contexts that ask for it.
use super::input_focus::{expect_pointer_point, expect_pointer_target, navigated, reply_to};
use super::investigation::owned_page;
use super::navigation::isolated_scope;
use super::*;

fn move_naturally(worker: &mut Worker, context: Reference) {
    worker
        .context_layout
        .entry(context)
        .or_default()
        .pointer_motion = crate::motion::Motion::Natural;
}

fn point(params: &Value) -> (f64, f64) {
    (params["x"].as_f64().unwrap(), params["y"].as_f64().unwrap())
}

/// Answers mouse moves until another command arrives, and returns their points
/// with that command.
async fn travelled(peer: &mut Peer) -> (Vec<(f64, f64)>, Value) {
    let mut points = Vec::new();
    loop {
        let message = tokio::time::timeout_at(deadline(), peer.next()).await;
        let Message::Text(text) = message.unwrap().unwrap().unwrap() else {
            panic!("Expected CDP command");
        };
        let request: Value = serde_json::from_str(&text).unwrap();
        if request["params"]["type"] != "mouseMoved" {
            return (points, request);
        }
        points.push(point(&request["params"]));
        reply(peer, &request, json!({})).await;
    }
}

/// A coordinate click at 400, 300 and the geometry it was observed with.
fn coordinate_click(worker: &mut Worker, page: Reference) -> (Request, Value) {
    let frame = worker.index.page_frame(page, None).unwrap();
    let geometry = json!({"viewport":{"width":1280,"height":720},"visualViewport":{"scale":1}});
    let observation =
        worker
            .inputs
            .observe(page, frame, geometry.clone(), std::time::Instant::now(), 0);
    let request = serde_json::from_value(json!({
        "operation":"page_input","page":page,"observation":observation,
        "actions":[{"kind":"mouse_click","x":400,"y":300,"button":"left"}]
    }))
    .unwrap();
    (request, geometry)
}

async fn expect_geometry(peer: &mut Peer, geometry: Value) {
    isolated_scope(peer, true).await;
    reply_to(
        peer,
        "Runtime.evaluate",
        json!({"result":{"type":"object","value":geometry}}),
    )
    .await;
}

async fn release_group(peer: &mut Peer) {
    reply_to(
        peer,
        "Runtime.evaluate",
        json!({"result":{"type":"boolean","value":true}}),
    )
    .await;
    reply_to(peer, "Runtime.releaseObjectGroup", json!({})).await;
}

#[tokio::test]
async fn natural_movement_reaches_the_exact_point_before_a_coordinate_click() {
    let (mut worker, mut peer, _root, context, page) = owned_page().await;
    move_naturally(&mut worker, context);
    let (request, geometry) = coordinate_click(&mut worker, page);
    let action = tokio::spawn(async move {
        let clicked = worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await;
        (clicked.expect("natural click"), worker)
    });
    expect_geometry(&mut peer, geometry).await;
    let (points, press) = travelled(&mut peer).await;
    // The movement ends at the point, and the click then sends its own move.
    assert!(points.len() > 2, "{points:?}");
    assert_eq!(points[points.len() - 2..], [(400., 300.); 2]);
    assert_eq!(press["params"]["type"], "mousePressed");
    reply(&mut peer, &press, json!({})).await;
    reply_to(&mut peer, "Input.dispatchMouseEvent", json!({})).await;
    let (clicked, worker) = action.await.unwrap();
    assert_eq!(clicked["completedActions"], 1);
    assert!(worker.condition_probes.is_empty());
}

#[tokio::test]
async fn natural_movement_finds_an_element_again_before_clicking_it() {
    let (mut worker, mut peer, _root, context, page) = owned_page().await;
    move_naturally(&mut worker, context);
    let request = serde_json::from_value(json!({
        "operation":"page_action","page":page,
        "locator":{"kind":"css","selector":"#continue"},"action":{"kind":"click"}
    }))
    .unwrap();
    let action = tokio::spawn(async move {
        let clicked = worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await;
        (clicked.expect("natural locator click"), worker)
    });
    isolated_scope(&mut peer, true).await;
    expect_pointer_target(&mut peer).await;
    // The guard is taken off, because the mouse crosses other elements.
    release_group(&mut peer).await;
    let (points, lookup) = travelled(&mut peer).await;
    assert!(points.len() > 1, "{points:?}");
    assert_eq!(points.last(), Some(&(40., 60.)));
    // The element moved while the mouse was on its way.
    assert_eq!(lookup["method"], "Runtime.evaluate");
    reply(
        &mut peer,
        &lookup,
        json!({"result":{"type":"object","subtype":"node","objectId":"Acme-link"}}),
    )
    .await;
    expect_pointer_point(&mut peer, 90).await;
    for phase in ["mouseMoved", "mousePressed", "mouseReleased"] {
        let mouse = command(&mut peer, "Input.dispatchMouseEvent").await;
        assert_eq!(mouse["params"]["type"], phase);
        assert_eq!(point(&mouse["params"]), (90., 60.));
        reply(&mut peer, &mouse, json!({})).await;
    }
    reply_to(
        &mut peer,
        "Runtime.callFunctionOn",
        json!({"result":{"type":"object","value":{"done":true}}}),
    )
    .await;
    release_group(&mut peer).await;
    let (clicked, worker) = action.await.unwrap();
    assert_eq!(clicked["dispatchCompleted"], true);
    // The next movement starts where the click was.
    assert_eq!(worker.pointer_positions[&page], (90., 60.));
    assert!(worker.inputs.held.is_empty());
}

#[tokio::test]
async fn a_page_that_navigates_during_the_movement_gets_no_click() {
    let (mut worker, mut peer, _root, context, page) = owned_page().await;
    move_naturally(&mut worker, context);
    let (request, geometry) = coordinate_click(&mut worker, page);
    let mut action = tokio::spawn(async move {
        worker
            .execute_one(Uuid::new_v4(), request, deadline())
            .await
            .unwrap_err()
    });
    expect_geometry(&mut peer, geometry).await;
    let first = command(&mut peer, "Input.dispatchMouseEvent").await;
    assert_eq!(first["params"]["type"], "mouseMoved");
    send(&mut peer, navigated("frame-acme", None)).await;
    reply(&mut peer, &first, json!({})).await;
    let error = loop {
        tokio::select! {
            done = &mut action => break done.unwrap(),
            Some(Ok(Message::Text(text))) = peer.next() => {
                let request: Value = serde_json::from_str(&text).unwrap();
                assert_ne!(request["params"]["type"], "mousePressed");
                reply(&mut peer, &request, json!({})).await;
            }
        }
    };
    assert_eq!(error.code, "STALE_REFERENCE");
}

/// Answers a drag from 100, 100 to 200, 200. Refuses the move after `accepted`
/// ones, and returns the points it moved through and where it let go.
async fn dragged(natural: bool, accepted: usize) -> (Vec<(f64, f64)>, (f64, f64)) {
    let (mut worker, mut peer, _root, context, page) = owned_page().await;
    if natural {
        move_naturally(&mut worker, context);
    }
    let drag = tokio::spawn(async move {
        let (from, to) = ((100., 100.), (200., 200.));
        worker
            .drag_action(Uuid::new_v4(), page, from, to, deadline())
            .await
    });
    reply_to(&mut peer, "Input.setInterceptDrags", json!({})).await;
    for phase in ["mouseMoved", "mousePressed"] {
        let mouse = command(&mut peer, "Input.dispatchMouseEvent").await;
        assert_eq!(mouse["params"]["type"], phase);
        assert_eq!(point(&mouse["params"]), (100., 100.));
        reply(&mut peer, &mouse, json!({})).await;
    }
    let mut points = Vec::new();
    let mut refused = false;
    let released = loop {
        let mouse = command(&mut peer, "Input.dispatchMouseEvent").await;
        let at = point(&mouse["params"]);
        if mouse["params"]["type"] == "mouseReleased" {
            reply(&mut peer, &mouse, json!({})).await;
            break at;
        }
        assert_eq!(mouse["params"]["buttons"], 1);
        if points.len() == accepted {
            refused = true;
            let refusal = json!({"id":mouse["id"],"sessionId":"session-acme",
                "error":{"code":-32000,"message":"Acme refusal"}});
            send(&mut peer, refusal).await;
        } else {
            points.push(at);
            reply(&mut peer, &mouse, json!({})).await;
        }
    };
    reply_to(&mut peer, "Input.setInterceptDrags", json!({})).await;
    assert_eq!(drag.await.unwrap().is_err(), refused);
    (points, released)
}

#[tokio::test]
async fn a_drag_keeps_its_ten_plain_steps_unless_movement_is_natural() {
    let (points, released) = dragged(false, usize::MAX).await;
    assert_eq!(points.len(), 10);
    for (index, (x, y)) in (1..).zip(points) {
        let expected = 100. + 10. * f64::from(index);
        assert!((x - expected).abs() < 1e-6 && (y - expected).abs() < 1e-6);
    }
    assert_eq!(released, (200., 200.));

    let (points, released) = dragged(true, usize::MAX).await;
    // A hand doesn't move in a straight line.
    let bent = points.iter().any(|(x, y)| (x - y).abs() > 1e-9);
    assert!(bent, "{points:?}");
    assert_eq!(points.last(), Some(&(200., 200.)));
    assert_eq!(released, (200., 200.));
}

#[tokio::test]
async fn a_drag_that_stops_on_its_way_never_drops_on_the_target() {
    let (points, released) = dragged(false, 3).await;
    assert_eq!(points.len(), 3);
    assert_eq!(points.last(), Some(&released));
}
