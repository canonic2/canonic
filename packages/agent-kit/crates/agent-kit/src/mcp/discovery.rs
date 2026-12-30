//! Reusable tool advertisements for hosts that start a separate server
//! on demand for each agent. No connections, credentials or approvals
//! are shared between sessions.
pub mod project;

use super::{Catalog, Client, Definitions, Result, Transport, error, invalid};
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// The host assigns these opaque IDs. Change the revision whenever the
/// endpoint, arguments, environment, credentials, identity or policy change.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Scope {
    pub environment: u64,
    pub project: u64,
    pub registration: u64,
    pub revision: u64,
}

/// Host-selected durations since discovery. A soft refresh never extends
/// the maximum age of a list.
#[derive(Clone, Copy)]
pub struct Lifetime {
    pub refresh: Duration,
    pub expire: Duration,
}

struct Snapshot {
    definitions: Arc<Definitions>,
    observed: Instant,
}

/// A private model-facing preview. Filter the list before disclosure.
/// Never use these definitions to approve or send a tool request.
pub struct Offer {
    snapshot: Arc<Snapshot>,
    pub refresh_due: bool,
}

impl Offer {
    #[must_use]
    pub fn tools(&self) -> &BTreeMap<String, serde_json::Value> {
        &self.snapshot.definitions
    }
}

/// One outstanding refresh. A newer attempt supersedes this one.
pub struct Refresh(Arc<()>);

/// One host-owned slot per security scope. Drop on project removal.
/// Invalidate on a list change, loss of authority or reconfiguration.
pub struct Cache {
    scope: Scope,
    lifetime: Lifetime,
    pending: Option<Arc<()>>,
    current: Option<Arc<Snapshot>>,
}

fn stale() -> crate::relay::Error {
    error(
        "mcp_stale",
        "Refresh the MCP tool list and review the new selection",
    )
}

impl Cache {
    /// # Errors
    /// Requires a nonzero expiry no shorter than the refresh interval.
    pub fn new(scope: Scope, lifetime: Lifetime) -> Result<Self> {
        if lifetime.expire.is_zero() || lifetime.refresh > lifetime.expire {
            return Err(invalid());
        }
        Ok(Self {
            scope,
            lifetime,
            pending: None,
            current: None,
        })
    }

    /// Inspect a private advertisement without opening a transport. A
    /// missing offer requires live discovery. Eager hosts can skip this.
    #[must_use]
    pub fn offer(&self, scope: Scope, now: Instant) -> Option<Offer> {
        if scope != self.scope {
            return None;
        }
        let snapshot = self.current.as_ref()?;
        let age = now.checked_duration_since(snapshot.observed)?;
        (age < self.lifetime.expire).then(|| Offer {
            snapshot: Arc::clone(snapshot),
            refresh_due: age >= self.lifetime.refresh,
        })
    }

    /// Reserve a single foreground or background discovery. On failed
    /// discovery drop the receipt and retain the old expiry.
    ///
    /// # Errors
    /// Refuses a different registration or revision.
    pub fn begin(&mut self, scope: Scope) -> Result<Refresh> {
        if scope != self.scope {
            return Err(stale());
        }
        let receipt = Arc::new(());
        self.pending = Some(Arc::clone(&receipt));
        Ok(Refresh(receipt))
    }

    /// Finish a refresh after successfully listing tools on a live
    /// connection. Empty and paginated lists require session-local
    /// startup. They clear the advertisement and return false.
    ///
    /// # Errors
    /// Rejects retired refreshes and missing or invalidated catalogs.
    pub fn publish<T: Transport>(
        &mut self,
        refresh: &Refresh,
        client: &Client<T>,
        observed: Instant,
    ) -> Result<bool> {
        if !self
            .pending
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &refresh.0))
        {
            return Err(stale());
        }
        self.pending = None;
        if self
            .current
            .as_ref()
            .is_some_and(|prior| observed < prior.observed)
        {
            return Err(stale());
        }
        let Some(list) = client
            .catalogs
            .get(&Catalog::Tools)
            .filter(|_| !client.pending.affects(Catalog::Tools))
        else {
            self.current = None;
            return Err(invalid());
        };
        self.current = (!client.paged_tools && !list.is_empty()).then(|| {
            Arc::new(Snapshot {
                definitions: Arc::clone(list),
                observed,
            })
        });
        Ok(self.current.is_some())
    }

    /// Start the host-approved connection only when a current offer is
    /// first used. Verify its live list before returning it for normal
    /// binding and review. Never send a tool call or retry a failed open.
    ///
    /// # Errors
    /// Rejects changed, expired or foreign offers before startup, plus
    /// connection errors, failed listings and changed definitions.
    pub fn activate<T: Transport>(
        &mut self,
        scope: Scope,
        offer: &Offer,
        now: Instant,
        open: impl FnOnce() -> Result<Client<T>>,
    ) -> Result<Client<T>> {
        let current = self.offer(scope, now).ok_or_else(stale)?;
        if !Arc::ptr_eq(&current.snapshot, &offer.snapshot) {
            return Err(stale());
        }
        let mut client = open()?;
        let matches = match client.refresh(Catalog::Tools) {
            Ok(list) => list == offer.tools(),
            Err(reason) => {
                self.invalidate();
                return Err(reason);
            }
        };
        if !matches || client.paged_tools {
            self.invalidate();
            return Err(stale());
        }
        Ok(client)
    }

    /// Already running connections remain owned by the host. Stop them
    /// separately on a settings or permission change.
    pub fn invalidate(&mut self) {
        self.current = None;
        self.pending = None;
    }
}
