use super::{Error, Location, Request, Response, Value, acknowledged, array};
use std::num::NonZeroUsize;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Comparison {
    Working,
    Branch,
    Committed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Untracked {
    Files,
    Folders,
}

/// Optional fields are omitted on the wire. A comparison base applies to
/// the single diff request and does not change the server's saved base.
#[derive(Clone, Copy)]
pub enum View<'a> {
    Info,
    Base,
    Status,
    Branches {
        search: Option<&'a str>,
        limit: Option<NonZeroUsize>,
    },
    Diff {
        mode: Comparison,
        base: Option<&'a str>,
        context: Option<u32>,
        untracked: Option<Untracked>,
    },
}

impl View<'_> {
    /// Prepare the SDK operation and its fields. Dispatch on the selected
    /// directory with a scoped data reply, after checking access to the
    /// repository, comparison reference and any returned file contents.
    #[must_use]
    pub fn operation(self) -> (&'static str, Value) {
        let mut fields = serde_json::json!({});
        let operation = match self {
            Self::Info => "vcs.get",
            Self::Base => "vcs.base",
            Self::Status => "vcs.status",
            Self::Branches { search, limit } => {
                if let Some(term) = search {
                    fields["search"] = term.into();
                }
                if let Some(max) = limit {
                    fields["limit"] = max.get().into();
                }
                "vcs.branch.list"
            }
            Self::Diff {
                mode,
                base,
                context,
                untracked,
            } => {
                let kind = match mode {
                    Comparison::Working => "working",
                    Comparison::Branch => "branch",
                    Comparison::Committed => "committed",
                };
                fields["mode"] = kind.into();
                if let Some(reference) = base {
                    fields["base"] = reference.into();
                }
                if let Some(lines) = context {
                    fields["context"] = lines.into();
                }
                if let Some(grouping) = untracked {
                    let option = match grouping {
                        Untracked::Files => "files",
                        Untracked::Folders => "folders",
                    };
                    fields["untracked"] = option.into();
                }
                "vcs.diff"
            }
        };
        (operation, fields)
    }
}

impl Location<'_> {
    fn inspect(
        &self,
        operation: &str,
        query: Vec<(String, String)>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let request = self.request("GET", operation, &[], query, None)?;
        self.data(self.api.contract(operation)?.exchange(request, send)?)
    }

    /// Inspect version control state, preserving partial diffs, paths and
    /// provider-specific information. Never apply returned patches implicitly.
    ///
    /// # Errors
    /// Rejects stale locations and requests outside the selected schema.
    pub fn vcs(
        &self,
        view: View<'_>,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        let (operation, fields) = view.operation();
        let Value::Object(fields) = fields else {
            return Err(Error::Parameters);
        };
        let query = fields
            .into_iter()
            .map(|(key, value)| {
                let text = match value {
                    Value::String(v) => v,
                    other => other.to_string(),
                };
                (key, text)
            })
            .collect();
        self.inspect(operation, query, send)
    }

    /// Initialize the selected provider and retire this location before
    /// dispatch. Resolve the actual project again even on response loss.
    ///
    /// # Errors
    /// Rejects a missing provider, an invalid request or failed confirmation.
    pub fn init_vcs(
        &self,
        provider: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<(), Error> {
        if provider.trim().is_empty() {
            return Err(Error::Parameters);
        }
        let op = "vcs.init";
        let request = self.request(
            "POST",
            op,
            &[],
            vec![("provider".into(), provider.into())],
            None,
        )?;
        let reply = self.api.contract(op)?.exchange(request, |request| {
            self.invalidate();
            send(request)
        })?;
        acknowledged(&reply)
    }

    /// List local and remote references. No path is opened and no repository
    /// is fetched. The host controls visibility of hidden entries.
    ///
    /// # Errors
    /// Rejects mismatched scope and unsupported reference records.
    pub fn references(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.inspect("reference.list", vec![], send)
    }

    /// Read the effective feature flags in this location.
    ///
    /// # Errors
    /// Rejects malformed flags and retired locations.
    pub fn flags(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Value, Error> {
        self.inspect("experimental.flag.get", vec![], send)
    }

    /// Preserve the service's low-to-high precedence of configuration files
    /// and discovery directories. Documents may contain private data.
    ///
    /// # Errors
    /// Refuses unscoped requests, stale handles and malformed entries.
    pub fn config_entries(
        &self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Vec<Value>, Error> {
        let op = "config.get";
        let request = self.request("GET", op, &[], vec![], None)?;
        let reply = self.api.contract(op)?.exchange(request, send)?;
        self.check()?;
        array(reply)
    }
}
