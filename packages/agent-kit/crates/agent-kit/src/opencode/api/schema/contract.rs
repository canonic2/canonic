//! Check a JSON exchange in both directions before exposing values to a caller.
//! The embedding transport supplies authentication, HTTP headers, content
//! negotiation, deadlines and size limits. Streams use separate decoders.
use super::{Api, Body, Error};
use crate::opencode::api::{Operation, Request, Response, Route};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// A reusable operation contract tied to one server catalog. Compile before
/// sending private data. Only explicitly enumerated success statuses pass.
pub struct Contract<'a> {
    api: &'a Api<'a>,
    operation: &'a str,
    parameters: Parameters,
    input: Option<Body>,
    required: bool,
    replies: BTreeMap<u16, Option<Body>>,
}

impl<'a> Api<'a> {
    /// Prepare a JSON operation with path and query checks. The transport owns
    /// optional ticket headers. Unrecognized media types and mandatory headers
    /// require a dedicated transport.
    ///
    /// # Errors
    /// Fails if the operation is absent or any required schema is unsupported.
    pub fn contract(&'a self, id: &str) -> Result<Contract<'a>, Error> {
        let (&operation, op) = self.operations.get_key_value(id).ok_or(Error::Operation)?;
        let definition = op.definition;
        let parameters = Parameters::compile(self, op)?;
        let mut replies = BTreeMap::new();
        for (status, reply) in definition["responses"].as_object().ok_or(Error::Catalog)? {
            if !status.starts_with('2') {
                continue;
            }
            let code = status.parse::<u16>().map_err(|_| Error::Catalog)?;
            let body = if code == 204 && reply.get("content").is_none() {
                None
            } else {
                Some(self.output(id, code)?)
            };
            if !(200..300).contains(&code) || replies.insert(code, body).is_some() {
                return Err(Error::Catalog);
            }
        }
        if replies.is_empty() {
            return Err(Error::Catalog);
        }
        let input = definition
            .get("requestBody")
            .map(|_| self.input(id))
            .transpose()?;
        Ok(Contract {
            api: self,
            operation,
            parameters,
            input,
            required: definition["requestBody"]["required"] == true,
            replies,
        })
    }
}

fn parameters() -> Value {
    json!({"type":"object","properties":{},"required":[],"additionalProperties":false})
}

pub(super) struct Parameters {
    path: Body,
    query: Body,
    location: bool,
}

impl Parameters {
    pub(super) fn compile(api: &Api<'_>, op: &Operation<'_>) -> Result<Self, Error> {
        let definition = op.definition;
        let mut path = parameters();
        let mut query = parameters();
        let mut location = false;
        let params = definition
            .get("parameters")
            .map(|value| value.as_array().ok_or(Error::Catalog))
            .transpose()?;
        for item in params.into_iter().flatten() {
            let key = item["name"].as_str().ok_or(Error::Catalog)?;
            if !(item["schema"].is_object() || item["schema"].is_boolean()) {
                return Err(Error::Catalog);
            }
            let required = item["required"] == true;
            let target = match item["in"].as_str() {
                Some("query") => {
                    location |= key == "location" && item["schema"]["type"] == "object";
                    &mut query
                }
                Some("path") => &mut path,
                Some("header") if !required => continue,
                _ => return Err(Error::Catalog),
            };
            if target["properties"].get(key).is_some() {
                return Err(Error::Catalog);
            }
            target["properties"][key] = item["schema"].clone();
            if required {
                target["required"]
                    .as_array_mut()
                    .ok_or(Error::Catalog)?
                    .push(key.into());
            }
        }
        if op.template.ends_with("/*") {
            path["properties"]["*"] = json!({"type":"string"});
        }
        Ok(Self {
            path: api.compile(&path)?,
            query: api.compile(&query)?,
            location,
        })
    }

    pub(super) fn check(&self, route: &Route<'_>, pairs: &[(String, String)]) -> Result<(), Error> {
        self.path.check(&json!(route.ids))?;
        let mut query = json!({});
        for (key, value) in pairs {
            if self.location && key == "location[directory]" {
                if query.get("location").is_some() {
                    return Err(Error::Parameters);
                }
                query["location"] = json!({"directory": value});
                continue;
            }
            if self.location && key == "location" {
                return Err(Error::Parameters);
            }
            let slot = &mut query[key];
            match slot {
                Value::Null => *slot = value.as_str().into(),
                Value::Array(values) => values.push(value.as_str().into()),
                Value::String(_) => {
                    *slot = Value::Array(vec![slot.take(), value.as_str().into()]);
                }
                _ => return Err(Error::Parameters),
            }
        }
        self.query.check(&query)
    }
}

impl Contract<'_> {
    /// Check the canonical method and path, unescaped query pairs and body.
    /// Repeated query names are arrays. The nested location uses bracket form.
    ///
    /// # Errors
    /// Fails on undeclared parameters, missing values or a different route.
    pub fn request(&self, request: &Request) -> Result<(), Error> {
        let route = self.api.route(request.method, &request.path)?;
        if route.operation != self.operation {
            return Err(Error::Operation);
        }
        self.parameters.check(&route, &request.query)?;
        match (&self.input, &request.body) {
            (Some(schema), Some(value)) => schema.check(value),
            (_, None) if !self.required => Ok(()),
            _ => Err(Error::Parameters),
        }
    }

    /// Validate a decoded successful reply. A missing body and JSON null
    /// remain distinct. The host retains control of diagnostics for failures.
    ///
    /// # Errors
    /// Rejects a missing, extra or malformed result and unlisted status codes.
    pub fn response(&self, response: &Response) -> Result<(), Error> {
        match (self.replies.get(&response.status), &response.body) {
            (Some(Some(schema)), Some(value)) => schema.check(value).map_err(|_| Error::Response),
            (Some(None), None) => Ok(()),
            _ => Err(Error::Response),
        }
    }

    /// Admit a request, send once and verify the result.
    ///
    /// # Errors
    /// Propagates admission, transport and response failures. A write may have
    /// succeeded even if the reply was absent or invalid.
    pub fn exchange(
        &self,
        request: Request,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Response, Error> {
        self.request(&request)?;
        let reply = send(request)?;
        self.response(&reply)?;
        Ok(reply)
    }
}
