//! Re-evaluate selectors after every native reply. A provider change can
//! replace the model catalog, effort levels and available speed tiers.
use super::{Client, Result, Value, invalid, json, protocol, unsupported};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub enum Mode {
    Ask,
    Automatic,
    FullAccess,
}

impl Client {
    /// Write an approved mode even if a new session reports it as current.
    /// This can change the saved default for future CLI sessions.
    ///
    /// # Errors
    /// Requires an idle connection and an advertised mode from this session.
    pub fn mode_fx(&mut self, session: &str, modes: &Value, mode: Mode) -> Result<Value> {
        self.fx_idle()?;
        let listed = modes["availableModes"].as_array().ok_or_else(invalid)?;
        let choices: &[&str] = match mode {
            Mode::Ask => &["ask"],
            Mode::Automatic => &["auto", "code"],
            Mode::FullAccess => &["full-access"],
        };
        let value = choices
            .iter()
            .find(|&&name| listed.iter().any(|item| item["id"] == name))
            .ok_or_else(unsupported)?;
        self.configure(session, "mode", json!(value))
    }
}

#[derive(Clone, Copy)]
pub enum Speed {
    Standard,
    Fast,
    Ultrafast,
}

#[derive(Clone, Copy)]
pub enum Model<'a> {
    Listed(&'a str),
    /// Permit sending a model absent from the selected provider's list.
    Custom(&'a str),
}

#[derive(Clone, Copy, Default)]
pub struct Target<'a> {
    pub provider: Option<&'a str>,
    pub model: Option<Model<'a>>,
    pub effort: Option<&'a str>,
    pub speed: Option<Speed>,
}

struct Select<'a> {
    current: Option<&'a str>,
    choices: Vec<&'a str>,
}

pub struct Catalog<'a>(BTreeMap<&'a str, Select<'a>>);

impl<'a> Catalog<'a> {
    /// Read a single session's `configOptions` array.
    ///
    /// # Errors
    /// Rejects malformed or ambiguous known selectors.
    pub fn parse(options: &'a Value) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for option in options.as_array().ok_or_else(invalid)? {
            let Some(key @ ("provider" | "model" | "effort" | "fast" | "ultrafast")) =
                option["id"].as_str()
            else {
                continue;
            };
            if option["type"] != "select" || entries.contains_key(key) {
                return Err(invalid());
            }
            let current = option
                .get("currentValue")
                .map(|v| protocol::id(v.as_str().ok_or_else(invalid)?))
                .transpose()?;
            let choices = protocol::choices(option)?;
            entries.insert(key, Select { current, choices });
        }
        Ok(Self(entries))
    }

    /// Retain the original selection before making a change. The caller
    /// can explicitly request its restoration on a partial failure.
    #[must_use]
    pub fn current(&self) -> Target<'a> {
        let get = |key: &str| self.0.get(key).and_then(|entry| entry.current);
        let fast = get("fast");
        let ultra = get("ultrafast");
        let speed = if fast.is_none() && ultra.is_none() {
            None
        } else {
            match (fast.unwrap_or("false"), ultra.unwrap_or("false")) {
                ("true", "false") => Some(Speed::Fast),
                ("false", "true") => Some(Speed::Ultrafast),
                ("false", "false") => Some(Speed::Standard),
                _ => None,
            }
        };
        Target {
            provider: get("provider"),
            model: get("model").map(Model::Listed),
            effort: get("effort"),
            speed,
        }
    }

    /// Split only a known backend prefix. Preserve other colons in IDs.
    #[must_use]
    pub fn split<'s>(&self, value: &'s str) -> (Option<&'s str>, &'s str) {
        if let Some((provider, model)) = value.split_once(':')
            && self
                .0
                .get("provider")
                .is_some_and(|p| p.choices.contains(&provider))
        {
            return (Some(provider), model);
        }
        (None, value)
    }

    /// Prepare at most one change. Rebuild from the returned options and
    /// check progress before continuing. Never automatically undo or retry.
    ///
    /// # Errors
    /// Refuses unavailable choices and busy sessions.
    pub fn next(
        &self,
        client: &mut Client,
        session: &str,
        target: Target<'_>,
    ) -> Result<Option<Value>> {
        client.fx_idle()?;
        protocol::id(session)?;
        let model = target.model.map(|m| match m {
            Model::Listed(id) | Model::Custom(id) => id,
        });
        if let Some(value) = model {
            protocol::id(value)?;
        }
        if let Some(value) = target.effort {
            protocol::id(value)?;
        }
        let (fast, ultra) = match target.speed {
            None => (None, None),
            Some(Speed::Fast) => (Some("true"), None),
            Some(Speed::Ultrafast) => (None, Some("true")),
            Some(Speed::Standard) => (Some("false"), Some("false")),
        };
        for (key, desired) in [
            ("provider", target.provider),
            ("model", model),
            ("effort", target.effort),
            ("fast", fast),
            ("ultrafast", ultra),
        ] {
            let Some(value) = desired else { continue };
            protocol::id(value)?;
            let Some(entry) = self.0.get(key) else {
                if matches!(key, "fast" | "ultrafast") && value == "false" {
                    continue;
                }
                return Err(unsupported());
            };
            if entry.current == Some(value) {
                continue;
            }
            if !(entry.choices.contains(&value)
                || key == "model" && matches!(target.model, Some(Model::Custom(_))))
            {
                return Err(unsupported());
            }
            return client.configure(session, key, json!(value)).map(Some);
        }
        Ok(None)
    }
}
