//! Inspect current ACP model and thinking options. The application chooses
//! the requested model, including whether to risk sending an unlisted ID.
use super::{Client, Result, Value, invalid, json, protocol, unsupported};

/// One native selector, including flat or grouped choices.
pub struct Selector<'a> {
    pub id: &'a str,
    pub current: Option<&'a str>,
    pub choices: Vec<&'a str>,
}

impl<'a> Selector<'a> {
    fn parse(option: &'a Value) -> Result<Self> {
        let id = protocol::id(option["id"].as_str().ok_or_else(invalid)?)?;
        let current = option
            .get("currentValue")
            .map(|v| protocol::id(v.as_str().ok_or_else(invalid)?))
            .transpose()?;
        let choices = protocol::choices(option)?;
        Ok(Self {
            id,
            current,
            choices,
        })
    }

    /// Find the longest listed family for a legacy combined model and
    /// thinking ID. This only changes presentation, never the wire value.
    #[must_use]
    pub fn family(&self, saved: &str) -> Option<&'a str> {
        self.choices
            .iter()
            .copied()
            .filter(|name| {
                *name == saved
                    || saved
                        .strip_prefix(*name)
                        .is_some_and(|tail| tail.starts_with('-') && tail.len() > 1)
            })
            .max_by_key(|name| name.len())
    }

    /// Bind even an unchanged current value after cold resume. A stale
    /// model list can be overridden explicitly. Thinking levels always
    /// require an advertised choice.
    ///
    /// # Errors
    /// Rejects malformed, unapproved or unadvertised selections.
    pub fn bind(
        &self,
        client: &mut Client,
        session: &str,
        selected: &str,
        allow_unlisted_model: bool,
    ) -> Result<Value> {
        client.antigravity_capabilities()?;
        protocol::id(selected)?;
        if !(self.choices.contains(&selected) || self.id == "model" && allow_unlisted_model) {
            return Err(unsupported());
        }
        client.configure(session, self.id, json!(selected))
    }
}

/// Rebuild after every session load, model change or configuration update.
#[derive(Default)]
pub struct Options<'a> {
    pub model: Option<Selector<'a>>,
    pub thinking: Option<Selector<'a>>,
}

impl<'a> Options<'a> {
    /// Inspect the server's `configOptions` array. Other options remain
    /// available through the original ACP response.
    ///
    /// # Errors
    /// Refuses ambiguous or malformed selectors.
    pub fn parse(entries: &'a Value) -> Result<Self> {
        let mut options = Self::default();
        for option in entries.as_array().ok_or_else(invalid)? {
            if option["type"] != "select" {
                continue;
            }
            let slot = if option["id"] == "model" {
                &mut options.model
            } else if option["category"] == "thought_level" {
                &mut options.thinking
            } else {
                continue;
            };
            if slot.replace(Selector::parse(option)?).is_some() {
                return Err(invalid());
            }
        }
        Ok(options)
    }
}

/// One catalog reading, stored by the application under the provider
/// instance and model. Restore only from approved private state.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DefaultLevel {
    instance: String,
    model: String,
    level: String,
}

impl DefaultLevel {
    #[must_use]
    pub fn level(&self) -> &str {
        &self.level
    }

    /// Keep a previously advertised default when opening a session that
    /// starts with a different level. Use an empty slot to intentionally
    /// refresh the catalog from a trusted discovery session.
    ///
    /// # Errors
    /// Refuses an invalid identity or another instance or model's slot.
    pub fn remember(
        slot: &mut Option<Self>,
        instance: &str,
        model: &str,
        options: &Options<'_>,
    ) -> Result<()> {
        protocol::id(instance)?;
        protocol::id(model)?;
        if let Some(saved) = slot {
            saved.check(instance, model)?;
        } else if options
            .model
            .as_ref()
            .is_some_and(|m| m.current == Some(model) && m.choices.contains(&model))
            && let Some(selector) = &options.thinking
            && let Some(level) = selector.current
            && selector.choices.contains(&level)
        {
            *slot = Some(Self {
                instance: instance.to_owned(),
                model: model.to_owned(),
                level: level.to_owned(),
            });
        }
        Ok(())
    }

    fn check(&self, instance: &str, model: &str) -> Result<()> {
        if self.instance != instance || self.model != model {
            return Err(invalid());
        }
        protocol::id(&self.level)?;
        Ok(())
    }
}

impl Options<'_> {
    /// After binding the model, use the fresh menu for a chat or a
    /// generated title. Clearing an explicit selection restores the
    /// catalog default. Leave a combined legacy model ID intact.
    ///
    /// # Errors
    /// Refuses inconsistent catalog or session identities, malformed
    /// identifiers, unsupported explicit choices and protocol errors.
    pub fn bind_level(
        &self,
        client: &mut Client,
        session: &str,
        instance: &str,
        selected: &str,
        saved: Option<&DefaultLevel>,
        explicit: Option<&str>,
    ) -> Result<Option<Value>> {
        protocol::id(instance)?;
        protocol::id(selected)?;
        let model = self.model.as_ref().ok_or_else(unsupported)?;
        if model
            .family(selected)
            .is_some_and(|family| family != selected)
        {
            return Ok(None);
        }
        if model.current != Some(selected) {
            return Err(invalid());
        }
        if let Some(level) = explicit {
            return self
                .thinking
                .as_ref()
                .ok_or_else(unsupported)?
                .bind(client, session, level, false)
                .map(Some);
        }
        let Some(saved) = saved else {
            return Ok(None);
        };
        saved.check(instance, selected)?;
        let Some(selector) = &self.thinking else {
            return Ok(None);
        };
        if !selector.choices.contains(&saved.level()) {
            return Ok(None);
        }
        selector
            .bind(client, session, saved.level(), false)
            .map(Some)
    }
}
