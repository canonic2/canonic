use super::{
    Action, Client, Operation, Response, Result, Target, Value, identifier, invalid, json, optional,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Clone, Copy)]
pub enum Detail {
    #[default]
    Full,
    ToolsAndAuthOnly,
}

#[derive(Default)]
pub struct Query {
    pub server: Option<String>,
    pub thread: Option<String>,
    pub environment: Option<String>,
    pub connector: Option<String>,
    pub detail: Detail,
    pub limit: Option<u32>,
}

impl Query {
    #[must_use]
    pub fn status(target: &Target) -> Self {
        Self {
            server: Some(target.server.clone()),
            thread: target.thread.clone(),
            environment: target.environment.clone(),
            detail: Detail::ToolsAndAuthOnly,
            ..Self::default()
        }
    }

    fn params(&self) -> Result<Value> {
        let mut params = json!({"detail": match self.detail {
            Detail::Full => "full",
            Detail::ToolsAndAuthOnly => "toolsAndAuthOnly",
        }});
        if self.environment.is_some() && (self.server.is_none() || self.thread.is_none()) {
            return Err(invalid());
        }
        for (key, id) in [
            ("serverName", &self.server),
            ("threadId", &self.thread),
            ("environmentId", &self.environment),
            ("connectorId", &self.connector),
        ] {
            if let Some(id) = id {
                params[key] = json!(identifier(id)?);
            }
        }
        if let Some(limit) = self.limit {
            if limit == 0 {
                return Err(invalid());
            }
            params["limit"] = json!(limit);
        }
        Ok(params)
    }
}

/// Private status and native capabilities, tools, resources and extensions.
pub struct Server(Value);

impl Server {
    #[must_use]
    pub fn raw(&self) -> &Value {
        &self.0
    }

    #[must_use]
    pub fn connected(&self) -> bool {
        self.0["runtimeStatus"] == "connected"
    }
}

type Key = (String, Option<String>);

pub struct Catalog {
    query: Query,
    servers: BTreeMap<Key, Server>,
}

impl Catalog {
    #[must_use]
    pub fn query(&self) -> &Query {
        &self.query
    }

    pub fn servers(&self) -> impl ExactSizeIterator<Item = &Server> {
        self.servers.values()
    }

    /// Resolve one registration. A name alone cannot disambiguate environments.
    #[must_use]
    pub fn find(&self, target: &Target) -> Option<&Server> {
        if self.query.thread != target.thread
            || (self.query.environment.is_some() && self.query.environment != target.environment)
        {
            return None;
        }
        let mut matches = self.servers.iter().filter(|((name, env), _)| {
            name == &target.server && (target.environment.is_none() || &target.environment == env)
        });
        let (_, server) = matches.next()?;
        matches.next().is_none().then_some(server)
    }
}

pub(super) struct Listing {
    catalog: Catalog,
    cursors: BTreeSet<String>,
    next: Option<String>,
    bytes: usize,
}

impl Listing {
    pub(super) fn page(&mut self, mut data: Value) -> Result<Response> {
        self.bytes += serde_json::to_vec(&data).map_err(|_| invalid())?.len();
        if self.bytes > 4 * 1024 * 1024 {
            return Err(invalid());
        }
        if !data["nextCursor"].is_null() {
            let cursor = data["nextCursor"].as_str().ok_or_else(invalid)?;
            if cursor.is_empty()
                || cursor.len() > 8192
                || self.cursors.len() >= 127
                || !self.cursors.insert(cursor.to_owned())
            {
                return Err(invalid());
            }
            self.next = Some(cursor.to_owned());
        }
        let Value::Array(rows) = data["data"].take() else {
            return Err(invalid());
        };
        let query = &self.catalog.query;
        for row in rows {
            let server = identifier(row["name"].as_str().ok_or_else(invalid)?)?;
            let env = optional(&row["environmentId"])?;
            if self.catalog.servers.len() >= 2048
                || query.server.as_deref().is_some_and(|s| s != server)
                || (query.environment.is_some() && query.environment.as_deref() != env)
                || row.get("tools").is_some_and(|v| !v.is_object())
                || ["resources", "resourceTemplates"]
                    .iter()
                    .any(|k| row.get(*k).is_some_and(|v| !v.is_array()))
            {
                return Err(invalid());
            }
            optional(&row["runtimeStatus"])?;
            optional(&row["authStatus"])?;
            let key = (server.to_owned(), env.map(str::to_owned));
            if self.catalog.servers.insert(key, Server(row)).is_some() {
                return Err(invalid());
            }
        }
        Ok(Response::Page {
            more: self.next.is_some(),
        })
    }
}

impl Client {
    /// Start a fresh server listing. No partial catalog is exposed.
    ///
    /// # Errors
    /// Rejects invalid filters and concurrent or uninitialized listings.
    pub fn list_mcp(&mut self, query: Query) -> Result<Value> {
        if self.outstanding(Operation::Mcp(Action::List)) {
            return Err(invalid());
        }
        let request = self.mcp_request(Action::List, Some(query.params()?))?;
        self.mcp.listing = Some(Listing {
            catalog: Catalog {
                query,
                servers: BTreeMap::new(),
            },
            cursors: BTreeSet::new(),
            next: None,
            bytes: 0,
        });
        Ok(request)
    }

    /// Prepare the next page with the original filters.
    ///
    /// # Errors
    /// Requires a live unconsumed cursor and a free request slot.
    pub fn more_mcp(&mut self) -> Result<Value> {
        let listing = self.mcp.listing.as_ref().ok_or_else(invalid)?;
        let mut params = listing.catalog.query.params()?;
        params["cursor"] = json!(listing.next.as_ref().ok_or_else(invalid)?);
        let request = self.mcp_request(Action::List, Some(params))?;
        self.mcp.listing.as_mut().ok_or_else(invalid)?.next = None;
        Ok(request)
    }

    /// Last complete listing until the next refresh, account change, login or reload.
    #[must_use]
    pub fn mcp_catalog(&self) -> Option<&Catalog> {
        let listing = self.mcp.listing.as_ref()?;
        (listing.next.is_none() && !self.outstanding(Operation::Mcp(Action::List)))
            .then_some(&listing.catalog)
    }
}
