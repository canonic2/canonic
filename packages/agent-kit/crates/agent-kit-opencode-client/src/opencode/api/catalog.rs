//! Scoped discovery and explicit model selection. The server supplies
//! metadata. The host decides which providers and accounts are active.

use super::{Error, Location, Request, Response};
use crate::opencode::{
    models::{Binding, Resolved, Selection},
    policy::Policies,
};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[cfg(feature = "relay")]
pub mod media;

/// Optional JavaScript adapter. Supply the underlying SDK, provider,
/// transport, liveness and authorization functions in a trusted host.
pub const PROVIDER_RUNTIME: &str = include_str!("catalog/provider.mjs");

/// Private inventory for a single location epoch. The three reads are not
/// atomic. Invalidate the location on account, catalog or policy changes.
pub struct Catalog<'a> {
    location: Location<'a>,
    snapshot: Value,
}

fn id<'a>(item: &'a Value, key: &str) -> Result<&'a str, Error> {
    item[key]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

fn array(value: &Value) -> Result<&[Value], Error> {
    value.as_array().map(Vec::as_slice).ok_or(Error::Response)
}

fn kind(model: &Value) -> Result<&str, Error> {
    if model.get("type").is_none() {
        Ok("chat")
    } else {
        id(model, "type")
    }
}

fn check_models(
    models: &Value,
    types: &BTreeSet<String>,
    providers: &BTreeSet<&str>,
) -> Result<(), Error> {
    let mut keys = BTreeSet::new();
    for model in array(models)? {
        let provider = id(model, "providerID")?;
        id(model, "modelID")?;
        if !providers.contains(provider)
            || !keys.insert((provider, id(model, "id")?))
            || !types.contains(kind(model)?)
            || !model["enabled"].is_boolean()
        {
            return Err(Error::Response);
        }
    }
    Ok(())
}

impl<'a> Location<'a> {
    /// Fetch an explicitly filtered inventory. An empty type filter selects
    /// the server's chat list. An empty active list permits discovery only.
    ///
    /// # Errors
    /// Rejects unscoped operations, ambiguous identities, unrequested types,
    /// unknown active providers and stale locations.
    pub fn catalog(
        &self,
        types: &[&str],
        active: &[&str],
        mut send: impl FnMut(Request) -> Result<Response, Error>,
    ) -> Result<Catalog<'a>, Error> {
        let (requests, read) = self.prepare_catalog(types)?;
        let providers = self.data(send(requests.providers)?)?;
        let integrations = self.data(send(requests.integrations)?)?;
        let models = self.data(send(requests.models)?)?;
        read.build(active, &providers, integrations, models)
    }

    /// Prepare the three reads before dispatching through an application
    /// transport. Bind each response to the matching request. Use the
    /// returned handle once, after all three observations are available.
    ///
    /// # Errors
    /// Refuses a stale location, unsupported operations and ambiguous types.
    pub fn prepare_catalog(
        &self,
        types: &[&str],
    ) -> Result<(Inventory<Request>, CatalogRead<'a>), Error> {
        let mut requested: BTreeSet<_> = types.iter().map(|v| (*v).to_owned()).collect();
        if requested.len() != types.len() || types.iter().any(|t| t.trim().is_empty()) {
            return Err(Error::Parameters);
        }
        if requested.is_empty() {
            requested.insert("chat".into());
        }
        let query = types
            .iter()
            .map(|t| ("types".into(), (*t).into()))
            .collect();
        let read = |op, query| self.request("GET", op, &[], query, None);
        let providers = read("provider.list", vec![])?;
        let integrations = read("integration.list", vec![])?;
        let models = read("model.list", query)?;
        let requests = Inventory {
            providers,
            integrations,
            models,
        };
        let read = CatalogRead {
            location: self.clone(),
            types: requested,
        };
        Ok((requests, read))
    }

    /// Retrieve a single provider by its server ID.
    ///
    /// # Errors
    /// Rejects a mismatched provider or location.
    pub fn provider(
        &self,
        key: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.lookup("provider.get", "providerID", key, send)
    }

    /// Refresh connection metadata without initiating authentication.
    ///
    /// # Errors
    /// Rejects a mismatched integration or location.
    pub fn integration(
        &self,
        key: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.lookup("integration.get", "integrationID", key, send)
    }

    fn lookup(
        &self,
        op: &str,
        parameter: &str,
        key: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.request("GET", op, &[(parameter, key)], vec![], None)?;
        let data = self.data(send(request)?)?;
        if id(&data, "id")? != key {
            return Err(Error::Response);
        }
        Ok(data)
    }

    /// Return the server's recommendation as metadata only.
    ///
    /// # Errors
    /// Rejects an invalid model identity or location.
    pub fn default_model(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Value>, Error> {
        let value = self.data(send(self.request(
            "GET",
            "model.default",
            &[],
            vec![],
            None,
        )?)?)?;
        if value.is_null() {
            return Ok(None);
        }
        for key in ["id", "providerID", "modelID"] {
            id(&value, key)?;
        }
        Ok(Some(value))
    }
}

/// A named set of catalog operations. Completion order is immaterial.
pub struct Inventory<T> {
    pub providers: T,
    pub integrations: T,
    pub models: T,
}

/// A pending read retains the location generation and requested model types.
pub struct CatalogRead<'a> {
    location: Location<'a>,
    types: BTreeSet<String>,
}

impl<'a> CatalogRead<'a> {
    /// Assemble a private catalog from the three matching responses. An
    /// empty active list allows discovery without permitting model use.
    ///
    /// # Errors
    /// Rejects inconsistent identities, unknown providers, unrequested
    /// model types and stale or foreign locations.
    pub fn finish(
        self,
        active: &[&str],
        replies: Inventory<Response>,
    ) -> Result<Catalog<'a>, Error> {
        let providers = self.location.data(replies.providers)?;
        let integrations = self.location.data(replies.integrations)?;
        let models = self.location.data(replies.models)?;
        self.build(active, &providers, integrations, models)
    }

    fn build(
        self,
        active: &[&str],
        providers: &Value,
        integrations: Value,
        models: Value,
    ) -> Result<Catalog<'a>, Error> {
        let mut names = BTreeSet::new();
        let mut sources = BTreeSet::new();
        for integration in array(&integrations)? {
            if !sources.insert(id(integration, "id")?) {
                return Err(Error::Response);
            }
            array(&integration["connections"])?;
        }
        let mut records = Vec::new();
        for provider in array(providers)? {
            if !names.insert(id(provider, "id")?) {
                return Err(Error::Response);
            }
            records.push(json!({"info": provider}));
        }
        if active.iter().any(|name| !names.contains(name)) {
            return Err(Error::Parameters);
        }
        check_models(&models, &self.types, &names)?;
        let mut snapshot = json!({"active":active});
        snapshot["providers"] = Value::Array(records);
        snapshot["integrations"] = integrations;
        snapshot["models"] = models;
        Ok(Catalog {
            location: self.location,
            snapshot,
        })
    }
}

impl Catalog<'_> {
    /// Prepare the public routing fields for a host-selected SDK provider.
    /// No account, headers, defaults or variant overrides are transferred.
    /// The host must still bind the account and enforce freshness at use.
    ///
    /// # Errors
    /// Refuses an unavailable selection, expired inventory or denial.
    pub fn target(
        &self,
        choice: &Selection<'_>,
        modality: &str,
        policies: &Policies,
        provider: &str,
        api: Option<&str>,
        allow: impl FnOnce(&Resolved<'_>) -> bool,
    ) -> Result<Value, Error> {
        let resolved = self.select(choice, modality, policies)?;
        if provider.trim().is_empty()
            || api.is_some_and(|name| name.trim().is_empty())
            || !allow(&resolved)
        {
            return Err(Error::Parameters);
        }
        self.snapshot()?;
        let mut result =
            json!({"provider":provider, "kind":modality, "model":id(resolved.model,"modelID")?});
        if let Some(name) = api {
            result["api"] = json!(name);
        }
        Ok(result)
    }

    /// Read the private metadata in the same shape as a plugin catalog.
    ///
    /// # Errors
    /// An invalidated location must be rediscovered.
    pub fn snapshot(&self) -> Result<&Value, Error> {
        self.location.check()?;
        Ok(&self.snapshot)
    }

    /// Resolve one alias, modality, variant and explicitly chosen account
    /// against current policy. The product still owns the actual credential.
    ///
    /// # Errors
    /// Refuses inactive, expired, ambiguous or unavailable selections.
    pub fn select(
        &self,
        choice: &Selection<'_>,
        modality: &str,
        policies: &Policies,
    ) -> Result<Resolved<'_>, Error> {
        self.select_as(choice, modality, policies, choice.binding.policy_account())
    }

    /// Use an authenticated account or organization ID for policy while
    /// checking the local connection by credential ID.
    ///
    /// # Errors
    /// As for [`Self::select`]. Rejects account claims on environment
    /// variables and anonymous bindings.
    pub fn select_as(
        &self,
        choice: &Selection<'_>,
        modality: &str,
        policies: &Policies,
        account: Option<&str>,
    ) -> Result<Resolved<'_>, Error> {
        let snapshot = self.snapshot()?;
        let resolved = choice
            .resolve_as(snapshot, policies, account)
            .map_err(|_| Error::Parameters)?;
        if kind(resolved.model)? != modality {
            return Err(Error::Parameters);
        }
        let integration = resolved.provider["integrationID"]
            .as_str()
            .unwrap_or(choice.provider);
        let source = array(&snapshot["integrations"])?
            .iter()
            .find(|v| v["id"] == integration);
        if source.is_some_and(|v| v["experimental"].get("status").is_some()) {
            return Err(Error::Parameters);
        }
        if choice.binding != Binding::Anonymous {
            let source = source.ok_or(Error::Parameters)?;
            let mut matches = array(&source["connections"])?
                .iter()
                .filter(|c| Binding::parse(c).ok() == Some(choice.binding));
            let account = matches.next().ok_or(Error::Parameters)?;
            if matches.next().is_some() || account.get("status").is_some() {
                return Err(Error::Parameters);
            }
        }
        Ok(resolved)
    }
}
