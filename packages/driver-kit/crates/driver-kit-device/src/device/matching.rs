//! Match a prepared mobile selector against successive observations.
use super::{Refusal, Screen, invalid};
use crate::ui::{Point, Query};
use canonic_driver_kit_core::element::{MobileElement, State};
use serde_json::Value;

/// Every element in the tree, depth first.
#[must_use]
pub fn nodes(root: &Value) -> Vec<&Value> {
    let mut stack = vec![root];
    let mut all = Vec::new();
    while let Some(node) = stack.pop() {
        all.push(node);
        if let Some(children) = node["children"].as_array() {
            stack.extend(children.iter().rev());
        }
    }
    all
}

fn queries(values: &[Value]) -> Result<Vec<Query>, Refusal> {
    if values.is_empty() {
        return Err(Refusal::new("INVALID_ARGUMENT", "missing mobile query"));
    }
    values
        .iter()
        .map(|value| {
            let query: Query = serde_json::from_value(value.clone())
                .map_err(|_| Refusal::new("INVALID_ARGUMENT", "invalid mobile query"))?;
            query.validate().map_err(invalid)?;
            Ok(query)
        })
        .collect()
}

fn matches_any(queries: &[Query], node: &Value) -> Result<bool, Refusal> {
    let mut unknown = false;
    for query in queries {
        match query.observed(node).map_err(invalid)? {
            Some(true) => return Ok(true),
            Some(false) => {}
            None => unknown = true,
        }
    }
    if unknown {
        Err(Refusal::new(
            "INCONCLUSIVE",
            "a label or value was cut short. Use a stable identifier or narrow the scope",
        ))
    } else {
        Ok(false)
    }
}

fn inconclusive() -> Refusal {
    Refusal::new(
        "INCONCLUSIVE",
        "the observation cannot establish this match",
    )
}

fn innermost<'a>(
    node: &'a Value,
    wanted: &[Query],
    eligible: &impl Fn(&Value) -> bool,
    found: &mut Vec<&'a Value>,
) -> Result<(), Refusal> {
    let before = found.len();
    for child in node["children"].as_array().into_iter().flatten() {
        innermost(child, wanted, eligible, found)?;
    }
    if found.len() == before && eligible(node) && matches_any(wanted, node)? {
        found.push(node);
    }
    Ok(())
}

fn rectangle(node: &Value) -> Option<[f64; 4]> {
    let frame = &node["frame"];
    Some([
        frame["x"].as_f64()?,
        frame["y"].as_f64()?,
        frame["width"].as_f64()?,
        frame["height"].as_f64()?,
    ])
}

/// Whether `inner`'s frame lies within `outer`'s.
fn inside(inner: &Value, outer: &Value) -> bool {
    let (Some(a), Some(b)) = (rectangle(inner), rectangle(outer)) else {
        return false;
    };
    a[0] >= b[0] && a[1] >= b[1] && a[0] + a[2] <= b[0] + b[2] && a[1] + a[3] <= b[1] + b[3]
}

/// The shown matches of `element`, after its containers and `nth`. Each
/// carries the `center` a tap takes.
/// # Errors
/// Rejects invalid selectors, incomplete traversal and missing display geometry.
pub fn find(screen: &Screen, element: &MobileElement) -> Result<Vec<Value>, Refusal> {
    Prepared::new(element)?.find(screen)
}

pub struct Prepared {
    target: Vec<Query>,
    containers: Vec<Vec<Query>>,
    nth: Option<u32>,
}

impl Prepared {
    /// Prepare a mobile element selector for repeated matching.
    /// # Errors
    /// Rejects empty or malformed mobile queries.
    pub fn new(element: &MobileElement) -> Result<Self, Refusal> {
        let containers = element
            .containers
            .iter()
            .rev()
            .map(|values| queries(values))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            target: queries(&element.target)?,
            containers,
            nth: element.nth,
        })
    }

    /// Match this prepared selector against an observed screen.
    /// # Errors
    /// Rejects truncated trees, invalid display geometry and inconclusive matches.
    pub fn find(&self, screen: &Screen) -> Result<Vec<Value>, Refusal> {
        if screen.truncated {
            return Err(Refusal::new(
                "INCONCLUSIVE",
                "the accessibility tree was cut short. Wait for a complete view or narrow the scope",
            ));
        }
        if !screen.root.is_object()
            || ["width", "height"]
                .iter()
                .any(|k| screen.display[*k].as_f64().is_none_or(|v| v <= 0.0))
        {
            return Err(inconclusive());
        }
        let all = if self.containers.is_empty() {
            Vec::new()
        } else {
            nodes(&screen.root)
        };
        let visible = |node: &Value| {
            node["states"]["hidden"] != true
                && crate::ui::node_center(node, &screen.display).is_some()
        };
        // Evaluate text only within the selected container, outermost first.
        let mut holders: Option<Vec<&Value>> = None;
        for wanted in &self.containers {
            let mut found = Vec::new();
            for &node in &all {
                if node["states"]["hidden"] != true
                    && holders
                        .as_ref()
                        .is_none_or(|outer| outer.iter().any(|holder| inside(node, holder)))
                    && matches_any(wanted, node)?
                {
                    found.push(node);
                }
            }
            holders = Some(found);
        }
        let mut found = Vec::new();
        let eligible = |node: &Value| {
            visible(node)
                && holders
                    .as_ref()
                    .is_none_or(|outer| outer.iter().any(|holder| inside(node, holder)))
        };
        innermost(&screen.root, &self.target, &eligible, &mut found)?;
        let mut shown: Vec<Value> = found
            .into_iter()
            .map(|node| crate::ui::summary(node).map_err(invalid))
            .collect::<Result<_, _>>()?;
        crate::ui::add_node_centers(&mut shown, &screen.display);
        Ok(match self.nth {
            Some(nth) => nth
                .checked_sub(1)
                .and_then(|index| shown.into_iter().nth(index as usize))
                .into_iter()
                .collect(),
            None => shown,
        })
    }
}

/// Whether a switch or check box is on.
#[must_use]
pub fn checked(node: &Value) -> bool {
    node["states"]["checked"] == true
        || (node["states"]["selected"] == true && node["role"] == "switch")
        || matches!(node["value"].as_str(), Some("1" | "true" | "on" | "On"))
}

#[must_use]
pub fn enabled(node: &Value) -> bool {
    node["states"]["enabled"] != false && node["states"]["disabled"] != true
}

#[must_use]
pub fn describe(node: &Value) -> String {
    let role = node["role"].as_str().unwrap_or("element");
    match node["label"].as_str().filter(|label| !label.is_empty()) {
        Some(label) => format!("{role} '{label}'"),
        None => node["identifier"]
            .as_str()
            .map_or_else(|| role.to_owned(), |id| format!("{role} #{id}")),
    }
}

/// Check whether a matched selection satisfies the expected UI state.
/// # Errors
/// Rejects partial coverage for absence or controls without the queried state.
pub fn satisfies(state: &State, selection: &[Value], complete: bool) -> Result<bool, Refusal> {
    if matches!(state, State::Gone) {
        if !complete && selection.is_empty() {
            return Err(Refusal::new(
                "INCONCLUSIVE",
                "partial accessibility coverage cannot prove absence. Check for an element on the next screen",
            ));
        }
        return Ok(selection.is_empty());
    }
    let [node] = selection else { return Ok(false) };
    let states = &node["states"];
    let known_state = || {
        Refusal::new(
            "INCONCLUSIVE",
            "the control does not expose that state. Check its label or a visible result",
        )
    };
    Ok(match state {
        State::Gone => false,
        State::Visible => true,
        State::Enabled | State::Disabled => {
            let known = states["enabled"].is_boolean() || states["disabled"].is_boolean();
            if !known {
                return Err(known_state());
            }
            enabled(node) == matches!(state, State::Enabled)
        }
        State::On | State::Off => {
            let known = states["checked"].is_boolean()
                || (node["role"] == "switch" && states["selected"].is_boolean())
                || matches!(
                    node["value"].as_str(),
                    Some("1" | "0" | "true" | "false" | "on" | "off" | "On" | "Off")
                );
            if !known {
                return Err(known_state());
            }
            checked(node) == matches!(state, State::On)
        }
        State::Value(expected) => read_value(node)? == expected,
    })
}

/// Read the node's value, falling back to its label.
///
/// # Errors
/// Refuses a secure node or a truncated value or label.
pub fn read_value(node: &Value) -> Result<&str, Refusal> {
    if node["secure"] == true {
        return Err(Refusal::new(
            "PROTECTED_VALUE",
            "a secure field cannot be read",
        ));
    }
    let (field, cut) = if node["value"].is_string() {
        ("value", "valueTruncated")
    } else {
        ("label", "labelTruncated")
    };
    if node[cut] == true {
        return Err(Refusal::new(
            "INCONCLUSIVE",
            "the field text was cut short. Read a shorter value",
        ));
    }
    Ok(node[field].as_str().unwrap_or_default())
}

/// Return the node's validated center point.
///
/// # Errors
/// Refuses a missing, malformed or out-of-range center.
pub fn center(node: &Value) -> Result<Point, Refusal> {
    let point: Point =
        serde_json::from_value(node["center"].clone()).map_err(|_| inconclusive())?;
    point.validate().map_err(invalid)?;
    Ok(point)
}

/// Build a query that identifies one editable field on the current screen.
///
/// # Errors
/// Refuses a field without a usable identifier or label, an invalid query,
/// or a match that cannot be shown to be unique.
pub fn edit_query(screen: &Screen, node: &Value) -> Result<Query, Refusal> {
    let identifier = node["identifier"]
        .as_str()
        .filter(|s| !s.is_empty() && node["identifierTruncated"] != true)
        .map(str::to_owned);
    let label = if node["labelTruncated"] != true && node["secure"] != true {
        node["label"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(|text| crate::ui::TextMatch {
                text: text.to_owned(),
                mode: "exact".into(),
                case_sensitive: true,
            })
    } else {
        None
    };
    if identifier.is_none() && label.is_none() {
        return Err(Refusal::new(
            "FOCUS_NOT_PROVEN",
            "replacement needs a stable field identifier or label",
        ));
    }
    let mut query = Query {
        identifier,
        role: node["role"].as_str().map(str::to_owned),
        label: None,
        value: None,
    };
    if query.identifier.is_some() {
        let (found, cut) = query.find_matches(&screen.root, 2).map_err(invalid)?;
        if !cut && found.len() == 1 {
            return Ok(query);
        }
    }
    query.label = label;
    let (found, cut) = query.find_matches(&screen.root, 2).map_err(invalid)?;
    if cut || found.len() != 1 {
        return Err(Refusal::new(
            "INCONCLUSIVE",
            "the field is not unique. Give it a distinct identifier or label",
        ));
    }
    Ok(query)
}
