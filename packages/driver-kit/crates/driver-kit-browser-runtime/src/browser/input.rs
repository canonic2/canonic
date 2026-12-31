//! Typed native input, short-lived viewport observations and owned held state.

pub use canonic_driver_kit_browser_contracts::input::*;
use serde_json::{Value, json};

/// One CSS viewport coordinate of native input.
pub fn coordinate_schema() -> Value {
    json!({"type":"number","minimum":0,"maximum":8192,"description":"CSS viewport coordinate; must also be strictly inside the observed viewport"})
}
pub fn schemas(reference: &Value) -> Vec<Value> {
    let object = |properties, required: &[&str]| json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});
    let point = coordinate_schema();
    let button = json!({"enum":["left","right","middle"],"default":"left"});
    let key = json!({"type":"string","minLength":1,"maxLength":128});
    let text = json!({"type":"string","maxLength":16384});
    let delay = json!({"type":"integer","minimum":0,"maximum":1000,"default":0});
    let mut actions = Vec::new();
    for kind in [
        "mouse_move",
        "mouse_down",
        "mouse_click",
        "mouse_wheel",
        "touch_tap",
    ] {
        let mut properties = json!({"kind":{"const":kind},"x":point,"y":point});
        let mut required = vec!["kind", "x", "y"];
        match kind {
            "mouse_move" => {
                properties["steps"] =
                    json!({"type":"integer","minimum":1,"maximum":100,"default":1})
            }
            "mouse_down" | "mouse_click" => {
                properties["button"] = button.clone();
                if kind == "mouse_click" {
                    properties["clickCount"] =
                        json!({"type":"integer","minimum":1,"maximum":3,"default":1});
                    properties["delayMs"] = delay.clone();
                }
            }
            "mouse_wheel" => {
                for field in ["deltaX", "deltaY"] {
                    properties[field] = json!({"type":"number","minimum":-100000,"maximum":100000});
                    required.push(field);
                }
            }
            _ => {}
        }
        actions.push(object(properties, &required));
    }
    actions.push(object(
        json!({"kind":{"const":"mouse_up"},"button":button}),
        &["kind"],
    ));
    for kind in ["key_down", "key_up", "key_press"] {
        let mut properties = json!({"kind":{"const":kind},"key":key});
        if kind == "key_press" {
            properties["delayMs"] = delay.clone();
        }
        actions.push(object(properties, &["kind", "key"]));
    }
    for kind in ["type", "insert_text"] {
        let mut properties = json!({"kind":{"const":kind},"text":text});
        if kind == "type" {
            properties["delayMs"] = delay.clone();
        }
        actions.push(object(properties, &["kind", "text"]));
    }
    actions.push(object(json!({"kind":{"const":"delay"},"durationMs":{"type":"integer","minimum":0,"maximum":30000}}),&["kind","durationMs"]));
    vec![
        object(
            json!({"operation":{"const":"page_input"},"page":reference,"observation":reference,"actions":{"type":"array","minItems":1,"maxItems":64,"items":{"oneOf":actions}}}),
            &["operation", "page", "actions"],
        ),
        object(
            json!({"operation":{"const":"input_release"}}),
            &["operation"],
        ),
    ]
}

pub fn status_schema(reference: &Value) -> Value {
    let count = json!({"type":"integer","minimum":0,"maximum":256});
    let flag = json!({"type":"boolean"});
    json!({"type":"object","additionalProperties":false,"required":["observations","observationTtlMs","pages"],"properties":{
        "observations":count,"observationTtlMs":{"const":10000},"pages":{"type":"array","maxItems":256,"items":{"type":"object","additionalProperties":false,"required":["page","state"],"properties":{"page":reference,"state":{"type":"object","additionalProperties":false,"required":["possiblyHeldKeys","possiblyHeldButtons","touchUncertain","uncertain","pendingNativeCalls","cleanupFailed","unknownKeyReleases","unknownButtonReleases"],"properties":{
            "possiblyHeldKeys":count,"possiblyHeldButtons":{"type":"array","maxItems":3,"items":{"enum":["left","right","middle"]}},"touchUncertain":flag,"uncertain":flag,"pendingNativeCalls":{"type":"integer","minimum":0,"maximum":1},"cleanupFailed":flag,"unknownKeyReleases":count,"unknownButtonReleases":count,"holdExpiresInMs":{"type":["integer","null"],"minimum":0,"maximum":30000},"expiryAttempted":flag
        }}}}}
    }})
}

/// Decode a viewer's input using the same bounds as native page input.
/// Only the viewer wire format uses `action` for the input discriminator.
pub fn viewer_request(
    page: super::contract::Reference,
    input: &Value,
) -> crate::error::Result<super::contract::Request> {
    let invalid = || crate::error::Error::invalid("Invalid browser input");
    let mut request = json!({"operation":"page_input","page":page,"actions":input["actions"]});
    if !input["observation"].is_null() {
        request["observation"] = input["observation"].clone();
    }
    for action in request["actions"].as_array_mut().ok_or_else(invalid)? {
        let fields = action.as_object_mut().ok_or_else(invalid)?;
        let kind = fields.remove("action").ok_or_else(invalid)?;
        if fields.insert("kind".into(), kind).is_some() {
            return Err(invalid());
        }
    }
    static SCHEMA: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        let reference = super::contract::schemas()["request"]["$defs"]["browserReference"].clone();
        schemas(&reference).remove(0)
    });
    crate::schema::validate(&SCHEMA, &request)?;
    serde_json::from_value(request).map_err(|_| invalid())
}

#[test]
fn viewer_input_uses_native_limits_and_rejects_conflicting_tags() {
    let page = super::contract::Reference {
        connection_id: uuid::Uuid::new_v4(),
        id: uuid::Uuid::new_v4(),
        generation: uuid::Uuid::new_v4(),
    };
    let mut input = json!({"actions":[{"action":"key_press","key":"A"}]});
    assert!(viewer_request(page, &input).is_ok());
    input["actions"][0]["kind"] = json!("mouse_up");
    assert!(viewer_request(page, &input).is_err());
    assert!(
        viewer_request(
            page,
            &json!({"actions":[{"action":"delay","durationMs":30001}]})
        )
        .is_err()
    );
}
