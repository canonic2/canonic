//! Location-scoped search and usage services. Returned URLs are data.
use super::{Error, Location, Request, Response};
use crate::opencode::policy::{Action, Policies};
use serde_json::{Value, json};
use std::collections::BTreeSet;

mod websearch;

pub struct Search<'a> {
    location: Location<'a>,
    providers: Providers,
}

/// An inventory of search providers for one location. Discard on a
/// provider change, location invalidation or credential switch.
pub struct Providers {
    providers: Vec<Value>,
}

/// A query for exactly one provider, with no ambient fallback.
#[must_use]
pub struct Query<'a> {
    provider: &'a str,
    input: Value,
}

impl Providers {
    /// Inspect the unwrapped result of `websearch.providers`.
    ///
    /// # Errors
    /// Refuses an invalid or duplicate provider ID.
    pub fn from_data(data: Value) -> Result<Self, Error> {
        let Value::Array(providers) = data else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        for item in &providers {
            let id = item["id"]
                .as_str()
                .filter(|s| !s.trim().is_empty() && !s.contains('\0'))
                .ok_or(Error::Response)?;
            if !seen.insert(id) {
                return Err(Error::Response);
            }
        }
        Ok(Self { providers })
    }

    /// Filter the current inventory using the supplied policy.
    pub fn visible<'a>(&'a self, policies: &'a Policies) -> impl Iterator<Item = &'a Value> {
        self.providers.iter().filter(move |v| {
            v["id"]
                .as_str()
                .is_some_and(|id| !policies.blocked(Action::Search, id))
        })
    }

    /// Select a listed provider. The host approves the exact input
    /// immediately before dispatch.
    ///
    /// # Errors
    /// Rejects a hidden or unknown provider.
    pub fn prepare<'a>(
        &self,
        provider: &'a str,
        query: &str,
        policies: &Policies,
    ) -> Result<Query<'a>, Error> {
        if !self.visible(policies).any(|item| item["id"] == provider) {
            return Err(Error::Parameters);
        }
        Ok(Query {
            provider,
            input: json!({"providerID":provider,"query":query}),
        })
    }
}

impl Query<'_> {
    /// Input to `websearch.query` on the original SDK directory.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.input
    }

    /// Check the unwrapped result without following any returned URL.
    ///
    /// # Errors
    /// Rejects malformed results and another provider's answer.
    pub fn confirm(self, data: Value) -> Result<Value, Error> {
        crate::opencode::tools::websearch::results(&data, self.provider)
            .map_err(|_| Error::Response)?;
        Ok(data)
    }
}

impl<'a> Location<'a> {
    fn service(
        &self,
        operation: &str,
        body: Option<Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let verb = if body.is_some() { "POST" } else { "GET" };
        let request = self.request(verb, operation, &[], vec![], body)?;
        self.data(self.api.contract(operation)?.exchange(request, send)?)
    }

    /// Discover search providers for this location. Discovery does not
    /// authorize sending a query.
    ///
    /// # Errors
    /// Rejects duplicate identities, unknown schemas and stale replies.
    pub fn search_providers(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Search<'a>, Error> {
        let providers = Providers::from_data(self.service("websearch.providers", None, send)?)?;
        Ok(Search {
            location: self.clone(),
            providers,
        })
    }

    /// Read the selected workspace's optional usage meters and budgets.
    /// Applying quota policy and deciding whether to follow the usage URL
    /// remain application decisions.
    ///
    /// # Errors
    /// Refuses another workspace, invalid data or a retired location.
    pub fn usage_limits(
        &self,
        workspace: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Value>, Error> {
        if workspace.trim().is_empty() {
            return Err(Error::Parameters);
        }
        let data = self.service("experimental.usage.limits", None, send)?;
        if data.is_null() {
            return Ok(None);
        }
        if data["workspace"]["id"] != workspace {
            return Err(Error::Response);
        }
        Ok(Some(data))
    }
}

impl Search<'_> {
    /// List the available providers without exposing a denied backend.
    pub fn visible<'a>(&'a self, policies: &'a Policies) -> impl Iterator<Item = &'a Value> {
        self.providers.visible(policies)
    }

    /// Ask the explicitly selected provider once. The transport owns final
    /// authorization, including approval of the exact query.
    ///
    /// # Errors
    /// Refuses hidden providers, retired locations and unexpected replies.
    pub fn query(
        &self,
        provider: &str,
        query: &str,
        policies: &Policies,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let mut plan = self.providers.prepare(provider, query, policies)?;
        let data = self
            .location
            .service("websearch.query", Some(plan.input.take()), send)?;
        plan.confirm(data)
    }
}
