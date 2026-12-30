//! Checks shared by global services with data envelopes and empty receipts.
use super::{Api, Error, Request, Response};
use serde_json::Value;

pub(super) fn id(item: &Value) -> Result<&str, Error> {
    item["id"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or(Error::Response)
}

pub(super) fn bind(
    api: &Api<'_>,
    op: &str,
    verb: &str,
    ids: &[(&str, &str)],
    query: Vec<(String, String)>,
    body: Option<Value>,
) -> Result<Request, Error> {
    let request = api.prepare(op, ids, query, body)?;
    if request.method != verb {
        return Err(Error::Catalog);
    }
    Ok(request)
}

pub(super) fn exchange(
    api: &Api<'_>,
    op: &str,
    request: Request,
    send: impl FnOnce(Request) -> Result<Response, Error>,
) -> Result<Value, Error> {
    api.contract(op)?
        .exchange(request, send)?
        .json()?
        .as_object_mut()
        .and_then(|o| o.remove("data"))
        .ok_or(Error::Response)
}

pub(super) fn confirm(
    api: &Api<'_>,
    op: &str,
    request: Request,
    send: impl FnOnce(Request) -> Result<Response, Error>,
) -> Result<(), Error> {
    let reply = api.contract(op)?.exchange(request, send)?;
    if reply.status != 204 || reply.body.is_some() {
        return Err(Error::Response);
    }
    Ok(())
}
