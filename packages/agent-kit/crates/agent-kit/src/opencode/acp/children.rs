//! Dedicated child notifications after advertising
//! [`child_updates`](crate::acp::opencode::child_updates). Keep one family
//! per attached root, including between prompts. These events are display
//! data only. Permissions and forms still use their own request IDs.
use super::{Child, Error, Event, id, view::Observation};
use crate::acp::Update;
use serde_json::Value;
use std::collections::{HashMap, hash_map::Entry as Slot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Created,
    Running,
    Completed,
    Failed,
    Interrupted,
}

pub enum Payload<'a> {
    /// Error details may include private provider content.
    Status {
        status: Status,
        error: Option<&'a Value>,
    },
    /// Preserves tool IDs, usage and metadata on the child projection.
    Update(Update),
}

pub struct Notice<'a> {
    pub root: &'a str,
    pub child: Child<'a>,
    pub payload: Payload<'a>,
}

impl<'a> Notice<'a> {
    /// Parse a dedicated notification without requiring earlier events.
    /// Other notifications and ordinary session updates return `None`.
    /// Route by root on the same authenticated connection before use.
    ///
    /// # Errors
    /// Rejects unknown statuses, invalid depths, contradictory envelope
    /// and update identities, and tool IDs outside the child scope.
    pub fn read(event: &'a Event) -> Result<Option<Self>, Error> {
        let Event::Notification { method, params } = event else {
            return Ok(None);
        };
        if !matches!(
            method.as_str(),
            "opencode/session/child_update" | "_opencode/session/child_update"
        ) {
            return Ok(None);
        }
        let root = id(&params["rootSessionId"])?;
        let child = Child::identity(
            params,
            &params["childSessionId"],
            &params["parentSessionId"],
            Some(root),
        )?;
        let payload = match params["type"].as_str() {
            Some("status") if params.get("update").is_none() => {
                let status = match params["status"].as_str() {
                    Some("created") => Status::Created,
                    Some("running") => Status::Running,
                    Some("completed") => Status::Completed,
                    Some("failed") => Status::Failed,
                    Some("interrupted") => Status::Interrupted,
                    _ => return Err(Error::Invalid),
                };
                let error = params.get("error");
                if error.is_some_and(|v| status != Status::Failed || !v.is_object()) {
                    return Err(Error::Invalid);
                }
                Payload::Status { status, error }
            }
            Some("update") if params.get("status").is_none() && params.get("error").is_none() => {
                let update = Update::from_parts(root.to_owned(), params["update"].clone())
                    .map_err(|_| Error::Invalid)?;
                if Observation::parse(&update)?.child != Some(child) {
                    return Err(Error::Scope);
                }
                Payload::Update(update)
            }
            _ => return Err(Error::Invalid),
        };
        Ok(Some(Self {
            root,
            child,
            payload,
        }))
    }
}

struct Entry {
    parent: String,
    depth: u64,
    status: Option<Status>,
}

/// Bounded ancestry and the latest reported status. Retain terminal
/// entries because a later follow-up can restart the same child.
pub struct Family {
    root: String,
    limit: usize,
    entries: HashMap<String, Entry>,
}

impl Family {
    /// Start tracking a new attachment. A zero limit refuses all children.
    ///
    /// # Errors
    /// Refuses an invalid root session ID.
    pub fn new(root: &str, limit: usize) -> Result<Self, Error> {
        let root = super::identifier(root)?;
        Ok(Self {
            root: root.to_owned(),
            limit,
            entries: HashMap::new(),
        })
    }

    /// Last status, if a status notification has arrived for this child.
    #[must_use]
    pub fn status(&self, child: &str) -> Option<Status> {
        self.entries.get(child)?.status
    }

    /// Seed known ancestry from a reviewed session listing in parent-first
    /// order. Listing metadata can omit depth. Preserve any live status.
    ///
    /// # Errors
    /// Refuses a root entry, mismatched identity, unknown parent,
    /// inconsistent depth or a new entry beyond the host limit.
    pub fn restore(&mut self, row: &super::sessions::Listing<'_>) -> Result<(), Error> {
        let child = row.child.ok_or(Error::Scope)?;
        if row.session != child.id {
            return Err(Error::Scope);
        }
        self.track(child).map(|_| ())
    }

    /// Validate one notification against this attachment, preserving the
    /// original event and returning its display projection. No receipt
    /// ends a parent prompt or authorizes an action.
    ///
    /// # Errors
    /// Refuses malformed notifications, another root, an unknown parent,
    /// changes of ancestry and new children beyond the host limit.
    pub fn observe<'a>(&mut self, event: &'a Event) -> Result<Option<Notice<'a>>, Error> {
        let Some(notice) = Notice::read(event)? else {
            return Ok(None);
        };
        if notice.root != self.root {
            return Err(Error::Scope);
        }
        let entry = self.track(notice.child)?;
        if let Payload::Status { status, .. } = notice.payload {
            entry.status = Some(status);
        }
        Ok(Some(notice))
    }

    fn track(&mut self, child: Child<'_>) -> Result<&mut Entry, Error> {
        super::identifier(child.id)?;
        if child.id == self.root {
            return Err(Error::Scope);
        }
        let depth = if child.parent == self.root {
            1
        } else {
            self.entries
                .get(child.parent)
                .ok_or(Error::Scope)?
                .depth
                .checked_add(1)
                .ok_or(Error::Limit)?
        };
        if child.depth.is_some_and(|value| value != depth) {
            return Err(Error::Scope);
        }
        let count = self.entries.len();
        let entry = match self.entries.entry(child.id.to_owned()) {
            Slot::Occupied(slot) if slot.get().parent == child.parent => slot.into_mut(),
            Slot::Occupied(_) => return Err(Error::Scope),
            Slot::Vacant(_) if count >= self.limit => return Err(Error::Limit),
            Slot::Vacant(slot) => slot.insert(Entry {
                parent: child.parent.to_owned(),
                depth,
                status: None,
            }),
        };
        Ok(entry)
    }
}
