//! Reopen an authorized range on each body-preserving HTTP hop.
use super::super::{Call, Review, engine::web_url, local};
use super::{
    Body, Budget, Context, Deserialize, Error, Handle, Host, Read, Reply, Value, json,
    request::admit,
};
use std::collections::BTreeMap;
use url::Url;

/// A single reviewed destination. Recheck the file and destination
/// together, including resolved peer addresses, before sending. The body
/// is absent after a redirect that changes the method to GET.
pub struct Hop<'a> {
    pub url: &'a str,
    pub method: &'a str,
    pub headers: &'a BTreeMap<String, String>,
    pub source: Option<(&'a Handle, &'a mut Body)>,
}

pub trait Transport {
    /// Choose a content type for an upload without an explicit header.
    fn media_type(&self, _path: &str) -> String {
        "application/octet-stream".into()
    }

    /// Disable automatic redirects and ambient credentials. Bind all
    /// attempts to the same authorized snapshot. Limit bytes, check
    /// cancellation while streaming and return only script-visible headers
    /// and text. Unread input is dropped as soon as this call returns.
    ///
    /// # Errors
    /// Return [`Error::Target`] for a refusal before sending. Report
    /// uncertain outcomes with [`Error::Partial`] to stop the script.
    fn send(&mut self, hop: Hop<'_>, context: Context<'_>) -> Result<local::Response, Error>;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::opencode::tools::execute) struct Plan {
    pub(super) handle: Handle,
    url: String,
    init: Value,
}

struct Destination {
    url: Url,
    method: String,
    headers: BTreeMap<String, String>,
    body: bool,
}

impl Destination {
    fn redirect(&mut self, status: u16, location: &str) -> Result<(), Error> {
        let next = web_url(self.url.join(location).map_err(|_| Error::Input)?)?;
        if next.origin() != self.url.origin() {
            // An application-specific header may be private too.
            self.headers.retain(|name, _| name == "content-type");
        }
        if status == 303 || (matches!(status, 301 | 302) && self.method == "POST") {
            self.method = "GET".into();
            self.body = false;
            self.headers.retain(|name, _| {
                !matches!(
                    name.as_str(),
                    "content-type"
                        | "content-length"
                        | "content-encoding"
                        | "content-language"
                        | "content-location"
                )
            });
        }
        self.url = next;
        Ok(())
    }

    fn send(
        &self,
        host: &mut impl Host,
        source: &Handle,
        budget: &Budget<'_>,
    ) -> Result<local::Response, Error> {
        let context = Context {
            deadline: budget.deadline,
            cancel: budget.cancel,
        };
        let call = Call::Fetch {
            url: self.url.to_string(),
            init: json!({
                "method": self.method, "headers": self.headers, "redirect":"manual"
            }),
        };
        if !host.approve(Review::Nested(&call)) {
            return Err(Error::Target);
        }
        let mut headers = self.headers.clone();
        let mut body = if self.body {
            let stream = open(host, source, context)?;
            headers.insert("content-length".into(), stream.remaining().to_string());
            Some(stream)
        } else {
            None
        };
        if context.cancel.stopped() || std::time::Instant::now() >= context.deadline {
            return Err(Error::Limit);
        }
        let hop = Hop {
            url: self.url.as_str(),
            method: &self.method,
            headers: &headers,
            source: body.as_mut().map(|reader| (source, reader)),
        };
        host.uploads().ok_or(Error::Target)?.send(hop, context)
    }
}

fn open(host: &mut impl Host, source: &Handle, context: Context<'_>) -> Result<Body, Error> {
    let api = host.files().ok_or(Error::Target)?;
    admit(api, "read", source.path(), context)?;
    api.open(source, context)
}

impl Plan {
    pub(super) fn run(
        mut self,
        host: &mut impl Host,
        http: bool,
        budget: &mut Budget<'_>,
        limit: usize,
    ) -> Result<Reply, Error> {
        let method = self.init["method"]
            .as_str()
            .ok_or(Error::Input)?
            .to_ascii_uppercase();
        if !matches!(
            method.as_str(),
            "POST" | "PUT" | "PATCH" | "DELETE" | "OPTIONS"
        ) {
            return Err(Error::Input);
        }
        if self.url.starts_with("opencode:") {
            if host.local_api().is_none() {
                return Err(Error::Target);
            }
            let context = Context {
                deadline: budget.deadline,
                cancel: budget.cancel,
            };
            let mut body = open(host, &self.handle, context)?;
            if body.remaining() > limit as u64 {
                return Err(Error::Limit);
            }
            let mut text = String::new();
            body.read_to_string(&mut text).map_err(|_| Error::Binary)?;
            self.init["body"] = text.into();
            let request = local::Request::prepare(&self.url, &self.init)?;
            return request.send(
                host.local_api().ok_or(Error::Target)?,
                budget.deadline,
                budget.cancel,
            );
        }
        if !http {
            return Err(Error::Target);
        }
        let redirect = match self.init.get("redirect") {
            Some(value) => value.as_str().ok_or(Error::Input)?,
            None => "follow",
        };
        if !matches!(redirect, "follow" | "manual" | "error") {
            return Err(Error::Input);
        }
        let mut headers = local::headers(&self.init["headers"])?;
        let transport = host.uploads().ok_or(Error::Target)?;
        let media = transport.media_type(self.handle.path());
        if media.contains(['\0', '\r', '\n']) {
            return Err(Error::Input);
        }
        headers.entry("content-type".into()).or_insert(media);
        let mut target = Destination {
            url: web_url(Url::parse(&self.url).map_err(|_| Error::Input)?)?,
            method,
            headers,
            body: true,
        };
        for turn in 0..=20 {
            if turn > 0 {
                budget.reserve(1)?;
            }
            let response = target.send(host, &self.handle, budget)?;
            budget.charge(0)?;
            let status = response.status;
            if !(100..600).contains(&status) {
                return Err(Error::Backend);
            }
            let headers: BTreeMap<_, _> = response
                .headers
                .into_iter()
                .map(|(name, value)| (name.to_ascii_lowercase(), value))
                .collect();
            if redirect != "manual"
                && matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(location) = headers.get("location")
            {
                if redirect == "error" {
                    return Err(Error::Target);
                }
                target.redirect(status, location)?;
                continue;
            }
            return Ok(Reply::Value(json!({
                "url":target.url.as_str(), "redirected":turn>0,
                "status":status,"headers":headers,"body":response.body
            })));
        }
        Err(Error::Limit)
    }
}
