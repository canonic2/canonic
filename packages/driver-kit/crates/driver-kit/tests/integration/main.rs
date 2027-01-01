//! Driver Kit contracts exercised without a simulator or browser installation.
#![allow(clippy::unwrap_used)]
mod desktop;
mod selection;
mod session;
use canonic_driver_kit::{
    BrowserRequest, DeviceRequest, Selector,
    browser_reference::Reference,
    capability::{Adjustment, Destination, Owner, Scope},
    device, ui,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn page(connection_id: Uuid, id: u128) -> Reference {
    Reference {
        connection_id,
        id: Uuid::from_u128(id),
        generation: Uuid::from_u128(id),
    }
}

#[test]
fn device_positions_count_only_visible_matches() {
    let selector: Selector = serde_json::from_value(json!({"role":"button","name":"Buy"})).unwrap();
    let mut mobile = selector.element().unwrap().mobile().unwrap();
    let button = |x, hidden| {
        json!({"role":"button","label":"Buy","states":{"hidden":hidden},
        "frame":{"x":x,"y":10,"width":20,"height":20},"children":[]})
    };
    let mut tree = device::Screen {
        complete: true,
        truncated: false,
        root: json!({"children":[button(0,true),button(10,false),button(60,false),button(110,false)]}),
        display: json!({"width":100,"height":100}),
    };
    let matches = device::find(&tree, &mobile).unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["center"], json!({"x":0.2,"y":0.2}));
    assert!(matches[0].get("children").is_none());
    mobile.nth = Some(2);
    assert_eq!(device::find(&tree, &mobile).unwrap(), matches[1..]);
    mobile.nth = Some(0);
    assert_eq!(device::find(&tree, &mobile).unwrap(), Vec::<Value>::new());
    mobile.nth = None;
    tree.display["x"] = json!("unknown");
    assert_eq!(
        device::find(&tree, &mobile).unwrap_err().code,
        "INCONCLUSIVE"
    );
}

#[test]
fn portable_requests_accept_advanced_capabilities_and_reject_unknown_fields() {
    let page = page(Uuid::new_v4(), 1);
    let request: BrowserRequest = serde_json::from_value(json!({"operation":"batch","requests":[
        {"operation":"page_screenshot","page":page,"capture":{"fullPage":true}},
        {"operation":"page_navigate","page":page,"navigation":{"kind":"reload"}},
        {"operation":"page_input","page":page,"actions":[{"kind":"insert_text","text":"Hello"}]}
    ]}))
    .unwrap();
    assert_eq!(request.validate(), Err("INPUT_OBSERVATION_REQUIRED"));
    let BrowserRequest::Batch { requests } = request else {
        panic!()
    };
    assert_eq!(requests.len(), 3);
    requests[0].validate().unwrap();
    requests[1].validate().unwrap();
    assert!(
        matches!(&requests[0], BrowserRequest::PageScreenshot{capture,..} if capture.full_page)
    );
    assert!(
        serde_json::from_value::<BrowserRequest>(
            json!({"operation":"page_list","unexpected":true})
        )
        .is_err()
    );
}

#[test]
fn advanced_device_requests_are_validated_without_a_platform() {
    let invalid: [DeviceRequest; 9] = [
        DeviceRequest::Wait {
            conditions: Vec::new(),
            timeout_ms: 500,
            allow_partial: false,
        },
        DeviceRequest::VolumeSet {
            destination: Destination::MusicStream,
            value: Some(1),
            adjust: Some(Adjustment::Up),
            observe_for_ms: None,
        },
        DeviceRequest::PreviewStop {
            preview_id: String::new(),
        },
        DeviceRequest::RecordingStart {
            max_duration_ms: Some(600_001),
        },
        DeviceRequest::ControlAcquire {
            owner: Owner::Viewer,
            viewer_id: None,
            expected_version: 1,
        },
        DeviceRequest::ControlAcquire {
            owner: Owner::Agent,
            viewer_id: Some("acme-viewer".into()),
            expected_version: 1,
        },
        DeviceRequest::UiFind {
            scope: Scope::App { app_id: " ".into() },
            allow_partial: true,
            query: ui::Query {
                role: Some("button".into()),
                ..Default::default()
            },
            limit: None,
        },
        DeviceRequest::UiSnapshot {
            scope: Scope::App { app_id: " ".into() },
            allow_partial: true,
            max_bytes: None,
            limit: None,
        },
        DeviceRequest::UiSnapshot {
            scope: Scope::Display,
            allow_partial: true,
            max_bytes: None,
            limit: Some(65_537),
        },
    ];
    for request in invalid {
        assert!(request.validate().is_err());
    }
    assert!(
        DeviceRequest::RecordingStart {
            max_duration_ms: Some(1500)
        }
        .validate()
        .is_ok()
    );
}
