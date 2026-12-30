use super::{Api, Error, Request, Response};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy)]
pub enum Direction {
    Next,
    Previous,
}

/// A bounded traversal of one server list. Keep the client, operation,
/// resource scope and filter stable for its lifetime.
pub struct Pages {
    first: Request,
    direction: Direction,
    cursor: Option<String>,
    seen: BTreeSet<String>,
    remaining: usize,
    done: bool,
}

impl Pages {
    /// Start at the first page. A server-provided order applies only there.
    ///
    /// # Errors
    /// Requires a GET list without an initial cursor and a positive budget.
    pub fn new(
        api: &Api<'_>,
        operation: &str,
        ids: &[(&str, &str)],
        query: Vec<(String, String)>,
        direction: Direction,
        budget: usize,
    ) -> Result<Self, Error> {
        if budget == 0 || query.iter().any(|(k, _)| k == "cursor") {
            return Err(Error::Parameters);
        }
        let first = api.prepare(operation, ids, query, None)?;
        if first.method != "GET" {
            return Err(Error::Parameters);
        }
        Ok(Self {
            first,
            direction,
            cursor: None,
            seen: BTreeSet::new(),
            remaining: budget,
            done: false,
        })
    }

    /// Return a page's data and retain its continuation. A malformed page,
    /// duplicate cursor or transport error retires the traversal.
    ///
    /// # Errors
    /// Rejects an incompatible response or exhausted page budget.
    pub fn next(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<Vec<Value>>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Response)?;
        let mut query = self.first.query.clone();
        if let Some(cursor) = self.cursor.take() {
            query.retain(|(k, _)| k != "order");
            query.push(("cursor".into(), cursor));
        }
        let mut page = send(Request {
            method: "GET",
            path: self.first.path.clone(),
            query,
            body: None,
        })?
        .json()?;
        let Value::Array(items) = page["data"].take() else {
            return Err(Error::Response);
        };
        if let Some(cursor) = continuation(&page, self.direction)? {
            if !self.seen.insert(cursor.into()) {
                return Err(Error::Response);
            }
            self.cursor = Some(cursor.into());
            self.done = false;
        }
        Ok(Some(items))
    }
}

fn continuation(page: &Value, direction: Direction) -> Result<Option<&str>, Error> {
    let field = match direction {
        Direction::Next => "next",
        Direction::Previous => "previous",
    };
    let Some(cursors) = page.get("cursor").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    cursors
        .as_object()
        .ok_or(Error::Response)?
        .get(field)
        .filter(|v| !v.is_null())
        .map(|value| {
            value
                .as_str()
                .filter(|v| !v.is_empty() && v.len() <= 65536)
                .ok_or(Error::Response)
        })
        .transpose()
}

/// One oldest-first SDK message traversal. Use one authenticated host
/// and a stable session. Drop the reader on cancellation or transport
/// failure. Bound each response independently at the SDK boundary.
pub struct MessagePages {
    session: String,
    limit: usize,
    remaining: usize,
    phase: Phase,
    seen: BTreeSet<String>,
    ids: BTreeSet<String>,
}

enum Phase {
    First,
    Next(String),
    Pending,
    Done,
    Failed,
}

impl MessagePages {
    // A newest-first read has the same row and cursor contract but
    // never continues the oldest-first traversal.
    pub(super) fn newest(session: &str, limit: usize, page: Value) -> Result<Vec<Value>, Error> {
        let mut reader = Self::new(session, limit, 1)?;
        reader.phase = Phase::Pending;
        reader.accept(page)
    }

    /// Include room in the page budget for a terminal empty page.
    ///
    /// # Errors
    /// Refuses an invalid session or zero budget.
    pub fn new(session: &str, limit: usize, budget: usize) -> Result<Self, Error> {
        if !session.starts_with("ses") || !super::segment(session) || limit == 0 || budget == 0 {
            return Err(Error::Parameters);
        }
        Ok(Self {
            session: session.into(),
            limit,
            remaining: budget,
            phase: Phase::First,
            seen: BTreeSet::new(),
            ids: BTreeSet::new(),
        })
    }

    /// Return the next SDK request, or None on confirmed completion.
    ///
    /// # Errors
    /// Refuses overlapping requests, a failed traversal or an exhausted budget.
    pub fn operation(&mut self) -> Result<Option<(&'static str, Value)>, Error> {
        let mut input = serde_json::json!({"sessionID":self.session,"limit":self.limit});
        match &self.phase {
            Phase::Done => return Ok(None),
            Phase::Pending | Phase::Failed => return Err(Error::Parameters),
            Phase::First => input["order"] = "asc".into(),
            Phase::Next(cursor) => input["cursor"] = cursor.as_str().into(),
        }
        self.remaining = self.remaining.checked_sub(1).ok_or(Error::Response)?;
        self.phase = Phase::Pending;
        Ok(Some(("session.message.list", input)))
    }

    /// Bind SDK messages that omit `sessionID` to the session used for
    /// this request. Use only with the matching trusted response.
    /// Raw rows remain available through [`Self::accept`].
    ///
    /// # Errors
    /// Rejects invalid pages as in [`Self::accept`], including any
    /// supplied session field that differs from the requested session.
    pub fn accept_bound(&mut self, page: Value) -> Result<Vec<Value>, Error> {
        let mut rows = self.accept(page)?;
        for row in &mut rows {
            row["sessionID"] = self.session.as_str().into();
        }
        Ok(rows)
    }

    /// Return a validated page. Commit accumulated results only after
    /// `operation` returns `None`. The server may advertise a continuation
    /// even for a short last page.
    ///
    /// # Errors
    /// Rejects malformed or unsolicited pages, duplicate message IDs,
    /// foreign session fields, cursor cycles and excess rows.
    pub fn accept(&mut self, mut page: Value) -> Result<Vec<Value>, Error> {
        if !matches!(self.phase, Phase::Pending) {
            return Err(Error::Parameters);
        }
        self.phase = Phase::Failed;
        if !page["cursor"].is_object() {
            return Err(Error::Response);
        }
        let Value::Array(items) = page["data"].take() else {
            return Err(Error::Response);
        };
        if items.len() > self.limit {
            return Err(Error::Response);
        }
        for row in &items {
            let id = row["id"]
                .as_str()
                .filter(|s| super::segment(s))
                .ok_or(Error::Response)?;
            if row
                .get("sessionID")
                .is_some_and(|v| v != self.session.as_str())
                || !self.ids.insert(id.into())
            {
                return Err(Error::Response);
            }
        }
        self.phase = if let Some(next) = continuation(&page, Direction::Next)? {
            if items.is_empty() || !self.seen.insert(next.into()) {
                return Err(Error::Response);
            }
            Phase::Next(next.into())
        } else {
            Phase::Done
        };
        Ok(items)
    }
}
