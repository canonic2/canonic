use super::{Actor, ROOT, SEND, digest, invalid, normalize, random, text, upload, valid, validate};
use crate::{
    Error, Result,
    dispatch::{
        t3::remote::access::{Action, Modes},
        workflow::shared::{Entries, Shared},
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// Snapshot from the host's authoritative thread directory. Resolve
/// visibility first. Hold the target stable through queue admission.
pub struct Target<'a> {
    pub thread: &'a str,
    pub modes: Modes,
    pub origin: Option<&'a str>,
    pub archived: bool,
    pub native_child: bool,
}

/// A single accepted message. All attachment IDs are now thread-owned.
pub struct Message<'a> {
    pub thread: &'a str,
    pub id: &'a str,
    pub sender: Option<&'a str>,
    pub text: &'a str,
    pub attachments: Vec<Value>,
}

/// Run allocated by the host in the same transaction.
pub struct Receipt {
    pub run_id: String,
    pub status: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    thread: String,
    body: String,
    meta: Value,
}

fn key(id: &str) -> Result<String> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(invalid());
    }
    Ok(format!("{ROOT}/sent/{id}"))
}

fn stored(db: &Entries<'_>, thread: &str, id: &str) -> Result<Stored> {
    let row: Stored = db.get(&key(id)?)?.ok_or_else(invalid)?;
    if row.thread != thread || row.meta["id"] != id {
        return Err(invalid());
    }
    Ok(row)
}

/// Read bytes only after the application verifies thread visibility.
///
/// # Errors
/// Rejects missing, damaged and foreign content.
pub fn read(store: &mut Shared, thread: &str, id: &str) -> Result<Vec<u8>> {
    store.transaction(|db| {
        let row = stored(db, thread, id)?;
        upload::bytes(db, &row.body)
    })
}

/// Drop the thread's copy after the host removes its last reference.
/// A pending source or another sent copy keeps its own reference.
///
/// # Errors
/// Refuses foreign, missing or damaged records.
pub fn release(store: &mut Shared, thread: &str, id: &str) -> Result<()> {
    store.transaction(|db| {
        let row = stored(db, thread, id)?;
        upload::drop_ref(db, &row.body)?;
        db.delete(&key(id)?)?;
        Ok(())
    })
}

fn claim(
    db: &Entries<'_>,
    owner: &str,
    thread: &str,
    requested: &[Value],
    now: u64,
) -> Result<Vec<Value>> {
    let mut ids = BTreeSet::new();
    let mut out = Vec::with_capacity(requested.len());
    for input in requested {
        let id = text(&input["id"], 128)?;
        if !ids.insert(id) {
            return Err(invalid());
        }
        if !super::identity::pending(id) {
            out.push(stored(db, thread, id)?.meta);
            continue;
        }
        let mut meta = input.clone();
        normalize(&mut meta)?;
        upload::retain(db, id, owner, &meta, now)?;
        let final_id = super::identity::fresh(Some(thread), &meta)?;
        let name = key(&final_id)?;
        if db.get::<Value>(&name)?.is_some() {
            return Err(invalid());
        }
        meta["id"] = json!(final_id);
        let row = Stored {
            thread: thread.to_owned(),
            body: id.to_owned(),
            meta,
        };
        db.set(&name, &json!(row))?;
        out.push(row.meta);
    }
    Ok(out)
}

pub(super) fn receipt(thread: &str, message: &str, run: &Receipt) -> Result<Value> {
    if !valid(&run.run_id)
        || !matches!(
            run.status.as_str(),
            "preparing"
                | "queued"
                | "starting"
                | "running"
                | "waiting"
                | "completed"
                | "interrupted"
                | "failed"
                | "cancelled"
                | "rolled_back"
        )
    {
        return Err(invalid());
    }
    Ok(json!({"threadId":thread,"messageId":message,"runId":run.run_id,"status":run.status}))
}

/// Accept a message with one to eight attachments. The host callback
/// writes the run and queue entry using only the supplied transaction.
/// Perform no external effects there. A retry with the same request ID
/// reuses the receipt even after the pending source has expired.
///
/// # Errors
/// Refuses unauthorized threads, stale or mismatched references,
/// duplicate IDs, changed retries and failed queue transactions.
pub fn send(
    store: &mut Shared,
    actor: Actor<'_>,
    target: &Target<'_>,
    args: &Value,
    now: u64,
    enqueue: impl FnOnce(&Entries<'_>, Message<'_>) -> Result<Receipt>,
) -> Result<Value> {
    let owner = actor.owner()?;
    validate(SEND, args)?;
    let thread = target.thread;
    let selected = args
        .get("threadId")
        .map(|v| text(v, 1024))
        .transpose()?
        .or(actor.thread);
    if !valid(thread) || target.archived || selected != Some(thread) {
        return Err(invalid());
    }
    actor
        .scope
        .control(
            target.modes,
            target.origin,
            Action::Send {
                native_child: target.native_child,
            },
        )
        .map_err(|_| invalid())?;
    let prompt = args["message"].as_str().unwrap_or_default();
    if prompt.encode_utf16().count() > 120_000 {
        return Err(invalid());
    }
    let requested = args["attachments"].as_array().ok_or_else(invalid)?;
    let request = args
        .get("clientRequestId")
        .map(|v| text(v, 256))
        .transpose()?;
    let command = if let Some(key) = request {
        digest(json!([actor.namespace, owner, key]).to_string().as_bytes())
    } else {
        random()?
    };
    let mut identity = json!([command, thread, prompt, requested]);
    identity.sort_all_objects();
    let message_id = format!(
        "message:mcp:attachments:{}",
        digest(identity.to_string().as_bytes())
    );
    let name = format!("{ROOT}/receipts/{command}");
    store.transaction(|db| {
        if let Some(prior) = db.get::<Value>(&name)? {
            if prior["threadId"] != thread || prior["messageId"] != message_id {
                return Err(Error::Conflict(
                    "Attachment request already used for a different message".into(),
                ));
            }
            return receipt(
                thread,
                &message_id,
                &Receipt {
                    run_id: text(&prior["runId"], 1024)?.to_owned(),
                    status: text(&prior["status"], 32)?.to_owned(),
                },
            );
        }
        let attachments = claim(db, &owner, thread, requested, now)?;
        let message = Message {
            thread,
            id: &message_id,
            sender: actor.thread,
            text: prompt,
            attachments,
        };
        let reply = receipt(thread, &message_id, &enqueue(db, message)?)?;
        if request.is_some() {
            db.set(&name, &reply)?;
        }
        Ok(reply)
    })
}
