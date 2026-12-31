//! Modern skills extension on a single authenticated transport.
mod names;
mod stack;
pub use stack::{Origin, Stack};

use super::{Context, Definition, Effect, Invalid, Manifest, Summary, Transport, relative, root};
use canonic_mcp_kit::skill::{EXTENSION, MAX_SKILL_BYTES};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

enum Content {
    Static(Manifest),
    Generated(Definition),
}

/// Exact, product-scoped identity for an optional saved approval. Keep
/// it in a trusted store. Equality is meaningful only after deriving a
/// fresh key under current policy on the current authenticated server.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalKey {
    scope: String,
    agent: String,
    server: String,
    uri: String,
    versioned: String,
}

/// Origin-bound metadata. Every reconnect needs a new listing or lookup.
pub struct Skill {
    owner: Arc<()>,
    content: Arc<Content>,
    registration: Option<names::Registration>,
}

impl Skill {
    fn definition(&self) -> &Definition {
        match self.content.as_ref() {
            Content::Static(manifest) => &manifest.definition,
            Content::Generated(entry) => entry,
        }
    }

    pub(in crate::opencode::skills) fn listing(&self) -> (&Summary, bool) {
        (self.summary(), self.definition().advertised)
    }

    pub(in crate::opencode::skills) fn effect(
        &self,
        context: &Context<'_>,
        agent: &str,
    ) -> Result<Effect, Invalid> {
        let original = match self.content.as_ref() {
            Content::Static(manifest) => manifest.effect(context, agent)?,
            Content::Generated(entry) => entry.effect(context, agent)?,
        };
        match &self.registration {
            Some(registration) => registration.effect(context, agent, original),
            None => Ok(original),
        }
    }

    #[must_use]
    pub fn uri(&self) -> &str {
        &self.definition().uri
    }

    /// Resolve a link without fetching it. Omit the link for the entry
    /// document. Static files retain their exact advertised URI.
    ///
    /// # Errors
    /// Rejects unlisted static files, traversal, queries and other roots.
    pub fn resolve(&self, reference: Option<&str>) -> Result<String, Invalid> {
        let base = root(self.uri())?;
        let key = super::reference_key(base, reference.unwrap_or("SKILL.md"))?;
        if let Content::Static(manifest) = self.content.as_ref() {
            return manifest.references.get(&key).cloned().ok_or(Invalid);
        }
        let uri = format!("{base}/{key}");
        relative(base, &uri)?;
        Ok(uri)
    }

    #[must_use]
    pub fn summary(&self) -> &Summary {
        self.registration
            .as_ref()
            .map_or_else(|| &self.definition().summary, |name| &name.summary)
    }

    /// A missing version requires fresh consent for each read.
    #[must_use]
    pub fn versioned(&self) -> Option<&str> {
        if let Some(name) = &self.registration {
            return Some(&name.versioned);
        }
        match self.content.as_ref() {
            Content::Static(manifest) => Some(manifest.versioned()),
            Content::Generated(_) => None,
        }
    }

    /// Bind a versioned skill to the product's opaque scope for this
    /// project, principal and authenticated endpoint. Change the scope
    /// when any of these changes. Only persist the key after explicit
    /// approval. Recompute it for every read, including after reconnect.
    /// A missing key never authorizes a read.
    ///
    /// # Errors
    /// Rejects invalid scopes and propagates permission evaluation errors.
    pub fn approval_key(
        &self,
        scope: &str,
        context: &Context<'_>,
        agent: &str,
    ) -> Result<Option<ApprovalKey>, Invalid> {
        use crate::opencode::{
            approval::{Check, Request},
            definitions::Resource,
        };

        if scope.trim().is_empty() || scope.chars().any(char::is_control) {
            return Err(Invalid);
        }
        let Content::Static(manifest) = self.content.as_ref() else {
            return Ok(None);
        };
        let versioned = self.versioned().ok_or(Invalid)?;
        if self.effect(context, agent)? == Effect::Deny {
            return Ok(None);
        }
        let entry = self.definition();
        let checks = [
            entry.summary.id.as_str(),
            manifest.versioned(),
            self.summary().id.as_str(),
            versioned,
        ]
        .into_iter()
        .map(|id| Check {
            action: "skill",
            resource: Resource::Literal(id),
            remember: Some(versioned),
        })
        .collect();
        if !context
            .controls(&Request {
                session: scope,
                agent,
                checks,
            })
            .save
        {
            return Ok(None);
        }
        Ok(Some(ApprovalKey {
            scope: scope.into(),
            agent: agent.into(),
            server: entry.server.clone(),
            uri: entry.uri.clone(),
            versioned: versioned.into(),
        }))
    }
}

/// The product binds a server label to a reviewed identity. Supply a
/// modern transport that adds request metadata and enforces wire limits.
pub struct Server<T> {
    label: String,
    owner: Arc<()>,
    directory: bool,
    transport: T,
}

impl<T: Transport> Server<T> {
    /// # Errors
    /// Requires both advertised resources and the skills extension.
    pub fn new(label: &str, capabilities: &Value, transport: T) -> Result<Self, Invalid> {
        let extension = &capabilities["extensions"][EXTENSION];
        if !capabilities["resources"].is_object()
            || !extension.is_object()
            || !super::valid_label(label)
        {
            return Err(Invalid);
        }
        let directory = extension
            .get("directoryRead")
            .map(|v| v.as_bool().ok_or(Invalid))
            .transpose()?
            .unwrap_or(false);
        Ok(Self {
            label: label.into(),
            owner: Arc::new(()),
            directory,
            transport,
        })
    }

    pub fn into_inner(self) -> T {
        self.transport
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Invalid> {
        let value = self
            .transport
            .request(method, params)
            .map_err(|_| Invalid)?;
        if value["resultType"] != "complete"
            || value["ttlMs"].as_u64().is_none_or(|n| n >= (1 << 53))
            || !matches!(value["cacheScope"].as_str(), Some("private" | "public"))
        {
            return Err(Invalid);
        }
        Ok(value)
    }

    fn pages(
        &mut self,
        method: &str,
        field: &str,
        mut params: Value,
    ) -> Result<Vec<Value>, Invalid> {
        let mut cursors = BTreeSet::new();
        let mut items = Vec::new();
        let mut left = MAX_SKILL_BYTES;
        loop {
            let mut page = self.request(method, params.clone())?;
            left = left
                .checked_sub(serde_json::to_vec(&page).map_err(|_| Invalid)?.len())
                .ok_or(Invalid)?;
            items.append(page[field].as_array_mut().ok_or(Invalid)?);
            if items.len() > 4096 {
                return Err(Invalid);
            }
            let Some(cursor) = page.get("nextCursor") else {
                return Ok(items);
            };
            let cursor = cursor
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 65536)
                .ok_or(Invalid)?;
            if cursors.len() >= 64 || !cursors.insert(cursor.to_owned()) {
                return Err(Invalid);
            }
            params["cursor"] = json!(cursor);
        }
    }

    fn bind(&self, entry: &Value) -> Result<Skill, Invalid> {
        let content = if entry["resources"] == "dynamic" {
            Content::Generated(Definition::parse(&self.label, entry)?)
        } else {
            Content::Static(Manifest::parse(&self.label, entry)?)
        };
        Ok(Skill {
            owner: Arc::clone(&self.owner),
            content: Arc::new(content),
            registration: None,
        })
    }

    /// List metadata only. Duplicate names are distinct by URI.
    ///
    /// # Errors
    /// Rejects malformed, duplicate or excessive records and cursor cycles.
    pub fn list(&mut self) -> Result<Vec<Skill>, Invalid> {
        self.listing(false)
    }

    /// Omit malformed records and every occurrence of a repeated URI,
    /// including duplicates on different pages. Preserve server order.
    ///
    /// # Errors
    /// Rejects failed, malformed or excessive pages and cursor cycles.
    pub fn list_valid(&mut self) -> Result<Vec<Skill>, Invalid> {
        self.listing(true)
    }

    fn listing(&mut self, skip_invalid: bool) -> Result<Vec<Skill>, Invalid> {
        let entries = self.pages("skills/list", "skills", json!({}))?;
        let mut counts = BTreeMap::new();
        for uri in entries.iter().filter_map(|e| e["uri"].as_str()) {
            *counts.entry(uri).or_insert(0_usize) += 1;
        }
        let mut result = Vec::new();
        for entry in &entries {
            match self.bind(entry) {
                Ok(skill) if counts.get(skill.uri()) == Some(&1) => result.push(skill),
                _ if skip_invalid => {}
                _ => return Err(Invalid),
            }
        }
        Ok(result)
    }

    fn lookup(&mut self, uri: &str) -> Result<Value, Invalid> {
        let mut reply = self.request("skills/get", json!({"uri":uri}))?;
        if reply["skill"]["uri"] != uri {
            return Err(Invalid);
        }
        Ok(reply["skill"].take())
    }

    /// Resolve an explicitly authorized URI, even outside a partial listing.
    ///
    /// # Errors
    /// Refuses an invalid target, a changed identity or a malformed record.
    pub fn get(&mut self, uri: &str) -> Result<Skill, Invalid> {
        root(uri)?;
        let entry = self.lookup(uri)?;
        self.bind(&entry)
    }

    /// Begin one activation. Do not reuse the reader for a different actor.
    ///
    /// # Errors
    /// Rejects another server or a previous connection before any I/O.
    pub fn reader<'a>(&'a mut self, skill: &'a Skill) -> Result<Reader<'a, T>, Invalid> {
        if !Arc::ptr_eq(&self.owner, &skill.owner) {
            return Err(Invalid);
        }
        Ok(Reader {
            server: self,
            skill,
            remaining: MAX_SKILL_BYTES,
        })
    }
}

/// A product may remember an approval only for the exact nonempty
/// version, within this project and originating server identity.
pub struct Consent<'a> {
    pub server: &'a str,
    pub id: &'a str,
    pub versioned: Option<&'a str>,
    pub uri: &'a str,
}

pub struct Reader<'a, T> {
    server: &'a mut Server<T>,
    skill: &'a Skill,
    remaining: usize,
}

pub struct Child {
    pub uri: String,
    pub directory: bool,
}

impl<T: Transport> Reader<'_, T> {
    fn admit(
        &mut self,
        uri: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(Consent<'_>) -> bool,
    ) -> Result<(), Invalid> {
        let entry = self.skill.definition();
        let effect = self.skill.effect(context, agent)?;
        let versioned = self.skill.versioned();
        if effect == Effect::Deny
            || ((effect == Effect::Ask || versioned.is_none())
                && !approve(Consent {
                    server: &entry.server,
                    id: &self.skill.summary().id,
                    versioned,
                    uri,
                }))
        {
            return Err(Invalid);
        }
        if self.server.lookup(&entry.uri)? != entry.snapshot {
            return Err(Invalid);
        }
        Ok(())
    }

    /// Read one explicit URI, without activating nested documents. Dynamic
    /// content has no stable identity and always requires fresh consent.
    ///
    /// # Errors
    /// Rejects unapproved, out-of-scope, stale or inconsistent resources.
    pub fn read(
        &mut self,
        uri: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(Consent<'_>) -> bool,
    ) -> Result<Vec<u8>, Invalid> {
        relative(root(self.skill.uri())?, uri)?;
        let skill = self.skill;
        let file = match skill.content.as_ref() {
            Content::Static(manifest) => Some(manifest.files.get(uri).ok_or(Invalid)?),
            Content::Generated(_) => None,
        };
        self.admit(uri, context, agent, approve)?;
        let reply = self.server.request("resources/read", json!({"uri":uri}))?;
        let bytes = self.skill.definition().verify(uri, &reply, file)?;
        if file.is_none() {
            self.remaining = self.remaining.checked_sub(bytes.len()).ok_or(Invalid)?;
        }
        Ok(bytes)
    }

    /// Read the entry document or a supporting link. Review and fetch
    /// only the resolved target, never a fragment or a relative spelling.
    ///
    /// # Errors
    /// Returns the same errors as [`Skill::resolve`] and [`Self::read`].
    pub fn read_ref(
        &mut self,
        reference: Option<&str>,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(Consent<'_>) -> bool,
    ) -> Result<Vec<u8>, Invalid> {
        let uri = self.skill.resolve(reference)?;
        self.read(&uri, context, agent, approve)
    }

    /// List direct children. Static listings use the complete manifest.
    /// Dynamic listings require the declared directory capability.
    ///
    /// # Errors
    /// Refuses unapproved directories, duplicates and non-child URIs.
    pub fn directory(
        &mut self,
        uri: &str,
        context: &Context<'_>,
        agent: &str,
        approve: impl FnOnce(Consent<'_>) -> bool,
    ) -> Result<Vec<Child>, Invalid> {
        let base = root(self.skill.uri())?;
        if uri != base {
            relative(base, uri)?;
        }
        if self.skill.versioned().is_none() && !self.server.directory {
            return Err(Invalid);
        }
        self.admit(uri, context, agent, approve)?;
        let mut children = BTreeMap::new();
        if let Content::Static(manifest) = self.skill.content.as_ref() {
            let prefix = format!("{uri}/");
            for path in manifest
                .files()
                .filter_map(|file| file.strip_prefix(&prefix))
            {
                let (child, directory) = path
                    .split_once('/')
                    .map_or((path, false), |(first, _)| (first, true));
                let key = format!("{prefix}{child}");
                if children
                    .insert(key, directory)
                    .is_some_and(|prior| prior != directory)
                {
                    return Err(Invalid);
                }
            }
            if children.is_empty() {
                return Err(Invalid);
            }
        } else {
            for item in
                self.server
                    .pages("resources/directory/read", "resources", json!({"uri":uri}))?
            {
                let target = item["uri"].as_str().ok_or(Invalid)?;
                if relative(uri, target)?.contains('/')
                    || children
                        .insert(target.to_owned(), item["mimeType"] == "inode/directory")
                        .is_some()
                {
                    return Err(Invalid);
                }
            }
        }
        Ok(children
            .into_iter()
            .map(|(uri, directory)| Child { uri, directory })
            .collect())
    }
}
