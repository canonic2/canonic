use super::{Client, Event, Operation, Reply, Result, Value, invalid, json, text};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Browser,
    Device,
    ApiKey,
}

impl Method {
    fn kind(self) -> &'static str {
        match self {
            Self::Browser => "chatgpt",
            Self::Device => "chatgptDeviceCode",
            Self::ApiKey => "apiKey",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Brand {
    Codex,
    ChatGpt,
}

/// Only the outgoing frame holds the supplied key. Send it privately.
#[derive(Clone, Copy)]
pub enum Login<'a> {
    /// Leave the success page to the local callback or opt into a hosted page.
    Browser {
        hosted: Option<Brand>,
    },
    Device,
    ApiKey(&'a str),
}

/// Private, untrusted provider data. The host must approve the destination
/// and decide whether to display a one-time code or open a browser.
pub enum Challenge {
    Browser {
        login_id: String,
        auth_url: String,
    },
    Device {
        login_id: String,
        verification_url: String,
        user_code: String,
    },
}

#[derive(Default)]
pub(super) enum Flow {
    #[default]
    Idle,
    Starting(BTreeMap<String, bool>),
    Active(String),
}

fn login_id(data: &Value) -> Result<&str> {
    let id = text(&data["loginId"])?;
    if id.len() > 256 {
        return Err(invalid());
    }
    Ok(id)
}

impl Client {
    pub(super) fn idle(&self) -> bool {
        #[cfg(feature = "codex-mcp")]
        if self.mcp.busy() {
            return false;
        }
        matches!(self.login, Flow::Idle)
            && !self.threads.busy()
            && self.compaction.is_none()
            && !self.outstanding(Operation::Inject)
            && !self.outstanding(Operation::Feedback)
            && !self.outstanding(Operation::Cancel)
            && !self.outstanding(Operation::Logout)
    }

    /// Begin exactly one login on this connection.
    ///
    /// # Errors
    /// Refuses concurrent login changes, empty keys and invalid requests.
    pub fn login(&mut self, login: Login<'_>) -> Result<Value> {
        if !self.idle() {
            return Err(invalid());
        }
        let mut params = json!({});
        let method = match login {
            Login::Browser { hosted } => {
                if let Some(brand) = hosted {
                    params["useHostedLoginSuccessPage"] = json!(true);
                    params["appBrand"] = json!(match brand {
                        Brand::Codex => "codex",
                        Brand::ChatGpt => "chatgpt",
                    });
                }
                Method::Browser
            }
            Login::Device => Method::Device,
            Login::ApiKey(key) => {
                if key.trim().is_empty() || key.len() >= super::FRAME_BYTES {
                    return Err(invalid());
                }
                params["apiKey"] = json!(key);
                Method::ApiKey
            }
        };
        params["type"] = json!(method.kind());
        let frame = self.request(Operation::Start(method), Some(params))?;
        self.login = Flow::Starting(BTreeMap::new());
        Ok(frame)
    }

    /// Cancel only the active provider-issued login ID. Keep reading until
    /// the reply, even when completion overtakes cancellation.
    ///
    /// # Errors
    /// Requires an active challenge and a free request slot.
    pub fn cancel(&mut self) -> Result<Value> {
        let Flow::Active(id) = &self.login else {
            return Err(invalid());
        };
        if self.outstanding(Operation::Cancel) {
            return Err(invalid());
        }
        self.request(Operation::Cancel, Some(json!({"loginId":id})))
    }

    /// Request sign-out of the account selected by this app-server.
    ///
    /// # Errors
    /// Refuses concurrent changes and invalid requests.
    pub fn logout(&mut self) -> Result<Value> {
        if !self.idle() {
            return Err(invalid());
        }
        self.request(Operation::Logout, None)
    }

    pub(super) fn started(&mut self, method: Method, data: &Value) -> Result<Reply> {
        let Flow::Starting(early) = std::mem::take(&mut self.login) else {
            return Err(invalid());
        };
        if data["type"] != method.kind() {
            return Err(invalid());
        }
        if method == Method::ApiKey {
            self.invalidate(None);
            return Ok(Reply::Submitted);
        }
        let id = login_id(data)?;
        if let Some(success) = early.get(id) {
            self.invalidate(None);
            return Ok(Reply::Completed { success: *success });
        }
        let challenge = if method == Method::Browser {
            Challenge::Browser {
                login_id: id.to_owned(),
                auth_url: text(&data["authUrl"])?.to_owned(),
            }
        } else {
            Challenge::Device {
                login_id: id.to_owned(),
                verification_url: text(&data["verificationUrl"])?.to_owned(),
                user_code: text(&data["userCode"])?.to_owned(),
            }
        };
        self.login = Flow::Active(id.to_owned());
        Ok(Reply::Challenge(challenge))
    }

    pub(super) fn canceled(&mut self, data: &Value) -> Result<Reply> {
        let result = match data["status"].as_str() {
            Some("canceled") => Reply::Canceled,
            Some("notFound") => Reply::NotFound,
            _ => return Err(invalid()),
        };
        self.login = Flow::Idle;
        Ok(result)
    }

    pub(super) fn completed(&mut self, data: &Value) -> Result<Event> {
        let success = data["success"].as_bool().ok_or_else(invalid)?;
        let id = data.get("loginId").ok_or_else(invalid)?;
        self.invalidate(None);
        if id.is_null() {
            return Ok(Event::Completed {
                login_id: None,
                success,
            });
        }
        let id = login_id(data)?;
        match &mut self.login {
            Flow::Starting(early) => {
                if early.len() >= 8 || early.insert(id.to_owned(), success).is_some() {
                    return Err(invalid());
                }
                Ok(Event::Deferred)
            }
            Flow::Active(active) if active == id => {
                self.login = Flow::Idle;
                Ok(Event::Completed {
                    login_id: Some(id.to_owned()),
                    success,
                })
            }
            _ => Ok(Event::Unmatched),
        }
    }
}
