//! Bounded accessibility queries and geometry checks, independent of native I/O.
use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
mod query;
pub mod semantic;
pub use query::{PreparedQuery, Query, TextMatch};

/// Shared role vocabulary; unknown native roles remain available for exact queries.
#[must_use]
pub fn canonical_role(role: &str) -> &str {
    match role {
        "AXApplication" | "application" => "application",
        "AXButton" | "Button" | "button" => "button",
        "AXStaticText" | "StaticText" | "text" => "text",
        "AXTextField" | "TextField" | "text_field" => "text_field",
        "AXSecureTextField" | "SecureTextField" | "secure_text_field" => "secure_text_field",
        "AXTextArea" | "TextArea" | "text_area" => "text_area",
        // iOS reports UISwitch as AXCheckBox; Android check boxes keep `checkbox`.
        "AXCheckBox" | "AXSwitch" | "switch" => "switch",
        "checkbox" => "checkbox",
        "radio_button" => "radio_button",
        "AXSlider" | "slider" => "slider",
        "AXImage" | "image" => "image",
        "AXScrollArea" | "scroll_view" => "scroll_view",
        "AXAlert" | "alert" => "alert",
        _ => role,
    }
}

/// Gives every platform's nodes the shared shape: a canonical `role` with the
/// platform's own in `nativeRole`, an `elementId` where native producers write
/// `elementRef`, and no value for secure fields.
pub fn normalize_roles(node: &mut Value) {
    let Some(fields) = node.as_object_mut() else {
        return;
    };
    if fields.get("secure") == Some(&json!(true)) {
        fields.remove("value");
    }
    if let Some(id) = fields.remove("elementRef") {
        fields.insert("elementId".into(), id);
    }
    if let Some(role) = fields
        .get("role")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        fields
            .entry("nativeRole")
            .or_insert_with(|| json!(role.clone()));
        fields.insert("role".into(), json!(canonical_role(&role)));
    }
    if let Some(children) = node["children"].as_array_mut() {
        for child in children {
            normalize_roles(child);
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
/// Shared millisecond bounds for complete mobile gestures at every adapter boundary.
///
/// # Errors
/// Rejects gestures longer than 10 seconds.
pub fn validate_gesture_duration(duration: u64) -> Result<()> {
    if duration > 10_000 {
        return Err(Error::invalid(format!(
            "durationMs must be between 0 and 10000; received {duration}"
        )));
    }
    Ok(())
}
impl Point {
    pub(crate) fn parse(value: &Value) -> Result<[f64; 2]> {
        Self::deserialize(value)
            .map_err(|_| Error::invalid("Invalid normalized point"))?
            .validate()
    }

    /// # Errors
    /// Rejects nonfinite coordinates and values outside the unit square.
    pub fn validate(&self) -> Result<[f64; 2]> {
        if !self.x.is_finite()
            || !self.y.is_finite()
            || !(0.0..=1.0).contains(&self.x)
            || !(0.0..=1.0).contains(&self.y)
        {
            return Err(Error::invalid(
                "Points must be finite normalized coordinates in 0..1",
            ));
        }
        Ok([self.x, self.y])
    }
}
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Display {
    pub display_id: String,
    pub geometry_version: String,
}
impl Display {
    /// # Errors
    /// Returns `STALE_GEOMETRY` for a different display or capture size.
    pub fn validate(&self, width: u32, height: u32) -> Result<()> {
        if self.display_id != "main" || self.geometry_version != format!("{width}x{height}") {
            return Err(Error::new(
                "STALE_GEOMETRY",
                "Display geometry changed; capture a fresh screenshot",
            ));
        }
        Ok(())
    }
}

/// Visit a tree in document order without copying its nodes.
pub(crate) fn walk(root: &Value) -> impl Iterator<Item = &Value> {
    let mut stack = vec![root];
    std::iter::from_fn(move || {
        let node = stack.pop()?;
        if let Some(children) = node["children"].as_array() {
            stack.extend(children.iter().rev());
        }
        Some(node)
    })
}

/// Project one node without descendants, cached coordinates or protected values.
///
/// # Errors
/// Rejects non-object nodes from the platform.
pub fn summary(node: &Value) -> Result<Value> {
    Ok(Value::Object(
        node.as_object()
            .ok_or_else(|| Error::new("PLATFORM_PROTOCOL", "UI node is not an object"))?
            .iter()
            .filter(|(key, _)| {
                !(matches!(key.as_str(), "children" | "center")
                    || node["secure"] == true && key.as_str() == "value")
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    ))
}

/// Adds each match's frame center as the display fraction that taps take.
/// A center outside the display, or a frame or display without usable
/// numbers, gets no point rather than a guess.
pub fn add_centers(matches: &mut Value, display: &Value) {
    if let Some(nodes) = matches.as_array_mut() {
        add_node_centers(nodes, extent(display));
    }
}

pub(crate) fn add_node_centers(nodes: &mut [Value], display: Option<[f64; 4]>) {
    for element in nodes {
        if let Some(point) = display.and_then(|area| node_center(element, area)) {
            element["center"] = json!({"x":point.x,"y":point.y});
        } else if let Some(fields) = element.as_object_mut() {
            fields.remove("center");
        }
    }
}

/// Display origin and size in the same units as accessibility frames.
pub(crate) fn extent(display: &Value) -> Option<[f64; 4]> {
    let width = display["width"].as_f64()?;
    let height = display["height"].as_f64()?;
    let origin = |axis: &str| display.get(axis).map_or(Some(0.0), Value::as_f64);
    (width > 0.0 && height > 0.0).then_some([origin("x")?, origin("y")?, width, height])
}

pub(crate) fn node_center(element: &Value, [x, y, width, height]: [f64; 4]) -> Option<Point> {
    let frame = &element["frame"];
    let w = frame["width"].as_f64()?;
    let h = frame["height"].as_f64()?;
    let point = Point {
        x: (frame["x"].as_f64()? + w / 2.0 - x) / width,
        y: (frame["y"].as_f64()? + h / 2.0 - y) / height,
    };
    (w > 0.0 && h > 0.0 && point.validate().is_ok()).then_some(point)
}
/// # Errors
/// Rejects invalid PNG headers and dimensions outside `1..=16384`.
pub fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return Err(Error::new(
            "PLATFORM_PROTOCOL",
            "Native capture returned invalid PNG",
        ));
    }
    let width = u32::from_be_bytes(
        bytes[16..20]
            .try_into()
            .map_err(|_| Error::new("PLATFORM_PROTOCOL", "Invalid PNG width"))?,
    );
    let height = u32::from_be_bytes(
        bytes[20..24]
            .try_into()
            .map_err(|_| Error::new("PLATFORM_PROTOCOL", "Invalid PNG height"))?,
    );
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return Err(Error::new(
            "PLATFORM_PROTOCOL",
            "Invalid capture dimensions",
        ));
    }
    Ok((width, height))
}
#[must_use]
pub fn focused_editable(node: &Value) -> bool {
    node["states"]["focused"].as_bool() == Some(true)
        && matches!(
            node["role"].as_str(),
            Some(
                "AXTextField"
                    | "AXTextArea"
                    | "AXSecureTextField"
                    | "text_field"
                    | "text_area"
                    | "secure_text_field"
            )
        )
        || node["children"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(focused_editable))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn normalization_preserves_native_role_query_aliases() {
        for native in [
            "AXApplication",
            "AXButton",
            "AXStaticText",
            "AXTextField",
            "AXSecureTextField",
            "AXTextArea",
            "AXCheckBox",
            "AXSwitch",
            "AXSlider",
            "AXImage",
            "AXScrollArea",
            "AXAlert",
            "AXUnknownRole",
        ] {
            let original = json!({"role":native});
            let mut normalized = original.clone();
            normalize_roles(&mut normalized);
            for alias in [
                native,
                native.strip_prefix("AX").unwrap(),
                canonical_role(native),
            ] {
                let query: Query = serde_json::from_value(json!({"role":alias})).unwrap();
                for root in [&original, &normalized] {
                    assert_eq!(
                        query.find(root, 10).unwrap()["matches"]
                            .as_array()
                            .unwrap()
                            .len(),
                        1,
                        "{alias} must match {root}"
                    );
                }
            }
        }
    }
    #[test]
    fn role_queries_match_both_backends_and_preserve_native_evidence() {
        let mut simulator = json!({"role":"AXApplication","children":[{"role":"AXButton","label":"Continue"},{"role":"AXSecureTextField","secure":true}]});
        normalize_roles(&mut simulator);
        assert_eq!(simulator["children"][0]["role"], "button");
        assert_eq!(simulator["children"][0]["nativeRole"], "AXButton");
        let physical =
            json!({"role":"application","children":[{"role":"button","label":"Continue"}]});
        for role in ["button", "AXButton", "Button"] {
            let query: Query = serde_json::from_value(json!({"role":role})).unwrap();
            for root in [&simulator, &physical] {
                assert_eq!(
                    query.find(root, 10).unwrap()["matches"]
                        .as_array()
                        .unwrap()
                        .len(),
                    1
                );
            }
        }
        let before = simulator.clone();
        normalize_roles(&mut simulator);
        assert_eq!(simulator, before);
    }
    #[test]
    fn mobile_focus_uses_editable_roles_across_both_platforms() {
        for role in [
            "AXTextField",
            "AXTextArea",
            "AXSecureTextField",
            "text_field",
            "text_area",
            "secure_text_field",
        ] {
            let field = json!({"role":role,"states":{"focused":true}});
            assert!(focused_editable(&field));
            assert!(focused_editable(
                &json!({"role":"application","children":[field]})
            ));
            assert!(!focused_editable(
                &json!({"role":role,"states":{"focused":false}})
            ));
        }
        assert!(!focused_editable(
            &json!({"role":"button","states":{"focused":true}})
        ));
        assert!(!focused_editable(&json!({"role":"text_field"})));
    }
    #[test]
    fn match_centers_follow_the_reported_display_not_a_model_size() {
        // A zoomed 390x844 phone reports a 320x693 display.
        let mut matches = json!([
            {"frame":{"x":0.0,"y":470.0,"width":320.0,"height":30.0}},
            {"frame":{"x":0.0,"y":900.0,"width":320.0,"height":30.0}},
            {"frame":{"available":false}},
            {"frame":{"x":10.0,"y":10.0,"width":0.0,"height":10.0}}
        ]);
        add_centers(&mut matches, &json!({"x":0,"y":0,"width":320,"height":693}));
        let center = &matches[0]["center"];
        assert_eq!(center["x"], 0.5);
        assert!((center["y"].as_f64().unwrap() - 485.0 / 693.0).abs() < 1e-9);
        for index in 1..4 {
            assert!(matches[index].get("center").is_none());
        }
        let mut offset = json!([{"frame":{"x":100,"y":100,"width":100,"height":100}}]);
        add_centers(
            &mut offset,
            &json!({"x":100,"y":100,"width":200,"height":200}),
        );
        assert_eq!(offset[0]["center"], json!({"x":0.25,"y":0.25}));
        let mut unknown = json!([{"frame":{"x":0,"y":0,"width":10,"height":10}}]);
        add_centers(&mut unknown, &Value::Null);
        assert!(unknown[0].get("center").is_none());
    }
    #[test]
    fn gesture_duration_includes_zero_and_rejects_overflow_at_every_boundary() {
        for duration in [0, 1, 50, 500, 10_000] {
            validate_gesture_duration(duration).unwrap();
        }
        for duration in [10_001, u64::MAX] {
            assert_eq!(
                validate_gesture_duration(duration).unwrap_err().code,
                "INVALID_ARGUMENT"
            );
        }
    }
    #[test]
    fn geometry_rejects_stale_input() {
        let display = Display {
            display_id: "main".into(),
            geometry_version: "100x200".into(),
        };
        assert_eq!(
            display.validate(200, 100).unwrap_err().code,
            "STALE_GEOMETRY"
        );
        assert!(
            Point {
                x: f64::NAN,
                y: 0.5
            }
            .validate()
            .is_err()
        );
    }
}
