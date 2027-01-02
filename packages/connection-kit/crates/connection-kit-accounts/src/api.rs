//! Approved operations extend a fixed account endpoint without authorizing a
//! caller-chosen path, query key, GraphQL document or RPC method.
use crate::{Access, Connections, Error, Grant, Method, Operation, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeSet, time::Duration};
use url::Url;

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Api {
    #[serde(rename = "openapi")]
    OpenApi {
        method: Method,
        path: String,
        #[serde(default)]
        query: BTreeSet<String>,
        #[serde(default)]
        required: BTreeSet<String>,
        #[serde(default)]
        body: bool,
    },
    #[serde(rename = "graphql")]
    GraphQl {
        document: String,
    },
    JsonRpc {
        method: String,
    },
}

fn scalar(value: &Value) -> Result<String, Error> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(_) | Value::Bool(_) => Ok(value.to_string()),
        _ => Err(Error::Body),
    }
}

fn segment(part: &str) -> bool {
    !matches!(part, "" | "." | "..")
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-._~".contains(&b))
}

impl Api {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        match self {
            Self::GraphQl { document } if document.trim().is_empty() => Err(Error::Body),
            Self::JsonRpc { method } if method.trim().is_empty() => Err(Error::Body),
            Self::OpenApi {
                method,
                path,
                query,
                required,
                body,
            } => {
                if *body && matches!(method, Method::Get | Method::Delete) {
                    return Err(Error::Body);
                }
                let mut names = BTreeSet::new();
                if path != "/" {
                    for part in path.strip_prefix('/').ok_or(Error::Endpoint)?.split('/') {
                        if let Some(key) = part.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
                        {
                            if !segment(key)
                                || key == "body"
                                || query.contains(key)
                                || !names.insert(key)
                            {
                                return Err(Error::Endpoint);
                            }
                        } else if !segment(part) {
                            return Err(Error::Endpoint);
                        }
                    }
                }
                if query.iter().any(|k| !segment(k) || k == "body")
                    || required.iter().any(|k| {
                        !(names.contains(k.as_str()) || query.contains(k) || *body && k == "body")
                    })
                {
                    return Err(Error::Body);
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
    /// Import exactly one reviewed `OpenAPI` 3 operation from a trusted document.
    /// The account endpoint is authoritative. Document servers are ignored.
    ///
    /// # Errors
    /// Refuse ambiguous IDs, references, unsupported parameter locations and non-JSON bodies.
    pub fn from_openapi(doc: &Value, id: &str) -> Result<Self, Error> {
        if !doc["openapi"].as_str().is_some_and(|s| s.starts_with("3.")) || id.is_empty() {
            return Err(Error::Endpoint);
        }
        let mut result = None;
        for (path, item) in doc["paths"].as_object().ok_or(Error::Endpoint)? {
            for verb in ["get", "post", "patch", "put", "delete"] {
                let op = &item[verb];
                if op["operationId"].as_str() != Some(id) {
                    continue;
                }
                if result.is_some() || item.get("$ref").is_some() || op.get("$ref").is_some() {
                    return Err(Error::Endpoint);
                }
                let method = serde_json::from_value(Value::String(verb.to_uppercase()))
                    .map_err(|_| Error::Denied)?;
                let mut required = BTreeSet::new();
                let mut query = BTreeSet::new();
                for list in [item.get("parameters"), op.get("parameters")]
                    .into_iter()
                    .flatten()
                {
                    for p in list.as_array().ok_or(Error::Body)? {
                        let name = p["name"]
                            .as_str()
                            .filter(|s| segment(s) && *s != "body")
                            .ok_or(Error::Body)?;
                        if p.get("$ref").is_some() {
                            return Err(Error::Body);
                        }
                        match p["in"].as_str() {
                            Some("query") => {
                                query.insert(name.to_owned());
                            }
                            Some("path")
                                if path.split('/').any(|s| {
                                    s.strip_prefix('{').and_then(|v| v.strip_suffix('}'))
                                        == Some(name)
                                }) => {}
                            _ => return Err(Error::Body),
                        }
                        required.remove(name);
                        if p["required"] == true {
                            required.insert(name.to_owned());
                        }
                    }
                }
                let body = op.get("requestBody").is_some();
                if body && !op["requestBody"]["content"]["application/json"].is_object() {
                    return Err(Error::Body);
                }
                if op["requestBody"]["required"] == true {
                    required.insert("body".into());
                }
                result = Some(Self::OpenApi {
                    method,
                    path: path.clone(),
                    query,
                    required,
                    body,
                });
            }
        }
        let op = result.ok_or(Error::Denied)?;
        op.validate()?;
        Ok(op)
    }

    fn protocol(&self) -> &'static str {
        match self {
            Self::OpenApi { .. } => "openapi",
            Self::GraphQl { .. } => "graphql",
            Self::JsonRpc { .. } => "json_rpc",
        }
    }

    fn resolve(&self, url: &mut Url, args: Value) -> Result<(Method, Option<Value>), Error> {
        let Value::Object(mut fields) = args else {
            return Err(Error::Body);
        };
        match self {
            Self::GraphQl { document } if !document.trim().is_empty() => Ok((
                Method::Post,
                Some(json!({"query":document,"variables":fields})),
            )),
            Self::JsonRpc { method } if !method.trim().is_empty() => Ok((
                Method::Post,
                Some(json!({"jsonrpc":"2.0","method":method,"id":1,"params":fields})),
            )),
            Self::OpenApi {
                method,
                path,
                query,
                required,
                body,
            } => {
                if required.iter().any(|k| !fields.contains_key(k)) {
                    return Err(Error::Body);
                }
                if path != "/" {
                    let mut segments = url.path_segments_mut().map_err(|()| Error::Endpoint)?;
                    segments.pop_if_empty();
                    for part in path.strip_prefix('/').ok_or(Error::Endpoint)?.split('/') {
                        let value = if let Some(key) =
                            part.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
                        {
                            scalar(&fields.remove(key).ok_or(Error::Body)?)?
                        } else {
                            part.to_owned()
                        };
                        if !segment(&value) {
                            return Err(Error::Endpoint);
                        }
                        segments.push(&value);
                    }
                }
                let payload = if *body { fields.remove("body") } else { None };
                for (key, value) in fields {
                    if !query.contains(&key) {
                        return Err(Error::Denied);
                    }
                    url.query_pairs_mut().append_pair(&key, &scalar(&value)?);
                }
                Ok((*method, payload))
            }
            _ => Err(Error::Denied),
        }
    }
}

/// One pre-authorized operation. Callers cannot edit the resolved destination.
pub struct ApiRequest<'a> {
    grant: Grant<'a>,
    body: Option<Value>,
}
impl ApiRequest<'_> {
    /// # Errors
    /// Same transport, response size and credential echo checks as [`Grant::http`].
    pub fn send(self, timeout: Duration) -> Result<Response, Error> {
        self.grant.http(self.body.as_ref(), timeout)
    }
}

impl Connections {
    fn recipe(&self, alias: &str, protocol: &str, id: &str) -> Option<(&crate::Account, &Api)> {
        let (account, Access::Api(operations)) = self.bindings.get(alias)? else {
            return None;
        };
        let operation = operations.get(id)?;
        (operation.protocol() == protocol).then_some((account, operation))
    }

    /// Check the exact protocol and operation without accessing credentials.
    #[must_use]
    pub fn allows_api(&self, alias: &str, protocol: &str, id: &str) -> bool {
        self.recipe(alias, protocol, id).is_some()
    }

    /// Resolve an operation and authorize one request with the current account.
    ///
    /// # Errors
    /// Rejects unauthorized operations or invalid parameters before any store access.
    pub fn api(
        &self,
        alias: &str,
        protocol: &str,
        id: &str,
        args: Value,
    ) -> Result<ApiRequest<'_>, Error> {
        let (account, operation) = self.recipe(alias, protocol, id).ok_or(Error::Denied)?;
        let mut url = account.endpoint.clone();
        let (method, body) = operation.resolve(&mut url, args)?;
        if body.is_some() && matches!(method, Method::Get | Method::Delete) {
            return Err(Error::Body);
        }
        let mut grant = self.grant(account, Operation::Http(method))?;
        grant.endpoint = std::borrow::Cow::Owned(url.into());
        Ok(ApiRequest { grant, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rpc_parameters_never_replace_the_method() {
        let op = Api::JsonRpc {
            method: "lookup".into(),
        };
        let mut url = Url::parse("https://acme.example/api").expect("valid");
        let (verb, payload) = op
            .resolve(&mut url, json!({"method":"other"}))
            .expect("args");
        assert_eq!(verb, Method::Post);
        assert_eq!(
            payload,
            Some(json!({"jsonrpc":"2.0","id":1,"method":"lookup","params":{"method":"other"}}))
        );
    }

    #[test]
    fn operation_query_overrides_path_requirement() {
        let doc = json!({"openapi":"3.1.0","paths":{"/items":{
            "parameters":[{"name":"page","in":"query","required":true}],
            "get":{"operationId":"list","parameters":[{"name":"page","in":"query","required":false}]}
        }}});
        let op = Api::from_openapi(&doc, "list").expect("operation");
        let mut url = Url::parse("https://acme.example/api").expect("fixture");
        assert!(op.resolve(&mut url, json!({})).is_ok());
    }

    #[test]
    fn rejects_invalid_bindings_before_dispatch() {
        for path in [
            "/items:batchGet",
            "/items/",
            "/items/{id}.json",
            "/../items",
        ] {
            let op: Api =
                serde_json::from_value(json!({"kind":"openapi","path":path,"method":"GET"}))
                    .expect("operation");
            assert!(op.validate().is_err());
        }
        assert!(
            Api::GraphQl {
                document: String::new()
            }
            .validate()
            .is_err()
        );
        assert!(
            Api::JsonRpc {
                method: String::new()
            }
            .validate()
            .is_err()
        );
        let op: Api =
            serde_json::from_value(json!({"kind":"openapi","path":"/","method":"GET","body":true}))
                .expect("operation");
        assert!(op.validate().is_err());
    }
}
