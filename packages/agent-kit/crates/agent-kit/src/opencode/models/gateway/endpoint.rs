//! Endpoints and bounded, host-driven gateway discovery.
use super::{Invalid, Status};
use crate::{document, storage::LIMIT};
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    OpenAi,
    OpenRouter,
    LiteLlm,
}

/// How the native gateway expects its key. An identity token or explicit
/// provider headers may replace this convention. Never send both by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authentication {
    Bearer,
    Kong,
    Bifrost,
    Portkey,
}

impl Authentication {
    /// Opt into the gateway's conventional API key headers. Keep returned
    /// values private. The caller resolves conflicts with configured headers.
    ///
    /// # Errors
    /// Refuses empty credentials and line breaks.
    pub fn headers(self, key: &str) -> Result<Value, Invalid> {
        if key.trim().is_empty() || key.chars().any(char::is_control) {
            return Err(Invalid);
        }
        Ok(match self {
            Self::Bearer => serde_json::json!({"authorization":format!("Bearer {key}")}),
            Self::Kong => serde_json::json!({"apikey":key}),
            Self::Portkey => {
                serde_json::json!({"authorization":format!("Bearer {key}"), "x-portkey-api-key":key})
            }
            Self::Bifrost => serde_json::json!({"x-bf-vk":key}),
        })
    }
}

/// One GET. Supply the same trusted authentication as for this provider's chat
/// calls. The transport owns deadlines, byte limits and redirect policy.
pub struct Request<'a> {
    pub url: &'a Url,
    pub format: Format,
    pub authentication: Authentication,
    pub headers: Option<&'a Value>,
    pub identity: Option<&'a str>,
}

pub struct Reply {
    pub status: u16,
    pub body: String,
}

pub(super) struct Endpoint {
    pub(super) native: bool,
    pub(super) key: Authentication,
    pub(super) url: Url,
    pub(super) format: Format,
    pub(super) authentication: Authentication,
    fallback: Option<Url>,
}

impl Endpoint {
    pub(super) fn base(config: &Value) -> Result<Url, Invalid> {
        let raw = config["settings"]["baseURL"].as_str().ok_or(Invalid)?;
        let url = Url::parse(raw).map_err(|_| Invalid)?;
        if !matches!(url.scheme(), "http" | "https")
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || url.query().is_some()
            || raw.contains('\\')
            || raw.chars().any(char::is_whitespace)
        {
            return Err(Invalid);
        }
        Ok(url)
    }

    pub(super) fn new(name: &str, config: &Value) -> Result<Self, Invalid> {
        let canonical = config
            .get("canonical")
            .map(super::name)
            .transpose()?
            .unwrap_or(name);
        Self::route(Some(canonical), config)
    }

    pub(super) fn route(canonical: Option<&str>, config: &Value) -> Result<Self, Invalid> {
        let mut url = Self::base(config)?;
        let (format, authentication, custom) = match canonical {
            Some("kong") => (Format::OpenAi, Authentication::Kong, false),
            Some("bifrost") => (Format::OpenRouter, Authentication::Bifrost, false),
            Some("portkey") => (Format::OpenAi, Authentication::Portkey, false),
            Some("litellm") => (Format::LiteLlm, Authentication::Bearer, false),
            _ => {
                let format = match config["discovery"]["format"].as_str() {
                    Some("openai") => Format::OpenAi,
                    Some("openrouter") => Format::OpenRouter,
                    Some("litellm") => Format::LiteLlm,
                    _ => return Err(Invalid),
                };
                (format, Authentication::Bearer, true)
            }
        };
        let prefix = url.path().trim_end_matches('/');
        let base = prefix.strip_suffix("/v1").unwrap_or(prefix);
        let mut fallback = None;
        let path = if format == Format::LiteLlm {
            let mut plain = url.clone();
            plain.set_path(&format!("{base}/v1/models"));
            fallback = Some(plain);
            format!("{base}/v1/model/info")
        } else if matches!(
            authentication,
            Authentication::Bifrost | Authentication::Portkey
        ) {
            format!("{base}/v1/models")
        } else {
            format!("{prefix}/models")
        };
        if custom && let Some(value) = config["discovery"].get("path") {
            let path = value.as_str().ok_or(Invalid)?;
            if !path.starts_with('/')
                || path.starts_with("//")
                || path.contains(['\\', '?', '#'])
                || path.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return Err(Invalid);
            }
            url.set_path(path);
        } else {
            url.set_path(&path);
        }
        if url.path().starts_with("//")
            || fallback
                .as_ref()
                .is_some_and(|plain| plain.path().starts_with("//"))
        {
            return Err(Invalid);
        }
        Ok(Self {
            native: false,
            key: authentication,
            url,
            format,
            authentication,
            fallback,
        })
    }

    pub(super) fn read(
        &self,
        config: &Value,
        send: &mut impl FnMut(Request<'_>) -> Result<Reply, Invalid>,
    ) -> Result<(Format, Vec<Value>), Status> {
        let mut url = self.url.clone();
        let mut format = self.format;
        let mut data = vec![];
        let mut seen = BTreeSet::new();
        let mut remaining = LIMIT;
        let mut pages = super::native::Pages::default();
        for _ in 0..128 {
            let response = send(Request {
                url: &url,
                format,
                authentication: self.key,
                headers: config.get("headers"),
                identity: config["identity"].as_str(),
            })
            .map_err(|_| Status::Unavailable)?;
            match response.status {
                403 | 404 if format == Format::LiteLlm && data.is_empty() => {
                    url = self.fallback.clone().ok_or(Status::Invalid)?;
                    format = Format::OpenAi;
                    continue;
                }
                401 | 403 => return Err(Status::Rejected),
                200 => {}
                201..=299 if self.native => {}
                _ => return Err(Status::Unavailable),
            }
            remaining = remaining
                .checked_sub(response.body.len() as u64)
                .ok_or(Status::Invalid)?;
            let mut page =
                document::parse_json_object(&response.body).map_err(|_| Status::Invalid)?;
            let Value::Array(mut items) = page["data"].take() else {
                return Err(Status::Invalid);
            };
            if items.len().saturating_add(data.len()) > 32_768 {
                return Err(Status::Invalid);
            }
            if self.native {
                let more = pages.advance(self.authentication, &mut url, &page, &mut items)?;
                data.append(&mut items);
                if more {
                    continue;
                }
                return Ok((format, data));
            }
            data.append(&mut items);
            match page.get("has_more") {
                None | Some(Value::Bool(false)) => return Ok((format, data)),
                Some(Value::Bool(true)) => {}
                _ => return Err(Status::Invalid),
            }
            let cursor = super::name(&page["last_id"]).map_err(|_| Status::Invalid)?;
            if !seen.insert(cursor.to_owned()) {
                return Err(Status::Invalid);
            }
            url.query_pairs_mut().clear().append_pair("after", cursor);
        }
        Err(Status::Invalid)
    }
}
