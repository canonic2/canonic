//! Resolve a model from a private candidate snapshot and explicit host state.
//! Never infer an account from a provider name or read an environment variable.
use super::{definitions::Invalid, policy::Policies};
use serde_json::{Value, json};

pub mod compatibility;
pub mod gateway;
pub mod pricing;
pub mod reasoning;
pub mod tool_ids;
pub mod updates;

/// Identity of a connection selected by the host. Supply metadata only.
#[derive(Clone, Copy, Eq, PartialEq)]
pub enum Binding<'a> {
    Credential(&'a str),
    Environment(&'a str),
    Anonymous,
}

impl<'a> Binding<'a> {
    /// # Errors
    /// Only credential IDs, environment variable names and null are admitted.
    pub fn parse(value: &'a Value) -> Result<Self, Invalid> {
        match value["type"].as_str() {
            Some("credential") => Ok(Self::Credential(id(&value["id"])?)),
            Some("env") => Ok(Self::Environment(id(&value["name"])?)),
            _ if value.is_null() => Ok(Self::Anonymous),
            _ => Err(Invalid),
        }
    }

    pub(super) fn policy_account(self) -> Option<&'a str> {
        match self {
            Self::Credential(id) => Some(id),
            Self::Environment(_) | Self::Anonymous => None,
        }
    }

    fn name(self) -> Option<&'a str> {
        match self {
            Self::Credential(s) | Self::Environment(s) => Some(s),
            Self::Anonymous => None,
        }
    }
}

fn id(v: &Value) -> Result<&str, Invalid> {
    v.as_str().filter(|s| !s.trim().is_empty()).ok_or(Invalid)
}

/// The host chooses the provider, account and optional variant. A selection
/// applies to one inventory and must be checked again on any account change.
pub struct Selection<'a> {
    pub provider: &'a str,
    pub model: &'a str,
    pub variant: Option<&'a str>,
    pub binding: Binding<'a>,
}

/// Treat these fields as private proposals. Review endpoints, headers, package
/// identity and settings before invoking a provider or attaching credentials.
pub struct Resolved<'a> {
    pub provider: &'a Value,
    pub model: &'a Value,
    pub variant: Option<&'a Value>,
    pub request: Value,
}

impl Resolved<'_> {
    /// Available choices in server order. Never infer support from a model
    /// name, protocol or another account's catalog.
    ///
    /// # Errors
    /// Refuses ambiguous, malformed or empty variant identifiers.
    pub fn variant_ids(&self) -> Result<Vec<&str>, Invalid> {
        let Some(variants) = self.model.get("variants") else {
            return Ok(Vec::new());
        };
        let mut seen = std::collections::BTreeSet::new();
        let mut names = Vec::new();
        for variant in variants.as_array().ok_or(Invalid)? {
            let name = id(&variant["id"])?;
            if !seen.insert(name) {
                return Err(Invalid);
            }
            names.push(name);
        }
        Ok(names)
    }

    /// Build a session model reference with the selected server alias.
    /// Request settings, credentials and native routing remain private.
    ///
    /// # Errors
    /// Refuses inconsistent provider identity and invalid model references.
    pub fn reference(&self) -> Result<Value, Invalid> {
        let provider = id(&self.provider["id"])?;
        if self.model["providerID"] != provider {
            return Err(Invalid);
        }
        let model = super::roles::Model {
            provider,
            id: id(&self.model["id"])?,
            variant: self.variant.map(|v| id(&v["id"])).transpose()?,
        };
        Ok(model.reference())
    }
}

fn unique(items: &Value, matches: impl Fn(&Value) -> bool) -> Result<&Value, Invalid> {
    let mut found = items
        .as_array()
        .ok_or(Invalid)?
        .iter()
        .filter(|v| matches(v));
    let value = found.next().ok_or(Invalid)?;
    if found.next().is_some() {
        return Err(Invalid);
    }
    Ok(value)
}

impl Selection<'_> {
    /// Resolve raw overrides from a catalog returned by a plugin or assembled
    /// by the application. A stale source binding invalidates the entire
    /// provider. Resolve again with the current policy before every dispatch.
    ///
    /// # Errors
    /// Refuses inactive or ambiguous providers, denied accounts, unavailable
    /// models and variants, and malformed request overrides.
    pub fn resolve<'a>(
        &self,
        catalog: &'a Value,
        policies: &Policies,
    ) -> Result<Resolved<'a>, Invalid> {
        self.resolve_as(catalog, policies, self.binding.policy_account())
    }

    /// Resolve against a verified organization or account ID when it
    /// differs from the local credential ID. Pass `None` for accountless
    /// providers. Never take this mapping from model input.
    ///
    /// # Errors
    /// As for [`Self::resolve`]. An environment variable or anonymous
    /// selection cannot claim a connected account.
    pub fn resolve_as<'a>(
        &self,
        catalog: &'a Value,
        policies: &Policies,
        account: Option<&str>,
    ) -> Result<Resolved<'a>, Invalid> {
        if account.is_some() && !matches!(self.binding, Binding::Credential(_)) {
            return Err(Invalid);
        }
        let record = unique(&catalog["providers"], |v| v["info"]["id"] == self.provider)?;
        let provider = &record["info"];
        let integration = provider
            .get("integrationID")
            .map(id)
            .transpose()?
            .unwrap_or(self.provider);
        if self.provider.trim().is_empty()
            || self.model.trim().is_empty()
            || self.binding.name().is_some_and(|s| s.trim().is_empty())
            || !catalog["active"]
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v == self.provider))
            || !matches!(provider["activation"].as_str(), Some("auto" | "enabled"))
            || policies.provider_blocked(self.provider, integration, account)
            || (!record["sourceConnection"].is_null()
                && Binding::parse(&record["sourceConnection"])? != self.binding)
        {
            return Err(Invalid);
        }
        let model = unique(&catalog["models"], |m| {
            m["providerID"] == self.provider && m["id"] == self.model
        })?;
        if model["enabled"] != true {
            return Err(Invalid);
        }
        let variant = self
            .variant
            .map(|name| {
                if name.trim().is_empty() {
                    return Err(Invalid);
                }
                unique(&model["variants"], |v| v["id"] == name)
            })
            .transpose()?;
        let mut request = json!({"settings":{},"headers":{},"body":{}});
        for layer in [Some(provider), Some(model), variant].into_iter().flatten() {
            for key in ["settings", "headers", "body"] {
                if let Some(value) = layer.get(key) {
                    let fields = value.as_object().ok_or(Invalid)?;
                    for (name, entry) in fields {
                        request[key][name].clone_from(entry);
                    }
                }
            }
        }
        Ok(Resolved {
            provider,
            model,
            variant,
            request,
        })
    }
}
