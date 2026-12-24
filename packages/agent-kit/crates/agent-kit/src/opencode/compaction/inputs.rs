//! Page task inputs under a single host-held, immutable session snapshot.
//! Hydrate attachments only after selecting the current page.
use super::{Error, Fragment, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Source {
    User,
    Automation,
}

/// Read at most `limit` rows, newest first, under this session and
/// source. Include `from`, exclude `before`. Filter in storage.
#[derive(Clone, Copy)]
pub struct Query<'a> {
    pub session: &'a str,
    pub source: Source,
    pub from: Option<u64>,
    pub before: Option<u64>,
    pub limit: usize,
}

pub struct Row {
    pub session: String,
    pub seq: u64,
    pub message: Value,
}

#[derive(Clone, Copy)]
pub struct Cursor<'a> {
    session: &'a str,
    start: Option<u64>,
    before: Option<u64>,
}

/// Chronological results from a backward scan.
pub struct Page<'a> {
    pub rows: Vec<Row>,
    pub next: Option<Cursor<'a>>,
}

impl Query<'_> {
    fn check(self, rows: &[Row]) -> Result<Option<u64>, Error> {
        if rows.len() > self.limit {
            return Err(Error::History);
        }
        let mut upper = self.before;
        for row in rows {
            let msg = &row.message;
            let matches = match self.source {
                Source::User => msg["type"] == "user",
                Source::Automation => {
                    msg["type"] == "synthetic" && msg["metadata"]["source"] == "automation"
                }
            };
            if !matches
                || row.session != self.session
                || self.from.is_some_and(|n| row.seq < n)
                || upper.is_some_and(|n| row.seq >= n)
            {
                return Err(Error::History);
            }
            upper = Some(row.seq);
        }
        Ok(if rows.len() == self.limit {
            upper
        } else {
            None
        })
    }
}

impl<'a> Cursor<'a> {
    /// Supply the latest completed *local* summary sequence. A native
    /// provider window does not bound original task history.
    ///
    /// # Errors
    /// Rejects empty session IDs.
    pub fn new(session: &'a str, start: Option<u64>) -> Result<Self, Error> {
        if session.trim().is_empty() {
            return Err(Error::History);
        }
        Ok(Self {
            session,
            start,
            before: None,
        })
    }

    #[must_use]
    pub fn before(self) -> Option<u64> {
        self.before
    }

    /// Request one page, skipping intervening assistant responses,
    /// shell output and subagent reports.
    ///
    /// # Errors
    /// Rejects missing limits, conflicting sequences, foreign rows,
    /// unexpected sources and pages outside the requested bounds.
    pub fn page(
        self,
        limit: usize,
        mut fetch: impl FnMut(Query<'a>) -> Result<Vec<Row>, Error>,
    ) -> Result<Page<'a>, Error> {
        if limit == 0 {
            return Err(Error::Settings);
        }
        let users = Query {
            session: self.session,
            source: Source::User,
            from: self.start,
            before: self.before,
            limit,
        };
        let mut rows = fetch(users)?;
        let first = users.check(&rows)?;
        let jobs = Query {
            source: Source::Automation,
            from: first.or(self.start),
            ..users
        };
        let tasks = fetch(jobs)?;
        let floor = jobs.check(&tasks)?;
        if let Some(seq) = floor {
            rows.retain(|r| r.seq >= seq);
        }
        rows.extend(tasks);
        rows.sort_unstable_by_key(|r| r.seq);
        if rows.windows(2).any(|pair| pair[0].seq == pair[1].seq) {
            return Err(Error::History);
        }
        let next = floor.or(first).map(|n| Self {
            before: Some(n),
            ..self
        });
        Ok(Page { rows, next })
    }

    /// Grow from 8 to 128 rows per source. Reapply the host's media
    /// bounds and token accounting to the whole candidate suffix for
    /// each page. Skill declarations are excluded before rendering.
    ///
    /// # Errors
    /// Propagates paging and rendering errors. The host must enforce
    /// storage, attachment and memory budgets during each operation.
    pub fn retain(
        self,
        keep: u64,
        mut fetch: impl FnMut(Query<'a>) -> Result<Vec<Row>, Error>,
        mut render: impl FnMut(&[Row]) -> Result<Vec<Fragment>, Error>,
    ) -> Result<Vec<Value>, Error> {
        if keep == 0 {
            return Ok(Vec::new());
        }
        let mut cursor = self;
        let mut rows = Vec::new();
        let mut limit = 8;
        loop {
            let mut page = cursor.page(limit, &mut fetch)?;
            for row in &mut page.rows {
                row.message
                    .as_object_mut()
                    .ok_or(Error::History)?
                    .remove("skills");
            }
            page.rows.append(&mut rows);
            rows = page.rows;
            let values = render(&rows)?;
            let mut left = keep;
            let mut start = values.len();
            for item in values.iter().rev() {
                let Some(rest) = left.checked_sub(item.tokens) else {
                    break;
                };
                start -= 1;
                left = rest;
            }
            if let Some(next) = page.next
                && start == 0
            {
                cursor = next;
                limit = (2 * limit).min(128);
            } else {
                return Ok(values
                    .into_iter()
                    .skip(start)
                    .map(|item| item.body)
                    .collect());
            }
        }
    }
}
