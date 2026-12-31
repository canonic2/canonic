//! Exercise the public selector and input APIs without a connected target.
use canonic_driver_kit::{Element, Locator, Selector, device, element::State, ui};
use serde_json::json;

#[test]
fn literal_rust_selectors_round_trip_and_keep_nearest_container_first() {
    let selector = Selector::new("button")
        .named("/Save/")
        .within("row", Some("Acme"))
        .within("dialog", None)
        .nth(2);
    let wire = json!({"role":"button","name":"/Save/","within":[
        {"role":"row","name":"Acme"},{"role":"dialog"}],"nth":2});
    assert_eq!(serde_json::to_value(&selector).unwrap(), wire);
    let decoded: Selector = serde_json::from_value(wire).unwrap();
    let element: Element = selector.element().unwrap();
    assert_eq!(element, decoded.element().unwrap());
    let locator: Locator = element.locator();
    let browser = locator.selector().unwrap();
    assert!(browser.contains(r#"[name="/Save/"s]"#));
    assert!(browser.ends_with("visible=true >> nth=1"));
    let mobile = element.mobile().unwrap();
    assert_eq!(mobile.nth, Some(2));
    assert_eq!(mobile.target[0]["label"]["mode"], "exact");
    assert_eq!(mobile.containers[0][0]["role"], "Cell");
    assert_eq!(mobile.containers[1][0]["role"], "alert");
}

#[test]
fn selectors_validate_the_frame_and_position_before_use() {
    let button = Selector::new("button");
    for invalid in [
        button.clone().in_frame(" "),
        button.clone().in_frame("x".repeat(1000)),
        button.clone().nth(0),
        button.clone().within("text", Some("Acme")),
        Selector::new("field"),
    ] {
        assert!(invalid.element().is_err());
    }
    let framed = button.in_frame("Acme").element().unwrap();
    assert_eq!(framed.frame.as_deref(), Some("Acme"));
    assert!(framed.mobile().is_err());
}

#[test]
fn mobile_input_rejects_uncertain_or_invalid_evidence_before_dispatch() {
    let node = json!({"identifier":"acme.field","role":"text_field","value":"1","secure":true});
    let screen = device::Screen {
        complete: true,
        truncated: true,
        root: node.clone(),
        display: json!({"width":100,"height":100}),
    };
    assert_eq!(
        device::edit_query(&screen, &node).unwrap_err().code,
        "INCONCLUSIVE"
    );
    for field in ["secure", "valueTruncated"] {
        let control = json!({"value":"1", (field):true});
        assert!(!device::checked(&control));
        for state in [State::On, State::Off] {
            assert_eq!(
                device::satisfies(&state, std::slice::from_ref(&control), true)
                    .unwrap_err()
                    .code,
                "INCONCLUSIVE"
            );
        }
    }
    let mut matches = json!([{"center":{"x":0.2,"y":0.3}}]);
    ui::add_centers(&mut matches, &screen.display);
    assert!(device::center(&matches[0]).is_err());
}

#[test]
fn mobile_gestures_and_chords_share_preflight_checks() {
    assert!(device::mobile_key("Ctrl-Control-A").is_err());
    assert!(
        device::Action::Key {
            key: "a".into(),
            modifiers: vec!["control".into(), "control".into()],
        }
        .validate()
        .is_err()
    );
}
