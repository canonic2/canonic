use super::{
    Action, Client, Event, Response, Result, State, Target, Value, identifier, invalid, json,
    optional,
};
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

pub enum Registration {
    Auto,
    Cimd,
    Dcr,
}

#[derive(Default)]
pub struct Login {
    pub registration: Option<Registration>,
    pub scopes: Option<Vec<String>>,
    pub timeout_secs: Option<u64>,
}

/// A connected server needs no request. Otherwise write the returned frame once.
pub enum Start {
    Connected,
    Request(Value),
}

/// Private, connection-bound credential material. The host decides whether
/// to show the URL, open a browser or permit a pasted redirect.
pub struct Challenge {
    pub(super) url: Url,
    id: Option<String>,
    pub(super) sent: bool,
}

impl Challenge {
    #[must_use]
    pub fn authorization_url(&self) -> &str {
        self.url.as_str()
    }

    #[must_use]
    pub fn login_id(&self) -> Option<&str> {
        self.id.as_deref()
    }
}

struct Attempt {
    target: Target,
    early: BTreeMap<Option<String>, bool>,
    challenge: Option<Challenge>,
}

#[derive(Default)]
pub(super) struct Flow {
    active: Option<Attempt>,
    seen: BTreeSet<String>,
    attempts: usize,
}

impl Flow {
    pub(super) fn busy(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn retire(&mut self) {
        self.active = None;
    }

    pub(super) fn challenge(&mut self, data: &Value) -> Result<Response> {
        let attempt = self.active.as_mut().ok_or_else(invalid)?;
        let id = optional(&data["loginId"])?.map(str::to_owned);
        // A delayed ID-less notice could belong to any preceding attempt.
        match &id {
            Some(value) if !self.seen.insert(value.clone()) => return Err(invalid()),
            None if self.attempts != 1 => return Err(invalid()),
            _ => {}
        }
        let raw = data["authorizationUrl"].as_str().ok_or_else(invalid)?;
        let url = Url::parse(raw).map_err(|_| invalid())?;
        let local = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        if raw.len() > 16384
            || raw.contains(char::is_whitespace)
            || !(url.scheme() == "https" || (local && url.scheme() == "http"))
            || !url.has_host()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err(invalid());
        }
        if let Some(success) = attempt.early.remove(&id) {
            self.retire();
            return Ok(Response::Completed { success });
        }
        attempt.early.clear();
        attempt.challenge = Some(Challenge {
            id,
            url,
            sent: false,
        });
        Ok(Response::Challenge)
    }
}

impl State {
    pub(in super::super) fn completed(&mut self, frame: Value) -> Result<Event> {
        let attempt = self.login.active.as_mut().ok_or_else(invalid)?;
        let data = &frame["params"];
        if data["name"] != attempt.target.server
            || optional(&data["threadId"])? != attempt.target.thread.as_deref()
            || (data.get("environmentId").is_some()
                && optional(&data["environmentId"])? != attempt.target.environment.as_deref())
        {
            return Ok(Event::Other(frame));
        }
        let id = optional(&data["loginId"])?.map(str::to_owned);
        if let Some(challenge) = &attempt.challenge {
            if id != challenge.id {
                return Ok(Event::Other(frame));
            }
            let success = data["success"].as_bool().ok_or_else(invalid)?;
            self.invalidate();
            return Ok(Event::McpLogin { success });
        }
        if id.as_ref().is_some_and(|v| self.login.seen.contains(v))
            || (id.is_none() && self.login.attempts != 1)
        {
            return Ok(Event::Other(frame));
        }
        let success = data["success"].as_bool().ok_or_else(invalid)?;
        if attempt.early.len() >= 8 || attempt.early.insert(id, success).is_some() {
            return Err(invalid());
        }
        Ok(Event::Deferred)
    }
}

impl Client {
    /// Use the current listing to avoid redundant login. Check again with a
    /// fresh status listing after native completion.
    ///
    /// # Errors
    /// Requires one unambiguous registration and an idle connection.
    pub fn mcp_login(&mut self, target: Target, options: Login) -> Result<Start> {
        if self
            .mcp_catalog()
            .and_then(|c| c.find(&target))
            .ok_or_else(invalid)?
            .connected()
        {
            return Ok(Start::Connected);
        }
        self.mcp_login_direct(target, options).map(Start::Request)
    }

    /// Explicit host fallback when status discovery is unsupported. This
    /// skips the connected check and asks Codex to start OAuth directly.
    ///
    /// # Errors
    /// Rejects invalid options, busy connections and excessive attempts.
    pub fn mcp_login_direct(&mut self, target: Target, options: Login) -> Result<Value> {
        if !self.pending.is_empty() || self.mcp.login.attempts >= 128 {
            return Err(invalid());
        }
        let mut params = target.params("name")?;
        if let Some(registration) = options.registration {
            params["clientRegistration"] = json!(match registration {
                Registration::Auto => "auto",
                Registration::Cimd => "cimd",
                Registration::Dcr => "dcr",
            });
        }
        if let Some(scopes) = options.scopes {
            for scope in &scopes {
                identifier(scope)?;
            }
            params["scopes"] = json!(scopes);
        }
        if let Some(timeout) = options.timeout_secs {
            if timeout == 0 {
                return Err(invalid());
            }
            params["timeoutSecs"] = json!(timeout);
        }
        let request = self.mcp_request(Action::Login, Some(params))?;
        self.mcp.listing = None;
        self.mcp.login.attempts += 1;
        self.mcp.login.active = Some(Attempt {
            target,
            early: BTreeMap::new(),
            challenge: None,
        });
        Ok(request)
    }

    /// Borrow only the active challenge on this account and connection.
    pub fn mcp_challenge(&mut self) -> Option<&mut Challenge> {
        self.mcp.login.active.as_mut()?.challenge.as_mut()
    }

    /// Stop waiting locally. This does not cancel browser authorization.
    /// Close the connection before retrying with legacy ID-less servers.
    pub fn abandon_mcp_login(&mut self) -> bool {
        if self.mcp_challenge().is_none() {
            return false;
        }
        self.mcp.login.retire();
        true
    }
}
