use super::{Catalog, Model, Result, Value, identifier, invalid};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

/// One query for the lifetime of a native cursor chain.
#[derive(Clone, Default)]
pub struct Query {
    /// Omit to use the provider chosen by the app-server.
    pub provider: Option<String>,
    pub include_hidden: bool,
    /// Native page limit, 1 through 100. Defaults to 50.
    pub limit: Option<usize>,
}

/// A page receipt. Only a completed list can be used for selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub received: usize,
    pub available: usize,
    pub more: bool,
}

pub(in crate::codex) struct Traversal {
    catalog: Catalog,
    hidden: bool,
    limit: usize,
    cursor: Option<String>,
    seen: BTreeSet<String>,
    bytes: usize,
    scanned: usize,
    complete: bool,
}

impl Traversal {
    pub(in crate::codex) fn new(query: Query) -> Result<Self> {
        let limit = query.limit.unwrap_or(50);
        if !(1..=100).contains(&limit) {
            return Err(invalid());
        }
        if let Some(provider) = &query.provider {
            identifier(provider)?;
        }
        Ok(Self {
            catalog: Catalog {
                request: String::new(),
                provider: query.provider,
                items: Vec::new(),
                index: BTreeMap::new(),
            },
            hidden: query.include_hidden,
            limit,
            cursor: None,
            seen: BTreeSet::new(),
            bytes: 0,
            scanned: 0,
            complete: false,
        })
    }

    pub(in crate::codex) fn params(&self) -> Value {
        let mut params = json!({"includeHidden":self.hidden,"limit":self.limit});
        if let Some(id) = &self.catalog.provider {
            params["modelProvider"] = json!(id);
        }
        if let Some(cursor) = &self.cursor {
            params["cursor"] = json!(cursor);
        }
        params
    }

    pub(in crate::codex) fn bind(&mut self, request: &Value) -> Result<()> {
        super::name(&request["id"])?.clone_into(&mut self.catalog.request);
        Ok(())
    }

    pub(in crate::codex) fn catalog(&self) -> Option<&Catalog> {
        self.complete.then_some(&self.catalog)
    }

    pub(in crate::codex) fn accept(&mut self, mut result: Value) -> Result<Progress> {
        let Value::Array(rows) = result["data"].take() else {
            return Err(invalid());
        };
        let received = rows.len();
        self.scanned += received;
        if received > self.limit || self.scanned > 2048 {
            return Err(invalid());
        }
        self.cursor = match result.get("nextCursor") {
            None | Some(Value::Null) => None,
            Some(Value::String(token))
                if !token.is_empty()
                    && token.len() <= 4096
                    && self.seen.len() < 127
                    && self.seen.insert(token.clone()) =>
            {
                Some(token.clone())
            }
            _ => return Err(invalid()),
        };
        for row in rows {
            let model = Model::parse(row)?;
            self.bytes += model.bytes;
            if self.bytes > 4 * 1024 * 1024 {
                return Err(invalid());
            }
            if model.hidden() && !self.hidden {
                continue;
            }
            let index = self.catalog.len();
            if self
                .catalog
                .index
                .insert(model.id().to_owned(), index)
                .is_some()
            {
                return Err(invalid());
            }
            self.catalog.items.push(model);
        }
        self.complete = self.cursor.is_none();
        Ok(Progress {
            received,
            available: self.catalog.len(),
            more: !self.complete,
        })
    }
}
