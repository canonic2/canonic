use super::{Api, Error, Request, Response, Value};
use serde_json::json;

/// Server-advertised voice models. Inspect provider and engine before use.
pub struct Voices<'a> {
    api: &'a Api<'a>,
    data: Value,
}

/// Private connection material. Do not log or follow the returned URL
/// without validating its origin. `WebRTC` negotiation is application-owned.
pub enum Handshake {
    WebRtc {
        sdp: String,
    },
    WebSocket {
        url: String,
        token: String,
        expires_at: f64,
    },
}

impl<'a> Api<'a> {
    /// Read the voice catalog without creating a session.
    ///
    /// # Errors
    /// Rejects an unrecognized response.
    pub fn voices(
        &'a self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Voices<'a>, Error> {
        let data = self.global("experimental.voice.models", &[], None, send)?;
        Ok(Voices { api: self, data })
    }
}

fn field(value: &Value, name: &str) -> Result<String, Error> {
    value[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or(Error::Response)
}

impl Voices<'_> {
    #[must_use]
    pub fn data(&self) -> &Value {
        &self.data
    }

    /// Negotiate an advertised transport for a single available model.
    /// Provide a `WebRTC` offer or a `WebSocket` request and the optional session
    /// settings. Check the returned expiry against the server clock before use.
    ///
    /// # Errors
    /// Refuses ambiguous model names, disabled transports, mismatched replies,
    /// empty SDP or missing or nonfinite ticket metadata.
    pub fn begin(
        &self,
        model: &str,
        transport: &Value,
        session: Option<&Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Handshake, Error> {
        self.exchange(
            VoiceOffer::prepare(&self.data, model, transport, session)?,
            send,
        )
    }

    /// Request a socket for a model explicitly configured with no authentication.
    /// Check the endpoint independently before connecting.
    ///
    /// # Errors
    /// Rejects unavailable models, an invalid transport or a returned credential.
    pub fn keyless(
        &self,
        model: &str,
        session: Option<&Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Handshake, Error> {
        self.exchange(VoiceOffer::keyless(&self.data, model, session)?, send)
    }

    fn exchange(
        &self,
        mut plan: VoiceOffer,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Handshake, Error> {
        let data = self.api.global(
            "experimental.voice.session",
            &[],
            Some(plan.input.take()),
            send,
        )?;
        plan.confirm(&data)
    }
}

/// One reviewed negotiation with a server-advertised model. Use the
/// same server and connection context for discovery and dispatch.
#[must_use]
pub struct VoiceOffer {
    input: Value,
    expected: Expected,
}

enum Expected {
    Sdp,
    Token,
    Keyless,
}

impl VoiceOffer {
    /// Check a `WebRTC` offer or an authenticated `WebSocket` request against
    /// the unwrapped result of `experimental.voice.models`.
    ///
    /// # Errors
    /// Refuses ambiguous, unavailable or unsupported choices.
    pub fn prepare(
        catalog: &Value,
        model: &str,
        transport: &Value,
        session: Option<&Value>,
    ) -> Result<Self, Error> {
        let mut candidates = catalog["models"]
            .as_array()
            .ok_or(Error::Response)?
            .iter()
            .filter(|m| m["model"] == model);
        let item = candidates.next().ok_or(Error::Parameters)?;
        let kind = transport["type"].as_str().ok_or(Error::Parameters)?;
        if candidates.next().is_some()
            || model.trim().is_empty()
            || !matches!(kind, "webrtc" | "websocket")
            || session.is_some_and(|v| !v.is_object())
            || item["available"] != true
            || !item["transports"]
                .as_array()
                .is_some_and(|a| a.iter().any(|s| s == kind))
            || (kind == "webrtc" && transport["sdp"].as_str().is_none_or(str::is_empty))
        {
            return Err(Error::Parameters);
        }
        let mut body = json!({"model":model,"transport":transport});
        if let Some(settings) = session {
            body["session"].clone_from(settings);
        }
        let expected = if kind == "webrtc" {
            Expected::Sdp
        } else {
            Expected::Token
        };
        Ok(Self {
            input: body,
            expected,
        })
    }

    /// Explicitly opt in to the provider's keyless `WebSocket` mode.
    ///
    /// # Errors
    /// Requires a unique, available model advertising `WebSocket` support.
    pub fn keyless(catalog: &Value, model: &str, session: Option<&Value>) -> Result<Self, Error> {
        let mut offer = Self::prepare(catalog, model, &json!({"type":"websocket"}), session)?;
        offer.expected = Expected::Keyless;
        Ok(offer)
    }

    /// Input to `experimental.voice.session`, including any private SDP.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Check the unwrapped SDK response. No transport is opened.
    ///
    /// # Errors
    /// Rejects an unexpected transport, missing expiry or different
    /// authentication mode. Keyless replies must carry the empty string.
    pub fn confirm(self, data: &Value) -> Result<Handshake, Error> {
        let reply = &data["transport"];
        match (self.expected, reply["type"].as_str()) {
            (Expected::Sdp, Some("webrtc")) => Ok(Handshake::WebRtc {
                sdp: field(reply, "sdp")?,
            }),
            (expected @ (Expected::Token | Expected::Keyless), Some("websocket")) => {
                let token = reply["token"].as_str().ok_or(Error::Response)?;
                if token.is_empty() != matches!(expected, Expected::Keyless)
                    || token
                        .chars()
                        .any(|ch| ch.is_whitespace() || ch.is_control())
                {
                    return Err(Error::Response);
                }
                Ok(Handshake::WebSocket {
                    url: field(reply, "url")?,
                    token: token.to_owned(),
                    expires_at: reply["expiresAt"]
                        .as_f64()
                        .filter(|n| n.is_finite())
                        .ok_or(Error::Response)?,
                })
            }
            _ => Err(Error::Response),
        }
    }
}

impl Handshake {
    /// Consume a socket ticket at connection time. Supply Unix seconds,
    /// then approve the exact address including the query. A keyless
    /// session has no credential. Do not forward credentials on redirects.
    ///
    /// # Errors
    /// Refuses SDP, expired tickets, URL credentials, fragments, unsupported
    /// schemes and any destination outside the host's approval.
    pub fn socket(
        self,
        now: f64,
        approve: impl FnOnce(&str) -> bool,
    ) -> Result<(String, Option<String>), Error> {
        let Self::WebSocket {
            url,
            token,
            expires_at,
        } = self
        else {
            return Err(Error::Parameters);
        };
        let destination = url::Url::parse(&url).map_err(|_| Error::Response)?;
        if !matches!(destination.scheme(), "ws" | "wss")
            || !destination.username().is_empty()
            || destination.password().is_some()
            || destination.fragment().is_some()
            || !expires_at.is_finite()
            || !now.is_finite()
            || now < 0.0
            || expires_at <= now
            || !approve(&url)
        {
            return Err(Error::Parameters);
        }
        Ok((url, (!token.is_empty()).then_some(token)))
    }
}
