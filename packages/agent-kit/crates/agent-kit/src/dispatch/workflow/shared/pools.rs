//! Durable concurrency reservations. The host supplies a unique operation
//! key and one request for every place to be acquired together.
use super::{Connection, Result, Shared, conflict, database, params, valid};
use rusqlite::OptionalExtension;
use std::collections::BTreeMap;

pub(super) const SCHEMA: &str = "
    CREATE TABLE requests (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        operation TEXT NOT NULL UNIQUE,
        revision INTEGER NOT NULL DEFAULT 0,
        status TEXT NOT NULL DEFAULT 'queued' CHECK(status IN ('queued','held','paused')),
        priority INTEGER NOT NULL DEFAULT 1 CHECK(priority IN (0,1))
    ) STRICT;
    CREATE TABLE places (
        request INTEGER NOT NULL REFERENCES requests(id) ON DELETE CASCADE,
        pool TEXT NOT NULL,
        capacity INTEGER NOT NULL CHECK(capacity > 0),
        PRIMARY KEY (request,pool)
    ) STRICT;
    CREATE INDEX by_pool ON places(pool,request);";

/// A pool name can be shared by workflows, versions and individual steps.
pub struct Pool<'a> {
    pub name: &'a str,
    pub limit: u32,
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Admission {
    Queued,
    Held,
    Paused,
}

/// Proof of the exact admission state that a worker observed.
#[derive(PartialEq, Eq)]
pub struct Ticket {
    owner: String,
    operation: String,
    id: i64,
    revision: i64,
    admission: Admission,
}

impl Ticket {
    #[must_use]
    pub fn admission(&self) -> Admission {
        self.admission
    }

    #[must_use]
    pub fn operation(&self) -> &str {
        &self.operation
    }

    fn verify(&self, db: &Connection, owner: &str) -> Result<()> {
        if &lookup(db, owner, &self.operation)?.ok_or_else(conflict)? != self {
            return Err(conflict());
        }
        Ok(())
    }
}

fn lookup(db: &Connection, owner: &str, operation: &str) -> Result<Option<Ticket>> {
    let row: Option<(i64, i64, String)> = db
        .query_row(
            "SELECT id,revision,status FROM requests WHERE operation=?1",
            [operation],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(database)?;
    let Some((id, revision, status)) = row else {
        return Ok(None);
    };
    let admission = match status.as_str() {
        "queued" => Admission::Queued,
        "held" => Admission::Held,
        "paused" => Admission::Paused,
        _ => return Err(conflict()),
    };
    Ok(Some(Ticket {
        owner: owner.into(),
        operation: operation.into(),
        id,
        revision,
        admission,
    }))
}

fn places(db: &Connection, id: i64) -> Result<BTreeMap<String, u32>> {
    let mut query = db
        .prepare("SELECT pool,capacity FROM places WHERE request=?1")
        .map_err(database)?;
    let rows = query
        .query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(database)?;
    let pools = rows
        .collect::<rusqlite::Result<BTreeMap<String, u32>>>()
        .map_err(database)?;
    if pools.is_empty() {
        return Err(conflict());
    }
    Ok(pools)
}

fn available(db: &Connection, id: i64) -> Result<bool> {
    let mut check = db
        .prepare(
            "SELECT
           count(*) FILTER (WHERE other.status='held'),
           min(p.capacity) FILTER (WHERE other.status='held'),
           count(*) FILTER (WHERE other.status='queued' AND
                           (other.priority,other.id) < (me.priority,me.id))
         FROM places p JOIN requests other ON other.id=p.request
         JOIN requests me ON me.id=?1 WHERE p.pool=?2",
        )
        .map_err(database)?;
    for (name, limit) in places(db, id)? {
        let (used, smallest, ahead): (i64, Option<u32>, i64) = check
            .query_row(params![id, name], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(database)?;
        if ahead > 0 || used >= i64::from(limit.min(smallest.unwrap_or(limit))) {
            return Ok(false);
        }
    }
    Ok(true)
}

impl Shared {
    /// Enqueue a single operation for all listed pools. A retry with identical
    /// places returns the existing ticket, including a held or paused ticket.
    /// Reconcile a recovered holder before running any work.
    ///
    /// # Errors
    /// Refuses a missing or repeated pool, more than 64 pools, zero capacity,
    /// a changed selection for an existing key or storage failures.
    pub fn enqueue(&mut self, operation: &str, pools: &[Pool<'_>]) -> Result<Ticket> {
        if !valid(operation) || pools.is_empty() || pools.len() > 64 {
            return Err(conflict());
        }
        let mut selection = BTreeMap::new();
        for pool in pools {
            if !valid(pool.name)
                || pool.limit == 0
                || selection.insert(pool.name.to_owned(), pool.limit).is_some()
            {
                return Err(conflict());
            }
        }
        self.write(|db, owner| {
            if let Some(ticket) = lookup(db, owner, operation)? {
                if places(db, ticket.id)? != selection {
                    return Err(conflict());
                }
                return Ok(ticket);
            }
            db.execute("INSERT INTO requests (operation) VALUES (?1)", [operation])
                .map_err(database)?;
            let id = db.last_insert_rowid();
            let mut insert = db
                .prepare("INSERT INTO places VALUES (?1, ?2, ?3)")
                .map_err(database)?;
            for (pool, limit) in selection {
                insert.execute(params![id, pool, limit]).map_err(database)?;
            }
            lookup(db, owner, operation)?.ok_or_else(conflict)
        })
    }

    /// Inspect a previously submitted operation without creating another.
    ///
    /// # Errors
    /// Propagates database and identity failures.
    pub fn ticket(&mut self, operation: &str) -> Result<Option<Ticket>> {
        self.write(|db, owner| lookup(db, owner, operation))
    }

    /// Take all requested places in one commit. A queued ticket retains its
    /// position on `None`. Only the worker that wins this transition may
    /// start new work, subject to a separate claim on the run.
    ///
    /// # Errors
    /// Rejects stale tickets, other owners and tickets outside the queue.
    pub fn acquire(&mut self, ticket: &Ticket) -> Result<Option<Ticket>> {
        if ticket.admission != Admission::Queued {
            return Err(conflict());
        }
        self.write(|db, owner| {
            ticket.verify(db, owner)?;
            if !available(db, ticket.id)? {
                return Ok(None);
            }
            db.execute(
                "UPDATE requests SET status='held',revision=revision+1 WHERE id=?1",
                [ticket.id],
            )
            .map_err(database)?;
            let held = lookup(db, owner, &ticket.operation)?.ok_or_else(conflict)?;
            Ok(Some(held))
        })
    }

    /// Give up all held places, retaining the exact request for resumption.
    ///
    /// # Errors
    /// Rejects a stale, foreign or non-held ticket and database failures.
    pub fn pause(&mut self, ticket: &Ticket) -> Result<Ticket> {
        self.transition(ticket, Admission::Held, "paused")
    }

    /// Requeue ahead of new requests. Call acquire to regain all places.
    ///
    /// # Errors
    /// Rejects a stale, foreign or non-paused ticket and database failures.
    pub fn resume(&mut self, ticket: &Ticket) -> Result<Ticket> {
        self.transition(ticket, Admission::Paused, "queued")
    }

    fn transition(&mut self, ticket: &Ticket, from: Admission, status: &str) -> Result<Ticket> {
        if ticket.admission != from {
            return Err(conflict());
        }
        self.write(|db, owner| {
            ticket.verify(db, owner)?;
            db.execute(
                "UPDATE requests SET status=?1,priority=0,revision=revision+1 WHERE id=?2",
                params![status, ticket.id],
            )
            .map_err(database)?;
            lookup(db, owner, &ticket.operation)?.ok_or_else(conflict)
        })
    }

    /// Cancel a request or release every held place once the operation ends.
    /// This deletes its queue record. Never reuse operation keys.
    ///
    /// # Errors
    /// Rejects stale and foreign tickets and database failures.
    pub fn release(&mut self, ticket: &Ticket) -> Result<()> {
        self.write(|db, owner| {
            ticket.verify(db, owner)?;
            db.execute("DELETE FROM requests WHERE id=?1", [ticket.id])
                .map_err(database)?;
            Ok(())
        })
    }
}
