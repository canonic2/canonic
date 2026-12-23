//! Models and HTTP request preparation. The application owns transport and TLS.
use crate::{Auth, Connection, Endpoint, Error, messages};
use http::{
    Request,
    header::{self, HeaderValue},
    request::Builder,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

impl Connection {
    /// All billing routes, in stable display order.
    pub const ALL: [Self; 9] = [
        Self::Claude,
        Self::Anthropic,
        Self::Bedrock,
        Self::Foundry,
        Self::Vertex,
        Self::KimiCodeAi,
        Self::KimiCodeCom,
        Self::KimiPlatformAi,
        Self::KimiPlatformCom,
    ];

    /// Starting points for manual configuration. These imply no account entitlement.
    #[must_use]
    pub const fn suggested_models(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Anthropic | Self::Foundry | Self::Vertex => &[
                "claude-sonnet-5-6",
                "claude-opus-5-6",
                "claude-haiku-5-5",
                "claude-fable-5-2",
            ],
            Self::Bedrock => &[
                "global.anthropic.claude-sonnet-5-6",
                "global.anthropic.claude-opus-5-6",
                "anthropic.claude-haiku-5-5",
                "global.anthropic.claude-fable-5-2",
            ],
            Self::KimiCodeAi | Self::KimiCodeCom => &[
                "k3.1-pro",
                "k3.1-pro-highspeed",
                "k3",
                "k3-256k",
                "kimi-for-coding",
                "kimi-for-coding-highspeed",
            ],
            Self::KimiPlatformAi | Self::KimiPlatformCom => {
                &["kimi-k3.1-pro", "kimi-k3.1-pro-highspeed", "kimi-k3"]
            }
        }
    }

    /// Build unique portable aliases for compatible IDs in provider order.
    /// Aliases contain ASCII letters, numbers, dots, underscores and hyphens.
    #[must_use]
    pub fn model_aliases<'a>(
        self,
        ids: impl IntoIterator<Item = &'a str>,
        limit: usize,
    ) -> BTreeMap<String, String> {
        let mut models = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for id in ids {
            if models.len() == limit {
                break;
            }
            if !self.accepts_model(id) || !seen.insert(id) {
                continue;
            }
            let base = id.replace(['@', ':'], "-");
            let mut alias = base.clone();
            let mut suffix = 2;
            while models.contains_key(&alias) {
                let tail = format!("-{suffix}");
                alias = format!("{base:.length$}{tail}", length = 128 - tail.len());
                suffix += 1;
            }
            models.insert(alias, id.to_owned());
        }
        models
    }

    /// Discovery URI relative to the connection's own HTTPS host.
    #[must_use]
    pub const fn models_path(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => Some("/v1/models?limit=128"),
            Self::KimiCodeAi | Self::KimiCodeCom => Some("/coding/v1/models"),
            Self::KimiPlatformAi | Self::KimiPlatformCom => Some("/v1/models"),
            _ => None,
        }
    }
}

/// One validated account. Send its requests only to the selected HTTPS host.
#[derive(Clone)]
pub struct Direct {
    connection: Connection,
    endpoint: Endpoint,
    models_path: &'static str,
    secret: HeaderValue,
    authorization: HeaderValue,
}

/// The first bounded page of a provider's model catalog.
pub struct ModelList {
    pub ids: Vec<String>,
    pub has_more: bool,
}

impl ModelList {
    pub const MAX_BYTES: usize = 1 << 20;
    pub(crate) const MAX_IDS: usize = 256;

    pub(crate) fn valid_id(id: &str) -> bool {
        !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
    }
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
            connection,
            endpoint,
            models_path: connection.models_path().ok_or(Error::Configuration)?,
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
        !prepared.thinking_block_binding || self.connection == Connection::Anthropic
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
    #[test]
    fn aliases_preserve_order_at_collisions_and_skip_duplicates() {
        let a = Connection::Vertex
            .model_aliases(["claude-a@1", "claude-a-1", "claude-a@1", "claude-b"], 2);
        assert_eq!(a["claude-a-1"], "claude-a@1");
        assert_eq!(a["claude-a-1-2"], "claude-a-1");
        for kind in Connection::ALL {
            assert_eq!(kind.endpoint().is_some(), kind.models_path().is_some());
            assert!(
                kind.suggested_models()
                    .iter()
                    .all(|id| kind.accepts_model(id))
            );
        }
    }
}
