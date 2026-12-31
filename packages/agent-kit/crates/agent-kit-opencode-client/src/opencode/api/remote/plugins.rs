use super::{BTreeSet, Error, Location, Request, Response, Value, key};
use crate::opencode::policy::{Policies, Verdict};
use serde_json::json;

/// Includes failures and package sources without a plugin ID. Discard on
/// plugin reload.
pub struct Plugins<'a> {
    location: Location<'a>,
    rows: Vec<Value>,
}

/// Resolve and verify the package identity in the host before approval.
pub struct Package<'a> {
    pub configured: &'a str,
    pub resolved: &'a str,
}

fn unique_ids(rows: &[Value]) -> Result<(), Error> {
    let mut seen = BTreeSet::new();
    for item in rows {
        if !item.is_object() || item.get("id").is_some() && !seen.insert(key(item, "id")?) {
            return Err(Error::Response);
        }
    }
    Ok(())
}

impl<'a> Package<'a> {
    #[cfg(feature = "sessions")]
    ///
    /// # Errors
    /// Rejects duplicate IDs, invalid plugin targets and refused approvals.
    pub fn sdk_targets(
        rows: &[Value],
        packages: &[Self],
        policies: &Policies,
        approve: impl FnOnce(&[Self]) -> bool,
    ) -> Result<Vec<&'a str>, Error> {
        unique_ids(rows)?;
        Self::targets(rows, packages, policies, approve)
    }

    fn targets(
        rows: &[Value],
        packages: &[Self],
        policies: &Policies,
        approve: impl FnOnce(&[Self]) -> bool,
    ) -> Result<Vec<&'a str>, Error> {
        let mut seen = BTreeSet::new();
        let mut targets = Vec::new();
        for package in packages {
            let name = package.configured;
            if [name, package.resolved]
                .iter()
                .any(|v| v.is_empty() || v.trim() != *v || v.chars().any(char::is_control))
                || !seen.insert(name)
                || policies
                    .plugin(name, package.resolved, true)
                    .is_some_and(|d| d.verdict == Verdict::Deny)
            {
                return Err(Error::Parameters);
            }
            let mut sources = rows
                .iter()
                .map(|v| &v["source"])
                .filter(|s| s["type"] == "package" && s["target"] == name);
            if sources
                .next()
                .is_none_or(|s| s.get("updating").is_some_and(|flag| flag != false))
                || sources.next().is_some()
            {
                return Err(Error::Parameters);
            }
            targets.push(name);
        }
        if targets.is_empty() || !approve(packages) {
            return Err(Error::Parameters);
        }
        Ok(targets)
    }
}

impl<'a> Location<'a> {
    /// Read current plugin states, including failed and pending sources.
    ///
    /// # Errors
    /// Rejects duplicate advertised IDs and stale responses.
    pub fn plugins(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Plugins<'a>, Error> {
        self.plugin_records("GET", "plugin.list", None, send)
    }

    /// Ask the server to check one package or the complete inventory. The
    /// application authorizes any outbound package-registry access.
    ///
    /// # Errors
    /// Rejects empty targets or a malformed response.
    pub fn check_plugins(
        &self,
        target: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Plugins<'a>, Error> {
        if target.is_some_and(|s| s.trim().is_empty()) {
            return Err(Error::Parameters);
        }
        let input = target.map_or_else(|| json!({}), |name| json!({"target":name}));
        self.plugin_records("POST", "plugin.check", Some(input), send)
    }

    fn plugin_records(
        &self,
        verb: &str,
        op: &str,
        body: Option<Value>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Plugins<'a>, Error> {
        let request = self.request(verb, op, &[], vec![], body)?;
        let Value::Array(rows) = self.load_remote(op, request, send)? else {
            return Err(Error::Response);
        };
        unique_ids(&rows)?;
        Ok(Plugins {
            location: self.clone(),
            rows,
        })
    }
}

impl Plugins<'_> {
    #[must_use]
    pub fn records(&self) -> &[Value] {
        &self.rows
    }

    /// Update the exact listed package sources after policy and host
    /// approval. All locations retire before dispatch. On any failure check
    /// the server again because other targets may already have changed.
    ///
    /// # Errors
    /// Refuses unauthorized, ambiguous or already updating targets and
    /// missing server acknowledgements.
    pub fn update(
        self,
        packages: &[Package<'_>],
        policies: &Policies,
        approve: impl FnOnce(&[Package<'_>]) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.location.check()?;
        let targets = Package::targets(&self.rows, packages, policies, approve)?;
        let op = "plugin.update";
        let request =
            self.location
                .request("POST", op, &[], vec![], Some(json!({"targets":targets})))?;
        let api = self.location.api;
        let reply = api.contract(op)?.exchange(request, |r| {
            api.invalidate_locations();
            send(r)
        })?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }
}
