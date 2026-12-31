//! Resolve a configured server and client connections under one reviewed name.
use super::{Arc, Invalid, Reader, Server, Skill, Transport};
use std::collections::BTreeMap;

/// Opaque identity for one registration. It cannot be reconstructed from
/// a server name, URI or version. The application retains the transport.
#[derive(Clone)]
pub struct Origin {
    identity: Arc<()>,
    connection: Option<Arc<()>>,
}

impl Origin {
    #[must_use]
    pub fn matches<T>(&self, server: &Server<T>) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|id| Arc::ptr_eq(id, &server.owner))
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.identity, &other.identity)
    }
}

struct Slot {
    origin: Origin,
    entries: Option<BTreeMap<String, Skill>>,
}

/// A directory for one account, location and MCP server name. Only the
/// newest client participates. A listing never authorizes a body read.
pub struct Stack {
    name: String,
    configured: Option<Slot>,
    clients: Vec<Slot>,
}

impl Stack {
    /// # Errors
    /// Rejects an invalid MCP server label.
    pub fn new(name: &str) -> Result<Self, Invalid> {
        if !super::super::valid_label(name) {
            return Err(Invalid);
        }
        Ok(Self {
            name: name.into(),
            configured: None,
            clients: Vec::new(),
        })
    }

    fn slot<T: Transport>(&self, server: &mut Server<T>) -> Result<Slot, Invalid> {
        if server.label != self.name
            || self
                .configured
                .iter()
                .chain(&self.clients)
                .any(|slot| slot.origin.matches(server))
        {
            return Err(Invalid);
        }
        let mut slot = Slot {
            origin: Origin {
                identity: Arc::new(()),
                connection: Some(Arc::clone(&server.owner)),
            },
            entries: None,
        };
        slot.refresh(server)?;
        Ok(slot)
    }

    /// List the authorized configured source before replacing a previous one.
    ///
    /// # Errors
    /// A failed listing, name mismatch or duplicate connection leaves
    /// the old configured source unchanged.
    pub fn configure<T: Transport>(&mut self, server: &mut Server<T>) -> Result<Origin, Invalid> {
        let slot = self.slot(server)?;
        let origin = slot.origin.clone();
        self.configured = Some(slot);
        Ok(origin)
    }

    /// List one reviewed client. Its advertised URIs shadow only matching
    /// configured entries. Older clients are dormant until refreshed.
    ///
    /// # Errors
    /// Rejects a failed listing, duplicate or wrong server before activation.
    pub fn attach<T: Transport>(&mut self, server: &mut Server<T>) -> Result<Origin, Invalid> {
        let slot = self.slot(server)?;
        Ok(self.push(slot))
    }

    /// A client with no skill capability still hides earlier clients.
    #[must_use]
    pub fn attach_without_skills(&mut self) -> Origin {
        self.push(Slot {
            origin: Origin {
                identity: Arc::new(()),
                connection: None,
            },
            entries: Some(BTreeMap::new()),
        })
    }

    fn push(&mut self, slot: Slot) -> Origin {
        if let Some(old) = self.clients.last_mut()
            && old.origin.connection.is_some()
        {
            old.entries = None;
        }
        let origin = slot.origin.clone();
        self.clients.push(slot);
        origin
    }

    /// Remove a connection on close, even out of order. Returns the newly
    /// exposed client when it requires a fresh listing. No implicit I/O.
    ///
    /// # Errors
    /// Rejects stale and foreign registrations.
    pub fn remove(&mut self, origin: &Origin) -> Result<Option<Origin>, Invalid> {
        if self
            .configured
            .as_ref()
            .is_some_and(|s| s.origin.same(origin))
        {
            self.configured = None;
            return Ok(None);
        }
        let index = self
            .clients
            .iter()
            .position(|s| s.origin.same(origin))
            .ok_or(Invalid)?;
        self.clients.remove(index);
        Ok(self
            .clients
            .last()
            .filter(|s| index == self.clients.len() && s.entries.is_none())
            .map(|s| s.origin.clone()))
    }

    /// Relist on a resource change or after removing a newer client.
    /// A failed refresh withdraws the affected listing until recovery.
    ///
    /// # Errors
    /// Rejects inactive connections and failed reads.
    pub fn refresh<T: Transport>(&mut self, server: &mut Server<T>) -> Result<(), Invalid> {
        self.clients
            .last_mut()
            .into_iter()
            .chain(&mut self.configured)
            .find(|slot| slot.origin.matches(server))
            .ok_or(Invalid)?
            .refresh(server)
    }

    /// Borrow the effective listing for a fresh skill directory.
    ///
    /// # Errors
    /// Rejects incomplete snapshots to keep shadowed entries private.
    pub fn listed(&self) -> Result<impl Iterator<Item = &Skill>, Invalid> {
        let client = self.clients.last().map(Slot::entries).transpose()?;
        let configured = self.configured.as_ref().map(Slot::entries).transpose()?;
        Ok(configured
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(move |skill| !client.is_some_and(|entries| entries.contains_key(skill.uri())))
            .chain(client.into_iter().flat_map(BTreeMap::values)))
    }

    /// Route a listed skill or explicit lookup. Unlisted URIs go only to
    /// the configured server when one exists. Never fall through on error.
    ///
    /// # Errors
    /// Rejects an invalid URI, missing source or stale listing.
    pub fn route(&self, uri: &str) -> Result<&Origin, Invalid> {
        super::root(uri)?;
        if let Some(client) = self.clients.last()
            && client.origin.connection.is_some()
            && (client.entries()?.contains_key(uri) || self.configured.is_none())
        {
            return Ok(&client.origin);
        }
        let configured = self.configured.as_ref().ok_or(Invalid)?;
        configured.entries()?;
        Ok(&configured.origin)
    }

    /// Fetch approved metadata through the selected connection.
    ///
    /// # Errors
    /// A different origin is refused before any request.
    pub fn get<T: Transport>(&self, server: &mut Server<T>, uri: &str) -> Result<Skill, Invalid> {
        if !self.route(uri)?.matches(server) {
            return Err(Invalid);
        }
        server.get(uri)
    }

    /// Keep the selected route borrowed through activation. The ordinary
    /// reader still checks permission, current metadata and file integrity.
    ///
    /// # Errors
    /// Rejects a shadowed or foreign connection and mismatched metadata.
    pub fn reader<'a, T: Transport>(
        &'a self,
        server: &'a mut Server<T>,
        skill: &'a Skill,
    ) -> Result<Reader<'a, T>, Invalid> {
        if !self.route(skill.uri())?.matches(server) {
            return Err(Invalid);
        }
        server.reader(skill)
    }
}

impl Slot {
    fn entries(&self) -> Result<&BTreeMap<String, Skill>, Invalid> {
        self.entries.as_ref().ok_or(Invalid)
    }

    fn refresh<T: Transport>(&mut self, server: &mut Server<T>) -> Result<(), Invalid> {
        self.entries = None;
        self.entries = Some(
            server
                .list_valid()?
                .into_iter()
                .map(|s| (s.uri().to_owned(), s))
                .collect(),
        );
        Ok(())
    }
}
