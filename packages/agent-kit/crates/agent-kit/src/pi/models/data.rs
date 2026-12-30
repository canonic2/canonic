//! Project only display and capability fields. A native model can also
//! contain private endpoint configuration and headers.
use super::{Result, Value, changed, invalid};
use std::collections::BTreeSet;

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub provider: String,
    pub id: String,
}

#[derive(Clone)]
pub struct Model {
    pub key: Key,
    pub name: String,
    pub api: String,
    pub input: Vec<String>,
    pub reasoning: bool,
    pub context_window: u64,
    pub max_tokens: u64,
    /// An absent list permits an explicit compatibility preset. An empty
    /// list means the provider advertised no optional tiers.
    pub service_tiers: Option<Vec<crate::pi::tiers::Tier>>,
}

#[derive(Default, PartialEq, Eq)]
pub struct State {
    pub session: String,
    pub model: Option<Key>,
    pub thinking: String,
}

#[derive(Default)]
pub struct Menu {
    pub state: State,
    pub models: Vec<Model>,
    /// Levels for the currently selected model only.
    pub levels: Vec<String>,
}

fn checked(value: &str) -> Result<String> {
    if value.trim().is_empty() || value.len() > 1024 || value.contains(char::is_control) {
        return Err(invalid());
    }
    Ok(value.into())
}

fn text(value: &Value) -> Result<String> {
    checked(value.as_str().ok_or_else(invalid)?)
}

pub(super) fn key(value: &Value) -> Result<Key> {
    Ok(Key {
        provider: text(&value["provider"])?,
        id: text(&value["id"])?,
    })
}

fn names(value: &Value) -> Result<Vec<String>> {
    let list = value
        .as_array()
        .filter(|items| items.len() <= 128)
        .ok_or_else(invalid)?;
    let mut unique = BTreeSet::new();
    list.iter()
        .map(|v| {
            let name = text(v)?;
            if !unique.insert(name.clone()) {
                return Err(invalid());
            }
            Ok(name)
        })
        .collect()
}

pub(super) fn levels(value: &Value) -> Result<Vec<String>> {
    names(&value["levels"])
}

pub(super) fn catalog(data: &Value) -> Result<Vec<Model>> {
    let entries = data["models"]
        .as_array()
        .filter(|items| items.len() <= 8192)
        .ok_or_else(invalid)?;
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for entry in entries {
        if let Some(kind) = entry.get("type") {
            match kind.as_str() {
                Some("chat") => {}
                Some(_) => continue,
                None => return Err(invalid()),
            }
        }
        let key = key(entry)?;
        if !seen.insert(key.clone()) {
            return Err(invalid());
        }
        models.push(Model {
            key,
            name: text(&entry["name"])?,
            api: text(&entry["api"])?,
            input: names(&entry["input"])?,
            reasoning: entry["reasoning"].as_bool().ok_or_else(invalid)?,
            context_window: entry["contextWindow"].as_u64().ok_or_else(invalid)?,
            max_tokens: entry["maxTokens"].as_u64().ok_or_else(invalid)?,
            service_tiers: crate::pi::tiers::advertised(entry)?,
        });
    }
    Ok(models)
}

impl Menu {
    pub(super) fn new(expected: Option<&str>) -> Result<Self> {
        let session = expected.map(checked).transpose()?.unwrap_or_default();
        Ok(Self {
            state: State {
                session,
                ..State::default()
            },
            ..Self::default()
        })
    }

    pub(super) fn observe(&self, data: &Value) -> Result<State> {
        let session = text(&data["sessionId"])?;
        if !self.state.session.is_empty() && session != self.state.session {
            return Err(changed());
        }
        crate::pi::check_idle(data)?;
        Ok(State {
            session,
            model: data.get("model").map(key).transpose()?,
            thinking: text(&data["thinkingLevel"])?,
        })
    }

    pub(super) fn verify(&self, data: &Value) -> Result<()> {
        if self.observe(data)? != self.state {
            return Err(changed());
        }
        Ok(())
    }
}
