//! Session-owned runtime MCP registrations. A product creates one ledger
//! per reviewed directory, account and host. No I/O or persistent changes.
use super::{Error, id};
use crate::opencode::api::mcp::Change;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};

mod config;
pub use config::{configuration, declaration};

/// A particular attachment, invalidated when the session closes or reopens.
#[derive(Clone)]
pub struct Attachment {
    session: String,
    identity: Arc<()>,
}

struct Owner {
    identity: Arc<()>,
    servers: BTreeMap<String, Value>,
}

/// One private operation on the bound SDK host. Send it once. The input
/// may include environment variables or HTTP headers.
pub struct Operation {
    pub method: &'static str,
    pub input: Value,
    ticket: Arc<()>,
}

struct Pending {
    ticket: Arc<()>,
    name: String,
    config: Option<Value>,
}

/// Keeps desired session bindings separate from acknowledged server state.
/// Reserve managed names exclusively for this ledger. Use the application's
/// canonical directory key, including its own symlink and case policy.
pub struct Registrations {
    directory: String,
    owners: BTreeMap<String, Owner>,
    installed: BTreeMap<String, Value>,
    pending: Option<Pending>,
}

impl Registrations {
    /// # Errors
    /// Requires an absolute, normalized UTF-8 directory.
    pub fn new(directory: &Path) -> Result<Self, Error> {
        if !directory.is_absolute()
            || directory
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(Error::Scope);
        }
        Ok(Self {
            directory: directory
                .to_str()
                .filter(|s| !s.contains('\0'))
                .ok_or(Error::Scope)?
                .into(),
            owners: BTreeMap::new(),
            installed: BTreeMap::new(),
            pending: None,
        })
    }

    /// Reattaching the same session retains its desired registrations
    /// and invalidates its previous attachment.
    ///
    /// # Errors
    /// Rejects an invalid session ID.
    pub fn attach(&mut self, session: &str) -> Result<Attachment, Error> {
        id(&Value::from(session))?;
        let identity = Arc::new(());
        let owner = self.owners.entry(session.into()).or_insert_with(|| Owner {
            identity: Arc::clone(&identity),
            servers: BTreeMap::new(),
        });
        owner.identity = Arc::clone(&identity);
        Ok(Attachment {
            session: session.into(),
            identity,
        })
    }

    fn check(&self, lease: &Attachment) -> Result<(), Error> {
        self.owners
            .get(&lease.session)
            .filter(|owner| Arc::ptr_eq(&owner.identity, &lease.identity))
            .map(|_| ())
            .ok_or(Error::Scope)
    }

    /// Review a complete replacement for a single name. Approve each
    /// owner independently, even when the registration is shared.
    ///
    /// # Errors
    /// Refuses stale attachments, invalid changes, denial and replacement
    /// of a different configuration still used by another session.
    pub fn bind(
        &mut self,
        lease: &Attachment,
        name: &str,
        config: Value,
        approve: impl FnOnce(&str, &str, &str, &Value) -> bool,
    ) -> Result<(), Error> {
        self.check(lease)?;
        if self.owners.iter().any(|(session, owner)| {
            session != &lease.session && owner.servers.get(name).is_some_and(|old| old != &config)
        }) {
            return Err(Error::Scope);
        }
        let (_, mut input) = Change::Install(config).operation(&self.directory, name, |dir, key, change| {
            matches!(change, Change::Install(value) if approve(dir, &lease.session, key, value))
        }).map_err(|_| Error::Invalid)?;
        self.owners
            .get_mut(&lease.session)
            .ok_or(Error::Scope)?
            .servers
            .insert(name.into(), input["config"].take());
        Ok(())
    }

    /// Prepare just this owner's desired servers for an ACP attachment,
    /// independent of acknowledgements on the SDK host. Review the exact
    /// private wire values before sending. A refusal leaves the ledger intact.
    ///
    /// # Errors
    /// Refuses a stale lease, an unrepresentable configuration or denial.
    pub fn declarations(
        &self,
        lease: &Attachment,
        approve: impl FnOnce(&str, &str, &[Value]) -> bool,
    ) -> Result<Vec<Value>, Error> {
        self.check(lease)?;
        let servers = self.owners[&lease.session]
            .servers
            .iter()
            .map(|(name, config)| declaration(name, config))
            .collect::<Result<Vec<_>, _>>()?;
        if !approve(&self.directory, &lease.session, &servers) {
            return Err(Error::Scope);
        }
        Ok(servers)
    }

    /// Drop a single binding. Check [`Self::changes`] for required cleanup.
    ///
    /// # Errors
    /// Rejects a stale attachment or a name it does not own.
    pub fn unbind(&mut self, lease: &Attachment, name: &str) -> Result<(), Error> {
        self.check(lease)?;
        self.owners
            .get_mut(&lease.session)
            .and_then(|owner| owner.servers.remove(name))
            .map(|_| ())
            .ok_or(Error::Scope)
    }

    /// Close, delete or roll back a failed load without waiting for
    /// cleanup I/O. Other attached sessions retain their bindings.
    ///
    /// # Errors
    /// Rejects an old or foreign attachment.
    pub fn close(&mut self, lease: &Attachment) -> Result<(), Error> {
        self.check(lease)?;
        self.owners.remove(&lease.session);
        Ok(())
    }

    fn desired(&self, name: &str) -> Option<&Value> {
        self.owners.values().find_map(|o| o.servers.get(name))
    }

    /// Recompute after each acknowledgment. A pending operation blocks
    /// further dispatch, including re-adds while a removal is running.
    ///
    /// # Errors
    /// An unresolved write must be reconciled first.
    pub fn changes(&self) -> Result<BTreeSet<&str>, Error> {
        if self.pending.is_some() {
            return Err(Error::Scope);
        }
        Ok(self
            .owners
            .values()
            .flat_map(|o| o.servers.keys())
            .chain(self.installed.keys())
            .map(String::as_str)
            .filter(|name| self.desired(name) != self.installed.get(*name))
            .collect())
    }

    /// Recheck authorization immediately before sending a single change.
    /// Retain the operation until acknowledgment or explicit reconciliation.
    ///
    /// # Errors
    /// Refuses pending, redundant or denied writes.
    pub fn begin(
        &mut self,
        name: &str,
        approve: impl FnOnce(&str, &str, &Change) -> bool,
    ) -> Result<Operation, Error> {
        if self.pending.is_some() || self.desired(name) == self.installed.get(name) {
            return Err(Error::Scope);
        }
        let config = self.desired(name).cloned();
        let change = config.clone().map_or(Change::Remove, Change::Install);
        let (method, input) = change
            .operation(&self.directory, name, approve)
            .map_err(|_| Error::Invalid)?;
        let ticket = Arc::new(());
        self.pending = Some(Pending {
            ticket: Arc::clone(&ticket),
            name: name.into(),
            config,
        });
        Ok(Operation {
            method,
            input,
            ticket,
        })
    }

    /// Acknowledge only the exact request. Use false only for a known
    /// refusal or a confirmed unchanged state. A lost reply requires
    /// reconciliation before calling this method. Readiness is separate.
    ///
    /// # Errors
    /// Refuses a stale, repeated or foreign acknowledgment.
    pub fn settle(&mut self, operation: &Operation, applied: bool) -> Result<(), Error> {
        if !self
            .pending
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(&p.ticket, &operation.ticket))
        {
            return Err(Error::Scope);
        }
        let pending = self.pending.take().ok_or(Error::Scope)?;
        if applied {
            if let Some(config) = pending.config {
                self.installed.insert(pending.name, config);
            } else {
                self.installed.remove(&pending.name);
            }
        }
        Ok(())
    }

    /// Call only after confirming the location has shut down and its
    /// runtime registrations are gone. Reauthorize active registrations
    /// before the next prompt. Stale replies can no longer settle.
    pub fn shutdown(&mut self) {
        self.installed.clear();
        self.pending = None;
    }
}
