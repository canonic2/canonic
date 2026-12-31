use super::{
    Actor, DISCARD, LIMITS, PREPARE, ROOT, ROUTE, digest, invalid, normalize, random, text,
    validate,
};
use crate::{
    Error, Result,
    dispatch::workflow::shared::{Entries, Shared},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::Read;

const TEN_MINUTES: u64 = 600_000;
const DAY: u64 = 86_400_000;
const CHUNK: usize = 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    owner: String,
    token_hash: String,
    meta: Value,
    expires: u64,
    completed: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Body {
    hash: String,
    bytes: usize,
    refs: u64,
}

fn key(id: &str) -> Result<String> {
    if !super::identity::pending(id) {
        return Err(invalid());
    }
    Ok(format!("{ROOT}/pending/{id}"))
}

fn body_key(id: &str) -> String {
    format!("{ROOT}/body/{id}")
}

fn part(id: &str, n: usize) -> String {
    format!("{ROOT}/chunks/{id}/{n}")
}

impl Pending {
    fn get(db: &Entries<'_>, id: &str) -> Result<Self> {
        let row: Self = db.get(&key(id)?)?.ok_or_else(invalid)?;
        if row.meta["id"] != id || row.bytes()? > LIMITS.file {
            return Err(invalid());
        }
        Ok(row)
    }
    fn bytes(&self) -> Result<u64> {
        self.meta["sizeBytes"]
            .as_u64()
            .filter(|&size| size > 0)
            .ok_or_else(invalid)
    }
    fn live(&self, now: u64) -> bool {
        now < self
            .completed
            .map_or(self.expires, |at| at.saturating_add(DAY))
    }
    fn remove(&self, db: &Entries<'_>, id: &str) -> Result<()> {
        if self.completed.is_some() {
            drop_ref(db, id)?;
        }
        db.delete(&key(id)?)?;
        Ok(())
    }
}

fn body(db: &Entries<'_>, id: &str) -> Result<Body> {
    key(id)?;
    let data: Body = db.get(&body_key(id))?.ok_or_else(invalid)?;
    if data.refs == 0 || data.bytes == 0 || data.bytes as u64 > LIMITS.file {
        return Err(invalid());
    }
    Ok(data)
}

pub(super) fn drop_ref(db: &Entries<'_>, id: &str) -> Result<()> {
    let mut data = body(db, id)?;
    data.refs -= 1;
    if data.refs == 0 {
        for n in 0..data.bytes.div_ceil(CHUNK) {
            db.delete(&part(id, n))?;
        }
        db.delete(&body_key(id))?;
    } else {
        db.set(&body_key(id), &json!(data))?;
    }
    Ok(())
}

pub(super) fn retain(
    db: &Entries<'_>,
    id: &str,
    owner: &str,
    meta: &Value,
    now: u64,
) -> Result<()> {
    let row = Pending::get(db, id)?;
    if row.completed.is_none() || !row.live(now) || row.owner != owner {
        return Err(invalid());
    }
    for field in ["name", "mimeType", "type", "sizeBytes"] {
        if row.meta[field] != meta[field] {
            return Err(invalid());
        }
    }
    let mut data = body(db, id)?;
    if data.bytes as u64 != row.bytes()? {
        return Err(invalid());
    }
    data.refs = data.refs.checked_add(1).ok_or_else(invalid)?;
    db.set(&body_key(id), &json!(data))
}

pub(super) fn bytes(db: &Entries<'_>, id: &str) -> Result<Vec<u8>> {
    let data = body(db, id)?;
    let mut result = Vec::with_capacity(data.bytes);
    for n in 0..data.bytes.div_ceil(CHUNK) {
        let chunk: String = db.get(&part(id, n))?.ok_or_else(invalid)?;
        let bytes = STANDARD.decode(chunk).map_err(|_| invalid())?;
        if bytes.len() != CHUNK.min(data.bytes - result.len()) {
            return Err(invalid());
        }
        result.extend(bytes);
    }
    if digest(&result) != data.hash {
        return Err(invalid());
    }
    Ok(result)
}

/// Issue an opaque ten-minute POST capability. Supply the public origin
/// from reviewed server configuration. Never log the resulting URL.
///
/// # Errors
/// Refuses unauthorized, invalid or oversized requests and invalid origins.
pub fn prepare(
    store: &mut Shared,
    actor: Actor<'_>,
    args: &Value,
    origin: Option<&url::Url>,
    now: u64,
) -> Result<Value> {
    let owner = actor.owner()?;
    validate(PREPARE, args)?;
    let mut meta = args["upload"].clone();
    normalize(&mut meta)?;
    let id = super::identity::fresh(None, &meta)?;
    meta["id"] = json!(id);
    let token = random()?;
    let expires = now.checked_add(TEN_MINUTES).ok_or_else(invalid)?;
    let relative = format!("{ROUTE}{id}.{token}");
    let mut result = json!({"attachmentId":id,"expiresAt":expires,"relativeUrl":relative});
    if let Some(base) = origin {
        super::client::check_origin(base)?;
        result["uploadUrl"] = json!(format!("{}{relative}", base.origin().ascii_serialization()));
    }
    let row = Pending {
        owner,
        token_hash: digest(token.as_bytes()),
        meta,
        expires,
        completed: None,
    };
    store.transaction(|db| {
        if db.get::<Value>(&key(&id)?)?.is_some() || db.get::<Value>(&body_key(&id))?.is_some() {
            return Err(invalid());
        }
        db.set(&key(&id)?, &json!(row))
    })?;
    Ok(result)
}

/// Accept the exact relative path of an authenticated POST. The URL is
/// the upload capability. Bound concurrent readers and transport deadlines
/// separately. Reads at most the declared size plus one byte outside SQLite.
/// Use the receipt time at request admission for expiry.
///
/// # Errors
/// Refuses an expired or revoked URL, wrong size, conflicting body or I/O failure.
pub fn receive(store: &mut Shared, path: &str, reader: impl Read, now: u64) -> Result<()> {
    let (id, token) = path
        .strip_prefix(ROUTE)
        .and_then(|p| p.split_once('.'))
        .filter(|(_, t)| t.len() == 64)
        .ok_or_else(invalid)?;
    let hash = digest(token.as_bytes());
    let check = |db: &Entries<'_>| {
        let row = Pending::get(db, id)?;
        if now >= row.expires || row.token_hash != hash {
            return Err(invalid());
        }
        Ok(row)
    };
    let expected = store.transaction(check)?.bytes()?;
    let mut data = Vec::with_capacity(usize::try_from(expected + 1).map_err(|_| invalid())?);
    reader
        .take(expected + 1)
        .read_to_end(&mut data)
        .map_err(|_| invalid())?;
    if data.len() as u64 != expected {
        return Err(invalid());
    }
    let incoming = Body {
        hash: digest(&data),
        bytes: data.len(),
        refs: 1,
    };
    store.transaction(|db| {
        let mut row = check(db)?;
        if row.completed.is_some() {
            let saved = body(db, id)?;
            return if saved.hash == incoming.hash && saved.bytes == incoming.bytes {
                Ok(())
            } else {
                Err(Error::Conflict(
                    "Upload already contains different bytes".into(),
                ))
            };
        }
        if row.bytes()? != expected || db.get::<Value>(&body_key(id))?.is_some() {
            return Err(invalid());
        }
        for (n, chunk) in data.chunks(CHUNK).enumerate() {
            db.set(&part(id, n), &Value::String(STANDARD.encode(chunk)))?;
        }
        db.set(&body_key(id), &json!(incoming))?;
        row.completed = Some(now);
        db.set(&key(id)?, &json!(row))
    })
}

/// Discard this caller's pending copy. Sent references survive independently.
///
/// # Errors
/// Rejects read-only or foreign callers, malformed and already retired IDs.
pub fn discard(store: &mut Shared, actor: Actor<'_>, args: &Value) -> Result<Value> {
    let owner = actor.owner()?;
    validate(DISCARD, args)?;
    let id = text(&args["attachmentId"], 256)?;
    store.transaction(|db| {
        let row = Pending::get(db, id)?;
        if row.owner != owner {
            return Err(invalid());
        }
        row.remove(db, id)?;
        Ok(json!({}))
    })
}

/// Reclaim expired URLs and pending bodies older than one day.
///
/// # Errors
/// Refuses an incomplete scan or malformed state without partial cleanup.
pub fn sweep(store: &mut Shared, now: u64, max_rows: usize) -> Result<usize> {
    store.transaction(|db| {
        let prefix = format!("{ROOT}/pending/");
        let mut count = 0;
        for name in db.keys(&prefix, max_rows)? {
            let id = name.strip_prefix(&prefix).ok_or_else(invalid)?;
            let row = Pending::get(db, id)?;
            if !row.live(now) {
                row.remove(db, id)?;
                count += 1;
            }
        }
        Ok(count)
    })
}
