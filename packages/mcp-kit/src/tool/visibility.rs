//! Prepared tool selection for one application-defined audience.

use super::{
    Catalog, Tool,
    pagination::{self, Pages},
};
use crate::{RpcError, http::Grant, modern, rpc};
use serde_json::Value;
use std::{fmt, sync::Arc};

type Select = dyn Fn(Option<&Grant>) -> Visibility + Send + Sync;

#[derive(Clone)]
pub(super) struct Policy(Arc<Select>);

impl PartialEq for Policy {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for Policy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Policy")
    }
}

/// A prepared set of enabled tools. Clones share the selection until edited.
/// Build one per audience outside the request path using [`Catalog::select`].
#[derive(Clone)]
pub struct Visibility {
    source: String,
    scope: String,
    enabled: Arc<Vec<bool>>,
    pages: Arc<Pages>,
}

impl Visibility {
    /// Updates one switch and its page indexes, reusing the prepared schemas.
    /// Publish the changed selection to subsequent policy calls yourself.
    ///
    /// # Errors
    /// Returns invalid parameters for a foreign catalog or unknown name.
    pub fn set_enabled(
        &mut self,
        catalog: &Catalog,
        name: &str,
        enabled: bool,
    ) -> Result<(), RpcError> {
        let index = *catalog
            .names
            .get(name)
            .filter(|_| self.source == catalog.pages.digest)
            .ok_or_else(invalid)?;
        if self.enabled[index] != enabled {
            Arc::make_mut(&mut self.enabled)[index] = enabled;
            self.pages = Arc::new(catalog.pages.filtered(&self.enabled, &self.scope));
        }
        Ok(())
    }
}

/// An immutable discovery and dispatch view for one revision, Apps capability
/// and policy decision. Refresh it for each request.
pub struct ToolView<'a> {
    catalog: &'a Catalog,
    selection: Option<Visibility>,
    grant: Option<&'a Grant>,
    version: &'a str,
    apps: bool,
}

impl Catalog {
    /// Prepares a visibility snapshot. Use a distinct scope for each policy
    /// boundary, including any tenant or generation known only to the server.
    /// Only a digest of this value appears in cursors.
    #[must_use]
    pub fn select(&self, scope: &str, allow: impl FnMut(&Tool) -> bool) -> Visibility {
        let enabled: Vec<_> = self.tools.iter().map(allow).collect();
        let scope = pagination::digest(scope);
        Visibility {
            source: self.pages.digest.clone(),
            pages: Arc::new(self.pages.filtered(&enabled, &scope)),
            enabled: Arc::new(enabled),
            scope,
        }
    }

    /// Installs a selector for list, search, definition lookup and call admission.
    /// The dispatcher invokes it synchronously. Return a prepared selection
    /// without performing I/O. Stdio and unauthenticated requests pass `None`.
    /// Direct catalog inspection with [`Self::tools`], [`Self::listing`] or
    /// [`Self::get`] remains server-only and returns the full definitions.
    #[must_use]
    pub fn with_visibility(
        mut self,
        select: impl Fn(Option<&Grant>) -> Visibility + Send + Sync + 'static,
    ) -> Self {
        self.policy = Some(Policy(Arc::new(select)));
        self
    }

    pub(crate) fn restricted(&self) -> bool {
        self.policy.is_some()
    }

    /// Resolves one selection from trusted request data. Pass the negotiated
    /// Apps capability and only a grant already verified for this request.
    ///
    /// # Errors
    /// Refuses unsupported revisions and policy snapshots from another catalog.
    pub fn view<'a>(
        &'a self,
        version: &'a str,
        apps: bool,
        grant: Option<&'a Grant>,
    ) -> Result<ToolView<'a>, RpcError> {
        if version != modern::PROTOCOL_VERSION
            && !crate::SUPPORTED_PROTOCOL_VERSIONS.contains(&version)
        {
            return Err(invalid());
        }
        let selection = self.policy.as_ref().map(|policy| (policy.0)(grant));
        if selection
            .as_ref()
            .is_some_and(|view| view.source != self.pages.digest)
        {
            return Err(invalid());
        }
        Ok(ToolView {
            catalog: self,
            selection,
            grant,
            version,
            apps: apps
                && matches!(
                    version,
                    crate::LATEST_PROTOCOL_VERSION | modern::PROTOCOL_VERSION
                ),
        })
    }
}

impl<'a> ToolView<'a> {
    /// Loads a single accessible definition. An inaccessible name is unknown.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&'a Tool> {
        let index = *self.catalog.names.get(name)?;
        self.visible(index).then(|| &self.catalog.tools[index])
    }

    fn pages(&self) -> &Pages {
        self.selection
            .as_ref()
            .map_or(&self.catalog.pages, |s| &s.pages)
    }

    fn visible(&self, index: usize) -> bool {
        self.pages()
            .indices(self.version, self.apps)
            .is_none_or(|indices| indices.binary_search(&index).is_ok())
    }

    /// Searches names, titles, descriptions and top-level input field names
    /// for an ASCII case-insensitive substring. Returns at most one page of
    /// names in publication order. Load individual contracts with [`Self::get`].
    ///
    /// # Errors
    /// Returns invalid parameters for empty queries or more than 256 bytes.
    pub fn search(&self, query: &str) -> Result<Vec<&'a str>, RpcError> {
        if query.len() > 256 || query.trim().is_empty() {
            return Err(invalid());
        }
        let query = query.trim().as_bytes();
        let matches = |text: &str| {
            text.as_bytes()
                .windows(query.len())
                .any(|part| part.eq_ignore_ascii_case(query))
        };
        Ok(self
            .catalog
            .tools
            .iter()
            .enumerate()
            .filter(|(index, _)| self.visible(*index))
            .map(|(_, tool)| tool)
            .filter(|tool| {
                matches(&tool.name)
                    || tool.title.as_deref().is_some_and(matches)
                    || matches(&tool.description)
                    || tool.input_schema["properties"]
                        .as_object()
                        .is_some_and(|fields| fields.keys().any(|field| matches(field)))
            })
            .take(pagination::PAGE_SIZE)
            .map(|tool| tool.name.as_str())
            .collect())
    }

    /// One revision-, capability-, caller- and policy-bound page.
    ///
    /// # Errors
    /// Returns invalid parameters for invalid fields or a foreign cursor.
    pub fn list_page(&self, params: &Value) -> Result<Value, RpcError> {
        let identity = self.selection.as_ref().map(|view| {
            let caller = self
                .grant
                .map(|g| (g.subject(), g.client_id(), g.scopes().collect::<Vec<_>>()));
            pagination::digest(&(&view.pages.digest, caller))
        });
        self.pages().page(
            self.catalog,
            params,
            self.version,
            self.apps,
            identity.as_deref(),
        )
    }
}

fn invalid() -> RpcError {
    RpcError::new(rpc::INVALID_PARAMS, "Invalid tool selection or query")
}
