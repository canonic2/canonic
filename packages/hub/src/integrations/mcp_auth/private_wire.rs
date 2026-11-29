//! Secret-bearing values are permitted only on authenticated private IPC.
//! The resident fingerprint covers these codecs. Secret-bearing types have no
//! Debug implementation and never belong in status/history.
use serde::{Deserialize, Deserializer, Serializer};
use zeroize::Zeroizing;

pub(crate) const LOGIN_DEADLINE: std::time::Duration = std::time::Duration::from_hours(1);
pub(crate) fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}
pub(crate) fn token() -> Result<Zeroizing<String>, GrantError> {
    use base64::Engine;
    let mut bytes = Zeroizing::new([0u8; 32]);
    getrandom::fill(&mut *bytes)
        .map_err(|_| GrantError::Unavailable("No system randomness is available".into()))?;
    Ok(Zeroizing::new(
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(*bytes),
    ))
}

/// A pending consent lives only in private memory, retaining its original age.
pub(crate) struct Remote {
    pub(crate) key: super::key::SessionKey,
    pub(crate) url: String,
    pub(crate) state: String,
    pub(crate) started: std::time::Instant,
    pub(in crate::integrations::mcp_auth) client: Client,
    pub(in crate::integrations::mcp_auth) discovery: Discovery,
    pub(in crate::integrations::mcp_auth) pkce: Pkce,
    pub(in crate::integrations::mcp_auth) _hold: canonic_process_kit::core::Hold,
}
impl Remote {
    pub(crate) fn data(&self) -> RemoteData {
        RemoteData {
            key: self.key.clone(),
            url: self.url.clone(),
            state: self.state.clone(),
            expires_at: now().saturating_add(
                LOGIN_DEADLINE
                    .saturating_sub(self.started.elapsed())
                    .as_secs(),
            ),
            client: self.client.clone(),
            discovery: self.discovery.clone(),
            pkce: self.pkce.clone(),
        }
    }
    pub(crate) fn from_data(
        data: RemoteData,
        admission: &canonic_process_kit::core::Admission,
    ) -> Result<Self, String> {
        let remaining = data.expires_at.saturating_sub(now());
        if remaining == 0 || remaining > LOGIN_DEADLINE.as_secs() {
            return Err("The remote login expired or has an invalid deadline".into());
        }
        let started = std::time::Instant::now()
            .checked_sub(LOGIN_DEADLINE.saturating_sub(std::time::Duration::from_secs(remaining)))
            .ok_or("Invalid remote login age")?;
        let hold = admission.hold().map_err(|_| "Auth transport is stopping")?;
        Ok(Self {
            key: data.key,
            url: data.url,
            state: data.state,
            started,
            client: data.client,
            discovery: data.discovery,
            pkce: data.pkce,
            _hold: hold,
        })
    }
    pub(crate) fn expired(&self) -> bool {
        self.started.elapsed() >= LOGIN_DEADLINE
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Bearer {
    pub(crate) id: String,
    #[serde(with = "secret")]
    pub(crate) token: Zeroizing<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, Deserialize)]
pub(crate) enum Need {
    Login,
    Unavailable(String),
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Issued {
    #[serde(with = "secret")]
    pub(crate) access_token: Zeroizing<String>,
    #[serde(with = "secret")]
    pub(crate) refresh_token: Zeroizing<String>,
    pub(crate) expires_in: u64,
    pub(crate) scope: Option<String>,
}
#[derive(Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
pub(crate) enum GrantError {
    InvalidGrant,
    Unavailable(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Challenge {
    pub(crate) resource_metadata: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) error: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "RFC 8414 endpoint names are part of the wire and record contracts"
)]
pub(crate) struct Authorization {
    pub(crate) issuer: String,
    pub(crate) authorization_endpoint: String,
    pub(crate) token_endpoint: String,
    pub(crate) revocation_endpoint: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Discovery {
    pub(crate) authorization: Authorization,
    pub(crate) registration_endpoint: Option<String>,
    pub(crate) userinfo_endpoint: Option<String>,
    pub(crate) scopes: Vec<String>,
}
#[derive(Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::struct_field_names,
    reason = "OAuth client names are part of the private wire contract"
)]
pub(crate) struct Client {
    pub(crate) client_id: String,
    #[serde(with = "optional_secret")]
    pub(crate) client_secret: Option<Zeroizing<String>>,
    pub(crate) redirect_uri: String,
}
#[derive(Clone, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pkce {
    #[serde(with = "secret")]
    pub(crate) verifier: Zeroizing<String>,
    pub(crate) challenge: String,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteData {
    pub(crate) key: super::key::SessionKey,
    pub(crate) url: String,
    pub(crate) state: String,
    pub(crate) expires_at: u64,
    pub(crate) client: Client,
    pub(crate) discovery: Discovery,
    pub(crate) pkce: Pkce,
}
#[derive(Default, Clone, Copy, serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Retry {
    pub(crate) at: u64,
    pub(crate) failures: u32,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Inventory {
    pub(crate) sessions: Vec<Runtime>,
    pub(crate) challenges: std::collections::HashMap<String, Challenge>,
}
#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Runtime {
    pub(crate) id: String,
    pub(crate) last_used: u64,
    pub(crate) retry: Retry,
}

pub(super) struct Payload(pub(super) serde_json::Value);
impl serde::Serialize for Payload {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.0, serializer)
    }
}
impl Drop for Payload {
    fn drop(&mut self) {
        fn scrub(value: &mut serde_json::Value) {
            use zeroize::Zeroize;
            match value {
                serde_json::Value::String(text) => text.zeroize(),
                serde_json::Value::Array(values) => values.iter_mut().for_each(scrub),
                serde_json::Value::Object(values) => values.values_mut().for_each(scrub),
                _ => {}
            }
        }
        scrub(&mut self.0);
    }
}

pub(super) mod secret {
    use super::{Deserialize, Deserializer, Serializer, Zeroizing};
    pub(crate) fn serialize<S: Serializer>(
        value: &Zeroizing<String>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value)
    }
    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(deserializer).map(Zeroizing::new)
    }
}

pub(super) mod optional_secret {
    use super::{Deserialize, Deserializer, Serializer, Zeroizing};
    use serde::Serialize;
    #[expect(
        clippy::ref_option,
        reason = "Serde's with adapter borrows the optional field"
    )]
    pub(crate) fn serialize<S: Serializer>(
        value: &Option<Zeroizing<String>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        value.as_deref().map(String::as_str).serialize(serializer)
    }
    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Zeroizing<String>>, D::Error> {
        Option::<String>::deserialize(deserializer).map(|value| value.map(Zeroizing::new))
    }
}
