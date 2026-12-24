//! Compare model-visible MCP definitions independently of transport lifetimes.
use super::{Catalog, Tool, Transport, Value};
use std::sync::Arc;

/// Visibility and optional view reported by the server. An embedding
/// application still checks the caller's permissions and resource scope.
pub struct AppView<'a> {
    pub model: bool,
    pub app: bool,
    pub resource: Option<&'a str>,
}

/// Read a projected tool's modern or legacy MCP Apps metadata. Only
/// the `ui://` scheme supplies an app resource. This does not load it.
#[must_use]
pub fn app_view(definition: &Value) -> AppView<'_> {
    let meta = &definition["_meta"];
    let ui = &meta["ui"];
    let visible = |who: &str| {
        ui["visibility"]
            .as_array()
            .is_none_or(|list| list.iter().any(|v| v == who))
    };
    let resource = ui["resourceUri"]
        .as_str()
        .or_else(|| meta["ui/resourceUri"].as_str())
        .filter(|uri| uri.starts_with("ui://"));
    AppView {
        model: visible("model"),
        app: visible("app"),
        resource,
    }
}

/// Code Mode's hint for repeatable calls. A server annotation is never
/// authority to retry a tool, issue a grant or bypass review.
#[must_use]
pub fn idempotent_hint(definition: &Value) -> bool {
    let annotations = &definition["annotations"];
    annotations["readOnlyHint"] == true || annotations["idempotentHint"] == true
}

/// One selected presentation. The original invocation contract stays
/// with the live catalog. Keep these untrusted definitions private.
#[derive(Eq, PartialEq)]
pub struct Offer {
    pub tool: Tool,
    pub codemode: bool,
    pub definition: Value,
}

/// Last published tool set, initially empty. Use a fresh listing for
/// each principal, policy and workspace. Equality includes the server,
/// exposure, Code Mode setting, schema, annotations and app metadata.
#[derive(Clone, Default, Eq, PartialEq)]
pub struct Listing(pub(super) Vec<Arc<Offer>>);

impl Listing {
    pub fn offers(&self) -> impl Iterator<Item = &Offer> {
        self.0.iter().map(AsRef::as_ref)
    }

    /// Reload a warm interpreter's declarations only when the freshly
    /// authorized tools changed. Always dispatch through the new catalog.
    /// This value retains neither client handles nor approved calls.
    ///
    /// # Errors
    /// Leaves the published snapshot unchanged when installation fails.
    pub fn reconcile<T: Transport, E>(
        &mut self,
        catalog: &Catalog<'_, T>,
        install: impl FnOnce(&Self) -> Result<(), E>,
    ) -> Result<bool, E> {
        let next = catalog.listing();
        if *self == next {
            return Ok(false);
        }
        install(&next)?;
        *self = next;
        Ok(true)
    }
}
