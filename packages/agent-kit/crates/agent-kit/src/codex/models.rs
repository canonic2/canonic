//! Account-scoped Codex model discovery and optional launch controls.
//! The host chooses whether to use a catalog default, override it, or
//! supply an explicitly configured model outside the listing.
use crate::relay::{self, Result, error};
use serde_json::Value;
use std::collections::BTreeMap;

mod cache;
mod entry;
mod selection;
mod traversal;

pub use cache::{CacheWatch, Refresh};
pub use entry::{Effort, Model, Tier};
pub use selection::{Options, Selection, ThreadTier};
pub(super) use traversal::Traversal;
pub use traversal::{Progress, Query};

fn invalid() -> relay::Error {
    error(
        "codex_models",
        "Invalid or inconsistent Codex model catalog",
    )
}

fn identifier(value: &str) -> Result<()> {
    if value.is_empty()
        || value.len() > 512
        || value.trim() != value
        || value.chars().any(char::is_control)
    {
        return Err(invalid());
    }
    Ok(())
}

/// One position in a completed, immutable discovery result.
pub struct Position {
    request: String,
    offset: usize,
}

pub struct Page<'a> {
    pub items: &'a [Model],
    pub next: Option<Position>,
}

/// A complete bounded snapshot in the order advertised by the app-server.
/// Borrow it from the owning connection. A refresh replaces the snapshot.
pub struct Catalog {
    request: String,
    provider: Option<String>,
    items: Vec<Model>,
    index: BTreeMap<String, usize>,
}

impl Catalog {
    /// Return models in provider order, preserving hidden entries only when
    /// explicitly requested. Use the returned position on this catalog only.
    ///
    /// # Errors
    /// Rejects foreign positions and limits outside 1 through 100.
    pub fn page(&self, after: Option<&Position>, limit: Option<usize>) -> Result<Page<'_>> {
        let limit = limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(invalid());
        }
        if after.is_some_and(|p| p.request != self.request) {
            return Err(error(
                "invalid_cursor",
                "Restart model listing without a cursor",
            ));
        }
        let start = after.map_or(0, |p| p.offset);
        let mut end = start;
        let mut bytes = 2;
        for model in self.items.iter().skip(start).take(limit) {
            bytes += model.bytes + usize::from(end != start);
            if end != start && bytes > 256 * 1024 {
                break;
            }
            end += 1;
        }
        Ok(Page {
            items: &self.items[start..end],
            next: (end < self.items.len()).then(|| Position {
                request: self.request.clone(),
                offset: end,
            }),
        })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Configured provider filter, if supplied.
    #[must_use]
    pub fn provider(&self) -> Option<&str> {
        self.provider.as_deref()
    }

    /// Exact listing ID. The wire model slug may differ.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Model> {
        self.index.get(id).map(|&index| &self.items[index])
    }

    /// The first visible model marked as a default by the native catalog.
    #[must_use]
    pub fn suggested(&self) -> Option<&Model> {
        self.items
            .iter()
            .find(|model| model.is_default() && !model.hidden())
    }

    /// Pick the first visible model in an application-defined order of IDs.
    /// No automatic fallback to a different model or provider.
    #[must_use]
    pub fn preferred(&self, ids: &[&str]) -> Option<&Model> {
        ids.iter()
            .find_map(|id| self.get(id).filter(|m| !m.hidden()))
    }

    /// Check explicit overrides against this snapshot. Available models do
    /// not establish spending authority or workspace access.
    ///
    /// # Errors
    /// Refuses unknown model IDs and options absent from this model.
    pub fn select(&self, id: &str, options: Options) -> Result<Selection> {
        let model = self.get(id).ok_or_else(invalid)?;
        model.check(&options)?;
        Selection::new(model.slug().to_owned(), self.provider.clone(), options)
    }
}

fn name(value: &Value) -> Result<&str> {
    let text = value.as_str().ok_or_else(invalid)?;
    identifier(text)?;
    Ok(text)
}
