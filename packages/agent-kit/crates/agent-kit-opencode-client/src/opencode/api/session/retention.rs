//! Local, newest-first message pages. Keep one cache per authorized
//! server, tenant and account. Drop it on disconnect or authority change.
use super::super::{MessagePages, segment};
use super::{Api, Error, Request, Response, operation};
use serde_json::Value;
use std::collections::{BTreeMap, btree_map::Entry};
use std::num::NonZeroUsize;

pub struct Cache<'a> {
    api: &'a Api<'a>,
    limit: NonZeroUsize,
    pages: BTreeMap<String, Vec<Value>>,
}

impl<'a> Cache<'a> {
    #[must_use]
    pub fn new(api: &'a Api<'a>, limit: NonZeroUsize) -> Self {
        Self {
            api,
            limit,
            pages: BTreeMap::new(),
        }
    }

    /// Call only for an authorized session. Hits reuse the last successful
    /// read without contacting the server. Bound response bytes in `send`.
    ///
    /// # Errors
    /// Returns request, transport and page errors without caching failures.
    pub fn newest(
        &mut self,
        id: &str,
        send: impl FnOnce(Request) -> Result<Response, Error>,
    ) -> Result<&[Value], Error> {
        if !valid(id) {
            return Err(Error::Parameters);
        }
        match self.pages.entry(id.into()) {
            Entry::Occupied(entry) => Ok(entry.into_mut()),
            Entry::Vacant(entry) => {
                let request = self.api.prepare(
                    "session.message.list",
                    &[("sessionID", id)],
                    vec![
                        ("order".into(), "desc".into()),
                        ("limit".into(), self.limit.to_string()),
                    ],
                    None,
                )?;
                let page = send(operation(request, "GET")?)?.json()?;
                let rows = MessagePages::newest(id, self.limit.get(), page)?;
                Ok(entry.insert(rows))
            }
        }
    }

    /// Invalidate on message changes. A subsequent read reloads the page.
    pub fn discard(&mut self, id: &str) {
        self.pages.remove(id);
    }

    /// Keep the pages selected by the host. This never changes server state.
    /// The callback sees only the session ID and its current local page.
    pub fn retain(&mut self, mut keep: impl FnMut(&str, &[Value]) -> bool) {
        self.pages.retain(|id, page| keep(id, page));
    }
}

fn valid(id: &str) -> bool {
    id.starts_with("ses") && segment(id)
}
