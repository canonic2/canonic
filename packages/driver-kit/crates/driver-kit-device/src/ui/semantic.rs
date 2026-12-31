//! Pure uniqueness, reference freshness and condition rules over bounded observations.
use crate::ui::Query;
use canonic_driver_kit_core::error::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};

/// An element is either a current query or a snapshot-qualified element id.
#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Target {
    Query {
        query: Query,
    },
    Reference {
        #[serde(rename = "snapshotId")]
        snapshot_id: String,
        #[serde(rename = "elementId")]
        element_ref: String,
    },
}
/// # Errors
/// Requires exactly one valid normalized point or element.
pub fn validate_pointer(args: &Value) -> Result<()> {
    if args.get("point").is_some() == args.get("element").is_some() {
        return Err(Error::invalid("Supply exactly one of point or element"));
    }
    if let Some(target) = args.get("element") {
        parse_target(target)?;
    } else {
        super::Point::parse(&args["point"])?;
    }
    Ok(())
}
/// # Errors
/// Rejects malformed queries, incomplete references and mixed target forms.
pub fn parse_target(value: &Value) -> Result<Target> {
    let target = Target::deserialize(value)
        .map_err(|_| Error::invalid("Supply query, or snapshotId and elementId"))?;
    target.validate()?;
    Ok(target)
}

impl Target {
    /// # Errors
    /// Reject invalid query matchers and blank reference identifiers.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Query { query } => query.validate(),
            Self::Reference {
                snapshot_id,
                element_ref,
            } if snapshot_id.trim().is_empty() || element_ref.trim().is_empty() => {
                Err(Error::invalid("A reference needs snapshotId and elementId"))
            }
            Self::Reference { .. } => Ok(()),
        }
    }
}

/// Partial scope is not traversal truncation: uniqueness can be proved inside
/// an untruncated frontmost-app scope, but absence on a partial tree stays unknown.
///
/// # Errors
/// Fails when the query is invalid or the observation cannot establish a
/// single match within its scope.
pub fn unique(query: &Query, snapshot: &Value) -> Result<Value> {
    let (matches, truncated) = query.find_matches(&snapshot["root"], 8)?;
    let complete = snapshot["truncated"] != true && !truncated;
    let code = match matches.as_slice() {
        [] if complete && snapshot["quality"] == "complete" => "ELEMENT_NOT_FOUND",
        [] => "INCONCLUSIVE",
        [element] if complete => return Ok(element.clone()),
        [_] => "UNIQUENESS_UNPROVEN",
        _ => "AMBIGUOUS_ELEMENT",
    };
    Err(Error::new(code, "Narrow the query within the exposed scope or read a fresh reference")
        .details(json!({"choices":matches,"quality":snapshot["quality"],"coverage":snapshot["coverage"],"truncated":snapshot["truncated"],"queryTruncated":truncated})))
}

// The named tree is the identity proof, including labels in sibling rows.
fn node<'a>(root: &'a Value, reference: &str) -> Result<Option<&'a Value>> {
    if reference.trim().is_empty() {
        return Err(stale("unproven", "Missing element identity"));
    }
    let mut found = None;
    for entry in super::walk(root) {
        if entry["identifierTruncated"] == true
            || entry["labelTruncated"] == true
            || (entry["secure"] != true && entry["valueTruncated"] == true)
        {
            return Err(stale("unproven", "Element identity was cut short"));
        }
        if entry["elementId"] == reference && found.replace(entry).is_some() {
            return Err(stale("unproven", "Duplicate element identity"));
        }
    }
    Ok(found)
}

/// Whether two values are equal, leaving out the `ignored` fields of objects.
fn equal_except(one: &Value, other: &Value, ignored: &[&str]) -> bool {
    match (one.as_object(), other.as_object()) {
        (Some(one), Some(other)) => one
            .keys()
            .chain(other.keys())
            .all(|key| ignored.contains(&key.as_str()) || one.get(key) == other.get(key)),
        _ => one == other,
    }
}

/// Whether anything in the subtree names it to a person or a test.
fn named(node: &Value) -> bool {
    ["identifier", "label", "value"].iter().any(|field| {
        (*field != "value" || node["secure"] != true)
            && node[field].as_str().is_some_and(|text| !text.is_empty())
    }) || node["children"]
        .as_array()
        .is_some_and(|children| children.iter().any(named))
}

/// Walk two trees together and return the `fresh` node in the place of
/// `reference`. Everything named must match, in order; position numbers,
/// frames, keyboard focus and nodes without any name, such as the moving parts
/// of an animation, are left out. The error is the first node that differs.
fn counterpart<'a>(
    old: &'a Value,
    fresh: &'a Value,
    reference: &str,
) -> std::result::Result<Option<&'a Value>, &'a Value> {
    if !equal_except(old, fresh, &["elementId", "frame", "states", "children"])
        || !equal_except(&old["states"], &fresh["states"], &["focused"])
    {
        return Err(old);
    }
    let mut found = (old["elementId"] == reference).then_some(fresh);
    let shown = |node: &'a Value| {
        let children = node["children"].as_array().into_iter().flatten();
        children.filter(|child| named(child))
    };
    let (mut before, mut now) = (shown(old), shown(fresh));
    loop {
        match (before.next(), now.next()) {
            (None, None) => return Ok(found),
            (Some(old), Some(fresh)) => found = counterpart(old, fresh, reference)?.or(found),
            (Some(only), None) | (None, Some(only)) => return Err(only),
        }
    }
}

/// Positional refs never become durable IDs. A reference survives only changes
/// in unnamed parts of the screen, while its element stays in place. Any other
/// change could leave an identical control that belongs to something else, such
/// as the same button of the row that replaced this one.
///
/// # Errors
/// Rejects a missing, moved or changed element, a different foreground app
/// or insufficient evidence to confirm the reference.
pub fn revalidate(old: &Value, fresh: &Value, reference: &str) -> Result<Value> {
    let previous = node(&old["root"], reference)?.ok_or_else(|| {
        Error::new(
            "ELEMENT_NOT_FOUND",
            "Reference was not present in its snapshot",
        )
    })?;
    if old["pid"] != fresh["pid"] || old["foregroundApp"] != fresh["foregroundApp"] {
        return Err(stale("app", "Another app or process is in front"));
    }
    if old["truncated"] == true || fresh["truncated"] == true {
        return Err(stale("unproven", "The accessibility tree was cut short"));
    }
    let current = if old["root"] == fresh["root"] {
        previous
    } else {
        let relocated = relocate(old, fresh, previous)?;
        let id = relocated["elementId"].as_str().unwrap_or_default();
        node(&fresh["root"], id)?.ok_or_else(|| stale("unproven", "Missing element identity"))?
    };
    super::summary(current)
}

fn relocate<'a>(old: &'a Value, fresh: &'a Value, previous: &Value) -> Result<&'a Value> {
    let id = previous["elementId"].as_str().unwrap_or_default();
    if !named(previous) {
        return Err(stale(
            "unproven",
            "The screen changed, and nothing shows this is still the same element",
        ));
    }
    match counterpart(&old["root"], &fresh["root"], id) {
        Ok(Some(current)) if current["frame"] == previous["frame"] => Ok(current),
        Ok(_) => Err(stale("moved", "The element moved")),
        Err(_) if fresh["quality"] == "complete" && node(&fresh["root"], id)?.is_none() => {
            Err(Error::new(
                "ELEMENT_NOT_FOUND",
                "The element is no longer on screen; read the screen again",
            ))
        }
        Err(changed) => {
            let mut error = stale("changed", "The screen changed");
            if let Some(details) = &mut error.details {
                details["change"] = json!({"role":changed["role"],"identifier":changed["identifier"],"label":changed["label"]});
            }
            Err(error)
        }
    }
}

fn stale(reason: &str, message: &str) -> Error {
    Error::new(
        "STALE_ELEMENT",
        format!("{message}; read the screen again or use a query"),
    )
    .details(json!({"reason":reason}))
}

#[derive(Debug, Deserialize, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Condition {
    Exists {
        query: Query,
    },
    Gone {
        query: Query,
    },
    Value {
        query: Query,
        value: crate::ui::TextMatch,
    },
    State {
        query: Query,
        state: String,
        equals: bool,
    },
    Foreground {
        #[serde(rename = "appId")]
        bundle_id: String,
    },
}

pub(crate) fn default_wait_ms() -> u64 {
    10_000
}

/// # Errors
/// Rejects invalid conditions or timeouts. The host checks platform capabilities.
pub fn parse_wait(args: &Value) -> Result<(Vec<Condition>, u64)> {
    let conditions = Vec::<Condition>::deserialize(&args["conditions"])
        .map_err(|_| Error::invalid("Arguments do not match the tool schema"))?;
    let ms = args
        .get("timeoutMs")
        .map_or(Some(default_wait_ms()), Value::as_u64)
        .ok_or_else(|| Error::invalid("timeoutMs must be 0..30000"))?;
    validate_wait(&conditions, ms)?;
    Ok((conditions, ms))
}

pub(crate) fn validate_wait(conditions: &[Condition], ms: u64) -> Result<()> {
    if conditions.is_empty() || conditions.len() > 8 {
        return Err(Error::invalid("Supply 1..8 conditions"));
    }
    for condition in conditions {
        condition.validate()?;
    }
    if ms > 30000 {
        return Err(Error::invalid("timeoutMs must be 0..30000"));
    }
    Ok(())
}

impl Condition {
    /// # Errors
    /// Rejects invalid matchers, state names and foreground app identifiers.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Exists { query } | Self::Gone { query } => query.validate(),
            Self::Value { query, value } => {
                query.validate()?;
                value.validate()
            }
            Self::State { query, state, .. } => {
                query.validate()?;
                if ![
                    "enabled",
                    "focused",
                    "selected",
                    "checked",
                    "clickable",
                    "scrollable",
                ]
                .contains(&state.as_str())
                {
                    return Err(Error::invalid("Unsupported state predicate"));
                }
                Ok(())
            }
            Self::Foreground { bundle_id } => {
                if bundle_id.is_empty()
                    || bundle_id.len() > 256
                    || !bundle_id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                {
                    return Err(Error::invalid("Invalid foreground app identifier"));
                }
                Ok(())
            }
        }
    }
    /// # Errors
    /// Returns an error for invalid matchers or missing evidence required
    /// by the condition.
    pub fn evaluate(&self, snapshot: &Value) -> Result<(bool, Value)> {
        let query = match self {
            Self::Exists { query } | Self::Gone { query } => query,
            Self::Value { query, value } => {
                return evaluate_one(query, snapshot, |element| {
                    // A cut value satisfies only when its kept start proves it.
                    Ok(element["secure"] != true
                        && element["value"]
                            .as_str()
                            .map(|text| {
                                value.matches_observed(text, element["valueTruncated"] == true)
                            })
                            .transpose()?
                            .flatten()
                            .unwrap_or(false))
                });
            }
            Self::State {
                query,
                state,
                equals,
            } => {
                return evaluate_one(query, snapshot, |element| {
                    Ok(element["states"][state].as_bool() == Some(*equals))
                });
            }
            Self::Foreground { .. } => {
                return Err(Error::invalid("Foreground needs platform evidence"));
            }
        };
        let (matches, truncated) = query.find_matches(&snapshot["root"], 8)?;
        let exists = !matches.is_empty();
        let complete =
            snapshot["quality"] == "complete" && snapshot["truncated"] != true && !truncated;
        Ok((
            if matches!(self, Self::Gone { .. }) {
                !exists && complete
            } else {
                exists
            },
            json!({"matches":matches,"quality":snapshot["quality"],"coverage":snapshot["coverage"],"truncated":snapshot["truncated"],"queryTruncated":truncated,"absenceConclusive":complete}),
        ))
    }
}

fn evaluate_one(
    query: &Query,
    snapshot: &Value,
    check: impl FnOnce(&Value) -> Result<bool>,
) -> Result<(bool, Value)> {
    match unique(query, snapshot) {
        Ok(element) => Ok((
            check(&element)?,
            json!({"element":element,"quality":snapshot["quality"],"coverage":snapshot["coverage"]}),
        )),
        Err(error) => Ok((false, json!({"resolution":error}))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn query() -> Query {
        serde_json::from_value(json!({"identifier":"acme.home"})).unwrap()
    }
    fn snapshot() -> Value {
        json!({"quality":"partial","coverage":"frontmost_app","truncated":false,"pid":123,"root":{"elementId":"root","children":[{"elementId":"one","identifier":"acme.home","label":"Home","states":{"enabled":true}}]}})
    }
    #[test]
    fn uniqueness_and_absence_preserve_scope_and_traversal_limits() {
        let mut tree = snapshot();
        assert_eq!(unique(&query(), &tree).unwrap()["label"], "Home");
        tree["truncated"] = json!(true);
        assert_eq!(
            unique(&query(), &tree).unwrap_err().code,
            "UNIQUENESS_UNPROVEN"
        );
        let duplicate = tree["root"]["children"][0].clone();
        tree["root"]["children"]
            .as_array_mut()
            .unwrap()
            .push(duplicate);
        let ambiguous = unique(&query(), &tree).unwrap_err();
        assert_eq!(ambiguous.code, "AMBIGUOUS_ELEMENT");
        assert_eq!(
            ambiguous.details.unwrap()["choices"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        tree["root"]["children"] = json!([]);
        assert_eq!(unique(&query(), &tree).unwrap_err().code, "INCONCLUSIVE");
        let gone = Condition::Gone { query: query() };
        assert!(!gone.evaluate(&tree).unwrap().0);
        tree["quality"] = json!("complete");
        assert!(!gone.evaluate(&tree).unwrap().0);
        assert_eq!(unique(&query(), &tree).unwrap_err().code, "INCONCLUSIVE");
        tree["truncated"] = json!(false);
        assert!(gone.evaluate(&tree).unwrap().0);
        assert_eq!(
            unique(&query(), &tree).unwrap_err().code,
            "ELEMENT_NOT_FOUND"
        );
    }
    #[test]
    fn clipped_attributes_do_not_prove_absence_or_uniqueness() {
        let mut tree = snapshot();
        tree["quality"] = json!("complete");
        let node = &mut tree["root"]["children"][0];
        node["identifier"] = json!("acme.");
        node["identifierTruncated"] = json!(true);
        let gone = Condition::Gone { query: query() };
        assert!(!gone.evaluate(&tree).unwrap().0);
        assert_eq!(unique(&query(), &tree).unwrap_err().code, "INCONCLUSIVE");
        tree["root"]["children"][0]["identifier"] = json!("other.");
        assert!(gone.evaluate(&tree).unwrap().0);
    }

    #[test]
    fn references_require_a_single_complete_identity_and_fresh_evidence() {
        let mixed = json!({"query":{"role":"button"},"snapshotId":"s","elementId":"one"});
        assert!(serde_json::from_value::<Target>(mixed.clone()).is_err());
        assert!(parse_target(&mixed).is_err());
        assert!(parse_target(&json!({"snapshotId":"s","elementId":" "})).is_err());
        let mut tree = snapshot();
        let field = &mut tree["root"]["children"][0];
        field["secure"] = json!(true);
        field["value"] = json!("private");
        field["center"] = json!({"x":0.5,"y":0.5});
        let result = revalidate(&tree, &tree, "one").unwrap();
        assert_eq!(result, unique(&query(), &tree).unwrap());
        assert!(result.get("value").is_none());
        assert!(result.get("center").is_none());
        let mut partial = tree.clone();
        partial["truncated"] = json!(true);
        assert_eq!(reason(&tree, &partial, "one"), "unproven");
        assert_eq!(reason(&partial, &tree, "one"), "unproven");
    }

    #[test]
    fn reference_requires_an_unchanged_element_and_process() {
        let old = snapshot();
        assert_eq!(revalidate(&old, &old, "one").unwrap()["label"], "Home");
        let mut fresh = old.clone();
        fresh["root"]["children"][0]["label"] = json!("Other");
        assert_eq!(
            revalidate(&old, &fresh, "one").unwrap_err().code,
            "STALE_ELEMENT"
        );
        fresh = old.clone();
        fresh["pid"] = json!(124);
        assert_eq!(
            revalidate(&old, &fresh, "one").unwrap_err().code,
            "STALE_ELEMENT"
        );
        fresh["pid"] = json!(123);
        fresh["root"]["children"] = json!([]);
        assert_eq!(
            revalidate(&old, &fresh, "one").unwrap_err().code,
            "STALE_ELEMENT"
        );
        fresh["quality"] = json!("complete");
        assert_eq!(
            revalidate(&old, &fresh, "one").unwrap_err().code,
            "ELEMENT_NOT_FOUND"
        );
    }
    /// A screen with an animated indicator of `bars` above rows with their own button.
    fn rows(bars: usize, names: &[&str]) -> Value {
        let bars: Vec<Value> = (0..bars)
            .map(|bar| json!({"elementId":format!("bar-{bar}"),"role":"element","label":"","frame":{"x":bar,"y":0,"width":1,"height":bars}}))
            .collect();
        let mut children = vec![
            json!({"elementId":"indicator","role":"element","frame":{"x":0,"y":0,"width":100,"height":10},"children":bars}),
        ];
        for (index, name) in names.iter().enumerate() {
            let y = 10 + index * 20;
            children.push(json!({"elementId":format!("row-{index}"),"role":"element","frame":{"x":0,"y":y,"width":100,"height":20},"children":[
                {"elementId":format!("name-{index}"),"role":"text","label":name,"frame":{"x":0,"y":y,"width":50,"height":20}},
                {"elementId":format!("delete-{index}"),"role":"button","label":"Delete","frame":{"x":50,"y":y,"width":50,"height":20}}]}));
        }
        json!({"quality":"complete","truncated":false,"pid":7,"root":{"elementId":"root","role":"application","children":children}})
    }
    fn reason(old: &Value, fresh: &Value, reference: &str) -> Value {
        let error = revalidate(old, fresh, reference).unwrap_err();
        assert_eq!(error.code, "STALE_ELEMENT", "{error}");
        error.details.unwrap()["reason"].clone()
    }
    #[test]
    fn reference_requires_unique_ids_and_unclipped_row_evidence() {
        let old = rows(3, &["Acme", "Example"]);
        let mut duplicate = old.clone();
        duplicate["root"]["children"][2]["children"][1]["elementId"] = json!("delete-0");
        assert_eq!(reason(&duplicate, &duplicate, "delete-0"), "unproven");
        assert_eq!(reason(&old, &duplicate, "delete-0"), "unproven");
        let mut clipped = old;
        clipped["root"]["children"][1]["children"][0]["labelTruncated"] = json!(true);
        assert_eq!(reason(&clipped, &clipped, "delete-0"), "unproven");
    }

    #[test]
    fn a_reference_survives_unnamed_animation_with_its_fresh_id() {
        let mut old = rows(3, &["Alice", "Bob"]);
        old["root"]["children"][1]["states"] = json!({"focused":false});
        let mut fresh = rows(5, &["Alice", "Bob"]);
        fresh["root"]["children"][1]["states"] = json!({"focused":true});
        fresh["root"]["children"][1]["elementId"] = json!("renumbered");
        let element = revalidate(&old, &fresh, "row-0").unwrap();
        assert_eq!(element["elementId"], "renumbered");
        assert!(element.get("children").is_none());
        // Every row has the same button; the order of the names tells them apart.
        let button = revalidate(&old, &fresh, "delete-1").unwrap();
        assert_eq!(button["frame"]["y"], 30);
    }
    #[test]
    fn a_reference_never_moves_to_an_identical_control_of_something_else() {
        // The only row was replaced, and its button looks and sits the same.
        let (alice, carol) = (rows(3, &["Alice"]), rows(3, &["Carol"]));
        let refused = revalidate(&alice, &carol, "delete-0").unwrap_err();
        assert_eq!(refused.code, "STALE_ELEMENT");
        let details = refused.details.unwrap();
        assert_eq!(details["reason"], "changed");
        assert_eq!(details["change"]["label"], "Alice");
        let old = rows(3, &["Alice", "Bob"]);
        for names in [
            &["Carol", "Alice"][..],
            &["Bob"],
            &["Alice", "Bob", "Carol"],
        ] {
            assert_eq!(reason(&old, &rows(3, names), "delete-0"), "changed");
        }
        assert_eq!(
            revalidate(&old, &alice, "name-1").unwrap_err().code,
            "ELEMENT_NOT_FOUND"
        );
        let mut scrolled = old.clone();
        scrolled["root"]["children"][1]["children"][1]["frame"]["y"] = json!(90);
        assert_eq!(reason(&old, &scrolled, "delete-0"), "moved");
    }
    #[test]
    fn a_reference_needs_a_whole_tree_and_something_that_names_it() {
        let old = rows(3, &["Alice"]);
        let mut fresh = rows(5, &["Alice"]);
        assert_eq!(reason(&old, &fresh, "bar-0"), "unproven");
        fresh["truncated"] = json!(true);
        assert_eq!(reason(&old, &fresh, "name-0"), "unproven");
        let mut toggled = old.clone();
        toggled["root"]["children"][1]["children"][0]["states"] = json!({"selected":true});
        assert_eq!(reason(&old, &toggled, "name-0"), "changed");
    }
    #[test]
    fn value_conditions_require_observable_text_from_a_unique_match() {
        let mut tree = snapshot();
        let condition = |mode: &str| Condition::Value {
            query: query(),
            value: crate::ui::TextMatch {
                text: "Home".into(),
                mode: mode.into(),
                case_sensitive: true,
            },
        };
        let exact = condition("exact");
        tree["root"]["children"][0]["value"] = json!("Home");
        let (matched, evidence) = exact.evaluate(&tree).unwrap();
        assert!(matched);
        assert_eq!(evidence["element"]["elementId"], "one");
        tree["root"]["children"][0]["valueTruncated"] = json!(true);
        assert!(!exact.evaluate(&tree).unwrap().0);
        assert!(condition("substring").evaluate(&tree).unwrap().0);
        tree["root"]["children"][0]["secure"] = json!(true);
        let (matched, evidence) = condition("substring").evaluate(&tree).unwrap();
        assert!(!matched);
        assert!(evidence["element"].get("value").is_none());
        tree["truncated"] = json!(true);
        let (matched, evidence) = exact.evaluate(&tree).unwrap();
        assert!(!matched);
        assert_eq!(evidence["resolution"]["code"], "UNIQUENESS_UNPROVEN");
    }
    #[test]
    fn unknown_state_is_not_false_and_secure_values_cannot_match() {
        let mut tree = snapshot();
        let state = Condition::State {
            query: query(),
            state: "selected".into(),
            equals: false,
        };
        assert!(!state.evaluate(&tree).unwrap().0);
        tree["root"]["children"][0]["secure"] = json!(true);
        tree["root"]["children"][0]["value"] = json!("secret");
        crate::ui::normalize_roles(&mut tree["root"]);
        assert!(!tree.to_string().contains("secret"));
        let value: Query =
            serde_json::from_value(json!({"value":{"text":"","mode":"substring"}})).unwrap();
        let result = value.find(&tree["root"]["children"][0], 8).unwrap();
        assert_eq!(result["matches"], json!([]));
    }
}
