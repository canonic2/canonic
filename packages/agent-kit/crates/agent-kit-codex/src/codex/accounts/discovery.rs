//! Native model discovery shares the account client's request namespace.
use super::{Client, Operation, Reply, Result, Value, invalid, json, models, text};
use std::collections::BTreeSet;

pub(super) fn providers(data: Value) -> Result<Reply> {
    let entries = data["data"].as_array().ok_or_else(invalid)?;
    if entries.len() > 100 || !data["canChangeDefault"].is_boolean() {
        return Err(invalid());
    }
    text(&data["defaultProviderId"])?;
    let mut seen = BTreeSet::new();
    for entry in entries {
        text(&entry["name"])?;
        if !seen.insert(text(&entry["id"])?) {
            return Err(invalid());
        }
    }
    Ok(Reply::Providers(data))
}

impl Client {
    /// Read the app-server's configured providers. This may require the
    /// host to negotiate the experimental API at initialization.
    ///
    /// # Errors
    /// Requires a ready connection and a free request slot.
    pub fn providers(&mut self) -> Result<Value> {
        self.request(Operation::Providers, Some(json!({})))
    }

    /// Start a bounded model listing. Replaces any earlier traversal on
    /// this connection. Request a new list when the provider changes.
    ///
    /// # Errors
    /// Refuses invalid filters, unavailable slots and uninitialized clients.
    pub fn models(&mut self, query: models::Query) -> Result<Value> {
        let mut traversal = models::Traversal::new(query)?;
        let frame = self.request(Operation::Models, Some(traversal.params()))?;
        traversal.bind(&frame)?;
        self.discovery = Some(traversal);
        Ok(frame)
    }

    /// Follow the last native cursor with exactly the same filters.
    ///
    /// # Errors
    /// Requires a completed nonterminal page and an available request slot.
    pub fn more_models(&mut self) -> Result<Value> {
        let traversal = self.discovery.as_ref().ok_or_else(invalid)?;
        if traversal.catalog().is_some() || self.outstanding(Operation::Models) {
            return Err(invalid());
        }
        self.request(Operation::Models, Some(traversal.params()))
    }

    /// Borrow the complete listing until the next provider or account change.
    /// A partial traversal never replaces the catalog with a partial result.
    #[must_use]
    pub fn catalog(&self) -> Option<&models::Catalog> {
        self.discovery.as_ref()?.catalog()
    }

    /// Opt into the target instance's reasoning effort for both thread and
    /// turn. An explicit or saved option wins. Otherwise prefer the latest
    /// global config if the native model advertises that exact effort, then
    /// the advertised model default. Never borrow project overrides.
    ///
    /// # Errors
    /// Rejects incomplete discovery, unknown models and invalid host choices.
    pub fn select_with_effort(
        &self,
        id: &str,
        mut options: models::Options,
    ) -> Result<models::Selection> {
        let catalog = self.catalog().ok_or_else(invalid)?;
        let model = catalog.get(id).ok_or_else(invalid)?;
        if options.effort.is_none() {
            options.effort = self
                .configured_effort
                .as_deref()
                .filter(|effort| {
                    model.raw()["isCustom"] != true
                        && model.efforts().iter().any(|choice| choice.id == *effort)
                })
                .or_else(|| model.default_effort())
                .map(str::to_owned);
        }
        let mut selection = catalog.select(id, options)?;
        selection.thread_effort = true;
        Ok(selection)
    }

    pub(super) fn models_reply(&mut self, result: Value) -> Result<Reply> {
        let mut traversal = self.discovery.take().ok_or_else(invalid)?;
        let receipt = traversal.accept(result)?;
        self.discovery = Some(traversal);
        Ok(Reply::Models(receipt))
    }
}
