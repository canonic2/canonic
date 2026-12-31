use super::{Offer, Scope, Value, json};
use canonic_mcp_kit::elicitation::Request;

fn app(meta: &Value) -> Option<String> {
    [
        &meta["app_name"],
        &meta["appName"],
        &meta["app"],
        &meta["connector_name"],
        &meta["connectorName"],
        &meta["target"]["app"],
        &meta["target"]["name"],
        &meta["tool_params"]["app_name"],
        &meta["tool_params"]["app"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .find(|s| !s.trim().is_empty())
    .map(str::to_owned)
}

// Match complete wire tokens. Text labels, descriptions, defaults and
// embedded fragments (such as "do_not_allow_for_session") grant nothing.
fn scope(token: &str) -> Option<Scope> {
    let token = token
        .trim()
        .to_ascii_lowercase()
        .replace(['_', '-', ' '], "");
    match token.as_str() {
        "once" | "allow" | "approve" | "accept" | "allowonce" | "approveonce" | "acceptonce"
        | "allowonceonly" | "allowthistime" | "approvethistime" | "acceptthistime" => {
            Some(Scope::Once)
        }
        "session"
        | "thissession"
        | "forsession"
        | "forthissession"
        | "allowsession"
        | "acceptforsession"
        | "allowforsession"
        | "approveforsession"
        | "allowforthissession"
        | "approveforthissession"
        | "acceptforthissession"
        | "unblockforsession" => Some(Scope::Session),
        "always" | "allowalways" | "acceptalways" | "alwaysallow" | "alwaysapprove"
        | "approvealways" | "persistent" | "permanent" => Some(Scope::Always),
        _ => None,
    }
}

fn advertised(meta: &Value, target: Scope) -> bool {
    let persist = &meta["persist"];
    let matches = |value: &Value| value.as_str().and_then(scope) == Some(target);
    matches(persist)
        || persist
            .as_array()
            .is_some_and(|values| values.iter().any(matches))
        || (persist.is_null() && target == Scope::Always && meta["allowPersistentApproval"] == true)
}

#[must_use]
pub fn has_scope_field(params: &Value) -> bool {
    params["mode"] != "url"
        && params["requestedSchema"]["properties"]
            .as_object()
            .is_some_and(|properties| {
                properties.keys().any(|key| {
                    matches!(
                        key.as_str(),
                        "approval" | "persist" | "always" | "remember" | "allowAlways"
                    ) || (matches!(
                        key.as_str(),
                        "scope" | "decision" | "permission" | "duration"
                    ) && !params["_meta"]["persist"].is_null())
                })
            })
}

fn select(field: &Value, target: Scope) -> Option<(&str, Option<&str>)> {
    let named = field["oneOf"].as_array();
    let choices = named.or_else(|| field["enum"].as_array())?;
    let mut matches = choices.iter().enumerate().filter_map(|(i, v)| {
        let (value, label) = if named.is_some() {
            (v["const"].as_str()?, v["title"].as_str())
        } else {
            (v.as_str()?, field["enumNames"][i].as_str())
        };
        (scope(value) == Some(target)).then_some((value, label))
    });
    let unique = matches.next()?;
    matches.next().is_none().then_some(unique)
}

fn answer(params: &Value, request: &Request, target: Scope) -> Option<(Value, Option<String>)> {
    let meta = &params["_meta"];
    let mut content = json!({});
    let mut label = None;
    let mut explicit = false;
    for (key, field) in params["requestedSchema"]["properties"].as_object()? {
        if field["type"] == "boolean"
            && matches!(
                key.as_str(),
                "persist" | "always" | "remember" | "allowAlways"
            )
        {
            content[key] = json!(target == Scope::Always);
            explicit |= target == Scope::Always;
        } else if field["type"] == "string"
            && matches!(
                key.as_str(),
                "approval" | "persist" | "scope" | "decision" | "permission" | "duration"
            )
        {
            let (value, title) = select(field, target)?;
            content[key] = json!(value);
            label = title.map(str::to_owned);
            explicit = true;
        } else {
            return None;
        }
    }
    let mut result = json!({"action":"accept","content":content});
    if target != Scope::Once {
        // An explicit metadata restriction narrows the schema choices.
        if (!explicit || !meta["persist"].is_null()) && !advertised(meta, target) {
            return None;
        }
        if target == Scope::Always && meta["allowPersistentApproval"] == false {
            return None;
        }
        result["_meta"] = json!({"persist":target.name()});
    }
    Some((request.answer(&result).ok()?.as_value(), label))
}

pub(super) fn populate(offer: &mut Offer, params: &Value) -> Option<()> {
    let request = Request::from_params(params, None).ok()?;
    if request.mode() != "form" {
        return None;
    }
    let meta = &params["_meta"];
    offer.app = app(meta);
    let empty = params["requestedSchema"]["properties"]
        .as_object()?
        .is_empty();
    if !empty && !has_scope_field(params) {
        return None;
    }
    if empty
        && offer.app.is_none()
        && meta["codex_approval_kind"] != "mcp_tool_call"
        && meta["tool_params"].is_null()
        && meta["tool_params_display"].is_null()
        && !advertised(meta, Scope::Session)
        && !advertised(meta, Scope::Always)
    {
        return None;
    }
    for target in [Scope::Once, Scope::Session, Scope::Always] {
        if let Some(choice) = answer(params, &request, target) {
            offer.choices.insert(target, choice);
        }
    }
    if empty
        && meta["codex_approval_kind"] == "mcp_tool_call"
        && offer.grant(Scope::Always).is_some()
        && meta["persist"].as_array().is_some_and(|values| {
            values.iter().all(Value::is_string) && values.iter().any(|v| v == "always")
        })
    {
        offer.tool = meta["tool_name"]
            .as_str()
            .filter(|name| super::valid_tool(name))
            .map(str::to_owned);
    }
    Some(())
}
