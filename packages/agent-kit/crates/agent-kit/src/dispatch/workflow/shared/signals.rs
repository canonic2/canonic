//! Durable inboxes for host-approved data signals. Neither a delivery nor
//! a broadcast can approve a step or advance a run by itself.
use super::{Result, Shared, Value, conflict, database, decode, encode, params, storage, valid};
use crate::dispatch::workflow::{Kind, Run, Status, Store};
use rusqlite::OptionalExtension;

pub(super) mod mailbox;

pub(super) const SCHEMA: &str = "
    CREATE TABLE listeners (
        workflow TEXT NOT NULL, delivery TEXT NOT NULL, step TEXT NOT NULL,
        revision INTEGER NOT NULL, channel TEXT, message BLOB,
        UNIQUE(workflow,delivery)
    ) STRICT;
    CREATE INDEX channels ON listeners(channel,workflow) WHERE message IS NULL;
    CREATE TABLE posts (
        sequence INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE, workflow TEXT NOT NULL,
        delivery TEXT NOT NULL, target TEXT NOT NULL,
        expires INTEGER NOT NULL, message BLOB NOT NULL,
        assigned INTEGER NOT NULL DEFAULT 0 CHECK(assigned IN (0,1))
    ) STRICT;
    CREATE INDEX buffered ON posts(workflow,delivery,target,sequence) WHERE assigned=0;
    CREATE INDEX expiry ON posts(expires);";

/// Address one signal step or the next listener in a named channel.
#[derive(Clone, Copy)]
pub enum Address<'a> {
    Wait {
        workflow: &'a str,
        key: &'a str,
        step: &'a str,
    },
    Channel {
        workflow: &'a str,
        channel: &'a str,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    Buffered,
    Assigned,
}

fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(|_| conflict())
}

fn waiting<'a>(run: &'a Run, channel: Option<&str>) -> Result<&'a str> {
    let step = run.current().ok_or_else(conflict)?;
    if run.status != Status::Waiting
        || !matches!(step.kind, Kind::Signal | Kind::TimedInbox(_))
        || channel.is_some_and(|name| !valid(name))
    {
        return Err(conflict());
    }
    Ok(&step.name)
}

impl Shared {
    /// Subscribe an exact outstanding signal step and return its reserved
    /// value, if any. Reopen with the same channel to recover after restart.
    /// Validate it before calling [`Store::signal`] for a plain signal or
    /// [`Self::settle`] for a timed inbox.
    ///
    /// # Errors
    /// Rejects a stale, foreign or non-signal wait, a changed channel, clock
    /// overflow or storage failure.
    pub fn listen(
        &mut self,
        run: &Run,
        channel: Option<&str>,
        now_ms: u64,
    ) -> Result<Option<Value>> {
        let step = waiting(run, channel)?;
        let name = &run.definition.name;
        let key = &run.key;
        let revision = integer(run.revision)?;
        let now_ms = integer(now_ms)?;
        let _guard = mailbox::current(self, run)?;
        self.write(|db, _| {
            db.execute(
                "DELETE FROM listeners WHERE workflow=?1 AND delivery=?2 AND revision<?3",
                params![name, key, revision],
            ).map_err(database)?;
            let changed = db.execute(
                "INSERT INTO listeners(workflow,delivery,step,revision,channel)
                 VALUES (?1,?2,?3,?4,?5) ON CONFLICT(workflow,delivery) DO NOTHING",
                params![name, key, step, revision, channel],
            ).map_err(database)?;
            if changed == 0 {
                let saved: Option<Vec<u8>> = db.query_row(
                    "SELECT message FROM listeners
                     WHERE workflow=?1 AND delivery=?2 AND step=?3 AND revision=?4 AND channel IS ?5",
                    params![name, key, step, revision, channel],
                    |row| row.get(0),
                ).map_err(database)?;
                if let Some(bytes) = saved {
                    return decode(&bytes).map(Some);
                }
            }
            let Some(post) = mailbox::oldest(db, run, channel, 0, now_ms)? else {
                return Ok(None);
            };
            let (sequence, bytes) = (post.sequence, post.bytes);
            db.execute("UPDATE posts SET assigned=1 WHERE sequence=?1", [sequence])
                .map_err(database)?;
            db.execute("UPDATE listeners SET message=?3 WHERE workflow=?1 AND delivery=?2",
                params![name,key,bytes]).map_err(database)?;
            decode(&bytes).map(Some)
        })
    }

    /// Settle a registered timed inbox with the exact reviewed message,
    /// or pass `None` to expire a still-empty inbox. Even a late message
    /// wins if reserved before the expiry check. A timeout removes the
    /// listener before publishing the run. If publication fails, reload
    /// the run and listen again. Retire a consumed message separately.
    ///
    /// # Errors
    /// Rejects stale receipts, absent registrations, changed payloads,
    /// early expiry, reserved messages during expiry and storage failures.
    pub fn settle(
        &mut self,
        run: &Run,
        name: &str,
        reviewed: Option<&Value>,
        now_ms: u64,
    ) -> Result<Run> {
        let store = Store {
            root: self.store.root.clone(),
        };
        store.update(run, |r| {
            if !matches!(r.wait_kind(name)?, Kind::TimedInbox(_)) {
                return Err(conflict());
            }
            if let Some(value) = reviewed {
                r.deliver(value.clone(), now_ms)?;
            } else {
                r.expire(now_ms)?;
            }
            self.write(|db, _| {
                let revision = integer(run.revision)?;
                let address = params![run.definition.name, run.key, name, revision];
                if let Some(expected) = reviewed {
                    let saved: Option<Vec<u8>> = db.query_row(
                        "SELECT message FROM listeners
                         WHERE workflow=?1 AND delivery=?2 AND step=?3 AND revision=?4",
                        address,
                        |row| row.get::<_, Option<Vec<u8>>>(0),
                    ).optional().map_err(database)?.flatten();
                    if &decode::<Value>(&saved.ok_or_else(conflict)?)? != expected {
                        return Err(conflict());
                    }
                } else if db.execute(
                    "DELETE FROM listeners
                     WHERE workflow=?1 AND delivery=?2 AND step=?3 AND revision=?4 AND message IS NULL",
                    address,
                ).map_err(database)? != 1 {
                    return Err(conflict());
                }
                Ok(())
            })
        })
    }

    /// Drop the subscription and reserved value after the run advances or
    /// is cancelled. A newer wait on the same run cannot be affected.
    ///
    /// # Errors
    /// Rejects a foreign or uncommitted run or database failure.
    pub fn retire_listener(&mut self, run: &Run) -> Result<bool> {
        let name = &run.definition.name;
        let revision = integer(run.revision)?;
        if &self.store.load(name, &run.key)? != run {
            return Err(conflict());
        }
        self.write(|db, _| {
            Ok(db
                .execute(
                    "DELETE FROM listeners WHERE workflow=?1 AND delivery=?2 AND revision<?3",
                    params![name, run.key, revision],
                )
                .map_err(database)?
                > 0)
        })
    }

    /// Route to one open listener or buffer until the supplied absolute
    /// expiration. Use a unique delivery ID. Retries must be identical.
    /// Expiration limits buffering and deduplication, never human input.
    ///
    /// # Errors
    /// Rejects empty identifiers, conflicting retries, expired deliveries,
    /// invalid data and storage failures.
    pub fn post(
        &mut self,
        id: &str,
        address: Address<'_>,
        value: &Value,
        expires_ms: u64,
        now_ms: u64,
    ) -> Result<Delivery> {
        let (name, key, target) = match address {
            Address::Wait {
                workflow,
                key,
                step,
            } if valid(key) => (workflow, key, step),
            Address::Channel { workflow, channel } => (workflow, "", channel),
            Address::Wait { .. } => return Err(conflict()),
        };
        if !valid(id) || !valid(name) || !valid(target) || expires_ms <= now_ms {
            return Err(conflict());
        }
        let expires_ms = integer(expires_ms)?;
        let bytes = encode(value)?;
        self.write(|db, _| {
            let inserted = db
                .execute(
                    "INSERT INTO posts(id,workflow,delivery,target,expires,message)
                 VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO NOTHING",
                    params![id, name, key, target, expires_ms, bytes],
                )
                .map_err(database)?;
            if inserted == 0 {
                let assigned: bool = db
                    .query_row(
                        "SELECT assigned FROM posts WHERE id=?1 AND workflow=?2 AND delivery=?3
                     AND target=?4 AND expires=?5 AND message=?6",
                        params![id, name, key, target, expires_ms, bytes],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(database)?
                    .ok_or_else(conflict)?;
                return Ok(if assigned {
                    Delivery::Assigned
                } else {
                    Delivery::Buffered
                });
            }
            let changed = db
                .execute(
                    "UPDATE listeners SET message=?4 WHERE rowid=(
                   SELECT rowid FROM listeners WHERE workflow=?1 AND message IS NULL AND
                   ((?2='' AND channel=?3) OR (delivery=?2 AND step=?3)) ORDER BY rowid LIMIT 1)",
                    params![name, key, target, bytes],
                )
                .map_err(database)?;
            if changed == 0 {
                return Ok(Delivery::Buffered);
            }
            db.execute("UPDATE posts SET assigned=1 WHERE id=?1", [id])
                .map_err(database)?;
            Ok(Delivery::Assigned)
        })
    }

    /// Assign only to currently subscribed, unfilled waits. No buffering.
    /// Limit one batch to 4,096 listeners and the single-value byte budget.
    ///
    /// # Errors
    /// Refuses invalid names, oversized batches and storage failures.
    pub fn broadcast(
        &mut self,
        workflow: Option<&str>,
        channel: &str,
        value: &Value,
    ) -> Result<usize> {
        if !valid(channel) || workflow.is_some_and(|name| !valid(name)) {
            return Err(conflict());
        }
        let bytes = encode(value)?;
        let max = (storage::LIMIT / bytes.len() as u64).min(4096);
        let limit = integer(max + 1)?;
        self.write(|db, _| {
            let count = db
                .execute(
                    "UPDATE listeners SET message=?3 WHERE rowid IN (
                   SELECT rowid FROM listeners WHERE channel=?2 AND message IS NULL
                   AND (?1 IS NULL OR workflow=?1) LIMIT ?4)",
                    params![workflow, channel, bytes, limit],
                )
                .map_err(database)?;
            if count as u64 > max {
                return Err(conflict());
            }
            Ok(count)
        })
    }

    /// Delete at most `limit` expired buffers and delivery IDs in one pass.
    /// An assigned message remains with its listener until retirement.
    ///
    /// # Errors
    /// Propagates clock overflow and database failures.
    pub fn prune_posts(&mut self, now_ms: u64, limit: u32) -> Result<usize> {
        let now_ms = integer(now_ms)?;
        self.write(|db, _| {
            db.execute(
                "DELETE FROM posts WHERE sequence IN (
                  SELECT sequence FROM posts WHERE expires<=?1 ORDER BY expires LIMIT ?2)",
                params![now_ms, limit],
            )
            .map_err(database)
        })
    }
}
