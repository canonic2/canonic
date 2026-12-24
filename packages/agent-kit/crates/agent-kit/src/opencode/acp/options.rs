//! Model, effort and agent selections from a session's current ACP menu.
//! Replace a menu on the correlated response or the next update. Never
//! synthesize provider IDs by splitting a label or truncating a path.
use super::{Error, id};
use crate::{
    acp::{Client, Event, UpdateKind},
    relay,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

mod catalog;
pub use catalog::Catalog;

struct Choice {
    current: String,
    values: BTreeSet<String>,
}

struct Pending {
    request: u64,
    key: String,
    value: String,
}

fn parse(options: &[Value]) -> Result<BTreeMap<String, Choice>, Error> {
    let mut choices = BTreeMap::new();
    let mut seen = BTreeSet::new();
    for item in options {
        let key = id(&item["id"])?;
        if !seen.insert(key) {
            return Err(Error::Invalid);
        }
        if item["type"] != "select" {
            continue;
        }
        let current = id(&item["currentValue"])?.into();
        let list = item["options"].as_array().ok_or(Error::Invalid)?;
        let mut values = BTreeSet::new();
        let mut groups = BTreeSet::new();
        let grouped = list.first().is_some_and(|v| v.get("group").is_some());
        for entry in list {
            let entries = match (grouped, entry.get("group")) {
                (false, None) => std::slice::from_ref(entry),
                (true, Some(group)) if groups.insert(id(group)?) => entry["options"]
                    .as_array()
                    .ok_or(Error::Invalid)?
                    .as_slice(),
                _ => return Err(Error::Invalid),
            };
            for value in entries {
                if !values.insert(id(&value["value"])?.into()) {
                    return Err(Error::Invalid);
                }
            }
        }
        choices.insert(key.to_owned(), Choice { current, values });
    }
    Ok(choices)
}

pub struct Menu {
    session: String,
    choices: BTreeMap<String, Choice>,
    options: Vec<Value>,
    pending: Option<Pending>,
}

impl Menu {
    /// # Errors
    /// Requires a successful open reply with an unambiguous session and
    /// settings. A fork cannot select its own source.
    pub fn opened(event: &Event) -> Result<Self, Error> {
        let Event::Reply {
            method,
            session,
            result: Ok(body),
            ..
        } = event
        else {
            return Err(Error::Scope);
        };
        let key = match *method {
            "session/new" | "session/fork" => {
                let next = id(&body["sessionId"])?;
                if session.as_deref() == Some(next) {
                    return Err(Error::Scope);
                }
                next
            }
            "session/load" | "session/resume" => session.as_deref().ok_or(Error::Scope)?,
            _ => return Err(Error::Scope),
        };
        let options = body["configOptions"].as_array().ok_or(Error::Invalid)?;
        Ok(Self {
            session: key.to_owned(),
            choices: parse(options)?,
            options: options.clone(),
            pending: None,
        })
    }

    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Original display order, grouped values, descriptions, categories
    /// and extension fields. Treat peer text as untrusted. Only validated
    /// select values are available via [`Self::values`].
    #[must_use]
    pub fn options(&self) -> &[Value] {
        &self.options
    }

    /// Return the actual active value, even when it is no longer offered.
    #[must_use]
    pub fn current(&self, key: &str) -> Option<&str> {
        self.choices.get(key).map(|c| c.current.as_str())
    }

    pub fn values(&self, key: &str) -> impl Iterator<Item = &str> {
        self.choices
            .get(key)
            .into_iter()
            .flat_map(|choice| choice.values.iter().map(String::as_str))
    }

    /// Project the flat mode selection for peers using ACP's legacy
    /// modes view. Preserve menu order, labels and optional descriptions.
    ///
    /// # Errors
    /// Refuses grouped modes or missing display names.
    pub fn modes(&self) -> Result<Option<Value>, Error> {
        let Some(current) = self.current("mode") else {
            return Ok(None);
        };
        let item = self
            .options
            .iter()
            .find(|item| item["id"] == "mode")
            .ok_or(Error::Invalid)?;
        let mut available = Vec::new();
        for entry in item["options"].as_array().ok_or(Error::Invalid)? {
            let name = entry["name"].as_str().ok_or(Error::Invalid)?;
            let mut mode = json!({"id":id(&entry["value"])?, "name":name});
            if let Some(text) = entry.get("description").filter(|v| !v.is_null()) {
                let description = text.as_str().ok_or(Error::Invalid)?;
                if !description.is_empty() {
                    mode["description"] = description.into();
                }
            }
            available.push(mode);
        }
        Ok(Some(
            json!({"currentModeId":current,"availableModes":available}),
        ))
    }

    /// # Errors
    /// Refuses child, foreign, malformed and other notifications. A
    /// rejected update leaves the previous snapshot unchanged.
    pub fn refresh(&mut self, event: &Event) -> Result<(), Error> {
        let body = match event {
            Event::Update(update)
                if update.session == self.session
                    && update.kind == UpdateKind::Mode
                    && update.child().is_none() =>
            {
                let current = id(&update.data["currentModeId"])?;
                let mode = self.choices.get_mut("mode").ok_or(Error::Capability)?;
                if !mode.values.contains(current) {
                    return Err(Error::Invalid);
                }
                let item = self
                    .options
                    .iter_mut()
                    .find(|item| item["id"] == "mode")
                    .ok_or(Error::Invalid)?;
                current.clone_into(&mut mode.current);
                item["currentValue"] = current.into();
                self.pending = None;
                return Ok(());
            }
            Event::Reply {
                method: "session/set_config_option",
                session: Some(key),
                result: Ok(result),
                ..
            } if key == &self.session => result,
            Event::Update(update)
                if update.session == self.session
                    && update.kind == UpdateKind::Config
                    && update.child().is_none() =>
            {
                &update.data
            }
            _ => return Err(Error::Scope),
        };
        let options = body["configOptions"].as_array().ok_or(Error::Invalid)?;
        self.choices = parse(options)?;
        self.options.clone_from(options);
        self.pending = None;
        Ok(())
    }

    /// Request an exact advertised selection. Confirm the result with
    /// a refresh. The lower-level client accepts provider extensions.
    ///
    /// # Errors
    /// Refuses a stale selection or uninitialized client.
    pub fn select(&self, client: &mut Client, key: &str, value: &str) -> relay::Result<Value> {
        if client.version() != Some(1)
            || !self
                .choices
                .get(key)
                .is_some_and(|c| c.values.contains(value))
        {
            return Err(relay::error(
                "agent_capability",
                "Selection is not in this ACP session",
            ));
        }
        client.configure(&self.session, key, value.into())
    }

    /// Review and prepare a selection on this menu's client. The newest
    /// request supersedes earlier confirmations. Send the frame once and
    /// pass the matching response to [`Self::confirm`]. A successful
    /// [`Self::refresh`] supersedes pending confirmations as well.
    ///
    /// # Errors
    /// Rejects unavailable or unapproved values before allocating a request.
    pub fn reviewed(
        &mut self,
        client: &mut Client,
        key: &str,
        value: &str,
        approve: impl FnOnce(&Self, &str, &str) -> bool,
    ) -> relay::Result<Value> {
        if !self
            .choices
            .get(key)
            .is_some_and(|c| c.values.contains(value))
            || !approve(self, key, value)
        {
            return Err(relay::error(
                "agent_capability",
                "ACP selection not approved",
            ));
        }
        let frame = self.select(client, key, value)?;
        let request = frame["id"]
            .as_u64()
            .ok_or_else(|| relay::error("agent_protocol", "Missing selection ID"))?;
        self.pending = Some(Pending {
            request,
            key: key.into(),
            value: value.into(),
        });
        Ok(frame)
    }

    /// Accept only the latest reviewed change on this client and session.
    /// A different confirmed selection still replaces the complete menu.
    /// Returns whether the approved value is now active.
    ///
    /// # Errors
    /// Refuses a stale, foreign, failed or malformed response. A matched
    /// failure consumes the request and leaves displayed options unchanged.
    pub fn confirm(&mut self, event: &Event) -> Result<bool, Error> {
        let Event::Reply {
            id,
            method: "session/set_config_option",
            session: Some(session),
            ..
        } = event
        else {
            return Err(Error::Scope);
        };
        if session != &self.session
            || self
                .pending
                .as_ref()
                .is_none_or(|change| change.request != *id)
        {
            return Err(Error::Scope);
        }
        let change = self.pending.take().ok_or(Error::Scope)?;
        self.refresh(event)?;
        Ok(self.current(&change.key) == Some(change.value.as_str()))
    }
}
