//! Browse current session assets. Rebuild the traversal after a revert,
//! reconnect or any asset change. Keep blob snapshots separate from paths.
use super::super::{events::Event, schema::Contract, segment};
use super::{Error, Request, Response, Session, Value, browse::include};
use serde_json::json;
use std::collections::BTreeSet;

#[derive(Default)]
pub struct Assets<'a> {
    pub types: &'a [&'a str],
    pub source: Option<&'a str>,
    pub message: Option<&'a str>,
    pub order: Option<&'a str>,
    pub limit: Option<usize>,
    pub distinct: bool,
    pub counts: bool,
}

pub struct Gallery<'a> {
    contract: Contract<'a>,
    first: Request,
    listing: AssetList<'a>,
}

/// An ordered traversal bound to one session. Use one request at a time.
pub struct AssetList<'a> {
    session: &'a str,
    filter: Assets<'a>,
    input: Value,
    remaining: usize,
    seen: BTreeSet<String>,
    ids: BTreeSet<String>,
    keys: BTreeSet<String>,
    retired: bool,
}

pub struct AssetPage {
    pub assets: Vec<Value>,
    pub counts: Option<Value>,
}

impl<'a> Assets<'a> {
    /// Bind an SDK asset filter to one session and page budget.
    ///
    /// # Errors
    /// Rejects invalid identifiers, limits, filter values or order.
    pub fn start(self, session: &'a str, budget: usize) -> Result<AssetList<'a>, Error> {
        if !session.starts_with("ses")
            || !segment(session)
            || self.limit == Some(0)
            || budget == 0
            || self
                .types
                .iter()
                .any(|kind| !matches!(*kind, "image" | "video" | "audio" | "document"))
            || !matches!(self.order, None | Some("asc" | "desc"))
            || !matches!(
                self.source,
                None | Some("user" | "tool" | "generated" | "reply" | "written")
            )
            || self.message.is_some_and(|id| !segment(id))
        {
            return Err(Error::Parameters);
        }
        let mut input = json!({"sessionID":session,"counts":self.counts,"distinct":self.distinct});
        if !self.types.is_empty() {
            input["type"] = json!(self.types);
        }
        for (name, value) in [
            ("messageID", self.message),
            ("source", self.source),
            ("order", self.order),
        ] {
            if let Some(v) = value {
                input[name] = v.into();
            }
        }
        if let Some(limit) = self.limit {
            input["limit"] = limit.into();
        }
        Ok(AssetList {
            session,
            filter: self,
            input,
            remaining: budget,
            seen: BTreeSet::new(),
            ids: BTreeSet::new(),
            keys: BTreeSet::new(),
            retired: false,
        })
    }
}

impl Session<'_> {
    /// Select assets with an explicit page budget and optional per-type totals.
    ///
    /// # Errors
    /// Rejects zero limits, unavailable operations or invalid schemas.
    pub fn assets<'a>(&'a self, filter: Assets<'a>, budget: usize) -> Result<Gallery<'a>, Error> {
        let mut query = Vec::new();
        for kind in filter.types {
            include(&mut query, "type", Some(*kind));
        }
        include(&mut query, "source", filter.source);
        include(&mut query, "messageID", filter.message);
        include(&mut query, "order", filter.order);
        include(&mut query, "limit", filter.limit);
        include(&mut query, "distinct", Some(filter.distinct));
        include(&mut query, "counts", Some(filter.counts));
        let op = "experimental.session.asset";
        let listing = filter.start(self.id(), budget)?;
        let first = self
            .api
            .prepare(op, &[("sessionID", self.id())], query, None)?;
        if first.method != "GET" {
            return Err(Error::Catalog);
        }
        Ok(Gallery {
            contract: self.api.contract(op)?,
            first,
            listing,
        })
    }
}

impl Gallery<'_> {
    /// Stop paging after a matching change or a revert.
    pub fn observe(&mut self, event: &Event) -> bool {
        self.listing.observe(event)
    }

    /// Validate one HTTP page using the same rules as the SDK.
    ///
    /// # Errors
    /// Transport, schema and validation failures end paging.
    pub fn next(
        &mut self,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<Option<AssetPage>, Error> {
        let Some(input) = self.listing.input()? else {
            return Ok(None);
        };
        let mut query = self.first.query.clone();
        include(&mut query, "cursor", input["cursor"].as_str());
        let request = Request {
            method: "GET",
            path: self.first.path.clone(),
            query,
            body: None,
        };
        let result = self
            .contract
            .exchange(request, send)
            .and_then(Response::json);
        match result {
            Ok(data) => self.listing.accept(data).map(Some),
            Err(error) => {
                self.listing.retired = true;
                Err(error)
            }
        }
    }
}

impl AssetList<'_> {
    /// Stop paging after a matching change or a revert. Return whether the
    /// caller should reopen. Feed only the current server's events.
    pub fn observe(&mut self, event: &Event) -> bool {
        if event.kind() == "server.connected"
            || matches!(
                event.kind(),
                "session.asset.added"
                    | "session.asset.updated"
                    | "session.asset.removed"
                    | "session.revert.staged"
                    | "session.revert.cleared"
                    | "session.revert.committed"
            ) && event.raw()["data"]["sessionID"]
                .as_str()
                .is_none_or(|id| id == self.session)
        {
            self.retired = true;
            return true;
        }
        false
    }

    /// Input for `experimental.session.asset`. A finished or retired
    /// traversal has no next request. Discard the list after a lost reply.
    ///
    /// # Errors
    /// Refuses to read past the page budget.
    pub fn input(&self) -> Result<Option<&Value>, Error> {
        if self.retired {
            return Ok(None);
        }
        if self.remaining == 0 {
            return Err(Error::Response);
        }
        Ok(Some(&self.input))
    }

    /// Accept the next SDK result, preserving metadata and per-type
    /// totals. A returned path never grants permission to read it.
    ///
    /// # Errors
    /// Refuses a stale traversal or an unrelated or repeated row or cursor.
    pub fn accept(&mut self, mut data: Value) -> Result<AssetPage, Error> {
        if self.input()?.is_none() {
            return Err(Error::Parameters);
        }
        self.retired = true;
        self.remaining -= 1;
        let object = data.as_object_mut().ok_or(Error::Response)?;
        let Some(Value::Array(assets)) = object.remove("data") else {
            return Err(Error::Response);
        };
        let counts = object.remove("counts").filter(|v| !v.is_null());
        let cursors = object
            .get("cursor")
            .and_then(Value::as_object)
            .ok_or(Error::Response)?;
        let next = cursors.get("next").filter(|v| !v.is_null());
        if let Some(value) = next {
            let cursor = value
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 65536)
                .ok_or(Error::Response)?;
            if !self.seen.insert(cursor.to_owned()) {
                return Err(Error::Response);
            }
            self.input["cursor"] = cursor.into();
        }
        if self.filter.limit.is_some_and(|n| assets.len() > n)
            || self.filter.counts && counts.is_none()
            || counts.as_ref().is_some_and(|v| {
                v.as_object()
                    .is_none_or(|map| map.values().any(|n| !n.is_u64()))
            })
        {
            return Err(Error::Response);
        }
        for asset in &assets {
            let id = asset["id"].as_str().ok_or(Error::Response)?;
            let key = asset["key"].as_str().ok_or(Error::Response)?;
            let kind = asset["type"].as_str().ok_or(Error::Response)?;
            if !matches!(kind, "image" | "video" | "audio" | "document")
                || asset["sessionID"] != self.session
                || id.is_empty()
                || key.is_empty()
                || self.filter.message.is_some_and(|m| asset["messageID"] != m)
                || self.filter.source.is_some_and(|s| asset["source"] != s)
                || (!self.filter.types.is_empty() && !self.filter.types.contains(&kind))
                || !self.ids.insert(id.to_owned())
                || (self.filter.distinct && !self.keys.insert(key.to_owned()))
            {
                return Err(Error::Response);
            }
        }
        self.retired = next.is_none();
        Ok(AssetPage { assets, counts })
    }
}
