//! Private browser-context proxy data shared with HTTP transport.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
/// Private HTTP(S)/SOCKS4/5 settings for one owned browser context.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextProxy {
    pub server: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bypass: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}
impl std::fmt::Debug for ContextProxy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PrivateContextProxy")
    }
}
impl ContextProxy {
    pub fn normalized(&self) -> Result<Self, &'static str> {
        if [
            Some(&self.server),
            self.bypass.as_ref(),
            self.username.as_ref(),
            self.password.as_ref(),
        ]
        .into_iter()
        .flatten()
        .any(|value| value.len() > 4096)
        {
            return Err("HTTP_PROXY_INVALID");
        }
        let url = url::Url::parse(&self.server)
            .ok()
            .filter(|url| url.host().is_some())
            .or_else(|| url::Url::parse(&format!("http://{}", self.server)).ok())
            .filter(|url| url.host().is_some())
            .ok_or("HTTP_PROXY_INVALID")?;
        if !matches!(url.scheme(), "http" | "https" | "socks4" | "socks5") {
            return Err("HTTP_PROXY_UNSUPPORTED");
        }
        if matches!(url.scheme(), "socks4" | "socks5")
            && [self.username.as_ref(), self.password.as_ref()]
                .into_iter()
                .flatten()
                .any(|value| !value.is_empty())
        {
            return Err("HTTP_PROXY_AUTH_UNSUPPORTED");
        }
        Ok(Self {
            server: format!(
                "{}://{}",
                url.scheme(),
                &url[url::Position::BeforeHost..url::Position::AfterPort]
            ),
            bypass: self.bypass.as_ref().map(|value| {
                value
                    .split(',')
                    .map(super::http::trim_proxy)
                    .collect::<Vec<_>>()
                    .join(",")
            }),
            username: self.username.clone(),
            password: self.password.clone(),
        })
    }
    pub fn password_required(&self) -> bool {
        self.username
            .as_ref()
            .is_some_and(|value| !value.is_empty())
            && self.password.is_none()
    }
    pub fn proxies_loopback(&self) -> bool {
        let bypass = self.bypass.as_deref().unwrap_or("");
        !bypass.split(',').any(|host| {
            matches!(
                host,
                "localhost" | "127.0.0.1" | "::1" | "[::]" | "[::1]" | "<loopback>" | "<-loopback>"
            )
        })
    }
    pub fn native_fields(&self) -> Value {
        let bypass = self.bypass.as_deref().unwrap_or("");
        let mut fields = json!({"proxyServer":self.server});
        if !self.proxies_loopback() {
            if let Some(bypass) = &self.bypass {
                fields["proxyBypassList"] = json!(bypass);
            }
        } else {
            fields["proxyBypassList"] = json!(if bypass.is_empty() {
                "<-loopback>".into()
            } else {
                format!("<-loopback>,{bypass}")
            });
        }
        fields
    }
    pub fn schema() -> Value {
        let field = json!({"type":"string","maxLength":4096});
        json!({"type":"object","properties":{"server":field,"bypass":field,"username":field,"password":field},"required":["server"],"additionalProperties":false,"description":"HTTP(S), SOCKS4 or SOCKS5 browser proxy. Context options override the browser launch default; associated HTTP clients inherit unless explicitly overridden. URI userinfo is discarded. SOCKS4/5 reject nonempty structured credentials; HTTP(S) credential/header defaults follow the pinned engine, with an explicit password required for nonempty WebKit usernames. Pinned WebKit SOCKS4 navigation sends HTTP rather than SOCKS and fails against a SOCKS server; SOCKS5 has native loopback bypass. Fields are bounded to 4096 UTF-8 bytes; other schemes remain unavailable."})
    }
}
