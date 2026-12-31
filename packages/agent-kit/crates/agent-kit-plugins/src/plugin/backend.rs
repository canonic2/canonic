//! Executable server plugin contributions. Keep provider selection,
//! repository identity, output checks and write authorization in the host.
use super::{Error, Generation, Interrupt, Plugin, Value, json};

/// Definitions for one loaded plugin revision. A registration change
/// invalidates all actions prepared from the previous snapshot.
pub struct Registry {
    generation: Generation,
    revision: u64,
    items: Value,
}

/// Callback selected from an inspected registry.
pub struct Method<'a> {
    registry: &'a Registry,
    domain: &'a str,
    id: &'a str,
    action: &'a str,
    definition: &'a Value,
}

impl Method<'_> {
    /// Domain, provider and callback in the reviewed registry.
    #[must_use]
    pub fn identity(&self) -> (&str, &str, &str) {
        (self.domain, self.id, self.action)
    }
}

/// An acknowledged interrupt is distinct from request or process failure.
pub enum Outcome {
    Returned(Value),
    ForceRequired,
    Interrupted,
    Stale,
    Failed,
}

impl Registry {
    /// Provider metadata and optional defaults by domain. A value of false
    /// disables web search. Missing worktree entries imply no local owner.
    #[must_use]
    pub fn items(&self) -> &Value {
        &self.items
    }

    /// Select an exact callback. Use the saved worktree owner for removal
    /// even if another strategy is now selected. Never fall back on failure.
    #[must_use]
    pub fn method<'a>(
        &'a self,
        domain: &'a str,
        id: &'a str,
        action: &'a str,
    ) -> Option<Method<'a>> {
        let definition = self
            .items
            .get(domain)?
            .get("entries")?
            .as_array()?
            .iter()
            .find(|item| item["id"] == id)?;
        definition["actions"]
            .as_array()?
            .iter()
            .any(|name| name == action)
            .then_some(Method {
                registry: self,
                domain,
                id,
                action,
                definition,
            })
    }
}

impl Plugin {
    /// Rebuild invalidated VCS, worktree and web search contributions.
    ///
    /// # Errors
    /// Rejects failed transforms, malformed snapshots and transport failures.
    pub async fn backends(&mut self) -> Result<Registry, Error> {
        let mut reply = self.invoke("backends", Value::Null).await?;
        let items = reply["items"].take();
        if !items.is_object() {
            return Err(Error::Response);
        }
        Ok(Registry {
            generation: self.generation(),
            revision: reply["revision"].as_u64().ok_or(Error::Response)?,
            items,
        })
    }

    /// Invoke the selected private callback. The host authorizes the
    /// exact metadata and input before dispatch and checks the result.
    /// A force request requires another explicit decision. Side effects
    /// are possible even if the call fails or is interrupted.
    ///
    /// # Errors
    /// Rejects denied calls, invalid replies and transport failures.
    pub async fn backend(
        &mut self,
        method: &Method<'_>,
        input: Value,
        interrupt: Option<&Interrupt>,
        approve: impl FnOnce(&Value, &Value) -> bool,
    ) -> Result<Outcome, Error> {
        if !self.current(&method.registry.generation) {
            return Ok(Outcome::Stale);
        }
        if interrupt.is_some_and(Interrupt::cancelled) {
            return Ok(Outcome::Interrupted);
        }
        if !approve(method.definition, &input) {
            return Err(Error::Request);
        }
        let mut payload = json!({"name":method.domain,"id":method.id,
            "action":method.action,"reviewed":method.registry.revision});
        payload["input"] = input;
        let Some(mut response) = self.invoke_with("backend", payload, interrupt).await? else {
            return Ok(Outcome::Interrupted);
        };
        match response["status"].as_str() {
            Some("returned") if response.get("value").is_some() => {
                Ok(Outcome::Returned(response["value"].take()))
            }
            Some("forceRequired") if method.domain == "worktree" && method.action == "remove" => {
                Ok(Outcome::ForceRequired)
            }
            Some("stale" | "missing") => Ok(Outcome::Stale),
            Some("failed") => Ok(Outcome::Failed),
            _ => Err(Error::Response),
        }
    }
}
