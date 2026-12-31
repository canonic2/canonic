use super::{Api, BTreeSet, Error, Location, Request, Response, Value, identity};
use std::num::NonZeroUsize;

pub struct Shell<'a> {
    location: Location<'a>,
    id: String,
    info: Value,
}

/// Absolute byte offsets are server positions. Never infer them from UTF-8
/// string lengths when the underlying output may be binary.
pub struct Page {
    pub output: String,
    pub cursor: u64,
    pub size: u64,
    pub truncated: bool,
}

impl Api<'_> {
    /// Read the global shell menu. The application chooses acceptable paths.
    ///
    /// # Errors
    /// Returns an error if the service does not provide the declared array.
    pub fn shell_options(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let operation = "config.shells";
        let request = self.prepare(operation, &[], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let reply = self.contract(operation)?.exchange(request, send)?;
        let Some(Value::Array(items)) = reply.body else {
            return Err(Error::Response);
        };
        Ok(items)
    }
}

impl<'a> Location<'a> {
    fn bind_shell(&self, info: Value) -> Result<Shell<'a>, Error> {
        let id = identity(&info)?.to_owned();
        Ok(Shell {
            location: self.clone(),
            id,
            info,
        })
    }

    /// List the commands running at this location.
    ///
    /// # Errors
    /// Rejects repeated IDs and stale locations.
    pub fn shells(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Shell<'a>>, Error> {
        let operation = "shell.list";
        let request = self.request("GET", operation, &[], vec![], None)?;
        let Value::Array(rows) =
            self.data(self.api.contract(operation)?.exchange(request, send)?)?
        else {
            return Err(Error::Response);
        };
        let mut ids = BTreeSet::new();
        rows.into_iter()
            .map(|row| {
                let item = self.bind_shell(row)?;
                if !ids.insert(item.id.clone()) {
                    return Err(Error::Response);
                }
                Ok(item)
            })
            .collect()
    }

    /// Submit one reviewed shell command. This can execute arbitrary
    /// application-authorized code on the server. Never repeat a lost write.
    ///
    /// # Errors
    /// Rejects unrecognized requests, responses or locations.
    pub fn start_shell(
        &self,
        body: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Shell<'a>, Error> {
        let operation = "shell.create";
        let request = self.request("POST", operation, &[], vec![], Some(body))?;
        self.bind_shell(self.data(self.api.contract(operation)?.exchange(request, send)?)?)
    }

    /// Reopen a command by ID to check for exit, timeout or cancellation.
    ///
    /// # Errors
    /// Refuses another command's metadata.
    pub fn shell(
        &self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Shell<'a>, Error> {
        let operation = "shell.get";
        let request = self.request("GET", operation, &[("id", id)], vec![], None)?;
        let shell =
            self.bind_shell(self.data(self.api.contract(operation)?.exchange(request, send)?)?)?;
        if shell.id != id {
            return Err(Error::Response);
        }
        Ok(shell)
    }
}

impl Shell<'_> {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Read at most one page from a saved absolute byte cursor.
    ///
    /// # Errors
    /// Rejects rewinds, impossible progress and repeated nonterminal cursors.
    pub fn output(
        &self,
        offset: u64,
        limit: NonZeroUsize,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Page, Error> {
        let operation = "shell.output";
        let query = vec![
            ("cursor".into(), offset.to_string()),
            ("limit".into(), limit.to_string()),
        ];
        let request = self
            .location
            .request("GET", operation, &[("id", &self.id)], query, None)?;
        let mut data = self.location.data(
            self.location
                .api
                .contract(operation)?
                .exchange(request, send)?,
        )?;
        let cursor = data["cursor"].as_u64().ok_or(Error::Response)?;
        let size = data["size"].as_u64().ok_or(Error::Response)?;
        let truncated = data["truncated"].as_bool().ok_or(Error::Response)?;
        let Value::String(output) = data["output"].take() else {
            return Err(Error::Response);
        };
        if cursor < offset
            || cursor > size
            || (cursor == offset && (truncated || !output.is_empty()))
            || cursor - offset > u64::try_from(limit.get()).map_err(|_| Error::Parameters)?
        {
            return Err(Error::Response);
        }
        Ok(Page {
            output,
            cursor,
            size,
            truncated,
        })
    }

    /// Stop this command. A missing receipt requires reconciliation.
    ///
    /// # Errors
    /// Requires an empty successful acknowledgement and current location.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let operation = "shell.remove";
        let request =
            self.location
                .request("DELETE", operation, &[("id", &self.id)], vec![], None)?;
        let reply = self
            .location
            .api
            .contract(operation)?
            .exchange(request, send)?;
        self.location.check()?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }
}
