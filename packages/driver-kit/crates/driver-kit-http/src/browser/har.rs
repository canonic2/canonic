//! Observed request data shared by HAR replay and isolated route fetch.
use super::{routing::Header, session::Error};
use axum::http;
use serde_json::{Value, json};
const MAX_BODY: usize = 1024 * 1024;
#[derive(Clone)]
pub struct Request {
    pub url: String,
    pub method: String,
    pub headers: Vec<Header>,
    pub body: Option<Vec<u8>>,
}
impl Request {
    pub fn new(
        url_text: &str,
        method: &str,
        fields: Value,
        body: Option<Vec<u8>>,
    ) -> Result<Self, Error> {
        if method.len() > 32
            || http::Method::from_bytes(method.as_bytes()).is_err()
            || body.as_ref().is_some_and(|body| body.len() > MAX_BODY)
        {
            return Err("HAR_REQUEST_BOUNDS".into());
        }
        Ok(Self {
            url: url(&json!(url_text))?,
            method: method.into(),
            headers: headers(&fields)?,
            body,
        })
    }
}
pub fn headers(value: &Value) -> Result<Vec<Header>, Error> {
    let input = value.as_array().ok_or("HAR_INVALID_HEADERS")?;
    if input.len() > 64 {
        return Err("HAR_INVALID_HEADERS".into());
    }
    let headers = input
        .iter()
        .map(|header| {
            Ok(Header {
                name: header["name"].as_str().ok_or("HAR_INVALID_HEADERS")?.into(),
                value: header["value"]
                    .as_str()
                    .ok_or("HAR_INVALID_HEADERS")?
                    .into(),
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut size = 0;
    for header in &headers {
        size += header.name.len() + header.value.len();
        if header.name.len() > 256
            || size > 8192
            || http::HeaderName::from_bytes(header.name.as_bytes()).is_err()
            || http::HeaderValue::from_bytes(header.value.as_bytes()).is_err()
        {
            return Err("HAR_INVALID_HEADERS".into());
        }
    }
    Ok(headers)
}
pub fn url(value: &Value) -> Result<String, Error> {
    let text = value.as_str().ok_or("HAR_INVALID_URL")?;
    let parsed = url::Url::parse(text).map_err(|_| Error::from("HAR_INVALID_URL"))?;
    if text.len() > 8192
        || !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err("HAR_INVALID_URL".into());
    }
    Ok(text.into())
}
