//! Location-scoped artifact storage. The host authorizes publication and
//! verifies every URL returned by the service. No files are written locally.
use super::{Error, Location, Request, Response, binary::MEDIA_TYPE};
use serde_json::Value;
use std::collections::BTreeSet;

pub struct Artifact<'a> {
    location: Location<'a>,
    info: Value,
}

/// The product chooses provider, visibility and whether to bind a session.
/// Always review the content, entry point and audience before publication.
pub struct Providers<'a> {
    location: Location<'a>,
    rows: Vec<Value>,
}

fn id(item: &Value) -> Result<&str, Error> {
    item["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

fn relative(path: &str) -> bool {
    !path.contains(['\\', ':'])
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| matches!(part, "" | "." | ".."))
}

fn files(body: &Value) -> Result<(), Error> {
    let files = body["files"].as_object().ok_or(Error::Parameters)?;
    if files.keys().any(|name| !relative(name))
        || body
            .get("entry")
            .is_some_and(|value| value.as_str().is_none_or(|s| !files.contains_key(s)))
    {
        return Err(Error::Parameters);
    }
    Ok(())
}

impl<'a> Location<'a> {
    fn artifact_data(
        &self,
        op: &str,
        request: Request,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.data(self.api.contract(op)?.exchange(request, send)?)
    }

    /// Discover capabilities and supported audiences per provider.
    ///
    /// # Errors
    /// Refuses malformed or ambiguous inventories and stale handles.
    pub fn artifact_providers(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Providers<'a>, Error> {
        let op = "experimental.artifacts.providers";
        let request = self.request("GET", op, &[], vec![], None)?;
        let Value::Array(rows) = self.artifact_data(op, request, send)? else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        for row in &rows {
            if !seen.insert(id(row)?) {
                return Err(Error::Response);
            }
        }
        Ok(Providers {
            location: self.clone(),
            rows,
        })
    }

    /// List artifacts using optional exact session and provider filters.
    ///
    /// # Errors
    /// Rejects duplicate identities and replies outside the requested scope.
    pub fn artifacts(
        &self,
        session: Option<&str>,
        provider: Option<&str>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Artifact<'a>>, Error> {
        let op = "experimental.artifacts.list";
        let filters = [("sessionID", session), ("provider", provider)];
        let query = filters
            .iter()
            .filter_map(|&(k, v)| v.map(|v| (k.into(), v.into())))
            .collect();
        let request = self.request("GET", op, &[], query, None)?;
        let Value::Array(rows) = self.artifact_data(op, request, send)? else {
            return Err(Error::Response);
        };
        let mut seen = BTreeSet::new();
        for row in &rows {
            if !seen.insert(id(row)?)
                || filters
                    .iter()
                    .any(|&(k, v)| v.is_some_and(|value| row[k] != value))
            {
                return Err(Error::Response);
            }
        }
        Ok(rows
            .into_iter()
            .map(|info| Artifact {
                location: self.clone(),
                info,
            })
            .collect())
    }
}

impl<'a> Providers<'a> {
    #[must_use]
    pub fn records(&self) -> &[Value] {
        &self.rows
    }

    /// Publish an explicitly reviewed file set. The body must name both
    /// the provider and intended audience, even if a default is advertised.
    ///
    /// # Errors
    /// Rejects unsafe paths, an unlisted audience, missing approval and
    /// unrelated receipts. Never automatically retry a lost response.
    pub fn create(
        &self,
        body: Value,
        approve: impl FnOnce(&Value, &Value) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Artifact<'a>, Error> {
        self.location.check()?;
        files(&body)?;
        let provider = body["provider"].as_str().ok_or(Error::Parameters)?;
        let item = self
            .rows
            .iter()
            .find(|p| p["id"] == provider)
            .ok_or(Error::Parameters)?;
        if !item["audiences"]
            .as_array()
            .is_some_and(|values| values.contains(&body["visibility"]))
            || !approve(item, &body)
        {
            return Err(Error::Parameters);
        }
        let expected = ["provider", "visibility", "sessionID"].map(|k| (k, body[k].clone()));
        let op = "experimental.artifacts.create";
        let request = self.location.request("POST", op, &[], vec![], Some(body))?;
        let info = self.location.artifact_data(op, request, send)?;
        id(&info)?;
        if expected.iter().any(|(key, value)| info[*key] != *value) {
            return Err(Error::Response);
        }
        Ok(Artifact {
            location: self.location.clone(),
            info,
        })
    }
}

impl Artifact<'_> {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    fn verify(&self, info: &Value) -> Result<(), Error> {
        for key in ["id", "url", "provider", "visibility", "sessionID"] {
            if self.info[key] != info[key] {
                return Err(Error::Response);
            }
        }
        Ok(())
    }

    /// Inspect the source and omitted-file map before using content.
    ///
    /// # Errors
    /// Rejects changed identity, audience, location or unsafe file names.
    pub fn content(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let op = "experimental.artifacts.get";
        let request =
            self.location
                .request("GET", op, &[("artifactID", id(&self.info)?)], vec![], None)?;
        let content = self.location.artifact_data(op, request, send)?;
        self.verify(&content["info"])?;
        for key in ["files", "omitted"] {
            if content[key]
                .as_object()
                .is_none_or(|o| o.keys().any(|path| !relative(path)))
            {
                return Err(Error::Response);
            }
        }
        Ok(content)
    }

    /// Replace the complete file set after reviewing the existing audience.
    /// The server may retain the old entry point when the body omits it.
    ///
    /// # Errors
    /// Refuses a session change, unapproved replacement or changed URL.
    pub fn replace(
        mut self,
        body: Value,
        approve: impl FnOnce(&Value, &Value) -> bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        self.location.check()?;
        files(&body)?;
        if body
            .get("sessionID")
            .is_some_and(|v| *v != self.info["sessionID"])
            || !approve(&self.info, &body)
        {
            return Err(Error::Parameters);
        }
        let op = "experimental.artifacts.update";
        let request = self.location.request(
            "PATCH",
            op,
            &[("artifactID", id(&self.info)?)],
            vec![],
            Some(body),
        )?;
        let info = self.location.artifact_data(op, request, send)?;
        self.verify(&info)?;
        self.info = info;
        Ok(self)
    }

    /// Prepare a bounded transport read of a relative path. Treat active
    /// content as untrusted and isolate it from the application's origin.
    ///
    /// # Errors
    /// Refuses an invalid path or missing binary response.
    pub fn view(&self, path: &str) -> Result<Request, Error> {
        let op = "experimental.artifacts.view";
        let request = self.location.request(
            "GET",
            op,
            &[("artifactID", id(&self.info)?), ("*", path)],
            vec![],
            None,
        )?;
        if !self.location.api.operations[op].definition["responses"]["200"]["content"][MEDIA_TYPE]
            .is_object()
        {
            return Err(Error::Catalog);
        }
        Ok(request)
    }

    /// Delete only the selected artifact after host authorization.
    ///
    /// # Errors
    /// Refuses a stale scope or an unconfirmed removal.
    pub fn remove(
        self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.artifacts.delete";
        let request = self.location.request(
            "DELETE",
            op,
            &[("artifactID", id(&self.info)?)],
            vec![],
            None,
        )?;
        let reply = self.location.api.contract(op)?.exchange(request, send)?;
        self.location.check()?;
        if reply.status != 204 || reply.body.is_some() {
            return Err(Error::Response);
        }
        Ok(())
    }
}
