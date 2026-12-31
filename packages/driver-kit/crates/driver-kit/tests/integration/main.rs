//! Driver Kit contracts exercised without a simulator or browser installation.
#![allow(clippy::unwrap_used)]
mod desktop;
use canonic_driver_kit::{
    browser_core::Request as BrowserRequest,
    browser_reference::Reference,
    capability::{Adjustment, Destination, Request as CapabilityRequest},
    device,
    element::Selector,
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
    let tree = device::Screen {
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
    let BrowserRequest::Batch { requests } = request else {
        panic!()
    };
    assert_eq!(requests.len(), 3);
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
    let invalid: [CapabilityRequest; 4] = [
        CapabilityRequest::Wait {
            conditions: Vec::new(),
            timeout_ms: 500,
            allow_partial: false,
        },
        CapabilityRequest::VolumeSet {
            destination: Destination::MusicStream,
            value: Some(1),
            adjust: Some(Adjustment::Up),
            observe_for_ms: None,
        },
        CapabilityRequest::PreviewStop {
            preview_id: String::new(),
        },
        CapabilityRequest::RecordingStart {
            max_duration_ms: Some(600_001),
        },
    ];
    for request in invalid {
        assert!(request.validate().is_err());
    }
    assert!(
        CapabilityRequest::<()>::RecordingStart {
            max_duration_ms: Some(1500)
        }
        .validate()
        .is_ok()
    );
}
