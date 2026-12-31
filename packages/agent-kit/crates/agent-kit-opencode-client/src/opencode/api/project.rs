//! Project and worktree operations on a trusted server. Paths belong to the
//! server and may use a different platform's syntax. The host verifies their
//! canonical identity, filesystem boundaries and authorization before writes.
use super::{Api, Error, Location, Request, Response};
use serde_json::{Value, json};
use std::collections::BTreeSet;
mod checkout;
#[cfg(feature = "opencode-projects")]
pub mod identity;
mod vcs;
mod visibility;
#[cfg(feature = "opencode-projects")]
pub mod workspace;
pub use checkout::{Creation, Worktrees};
pub use vcs::{Comparison, Untracked, View};
pub use visibility::Visibility;

pub struct Project<'a> {
    api: &'a Api<'a>,
    id: String,
    info: Value,
}

/// A listed checkout. Keep the original directory and strategy for review.
pub struct Worktree<'a> {
    project: &'a Project<'a>,
    entry: Value,
}

fn field<'a>(value: &'a Value, key: &str) -> Result<&'a str, Error> {
    value[key]
        .as_str()
        .filter(|s| !s.is_empty() && !s.contains('\0'))
        .ok_or(Error::Response)
}

fn array(reply: Response) -> Result<Vec<Value>, Error> {
    let Some(Value::Array(items)) = reply.body else {
        return Err(Error::Response);
    };
    Ok(items)
}

fn acknowledged(reply: &Response) -> Result<(), Error> {
    if reply.status != 204 || reply.body.is_some() {
        return Err(Error::Response);
    }
    Ok(())
}

/// A read-only view of V1 migration progress. Labels and errors belong
/// to the server and may contain private project data.
pub enum Migration<'a> {
    Required,
    Running {
        label: &'a str,
        numerator: Option<f64>,
        denominator: Option<f64>,
    },
    Completed,
    Failed(&'a str),
}

impl<'a> Migration<'a> {
    /// Interpret an SDK or HTTP `experimental.migration.v1.status` reply.
    ///
    /// # Errors
    /// Rejects unknown states and malformed progress.
    pub fn inspect(data: &'a Value) -> Result<Self, Error> {
        match data["status"].as_str() {
            Some("required") => Ok(Self::Required),
            Some("completed") => Ok(Self::Completed),
            Some("running") => {
                let progress = &data["progress"];
                let amount = |key: &str| {
                    progress
                        .get(key)
                        .map(|n| n.as_f64().ok_or(Error::Response))
                        .transpose()
                };
                Ok(Self::Running {
                    label: progress["label"].as_str().ok_or(Error::Response)?,
                    numerator: amount("numerator")?,
                    denominator: amount("denominator")?,
                })
            }
            Some("error") => Ok(Self::Failed(data["error"].as_str().ok_or(Error::Response)?)),
            _ => Err(Error::Response),
        }
    }
}

impl<'a> Api<'a> {
    /// Inspect the raw server migration state. Never start a migration on read.
    ///
    /// # Errors
    /// Returns an error for a malformed progress, error or completion response.
    pub fn migration_status(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let op = "experimental.migration.v1.status";
        let request = self.prepare(op, &[], vec![], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let data = self.contract(op)?.exchange(request, send)?.json()?;
        Migration::inspect(&data)?;
        Ok(data)
    }

    /// Retrieve server projects in order, optionally including archived entries.
    ///
    /// # Errors
    /// Refuses duplicate identities, missing roots and invalid responses.
    pub fn projects(
        &'a self,
        archived: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Project<'a>>, Error> {
        let op = "project.list";
        let request = self.prepare(
            op,
            &[],
            vec![("archived".into(), archived.to_string())],
            None,
        )?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let rows = array(self.contract(op)?.exchange(request, send)?)?;
        let mut ids = BTreeSet::new();
        rows.into_iter()
            .map(|info| {
                let id = field(&info, "id")?.to_owned();
                field(&info, "canonical")?;
                if !ids.insert(id.clone()) || (!archived && info["time"].get("archived").is_some())
                {
                    return Err(Error::Response);
                }
                Ok(Project {
                    api: self,
                    id,
                    info,
                })
            })
            .collect()
    }

    /// Patch the highest-priority global document. Retire this catalog's
    /// location handles before sending, including on potential loss.
    /// Null and omitted fields remain distinct.
    ///
    /// # Errors
    /// Refuses unsupported edits or an unconfirmed write.
    pub fn patch_config(
        &self,
        patch: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "experimental.config.update";
        let request = self.prepare(op, &[], vec![], Some(patch))?;
        if request.method != "PATCH" {
            return Err(Error::Catalog);
        }
        acknowledged(&self.contract(op)?.exchange(request, |request| {
            self.invalidate_locations();
            send(request)
        })?)
    }
}

impl Project<'_> {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    #[must_use]
    pub fn info(&self) -> &Value {
        &self.info
    }

    /// Replace this snapshot with the server's acknowledged project. Review
    /// changes to the canonical root and startup command before dispatch.
    ///
    /// # Errors
    /// A lost or mismatched receipt requires rediscovery.
    pub fn update(
        mut self,
        patch: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Self, Error> {
        let op = "project.update";
        let request = self
            .api
            .prepare(op, &[("projectID", &self.id)], vec![], Some(patch))?;
        if request.method != "PATCH" {
            return Err(Error::Catalog);
        }
        let info = self.api.contract(op)?.exchange(request, send)?.json()?;
        if field(&info, "id")? != self.id {
            return Err(Error::Response);
        }
        field(&info, "canonical")?;
        self.info = info;
        Ok(self)
    }

    /// List saved worktrees for this project. Review again after a refresh.
    ///
    /// # Errors
    /// Refuses ambiguous directories or an invalid response.
    pub fn worktrees(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Worktree<'_>>, Error> {
        let op = "worktree.list";
        let request =
            self.api
                .prepare(op, &[], vec![("projectID".into(), self.id.clone())], None)?;
        if request.method != "GET" {
            return Err(Error::Catalog);
        }
        let rows = array(self.api.contract(op)?.exchange(request, send)?)?;
        checkout::check_rows(&rows)?;
        Ok(rows
            .into_iter()
            .map(|entry| Worktree {
                project: self,
                entry,
            })
            .collect())
    }

    /// Create a checkout using the server's strategy and project setup script.
    /// The directory option names a parent. Review the setup script,
    /// source, branch, parent and optional child name before dispatch.
    ///
    /// # Errors
    /// Refuses mismatched targets or unconfirmed creation. Check the server
    /// inventory after a failure before attempting another creation.
    pub fn create_worktree(
        &self,
        options: Value,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<String, Error> {
        let op = "worktree.create";
        let plan = Worktrees::bind(&self.info)?.create(options)?;
        let request = self
            .api
            .prepare(op, &[], vec![], Some(plan.input().clone()))?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        let info = self.api.contract(op)?.exchange(request, send)?.json()?;
        plan.confirm(&info)
    }

    /// Ask the server to refresh this project's saved worktrees.
    ///
    /// # Errors
    /// Refuses a missing acknowledgement.
    pub fn refresh(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "worktree.refresh";
        let request = self
            .api
            .prepare(op, &[], vec![], Some(json!({"projectID":self.id})))?;
        if request.method != "POST" {
            return Err(Error::Catalog);
        }
        acknowledged(&self.api.contract(op)?.exchange(request, send)?)
    }
}

impl Worktree<'_> {
    #[must_use]
    pub fn info(&self) -> &Value {
        &self.entry
    }

    /// Remove this listed checkout using the recorded strategy. Verify
    /// canonical paths and local changes at the server immediately before
    /// accepting deletion. The force choice must be made by the application.
    ///
    /// # Errors
    /// Rejects the canonical directory and failed acknowledgements. A lost
    /// reply is ambiguous. Refresh and list before any further changes.
    pub fn remove(
        self,
        force: bool,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        let op = "worktree.remove";
        let api = self.project.api;
        let body = Worktrees::bind(&self.project.info)?.removal(&self.entry, force)?;
        let request = api.prepare(op, &[], vec![], Some(body))?;
        if request.method != "DELETE" {
            return Err(Error::Catalog);
        }
        acknowledged(&api.contract(op)?.exchange(request, send)?)
    }
}
