//! Native read receipts that survive the loss of an interactive command.
use super::{BTreeMap, BTreeSet, Offer, Outcome, Result, Schedule, id, invalid, reserved};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};

/// Derive the same private Claude command ID as T3 from stable, unique
/// provider turn and message IDs. Use the same pair only to reconcile
/// that exact delivery. Never derive an ID from prompt text.
///
/// # Errors
/// Refuses empty, unsafe or overlong IDs.
pub fn t3_uuid(provider_turn: &str, message: &str) -> Result<String> {
    let mut hash = Sha256::new();
    hash.update(id(provider_turn)?);
    hash.update([0]);
    hash.update(id(message)?);
    let mut raw = hash.finalize();
    for index in [6, 8] {
        raw[index] = (raw[index] & 15) | 0x80;
    }
    let hex = crate::storage::hex(&raw[..16]);
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Removal<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    operation: &'a str,
    reason: &'a str,
    command_uuid: &'a str,
    session_id: Option<&'a str>,
}

fn tail(reader: &mut (impl Read + Seek), limit: usize) -> Result<(Vec<u8>, bool)> {
    if !(1..=16 * 1024 * 1024).contains(&limit) {
        return Err(invalid());
    }
    let end = reader.seek(SeekFrom::End(0)).map_err(|_| invalid())?;
    let cut = end > limit as u64;
    let size = usize::try_from(end.min(limit as u64 + 1)).map_err(|_| invalid())?;
    let mut bytes = vec![0; size];
    reader
        .seek(SeekFrom::Start(end - size as u64))
        .map_err(|_| invalid())?;
    reader.read_exact(&mut bytes).map_err(|_| invalid())?;
    if reader.seek(SeekFrom::End(0)).map_err(|_| invalid())? != end {
        return Err(invalid());
    }
    Ok((bytes, cut))
}

/// Probe the tail of the exact root transcript authorized by the host.
/// Bound the I/O time separately. Supply only persisted UUIDs and their
/// original reservations for one interrupted attempt. A missing record
/// cannot authorize redelivery. The result contains delivered draft IDs
/// in transcript order. All other offers remain held for reconciliation.
///
/// # Errors
/// Rejects invalid or stale receipts, ambiguous mappings, a read budget
/// outside 1 byte to 16 MiB, failed reads and changes in file length
/// before modifying the queue.
pub fn reconcile(
    queue: &mut Schedule,
    turn: u64,
    session: &str,
    bindings: &[(&str, Offer)],
    transcript: &mut (impl Read + Seek),
    max_bytes: usize,
) -> Result<Vec<u64>> {
    let session = id(session)?;
    if turn == 0 || bindings.len() > 4096 {
        return Err(invalid());
    }
    let mut pending = BTreeMap::new();
    let mut drafts = BTreeSet::new();
    for &(key, offer) in bindings {
        if offer.turn() != turn
            || !drafts.insert(offer.draft())
            || !reserved(queue, offer)
            || pending.insert(id(key)?, offer).is_some()
        {
            return Err(invalid());
        }
    }
    if pending.is_empty() {
        return Ok(Vec::new());
    }
    let (bytes, cut) = tail(transcript, max_bytes)?;
    let mut lines = bytes.split(|b| *b == b'\n');
    // Include one preceding byte to distinguish an exact boundary from
    // a line cut by the tail window. Never trust an unfinished final row.
    if cut {
        lines.next();
    }
    lines.next_back();
    let mut delivered = Vec::new();
    for line in lines {
        let Ok(row) = serde_json::from_slice::<Removal<'_>>(line) else {
            continue;
        };
        if row.kind == "queue-operation"
            && row.operation == "remove"
            && row.reason == "absorbed_mid_turn"
            && row.session_id.is_none_or(|found| found == session)
            && let Some(offer) = pending.remove(row.command_uuid)
        {
            queue.settle_steer(offer, Outcome::Delivered)?;
            delivered.push(offer.draft());
            if pending.is_empty() {
                break;
            }
        }
    }
    Ok(delivered)
}
