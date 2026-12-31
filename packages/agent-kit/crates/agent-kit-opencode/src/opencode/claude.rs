//! Optional Claude Agent provider registration. Use one instance for each
//! application-selected profile. No login, storage, probing or reload runs
//! implicitly. Only pass reports from a verified connection.
mod catalog;
pub mod connection;
#[cfg(feature = "sessions")]
pub mod discovery;
pub mod instructions;
#[cfg(feature = "sessions")]
pub mod pool;
mod probe;
mod projection;
pub mod recorder;
pub mod stream;
pub mod sync;
pub mod tools;

use super::{definitions::Invalid, models::Binding};
use catalog::Catalog;
pub use catalog::Model;
pub use probe::{Failure, Probe};
use serde_json::Value;
use std::collections::BTreeSet;

pub const ID: &str = "claude-agent";

/// Opaque host scope. Rotate the profile key on changes to the principal,
/// configuration directory, endpoint or connection generation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Scope<'a> {
    pub profile: &'a str,
    pub binding: Binding<'a>,
}

/// No stamp is recorded for a chat. Only a full probe may replace one.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Chat,
    Discovery(Option<&'a str>),
}

/// Host actions after an accepted report. A stamp-only change needs
/// persistence but no model reload.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Change {
    pub persist: bool,
    pub reload: bool,
    pub refresh: bool,
}

#[derive(Clone)]
pub struct Registration<'a> {
    scope: Scope<'a>,
    catalog: Catalog,
    checked: BTreeSet<String>,
}

impl<'a> Registration<'a> {
    /// Pass a snapshot only after checking its exact private storage key.
    ///
    /// # Errors
    /// Refuses missing identity, malformed records and ambiguous IDs.
    pub fn new(scope: Scope<'a>, saved: Option<&Value>) -> Result<Self, Invalid> {
        let empty =
            |s: &str| s.trim().is_empty() || s.len() > 4096 || s.chars().any(char::is_control);
        if empty(scope.profile)
            || matches!(scope.binding,Binding::Credential(s)|Binding::Environment(s) if empty(s))
        {
            return Err(Invalid);
        }
        Ok(Self {
            scope,
            catalog: saved.map(Catalog::restore).transpose()?.unwrap_or_default(),
            checked: BTreeSet::new(),
        })
    }

    /// A disconnected provider has no usable models. Rebind by creating a
    /// registration for the new scope and reloading the provider.
    #[must_use]
    pub fn needs_refresh(&self, stamp: Option<&str>) -> bool {
        self.scope.binding != Binding::Anonymous
            && (self.catalog.models.is_empty()
                || stamp.is_some_and(|v| Some(v) != self.catalog.stamp.as_deref()))
    }

    /// Private storage value compatible with the provider's models key.
    #[must_use]
    pub fn snapshot(&self) -> Value {
        serde_json::json!(self.catalog)
    }

    fn check(&self, scope: Scope<'_>) -> Result<(), Invalid> {
        if self.scope != scope || scope.binding == Binding::Anonymous {
            return Err(Invalid);
        }
        Ok(())
    }

    /// Merge one report with the latest private snapshot when multiple
    /// projects share a connection. Pass the result of a single `ready`
    /// or `context` operation through from the closure. Use the host's
    /// storage revision for compare-and-swap before adopting the change.
    ///
    /// # Errors
    /// Leaves this instance untouched on a stale scope, malformed snapshot
    /// or refused report.
    pub fn reconcile(
        &mut self,
        scope: Scope<'_>,
        latest: &Value,
        report: impl FnOnce(&mut Self) -> Result<Change, Invalid>,
    ) -> Result<Change, Invalid> {
        self.check(scope)?;
        let mut next = Self::new(self.scope, Some(latest))?;
        next.checked.clone_from(&self.checked);
        let mut change = report(&mut next)?;
        self.check(next.scope)?;
        change.reload = self.catalog.models != next.catalog.models
            || self.catalog.price_source != next.catalog.price_source;
        *self = next;
        Ok(change)
    }

    /// Fold a verified initialization into this registration. A limit
    /// observed in this same session can also be applied to its aliases.
    /// To commit after persistence, apply to a clone and swap it in on success.
    ///
    /// # Errors
    /// Rejects a stale binding, invalid stamp, overfull history or
    /// inconsistent measurement without modifying the registration.
    pub fn ready(
        &mut self,
        scope: Scope<'_>,
        source: Source<'_>,
        probe: Probe,
        context: Option<(&str, u64)>,
    ) -> Result<Change, Invalid> {
        self.check(scope)?;
        let stamp = match source {
            Source::Chat => self.catalog.stamp.clone(),
            Source::Discovery(Some(s)) if !catalog::valid_stamp(s) => return Err(Invalid),
            Source::Discovery(stamp) => stamp.map(str::to_owned),
        };
        let mut next = self.catalog.merge(probe, stamp)?;
        if let Some((id, tokens)) = context {
            next.measure(id, tokens)?;
        }
        let mut change = Change {
            persist: next != self.catalog,
            reload: next.models != self.catalog.models
                || next.price_source != self.catalog.price_source,
            refresh: false,
        };
        if matches!(source, Source::Chat) {
            for row in &next.models {
                if !row.hidden
                    && row.context_window.is_none()
                    && self.checked.insert(row.id.clone())
                {
                    change.refresh = true;
                }
            }
        }
        self.catalog = next;
        Ok(change)
    }

    /// Apply a standalone limit observed in the current model generation.
    ///
    /// # Errors
    /// Rejects a stale binding, unknown ID or unsafe token count.
    pub fn context(&mut self, scope: Scope<'_>, id: &str, tokens: u64) -> Result<Change, Invalid> {
        self.check(scope)?;
        let mut next = self.catalog.clone();
        next.measure(id, tokens)?;
        let changed = self.catalog != next;
        self.catalog = next;
        Ok(Change {
            persist: changed,
            reload: changed,
            refresh: false,
        })
    }
}

/// Fingerprint an approved executable without running it. Pass the bytes
/// of the installed package manifest as well for an unchanged launcher
/// shim. Only the host chooses and opens that manifest.
///
/// # Errors
/// Refuses relative or inaccessible paths and non-files.
pub fn installation_stamp(
    executable: &std::path::Path,
    manifest: Option<&[u8]>,
) -> Result<String, Invalid> {
    use sha2::{Digest, Sha256};
    if !executable.is_absolute() {
        return Err(Invalid);
    }
    let path = executable.canonicalize().map_err(|_| Invalid)?;
    let info = path.metadata().map_err(|_| Invalid)?;
    if !info.is_file() {
        return Err(Invalid);
    }
    let modified = info
        .modified()
        .map_err(|_| Invalid)?
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Invalid)?;
    let mut hash = Sha256::new();
    hash.update(path.as_os_str().as_encoded_bytes());
    hash.update([0]);
    hash.update(info.len().to_le_bytes());
    hash.update(modified.as_nanos().to_le_bytes());
    #[cfg(unix)]
    hash.update(std::os::unix::fs::MetadataExt::ino(&info).to_le_bytes());
    if let Some(bytes) = manifest {
        hash.update(Sha256::digest(bytes));
    }
    Ok(crate::storage::hex(&hash.finalize()))
}
