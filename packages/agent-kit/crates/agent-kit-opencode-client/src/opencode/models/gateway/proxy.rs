//! Host-driven discovery for the built-in and named `LiteLLM` integrations.
mod models;

use super::{Authentication, Endpoint, Format, Invalid, Query, Reply, Request, Status, name};
use crate::{document, storage::LIMIT};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use url::Url;

pub(super) struct Discovery {
    id: String,
    explicit: bool,
    listed: Url,
}

pub(super) fn configure(id: &str, config: &mut Value) -> Result<(Endpoint, Discovery), Invalid> {
    let canonical = config.get("canonical").map(name).transpose()?.unwrap_or(id);
    if canonical != "litellm" {
        return Err(Invalid);
    }
    let explicit = id != "litellm" && config.get("discovery").is_some();
    let endpoint = Endpoint::route((!explicit).then_some("litellm"), config)?;
    let mut base = Endpoint::base(config)?;
    let path = base.path().trim_end_matches('/');
    let root = path.strip_suffix("/v1").unwrap_or(path);
    let chat = format!("{root}/v1");
    let mut listed = base.clone();
    listed.set_path(&format!("{}/models", if explicit { path } else { &chat }));
    if listed.path().starts_with("//") || chat.starts_with("//") {
        return Err(Invalid);
    }
    base.set_path(&chat);
    config["settings"]["baseURL"] = json!(base.as_str());
    config["settings"]["provider"] = json!(id);
    config["integrationID"] = json!(id);
    if config.get("name").is_none() {
        config["name"] = json!(if id == "litellm" { "LiteLLM" } else { id });
    }
    if config.get("package").is_none() {
        config["package"] = json!("@opencode/ai/providers/openai-compatible");
    }
    Ok((
        endpoint,
        Discovery {
            id: id.into(),
            explicit,
            listed,
        },
    ))
}

impl Discovery {
    pub(super) fn collect<'a>(
        &self,
        endpoint: &Endpoint,
        config: &Value,
        send: &mut impl FnMut(Request<'_>) -> Result<Reply, Invalid>,
        lookup: impl Fn(Query<'_>) -> Option<&'a Value>,
    ) -> Result<Map<String, Value>, Status> {
        let mut remaining = LIMIT;
        let mut get = |url: &Url, format| {
            if remaining == 0 {
                return Err(Status::Invalid);
            }
            let reply = send(Request {
                url,
                format,
                authentication: Authentication::Bearer,
                headers: config.get("headers"),
                identity: config["identity"].as_str(),
            })
            .map_err(|_| Status::Unavailable)?;
            let Some(rest) = remaining.checked_sub(reply.body.len() as u64) else {
                remaining = 0;
                return Err(Status::Invalid);
            };
            remaining = rest;
            match reply.status {
                401 | 403 => Err(Status::Rejected),
                408 | 429 | 500 | 502..=504 => Err(Status::Unavailable),
                200..=299 => document::parse_json_object(&reply.body).map_err(|_| Status::Invalid),
                _ => Err(Status::Invalid),
            }
        };
        let (rows, plain) = if endpoint.format == Format::LiteLlm {
            let info = get(&endpoint.url, Format::LiteLlm);
            if matches!(info, Err(Status::Unavailable)) {
                return Err(Status::Unavailable);
            }
            let rejected = matches!(info, Err(Status::Rejected));
            let info = info.ok().and_then(|mut page| items(&mut page));
            let valid = info.and_then(|mut rows| {
                let empty = rows.is_empty();
                rows.retain(|row| name(&row["model_name"]).is_ok());
                (empty || !rows.is_empty()).then_some(rows)
            });
            if let Some(rows) = valid {
                (rows, false)
            } else {
                let mut page = get(&self.listed, Format::OpenAi)
                    .map_err(|e| if rejected { Status::Rejected } else { e })?;
                (items(&mut page).ok_or(Status::Invalid)?, true)
            }
        } else {
            (pages(endpoint, get)?, false)
        };
        if rows.len() > 32_768 {
            return Err(Status::Invalid);
        }
        models::normalize(self, endpoint.format, config, &rows, plain, lookup)
            .map_err(|_| Status::Invalid)
    }
}

fn items(page: &mut Value) -> Option<Vec<Value>> {
    match page.get_mut("data")?.take() {
        Value::Array(rows) => Some(rows),
        _ => None,
    }
}

fn pages(
    endpoint: &Endpoint,
    mut get: impl FnMut(&Url, Format) -> Result<Value, Status>,
) -> Result<Vec<Value>, Status> {
    let mut url = endpoint.url.clone();
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    for _ in 0..50 {
        let mut page = get(&url, endpoint.format)?;
        let before = rows.len();
        let mut last = None;
        for row in items(&mut page).ok_or(Status::Invalid)? {
            if let Ok(id) = name(&row["id"]) {
                last = Some(id.to_owned());
                if seen.insert(id.to_owned()) {
                    rows.push(row);
                }
            }
        }
        if rows.len() == before {
            break;
        }
        let (key, cursor) = match endpoint.format {
            Format::OpenRouter => ("page_token", page["next_page_token"].as_str()),
            Format::OpenAi if page["has_more"] == true => {
                ("after", page["last_id"].as_str().or(last.as_deref()))
            }
            _ => break,
        };
        let Some(value) = cursor.filter(|s| !s.is_empty()) else {
            break;
        };
        url.query_pairs_mut().clear().append_pair(key, value);
    }
    Ok(rows)
}
