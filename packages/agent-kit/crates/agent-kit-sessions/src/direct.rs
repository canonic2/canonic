//! Prepare authenticated HTTPS requests. The application owns transport and TLS.
use crate::{Auth, Connection, Endpoint, Error, ModelList, messages};
use http::{
    Request,
    header::{self, HeaderValue},
    request::Builder,
};
use serde_json::Value;

/// One validated account. Send its requests only to the selected HTTPS host.
#[derive(Clone)]
pub struct Direct {
    thinking_binding: bool,
    endpoint: Endpoint,
    models_path: &'static str,
    secret: HeaderValue,
    authorization: HeaderValue,
}

impl Direct {
    /// Validate a key for the chosen direct provider, without a network call.
    ///
    /// # Errors
    /// Rejects CLI connections and keys with an incompatible format.
    pub fn new(connection: Connection, key: &str) -> Result<Self, Error> {
        let endpoint = connection.endpoint().ok_or(Error::Configuration)?;
        if !connection.accepts_key(key) {
            return Err(Error::Configuration);
        }
        let mut account = Self::custom(
            endpoint,
            connection.models_path().ok_or(Error::Configuration)?,
            key,
        )?;
        account.thinking_binding = connection == Connection::Anthropic;
        Ok(account)
    }

    /// Bind an application-approved Messages endpoint and catalog to one key.
    /// Choose both paths and the authority from trusted configuration. The
    /// application owns key format, model policy and verified HTTPS transport.
    ///
    /// # Errors
    /// Refuses invalid authorities, non-origin paths and empty or invalid secrets.
    pub fn custom(endpoint: Endpoint, models_path: &'static str, key: &str) -> Result<Self, Error> {
        if endpoint.host.contains('@')
            || endpoint.host.parse::<http::uri::Authority>().is_err()
            || [endpoint.path, models_path].into_iter().any(|path| {
                !path.starts_with('/')
                    || path.starts_with("//")
                    || path.contains('#')
                    || path.parse::<http::uri::PathAndQuery>().is_err()
            })
            || key.is_empty()
            || !key.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err(Error::Configuration);
        }
        let mut secret = HeaderValue::from_str(key).map_err(|_| Error::Configuration)?;
        secret.set_sensitive(true);
        let mut authorization = match endpoint.auth {
            Auth::ApiKey => secret.clone(),
            Auth::Bearer => {
                HeaderValue::from_str(&format!("Bearer {key}")).map_err(|_| Error::Configuration)?
            }
        };
        authorization.set_sensitive(true);
        Ok(Self {
            thinking_binding: false,
            endpoint,
            models_path,
            secret,
            authorization,
        })
    }

    #[must_use]
    pub fn host(&self) -> &'static str {
        self.endpoint.host
    }

    /// Compare configured credentials without exposing their text.
    #[must_use]
    pub fn same_key(&self, other: &Self) -> bool {
        self.secret == other.secret
    }

    /// Check a complete decoded record for a reflected credential.
    #[must_use]
    pub fn reflected(&self, bytes: &[u8]) -> bool {
        let secret = self.secret.as_bytes();
        bytes.windows(secret.len()).any(|window| window == secret)
    }

    fn authorize(&self, request: Builder) -> Builder {
        let name = match self.endpoint.auth {
            Auth::ApiKey => "x-api-key",
            Auth::Bearer => "authorization",
        };
        request
            .header(header::HOST, self.host())
            .header("anthropic-version", messages::VERSION)
            .header(name, self.authorization.clone())
    }

    /// Check transport features before reserving resources for a request.
    #[must_use]
    pub fn supports(&self, prepared: &messages::Prepared) -> bool {
        !prepared.thinking_block_binding || self.thinking_binding
    }

    /// Attach the prepared body and optional application user agent before dispatch.
    ///
    /// # Errors
    /// Rejects thinking binding on routes without support for the Anthropic beta.
    pub fn messages(&self, prepared: &messages::Prepared) -> Result<Builder, Error> {
        if !self.supports(prepared) {
            return Err(Error::Request);
        }
        let mut request = self
            .authorize(Request::post(self.endpoint.path))
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, prepared.media_type());
        if prepared.thinking_block_binding {
            request = request.header("anthropic-beta", messages::THINKING_BINDING_BETA);
        }
        Ok(request)
    }

    /// GET the model catalog without submitting a conversation.
    pub fn models(&self) -> Builder {
        self.authorize(Request::get(self.models_path))
            .header(header::ACCEPT, "application/json")
    }

    /// Decode a successful model list response without exposing diagnostics.
    ///
    /// # Errors
    /// Rejects malformed or oversized responses.
    pub fn decode_models(&self, bytes: &[u8]) -> Result<ModelList, Error> {
        if bytes.len() > ModelList::MAX_BYTES {
            return Err(Error::Limit);
        }
        let data: Value = serde_json::from_slice(bytes).map_err(|_| Error::Response)?;
        let rows = data["data"].as_array().ok_or(Error::Response)?;
        let ids = rows
            .iter()
            .filter_map(|m| m["id"].as_str())
            .filter(|id| ModelList::valid_id(id) && !self.reflected(id.as_bytes()))
            .take(ModelList::MAX_IDS)
            .map(str::to_owned)
            .collect();
        Ok(ModelList {
            ids,
            has_more: data["has_more"] == true || rows.len() > ModelList::MAX_IDS,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn custom_account_binds_both_requests_to_the_selected_host() {
        let endpoint = Endpoint {
            host: "api.example.com",
            path: "/chat",
            auth: Auth::Bearer,
        };
        let key = "acme-test";
        let account = Direct::custom(endpoint, "/models", key).unwrap();
        let body = serde_json::json!({"model":"acme","max_tokens":4,"messages":[{"role":"user","content":"hi"}]});
        let message = messages::prepare_value("acme", 4, &body).unwrap();
        for (request, path) in [
            (account.messages(&message).unwrap(), "/chat"),
            (account.models(), "/models"),
        ] {
            let request = request.body(()).unwrap();
            assert_eq!(request.uri(), path);
            assert_eq!(request.headers()["host"], endpoint.host);
            assert!(request.headers()["authorization"].is_sensitive());
            assert_eq!(request.headers()["authorization"], "Bearer acme-test");
        }
        for path in [
            "https://other.example.com/",
            "//other.example.com",
            "/path#fragment",
        ] {
            assert!(Direct::custom(endpoint, path, key).is_err());
        }
        assert!(Direct::custom(endpoint, "/models", "").is_err());
        assert!(
            Direct::custom(
                Endpoint {
                    host: "user@example.com",
                    ..endpoint
                },
                "/models",
                key
            )
            .is_err()
        );
    }

    #[test]
    fn binding_is_opt_in_and_anthropic_only() {
        let mut body = serde_json::json!({"model":"claude-acme","max_tokens":32,"messages":[{"role":"user","content":"hello"}]});
        let prepare = |body: &Value| messages::prepare_value("claude-acme", 32, body).unwrap();
        let direct = Direct::new(
            Connection::Anthropic,
            &format!("sk-ant-api{}", "z".repeat(24)),
        )
        .unwrap();
        assert!(
            !direct
                .messages(&prepare(&body))
                .unwrap()
                .body(())
                .unwrap()
                .headers()
                .contains_key("anthropic-beta")
        );
        body["thinking"] = serde_json::json!({"type":"adaptive","block_binding":{"prefix_mismatch_behavior":"error"}});
        let bound = prepare(&body);
        assert_eq!(
            direct.messages(&bound).unwrap().body(()).unwrap().headers()["anthropic-beta"],
            messages::THINKING_BINDING_BETA
        );
        let kimi = Direct::new(Connection::KimiCodeAi, &format!("sk-{}", "z".repeat(28))).unwrap();
        assert_eq!(bound.max_tokens, 32);
        assert!(direct.supports(&bound));
        assert!(!kimi.supports(&bound));
        assert!(kimi.messages(&bound).is_err());
    }

    #[test]
    fn discovery_stays_on_the_same_account_and_filters_reflections() {
        let key = format!("sk-{}", "a".repeat(30));
        for (kind, path, auth) in [
            (Connection::KimiPlatformCom, "/v1/models", "authorization"),
            (Connection::KimiCodeAi, "/coding/v1/models", "x-api-key"),
        ] {
            let api = Direct::new(kind, &key).unwrap();
            let req = api.models().body(()).unwrap();
            assert_eq!(req.uri(), path);
            assert_eq!(req.headers()["host"], api.host());
            assert!(req.headers()[auth].is_sensitive());
            let body = serde_json::json!({"data":[{"id":key},{"id":"k3"}],"has_more":true});
            let list = api.decode_models(body.to_string().as_bytes()).unwrap();
            assert_eq!(list.ids, ["k3"]);
            assert!(list.has_more);
        }
    }
}
