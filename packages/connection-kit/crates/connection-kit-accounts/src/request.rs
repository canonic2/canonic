//! Use an exact destination and operation. Do not forward credentials across redirects.
use crate::account::{Account, Authentication, Error, Method, Operation};
use canonic_connection_kit_store::Secret;
use serde_json::Value;
use std::time::Duration;
use zeroize::Zeroizing;

const RESPONSE_LIMIT: u64 = 4 * 1024 * 1024;

/// A single dispatch. No Debug, serialization or token getter.
pub struct Grant<'a> {
    pub(crate) endpoint: std::borrow::Cow<'a, str>,
    operation: Operation<'a>,
    header: Option<(&'static str, Zeroizing<String>)>,
}

/// A bounded HTTP reply, including non-success statuses for tests and routing.
pub struct Response {
    pub status: u16,
    pub body: Value,
}

impl<'a> Grant<'a> {
    pub(crate) fn new(
        account: &'a Account,
        operation: Operation<'a>,
        secret: Option<&Secret>,
    ) -> Self {
        let header = secret.map(|s| match account.authentication {
            Authentication::ApiKey => ("x-api-key", Zeroizing::new(s.access_token.clone())),
            _ => (
                "authorization",
                Zeroizing::new(format!("Bearer {}", s.access_token)),
            ),
        });
        Self {
            endpoint: account.endpoint.as_str().into(),
            operation,
            header,
        }
    }

    fn token(&self) -> Option<&str> {
        let (name, value) = self.header.as_ref()?;
        if *name == "authorization" {
            value.strip_prefix("Bearer ")
        } else {
            Some(value)
        }
    }

    // Check decoded JSON keys and values as well as plain text. A JSON
    // escape can otherwise conceal an exact echo of a credential on the wire.
    fn checked(&self, body: Value) -> Result<Value, Error> {
        if let Some(token) = self.token() {
            // Parse a possible numeric credential once, even in a long array.
            let numeric_token = token.parse::<serde_json::Number>().ok();
            let mut stack = vec![&body];
            while let Some(value) = stack.pop() {
                match value {
                    Value::Object(fields) => {
                        if fields.keys().any(|key| key.contains(token)) {
                            return Err(Error::Response);
                        }
                        stack.extend(fields.values());
                    }
                    Value::Array(items) => stack.extend(items),
                    Value::String(text) if text.contains(token) => return Err(Error::Response),
                    Value::Number(number) if Some(number) == numeric_token.as_ref() => {
                        return Err(Error::Response);
                    }
                    Value::Bool(true) if token == "true" => return Err(Error::Response),
                    Value::Bool(false) if token == "false" => return Err(Error::Response),
                    Value::Null if token == "null" => return Err(Error::Response),
                    _ => {}
                }
            }
        }
        Ok(body)
    }

    /// Supply the selected endpoint, tool and optional sensitive header only
    /// to a trusted MCP transport. It must disable redirects, bound the reply
    /// and use the supplied tool on that endpoint for this one call.
    ///
    /// # Errors
    /// Rejects HTTP grants, transport failures and echoed credentials.
    pub async fn mcp(
        self,
        transport: impl AsyncFnOnce(&str, &str, Option<(&str, &str)>) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        let Operation::Mcp(tool) = self.operation else {
            return Err(Error::Denied);
        };
        let header = self
            .header
            .as_ref()
            .map(|(name, value)| (*name, value.as_str()));
        self.checked(transport(&self.endpoint, tool, header).await?)
    }

    /// Send a JSON request to the bound resource. Returns JSON, UTF-8 text or
    /// null for an empty body. The host supplies a positive remaining timeout.
    ///
    /// # Errors
    /// Returns Denied for MCP grants. Redirects are returned unchanged. A
    /// transport error cannot establish whether a write has taken effect.
    pub fn http(self, body: Option<&Value>, timeout: Duration) -> Result<Response, Error> {
        let Operation::Http(method) = self.operation else {
            return Err(Error::Denied);
        };
        if timeout.is_zero() {
            return Err(Error::Transport);
        }
        if body.is_some() && matches!(method, Method::Get | Method::Delete) {
            return Err(Error::Body);
        }
        let agent = ureq::Agent::config_builder()
            .proxy(None)
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(timeout))
            .tls_config(canonic_connection_kit_oauth::tls())
            .build()
            .new_agent();
        let bytes = body
            .map(serde_json::to_vec)
            .transpose()
            .map_err(|_| Error::Body)?
            .unwrap_or_default();
        let mut request = ureq::http::Request::builder()
            .uri(self.endpoint.as_ref())
            .method(match method {
                Method::Get => "GET",
                Method::Delete => "DELETE",
                Method::Post => "POST",
                Method::Put => "PUT",
                Method::Patch => "PATCH",
            })
            .header("accept", "application/json");
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        if let Some((key, value)) = self.header.as_ref() {
            let mut header =
                ureq::http::HeaderValue::from_str(value).map_err(|_| Error::Credential)?;
            header.set_sensitive(true);
            request = request.header(*key, header);
        }
        let request = request
            .body(bytes.as_slice())
            .map_err(|_| Error::Endpoint)?;
        let mut response = agent.run(request).map_err(|error| {
            if canonic_connection_kit_oauth::unavailable(&error) {
                Error::Unavailable
            } else {
                Error::Transport
            }
        })?;
        let status = response.status().as_u16();
        let bytes = response
            .body_mut()
            .with_config()
            .limit(RESPONSE_LIMIT)
            .read_to_vec()
            .map_err(|_| Error::Response)?;
        let body = if bytes.is_empty() {
            Value::Null
        } else if let Ok(value) = serde_json::from_slice(&bytes) {
            value
        } else {
            Value::String(String::from_utf8(bytes).map_err(|_| Error::Response)?)
        };
        Ok(Response {
            status,
            body: self.checked(body)?,
        })
    }
}
