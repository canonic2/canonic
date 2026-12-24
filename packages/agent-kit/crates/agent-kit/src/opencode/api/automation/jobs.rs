use super::{Api, BTreeSet, Error, Request, Response, Value, bind, confirm, exchange, id};

/// Optional server job filters. A descendant search needs the application
/// to check each child against its own session tree before acting on it.
#[derive(Clone, Copy, Default)]
pub struct Jobs<'a> {
    pub session: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub status: Option<&'a str>,
    pub descendants: bool,
}

pub struct Job<'a> {
    api: &'a Api<'a>,
    info: Value,
}

impl<'a> Jobs<'a> {
    fn pairs(&self) -> [(&'static str, Option<&'a str>); 3] {
        [
            ("sessionID", self.session),
            ("kind", self.kind),
            ("status", self.status),
        ]
    }

    /// Prepare the exact filters for an SDK job listing.
    #[must_use]
    pub fn operation(&self) -> (&'static str, Value) {
        let mut input = serde_json::json!({"descendants":self.descendants});
        for (key, value) in self.pairs() {
            if let Some(value) = value {
                input[key] = value.into();
            }
        }
        ("experimental.job.list", input)
    }

    /// Check an SDK job page, preserving all provider-specific details.
    /// For descendant searches verify lineage separately before acting.
    ///
    /// # Errors
    /// Rejects repeated IDs, wrong kinds, statuses and unrelated owners.
    pub fn check(&self, page: &Value) -> Result<(), Error> {
        let rows = page.as_array().ok_or(Error::Response)?;
        self.check_rows(rows)
    }

    fn check_rows(&self, rows: &[Value]) -> Result<(), Error> {
        let pairs = self.pairs();
        let mut seen = BTreeSet::new();
        for row in rows {
            if !seen.insert(id(row)?)
                || pairs.iter().any(|&(name, value)| {
                    !(self.descendants && name == "sessionID")
                        && value.is_some_and(|v| row[name] != v)
                })
            {
                return Err(Error::Response);
            }
        }
        Ok(())
    }

    /// Prepare a single SDK cancellation after reviewing a running job
    /// and refreshing the selected session. Reconcile the result by
    /// listing again. Completion can race with a cancellation.
    ///
    /// # Errors
    /// Requires an exact owner, a matching listing and an unchanged job.
    pub fn cancel_operation(
        &self,
        reviewed: &Value,
        fresh: &Value,
        quiet: bool,
    ) -> Result<(&'static str, Value), Error> {
        if self.descendants
            || self.session.is_none_or(|name| name.trim().is_empty())
            || reviewed["status"] != "running"
        {
            return Err(Error::Parameters);
        }
        let rows = fresh.as_array().ok_or(Error::Response)?;
        self.check_rows(rows)?;
        let key = id(reviewed)?;
        super::super::paths::append(&mut String::new(), "id", key)?;
        if !rows.contains(reviewed) {
            return Err(Error::Response);
        }
        Ok((
            "experimental.job.cancel",
            serde_json::json!({"id":key,"quiet":quiet}),
        ))
    }
}

impl<'a> Api<'a> {
    /// List background jobs and retain kind-specific progress and result data.
    ///
    /// # Errors
    /// Rejects duplicate IDs or replies inconsistent with exact filters.
    pub fn jobs(
        &'a self,
        filter: Jobs<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Job<'a>>, Error> {
        let op = "experimental.job.list";
        let mut query = vec![("descendants".into(), filter.descendants.to_string())];
        for (name, value) in filter.pairs() {
            if let Some(value) = value {
                query.push((name.into(), value.into()));
            }
        }
        let request = bind(self, op, "GET", &[], query, None)?;
        let Value::Array(rows) = exchange(self, op, request, send)? else {
            return Err(Error::Response);
        };
        filter.check_rows(&rows)?;
        Ok(rows
            .into_iter()
            .map(|info| Job { api: self, info })
            .collect())
    }
}

impl Job<'_> {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Cancel a single job. Choose quiet mode when the application owns the
    /// cancellation notice. Completion may race with cancellation.
    ///
    /// # Errors
    /// Fails on a missing acknowledgement. Refresh the list to reconcile.
    pub fn cancel(
        self,
        quiet: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.job.cancel";
        let query = vec![("quiet".into(), quiet.to_string())];
        let request = bind(
            self.api,
            op,
            "POST",
            &[("id", id(&self.info)?)],
            query,
            None,
        )?;
        confirm(self.api, op, request, send)
    }
}
