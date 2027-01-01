//! Observation-bound document-order UI pages. JSON pointers retain ancestry.
use crate::pagination::{BYTES, collect, scope};
use canonic_driver_kit_core::error::{Error, Result};
use canonic_mcp_kit::page::{Builder, Limits, Position, Request};
use serde::Serialize;
use serde_json::{Value, json};

fn nodes(root: &Value) -> Vec<(String, &Value)> {
    let mut stack = vec![(String::new(), root)];
    let mut rows = Vec::new();
    while let Some((path, node)) = stack.pop() {
        if let Some(children) = node["children"].as_array() {
            stack.extend(
                children
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, child)| (format!("{path}/children/{index}"), child)),
            );
        }
        rows.push((path, node));
    }
    rows
}
fn binding(query: &impl Serialize, root: &Value) -> Result<Value> {
    Ok(json!([
        query,
        canonic_mcp_kit::page::digest(root.to_string().as_bytes())
    ]))
}
pub fn find(
    root: &Value,
    query: &crate::ui::Query,
    args: &Value,
    identity: &Value,
) -> Result<Value> {
    let prepared = query.prepare()?;
    let mut uncertain = false;
    let rows = canonic_driver_kit_device::device::nodes(root)
        .into_iter()
        .enumerate()
        .filter(|(_, node)| {
            let matched = prepared.observed(node);
            uncertain |= matched.is_none();
            matched == Some(true)
        })
        .map(|(ordinal, node)| ((ordinal as u64).to_be_bytes().to_vec(), node));
    let page = collect(
        "ui_find",
        &binding(&(identity, query), root)?,
        args,
        rows,
        crate::ui::summary,
        "ui_read",
    )?;
    if uncertain {
        return Err(Error::new(
            "INCONCLUSIVE",
            "A property was cut short. Narrow the query or read a fresh observation.",
        ));
    }
    Ok(json!({"matches":page.items,"nextCursor":page.next_cursor}))
}
pub fn snapshot(root: &Value, args: &Value, identity: &Value) -> Result<Value> {
    let request = Request::from_mcp_units(args, BYTES)?;
    let scope = scope("ui_snapshot", &binding(identity, root)?)?;
    let after = request
        .cursor
        .as_deref()
        .map(|cursor| scope.decode(cursor))
        .transpose()?;
    let after = match after {
        Some(Position::Keyset(key)) if key.len() == 8 => Some(u64::from_be_bytes(
            key.try_into()
                .map_err(|_| canonic_mcp_kit::page::Error::InvalidCursor)?,
        )),
        None => None,
        _ => return Err(canonic_mcp_kit::page::Error::InvalidCursor.into()),
    };
    let limits = Limits {
        max_bytes: usize::try_from(request.limit.get())
            .expect("byte limit")
            .max(2),
        ..BYTES
    };
    let mut builder = Builder::new(
        &scope,
        request.limit,
        limits,
        canonic_driver_kit_core::MAX_REPLY,
        "ui_read",
    )?;
    let mut rows = nodes(root)
        .into_iter()
        .enumerate()
        .filter(|(index, _)| after.is_none_or(|after| *index as u64 > after));
    let mut ended = false;
    while !builder.is_full() {
        let Some((ordinal, (path, node))) = rows.next() else {
            ended = true;
            break;
        };
        if !builder.push(
            json!({"path":path,"node":crate::ui::summary(node)?}),
            &Position::Keyset((ordinal as u64).to_be_bytes().to_vec()),
        )? {
            break;
        }
    }
    let page = builder.finish(!ended && rows.size_hint().1 != Some(0));
    Ok(
        json!({"nodes":page.items,"nextCursor":page.next_cursor,"unit":"bytes","placement":"path is a JSON pointer into the observation's original root"}),
    )
}

#[test]
fn clipped_text_cannot_prove_an_empty_page() {
    let root = json!({"role":"button","label":"Ac","labelTruncated":true});
    let query = serde_json::from_value::<crate::ui::Query>(json!({
        "role":"button","label":{"text":"^Acme$","mode":"regex"}
    }))
    .unwrap();
    assert_eq!(query.find(&root, 1).unwrap()["truncated"], true);
    assert_eq!(
        find(&root, &query, &json!({}), &json!("target"))
            .unwrap_err()
            .code,
        "INCONCLUSIVE"
    );
}

#[test]
fn pages_never_expose_protected_values_or_cached_centers() {
    let root = json!({"role":"text_field","secure":true,"value":"private","center":{"x":0,"y":0}});
    let query = crate::ui::Query {
        role: Some("text_field".into()),
        ..Default::default()
    };
    let page = snapshot(&root, &json!({}), &json!("target")).unwrap();
    let matches = find(&root, &query, &json!({}), &json!("target")).unwrap();
    let expected = json!({"role":"text_field","secure":true});
    assert_eq!(page["nodes"][0]["node"], expected);
    assert_eq!(matches["matches"][0], expected);
}

#[test]
fn ui_pages_retain_document_paths_and_refuse_changed_observations() {
    let root = json!({"role":"application","elementId":"root","children":[{"elementId":"a","role":"button","label":"a"},{"elementId":"b","role":"button","label":"b"}]});
    let query: crate::ui::Query = serde_json::from_value(json!({"role":"button"})).unwrap();
    let first = find(
        &root,
        &query,
        &json!({"query":{"role":"button"},"limit":1}),
        &json!("target"),
    )
    .unwrap();
    assert_eq!(first["matches"][0]["elementId"], "a");
    let args = json!({"query":{"role":"button"},"limit":1,"cursor":first["nextCursor"]});
    let next = find(&root, &query, &args, &json!("target")).unwrap();
    assert_eq!(next["matches"][0]["elementId"], "b");
    let different = crate::ui::Query {
        role: Some("textbox".into()),
        ..Default::default()
    };
    assert_eq!(
        find(&root, &different, &args, &json!("target"))
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
    let mut changed = root.clone();
    changed["children"][0]["label"] = json!("changed");
    assert_eq!(
        find(&changed, &query, &args, &json!("target"))
            .unwrap_err()
            .code,
        "invalid_cursor"
    );
    let page = snapshot(&root, &json!({"limit":100}), &json!("target")).unwrap();
    assert_eq!(page["nodes"][0]["path"], "");
    assert!(page["nextCursor"].is_string());
}
