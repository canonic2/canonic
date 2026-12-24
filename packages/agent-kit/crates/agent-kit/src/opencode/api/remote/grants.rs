use super::{BTreeSet, Error, Location, Request, Response, Value, key};

/// A remote project's saved permission. Local policy and local grants
/// remain independent of this record.
pub struct Saved<'a> {
    location: Location<'a>,
    info: Value,
}

fn identity<'a>(info: &'a Value, project: &str) -> Result<&'a str, Error> {
    if key(info, "projectID")? != project {
        return Err(Error::Response);
    }
    key(info, "action")?;
    key(info, "resource")?;
    key(info, "id")
}

impl<'a> Location<'a> {
    /// Request permissions explicitly for this location's project.
    ///
    /// # Errors
    /// Refuses unrelated, duplicate, malformed or stale records.
    pub fn saved_permissions(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Saved<'a>>, Error> {
        self.check()?;
        let project = key(self.project(), "id")?;
        let op = "permission.saved.list";
        let request =
            self.api
                .prepare(op, &[], vec![("projectID".into(), project.into())], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let mut reply = self.api.contract(op)?.exchange(request, send)?.json()?;
        self.check()?;
        let Value::Array(rows) = reply["data"].take() else {
            return Err(Error::Response);
        };
        let mut ids = BTreeSet::new();
        for row in &rows {
            if !ids.insert(identity(row, project)?) {
                return Err(Error::Response);
            }
        }
        Ok(rows
            .into_iter()
            .map(|info| Saved {
                location: self.clone(),
                info,
            })
            .collect())
    }
}

impl Saved<'_> {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Update the selected grant. Review the last known version and serialize
    /// competing changes in the host. Rediscover on conflict or reply loss.
    ///
    /// # Errors
    /// Refuses unsupported edits and mismatched acknowledgements.
    pub fn update(
        mut self,
        patch: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        self.location.check()?;
        let id = key(&self.info, "id")?;
        let api = self.location.api;
        let op = "permission.saved.update";
        let expected = ["action", "resource"].map(|field| {
            patch
                .get(field)
                .and_then(Value::as_str)
                .map(|value| (field, value.to_owned()))
        });
        let request = api.prepare(op, &[("id", id)], vec![], Some(patch))?;
        if request.method != "PATCH" {
            return Err(Error::Catalog);
        }
        let mut reply = api.contract(op)?.exchange(request, send)?.json()?;
        self.location.check()?;
        let info = reply["data"].take();
        if identity(&info, key(self.location.project(), "id")?)? != id
            || expected
                .into_iter()
                .flatten()
                .any(|(field, value)| info[field] != value)
        {
            return Err(Error::Response);
        }
        self.info = info;
        Ok(self)
    }

    /// Remove this grant on the server after authorization.
    ///
    /// # Errors
    /// Requires a current location and an empty successful acknowledgement.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        self.location.check()?;
        let api = self.location.api;
        let op = "permission.saved.remove";
        let request = api.prepare(op, &[("id", key(&self.info, "id")?)], vec![], None)?;
        if request.method != "DELETE" {
            return Err(Error::Catalog);
        }
        let reply = api.contract(op)?.exchange(request, send)?;
        self.location.check()?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }
}
