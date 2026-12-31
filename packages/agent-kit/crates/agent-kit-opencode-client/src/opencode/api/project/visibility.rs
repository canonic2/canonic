//! Client-side project visibility. The host keeps a separate set per
//! authenticated server. Nothing here archives a project on the server.
use super::{Error, Project, Request, Response, field};
use std::collections::{BTreeMap, BTreeSet};

/// Restore and save these sets separately. A connection's inferred
/// usage is not necessarily an explicit choice to reopen a project.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct Visibility {
    pub closed: BTreeSet<String>,
    pub used: BTreeSet<String>,
}

fn local(id: &str) -> bool {
    !id.trim().is_empty() && id != "global"
}

fn directory<'a>(project: &'a Project<'_>) -> Result<&'a str, Error> {
    let info = project.info();
    field(
        info,
        if info.get("directory").is_some() {
            "directory"
        } else {
            "canonical"
        },
    )
}

impl Visibility {
    /// Consume the previous and adopted IDs of a verified adoption
    /// event. Persist only the closed set on change.
    pub fn adopt<'a>(&mut self, new_id: &str, old: impl IntoIterator<Item = &'a str>) -> bool {
        if !local(new_id) {
            return false;
        }
        let before = self.closed.len();
        for id in old {
            if local(id) && id != new_id {
                self.closed.remove(id);
            }
        }
        if self.closed.len() == before {
            return false;
        }
        if !self.used.contains(new_id) {
            self.closed.insert(new_id.into());
        }
        true
    }

    #[must_use]
    pub fn unresolved(&self, live: &[Project<'_>]) -> bool {
        let ids: BTreeSet<_> = live.iter().map(Project::id).collect();
        !ids.is_empty()
            && self
                .closed
                .iter()
                .any(|id| local(id) && !ids.contains(id.as_str()))
    }

    /// Match an old listing to the current listing using server directory
    /// keys. Return `None` from `key` for an untrusted or unknown match.
    /// Supply the persisted used set on startup, before inferred activity.
    /// On change, save the updated closed set. Never transfer credentials
    /// or permissions through a directory match.
    ///
    /// # Errors
    /// Fails atomically on a different API, duplicate records or invalid data.
    pub fn reconcile(
        &mut self,
        live: &[Project<'_>],
        prior: &[Project<'_>],
        persisted: Option<&BTreeSet<String>>,
        key: impl Fn(&str) -> Option<String>,
    ) -> Result<bool, Error> {
        let Some(first) = live.first() else {
            return Ok(false);
        };
        let mut ids = BTreeSet::new();
        let mut destinations: BTreeMap<String, Vec<&str>> = BTreeMap::new();
        let directory_key = |p: &Project<'_>| -> Result<_, Error> {
            if !std::ptr::eq(p.api, first.api) {
                return Err(Error::Parameters);
            }
            Ok(key(directory(p)?).filter(|k| !k.is_empty()))
        };
        for project in live {
            if project.info()["time"].get("archived").is_some() || !ids.insert(project.id()) {
                return Err(Error::Parameters);
            }
            if let Some(k) = directory_key(project)?
                && local(project.id())
            {
                destinations.entry(k).or_default().push(project.id());
            }
        }
        let mut removed = BTreeSet::new();
        let mut replacements = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let used = persisted.unwrap_or(&self.used);
        for old in prior {
            let id = old.id();
            if !seen.insert(id) {
                return Err(Error::Parameters);
            }
            let Some(k) = directory_key(old)? else {
                continue;
            };
            if !local(id) || ids.contains(id) || !self.closed.contains(id) {
                continue;
            }
            if let Some(matches) = destinations.get(&k) {
                removed.insert(id);
                replacements.extend(matches.iter().copied().filter(|id| !used.contains(*id)));
            }
        }
        for id in &removed {
            self.closed.remove(*id);
        }
        for id in replacements {
            self.used.remove(id);
            self.closed.insert(id.into());
        }
        Ok(!removed.is_empty())
    }

    /// Recover on reconnect with one archived listing only if a closed ID
    /// is missing. Filter out live rows returned by the inclusive endpoint.
    ///
    /// # Errors
    /// Propagates discovery, transport and reconciliation errors without
    /// changing either set.
    pub fn recover(
        &mut self,
        live: &[Project<'_>],
        persisted: &BTreeSet<String>,
        key: impl Fn(&str) -> Option<String>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<bool, Error> {
        if !self.unresolved(live) {
            return Ok(false);
        }
        let first = live.first().ok_or(Error::Parameters)?;
        if live.iter().any(|p| !std::ptr::eq(p.api, first.api)) {
            return Err(Error::Parameters);
        }
        let mut prior = first.api.projects(true, send)?;
        prior.retain(|p| p.info()["time"]["archived"].is_number());
        self.reconcile(live, &prior, Some(persisted), key)
    }
}
