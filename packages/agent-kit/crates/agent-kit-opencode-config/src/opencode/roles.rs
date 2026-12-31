//! Effective agent settings for a host-owned model loop. No instruction
//! text, model, credentials or request overlays are applied automatically.
use super::definitions::{Catalog, Invalid};
use serde_json::{Value, json};

fn text(value: &Value) -> Result<&str, Invalid> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .ok_or(Invalid)
}

/// Expanded or compact model setting. Provider-specific model names may
/// themselves contain slashes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Model<'a> {
    pub provider: &'a str,
    pub id: &'a str,
    pub variant: Option<&'a str>,
}

impl<'a> Model<'a> {
    /// # Errors
    /// Refuses missing provider or model, empty variants and ambiguous forms.
    pub fn parse(value: &'a Value) -> Result<Self, Invalid> {
        let (provider, model, variant) = if value.is_string() {
            let (provider, rest) = text(value)?.split_once('/').ok_or(Invalid)?;
            let (model, variant) = rest
                .split_once('#')
                .map_or((rest, None), |(model, v)| (model, Some(v)));
            (provider, model, variant)
        } else {
            let provider = text(&value["providerID"])?;
            let model = text(&value["model"])?;
            (provider, model, value.get("variant").map(text).transpose()?)
        };
        if provider.contains('/')
            || [Some(provider), Some(model), variant]
                .into_iter()
                .flatten()
                .any(|s| s.trim().is_empty() || s.contains('#'))
        {
            return Err(Invalid);
        }
        Ok(Self {
            provider,
            id: model,
            variant,
        })
    }

    #[must_use]
    pub fn compact(self) -> String {
        let mut label = format!("{}/{}", self.provider, self.id);
        if let Some(variant) = self.variant {
            label.push('#');
            label.push_str(variant);
        }
        label
    }

    #[must_use]
    pub fn reference(self) -> Value {
        let mut value = json!({"providerID":self.provider,"id":self.id});
        if let Some(variant) = self.variant {
            value["variant"] = variant.into();
        }
        value
    }
}

pub struct Role<'a> {
    pub model: Option<Model<'a>>,
    pub system: Option<&'a str>,
    pub steps: Option<u64>,
    /// Treat request overlays as private proposals. An application must
    /// opt in before sending a header or body override.
    pub request: Option<&'a Value>,
}

impl Catalog {
    /// Resolve model settings for one enabled agent, including internal
    /// roles. Visibility and tool permission checks remain separate.
    ///
    /// # Errors
    /// Rejects missing roles, invalid model references and invalid step limits.
    pub fn role(&self, id: &str) -> Result<Role<'_>, Invalid> {
        let agent = self.agent(id).ok_or(Invalid)?;
        let model = agent.get("model").map(Model::parse).transpose()?;
        let system = agent
            .get("system")
            .map(|s| s.as_str().ok_or(Invalid))
            .transpose()?
            .filter(|s| !s.is_empty());
        let steps = agent
            .get("steps")
            .map(|n| n.as_u64().filter(|n| *n != 0).ok_or(Invalid))
            .transpose()?;
        let request = agent.get("request");
        if request.is_some_and(|v| {
            !v.is_object()
                || ["headers", "body"]
                    .iter()
                    .any(|k| v.get(*k).is_some_and(|map| !map.is_object()))
        }) {
            return Err(Invalid);
        }
        Ok(Role {
            model,
            system,
            steps,
            request,
        })
    }
}

/// A per-turn allowance. Reuse the selected step for a transport retry.
/// Reset only on a newly admitted user input.
pub struct Allowance {
    limit: Option<u64>,
    used: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Tools,
    FinalText,
}

impl Role<'_> {
    #[must_use]
    pub fn allowance(&self) -> Allowance {
        Allowance {
            limit: self.steps,
            used: 0,
        }
    }
}

impl Allowance {
    pub fn user_input(&mut self) {
        self.used = 0;
    }

    /// Reserve one model step. On the final step omit tools. Any summary
    /// instruction is chosen and supplied by the application.
    ///
    /// # Errors
    /// Rejects another attempt after the last step or counter overflow.
    pub fn reserve(&mut self) -> Result<Step, Invalid> {
        if self.limit.is_some_and(|n| self.used >= n) {
            return Err(Invalid);
        }
        self.used = self.used.checked_add(1).ok_or(Invalid)?;
        Ok(if self.limit == Some(self.used) {
            Step::FinalText
        } else {
            Step::Tools
        })
    }
}
