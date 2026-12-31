//! Project authorized thread listings and history pages for T3 clients.
//! The host verifies the caller, target environment and visibility first.
//! Use only wire-safe rows. Extra host fields are preserved, not redacted.
mod page;
mod search;

use super::super::links::thread::{Listing, Thread};
pub use page::{Window, read};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("Invalid thread page or selection")]
    Invalid,
    #[error("Unsupported thread link")]
    Link,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Audience {
    /// Complete rows for external clients and linked environments.
    External,
    /// Short rows for a thread's agent.
    Agent,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Links<'a> {
    Labeled,
    Bare,
    Hosted(&'a str),
}

/// The input snapshot is already scoped to a single authorized environment.
/// Preserve index order. Missing detail rows still advance the unfiltered
/// cursor. Exclude hidden workflow steps and side chats before listing.
pub struct Entry<'a> {
    pub id: &'a str,
    pub project: &'a str,
    pub title: &'a str,
    pub archived: bool,
    pub subagent: bool,
    pub settled: bool,
    /// A complete public MCP list item with current status and snooze state.
    /// Use None if the index entry outlived the corresponding shell.
    pub detail: Option<&'a Value>,
}

/// Use None for the project only after authorizing an all-projects view.
/// Resolve client request IDs in the caller's namespace before filtering.
#[derive(Default)]
pub struct Filter<'a> {
    pub project: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub archived: bool,
    pub exclude_subagents: bool,
    pub settled: Option<bool>,
    pub snoozed: Option<bool>,
    pub statuses: &'a [&'a str],
    pub title: Option<&'a str>,
}

pub struct Client<'a> {
    pub environment: &'a str,
    pub current: Option<&'a str>,
    pub audience: Audience,
    pub groups: bool,
    pub links: Links<'a>,
}

/// The byte threshold is soft. Retain at least one complete row to ensure
/// progress. Apply a separate hard output limit at the transport boundary.
#[derive(Clone, Copy)]
pub struct Page {
    pub cursor: usize,
    pub limit: usize,
    pub bytes: usize,
}

impl Default for Page {
    fn default() -> Self {
        Self {
            cursor: 0,
            limit: 10,
            bytes: 30_000,
        }
    }
}

impl Filter<'_> {
    fn includes(&self, entry: &Entry<'_>, needle: Option<&str>) -> bool {
        if entry.archived != self.archived
            || self.project.is_some_and(|key| key != entry.project)
            || self.thread.is_some_and(|id| id != entry.id)
            || (self.exclude_subagents && entry.subagent)
            || self.settled.is_some_and(|value| value != entry.settled)
            || needle.is_some_and(|part| !search::fold(entry.title).contains(part))
        {
            return false;
        }
        let Some(row) = entry.detail else {
            return self.statuses.is_empty() && self.snoozed.is_none();
        };
        self.snoozed.is_none_or(|state| row["snoozed"] == state)
            && (self.statuses.is_empty()
                || row["status"]
                    .as_str()
                    .is_some_and(|s| self.statuses.contains(&s)))
    }
}

fn unset(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => true,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Bool(true) | Value::Object(_) => false,
    }
}

fn short(row: &mut Map<String, Value>, project: Option<&str>) {
    row.retain(|key, value| match key.as_str() {
        "latestRunId" | "settled" | "snoozed" => false,
        "interactionMode" => value != "default",
        "projectId" => value.as_str() != project,
        "linkedPullRequest"
        | "pullRequests"
        | "pullRequestCount"
        | "openPullRequestCount"
        | "pinned"
        | "blockedOnThreadWait"
        | "pendingBackgroundTasks"
        | "waitingForInput"
        | "parentThreadId"
        | "relationshipToParent" => !unset(value),
        _ => true,
    });
}

fn size(input: &Value) -> Result<usize, Error> {
    serde_json::to_vec(input)
        .map(|bytes| bytes.len())
        .map_err(|_| Error::Invalid)
}

impl Client<'_> {
    fn render(
        &self,
        entry: &Entry<'_>,
        detail: &Value,
        project: Option<&str>,
    ) -> Result<Value, Error> {
        if detail["threadId"] != entry.id
            || detail["projectId"] != entry.project
            || detail["title"] != entry.title
            || detail["settled"] != entry.settled
            || !detail["status"].is_string()
            || !detail["snoozed"].is_boolean()
        {
            return Err(Error::Invalid);
        }
        let mut row = detail.as_object().ok_or(Error::Invalid)?.clone();
        let thread = Thread {
            environment: self.environment.into(),
            id: entry.id.into(),
        };
        let origin = if let Links::Hosted(url) = self.links {
            Some(url)
        } else {
            None
        };
        let listing = Listing::new(&thread, entry.title, origin).map_err(|_| Error::Link)?;
        let link = if self.links == Links::Labeled {
            listing.markdown()
        } else {
            listing.link().to_owned()
        };
        row.insert("link".into(), Value::String(link));
        if !self.groups {
            row.remove("group");
        }
        if self.audience == Audience::Agent {
            short(&mut row, project);
        }
        Ok(Value::Object(row))
    }

    /// Filter before paging. The cursor counts matching index entries,
    /// including missing shells unless the filter requires live state.
    ///
    /// # Errors
    /// Rejects invalid filters, duplicate IDs, mismatched shell identities
    /// and malformed link destinations. No partial response is returned.
    pub fn list(
        &self,
        entries: &[Entry<'_>],
        filter: &Filter<'_>,
        page: Page,
    ) -> Result<Value, Error> {
        if self.environment.trim().is_empty()
            || page.limit == 0
            || filter.statuses.len() > 10
            || filter
                .title
                .is_some_and(|s| s.trim().is_empty() || s.encode_utf16().count() > 256)
        {
            return Err(Error::Invalid);
        }
        let needle = filter.title.map(|s| search::fold(s.trim()));
        let mut seen = HashSet::new();
        let mut total = 0;
        let limit = page.limit.min(100);
        let mut selected = Vec::new();
        for entry in entries {
            if !filter.includes(entry, needle.as_deref()) {
                continue;
            }
            if entry.project.is_empty() || entry.id.is_empty() || !seen.insert(entry.id) {
                return Err(Error::Invalid);
            }
            if total >= page.cursor
                && total - page.cursor < limit
                && let Some(detail) = entry.detail
            {
                selected.push((total, entry, detail));
            }
            total += 1;
        }
        let mut reply = json!({"projectId":filter.project,"currentThreadId":self.current,
            "threads":[],"total":total,"nextCursor":null});
        let mut used = size(&reply)? + total.to_string().len().saturating_sub(4);
        let mut rows = Vec::new();
        let mut next = page.cursor.saturating_add(limit);
        for (position, entry, detail) in selected {
            let row = self.render(entry, detail, filter.project)?;
            used = used
                .saturating_add(size(&row)?)
                .saturating_add(usize::from(!rows.is_empty()));
            if !rows.is_empty() && used > page.bytes {
                next = position;
                break;
            }
            rows.push(row);
        }
        reply["threads"] = Value::Array(rows);
        if next < total {
            reply["nextCursor"] = json!(next);
        }
        Ok(reply)
    }
}
