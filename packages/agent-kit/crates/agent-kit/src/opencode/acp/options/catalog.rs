//! Optional selection policy for an ACP v1 host. Only pass reviewed
//! catalog rows from a single server location and credential scope.
use super::{Error, Menu, id, parse};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

struct Model<'a> {
    provider: &'a str,
    name: &'a str,
    label: &'a str,
    variants: Vec<&'a str>,
}

impl<'a> Model<'a> {
    fn parse(row: &'a Value) -> Result<Self, Error> {
        let name = id(&row["id"])?;
        let mut seen = BTreeSet::new();
        let mut variants = Vec::new();
        for variant in row["variants"].as_array().ok_or(Error::Invalid)? {
            let key = id(&variant["id"])?;
            if !seen.insert(key) {
                return Err(Error::Invalid);
            }
            variants.push(key);
        }
        Ok(Self {
            provider: id(&row["providerID"])?,
            name,
            label: row["name"].as_str().unwrap_or(name),
            variants,
        })
    }

    fn matches(&self, value: &Value) -> bool {
        value["providerID"] == self.provider && value["id"] == self.name
    }
}

/// A model reference and visible primary modes for a fresh ACP session.
/// Rebuild when the server catalog or credential changes. Session input
/// is never sent automatically.
pub struct Catalog<'a> {
    models: BTreeMap<String, Model<'a>>,
    model: String,
    variant: Option<String>,
    modes: Vec<Value>,
    mode: String,
}

impl<'a> Catalog<'a> {
    /// Resolve the first visible primary agent's pin, then the server
    /// default or the first enabled model if the default is absent.
    ///
    /// # Errors
    /// Rejects incomplete snapshots, ambiguous IDs and a stale default
    /// when no usable pin is present.
    pub fn new(
        agents: &[Value],
        inventory: &'a [Value],
        preferred: Option<&Value>,
    ) -> Result<Self, Error> {
        let mut available = BTreeMap::new();
        let mut first = None;
        for row in inventory.iter().filter(|v| v["enabled"] == true) {
            let model = Model::parse(row)?;
            let key = format!("{}/{}", model.provider, model.name);
            if available.is_empty() {
                first = Some(key.clone());
            }
            if available.insert(key, model).is_some() {
                return Err(Error::Invalid);
            }
        }
        let mut modes = Vec::new();
        let mut names = BTreeSet::new();
        let mut primary = None;
        for row in agents
            .iter()
            .filter(|v| v["mode"] != "subagent" && v["hidden"] != true)
        {
            let key = id(&row["id"])?;
            if !names.insert(key) {
                return Err(Error::Invalid);
            }
            primary.get_or_insert(row);
            let mut mode = json!({"value":key,"name":row["name"].as_str().unwrap_or(key)});
            if let Some(text) = row["description"].as_str().filter(|s| !s.is_empty()) {
                mode["description"] = text.into();
            }
            modes.push(mode);
        }
        let agent = primary.ok_or(Error::Capability)?;
        let lookup = |reference: &Value| available.iter().find(|(_, m)| m.matches(reference));
        let pinned = lookup(&agent["model"]);
        let (key, selected) = match (pinned, preferred) {
            (Some(found), _) => found,
            (_, Some(value)) => lookup(value).ok_or(Error::Capability)?,
            _ => available
                .get_key_value(&first.ok_or(Error::Capability)?)
                .ok_or(Error::Capability)?,
        };
        let pin = if pinned.is_some() && !agent["model"]["variant"].is_null() {
            Some(id(&agent["model"]["variant"])?)
        } else {
            None
        };
        let variant = pin.or_else(|| selected.variants.contains(&"default").then_some("default"));
        Ok(Self {
            mode: id(&agent["id"])?.into(),
            modes,
            model: key.clone(),
            variant: variant.map(str::to_owned),
            models: available,
        })
    }

    /// Only the server alias, provider ID and selected variant. Validate
    /// against the current provider binding before sending this reference.
    #[must_use]
    pub fn reference(&self) -> Value {
        let model = &self.models[&self.model];
        let mut value = json!({"id":model.name, "providerID":model.provider});
        if let Some(variant) = &self.variant {
            value["variant"] = variant.as_str().into();
        }
        value
    }

    /// Apply an authorized selection. An exact advertised ID wins over
    /// interpreting the trailing component as a variant.
    ///
    /// # Errors
    /// Refuses unavailable modes, models, efforts and unknown keys.
    pub fn select(&mut self, key: &str, value: &str) -> Result<(), Error> {
        match key {
            "model" => {
                let (next, variant) = if let Some(model) = self.models.get(value) {
                    let retain = self.variant.as_deref().filter(|v| {
                        self.model == value && (*v == "default" || model.variants.contains(v))
                    });
                    (value, retain)
                } else {
                    let (name, effort) = value.rsplit_once('/').ok_or(Error::Capability)?;
                    if !self
                        .models
                        .get(name)
                        .is_some_and(|m| m.variants.contains(&effort))
                    {
                        return Err(Error::Capability);
                    }
                    (name, Some(effort))
                };
                self.variant = variant.map(str::to_owned);
                next.clone_into(&mut self.model);
            }
            "effort"
                if value == "default" || self.models[&self.model].variants.contains(&value) =>
            {
                self.variant = Some(value.into());
            }
            "mode" if self.modes.iter().any(|m| m["value"] == value) => {
                value.clone_into(&mut self.mode);
            }
            _ => return Err(Error::Capability),
        }
        Ok(())
    }

    /// Build the current menu. The host chooses provider and effort
    /// display text. All returned display strings are untrusted.
    ///
    /// # Errors
    /// Returns an error for an invalid session or ambiguous menu.
    pub fn menu(
        &self,
        session: &str,
        provider: impl Fn(&str) -> String,
        effort: impl Fn(&str) -> String,
    ) -> Result<Menu, Error> {
        id(&Value::from(session))?;
        let mut rows: Vec<_> = self.models.iter().collect();
        rows.sort_by_key(|(_, model)| (model.provider, model.label));
        let items = rows
            .into_iter()
            .map(|(value, model)| {
                let label = format!("{} / {}", provider(model.provider), model.label);
                json!({"value":value,"name":label})
            })
            .collect::<Vec<_>>();
        let mut options = vec![
            json!({"type":"select","id":"model","name":"Model","category":"model","currentValue":self.model,"options":items}),
        ];
        let mut variants = self.models[&self.model].variants.clone();
        if !variants.is_empty() {
            let desired = self.variant.as_deref().unwrap_or("default");
            let current = if desired == "default" || variants.contains(&desired) {
                desired
            } else if variants.contains(&"default") {
                "default"
            } else {
                variants[0]
            };
            if !variants.contains(&"default") {
                variants.push("default");
            }
            let choices = variants
                .into_iter()
                .map(|v| json!({"value":v, "name":effort(v)}))
                .collect::<Vec<_>>();
            options.push(json!({"type":"select","id":"effort","name":"Effort","description":"Available effort levels for this model","category":"thought_level","currentValue":current,"options":choices}));
        }
        options.push(json!({"type":"select","id":"mode","name":"Session Mode","category":"mode","currentValue":self.mode,"options":self.modes}));
        Ok(Menu {
            session: session.into(),
            choices: parse(&options)?,
            options,
            pending: None,
        })
    }
}
