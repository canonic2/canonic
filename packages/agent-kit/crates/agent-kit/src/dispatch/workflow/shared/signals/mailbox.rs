//! Review buffered signals before assignment. Dropping a candidate skips
//! it only for this scan. No SQLite transaction spans application review.
use super::{
    Kind, Result, Run, Shared, Store, Value, conflict, database, decode, integer, params, storage,
    waiting,
};
use rusqlite::{Connection, OptionalExtension};

pub(super) struct Post {
    pub(super) sequence: i64,
    pub(super) bytes: Vec<u8>,
    id: String,
    direct: bool,
}

// Seek to the first live entry in each indexed address. Fetch a payload
// only for the earlier sequence, within the same SQLite snapshot.
pub(super) fn oldest(
    db: &Connection,
    run: &Run,
    channel: Option<&str>,
    after: i64,
    now: i64,
) -> Result<Option<Post>> {
    let step = run.current().ok_or_else(conflict)?;
    db.query_row(
        "SELECT sequence, id, delivery <> '', message FROM posts
         WHERE sequence = (SELECT min(first) FROM (
             SELECT min(sequence) AS first FROM posts
             WHERE workflow=?1 AND delivery=?2 AND target=?3
               AND assigned=0 AND sequence>?5 AND expires>?6
             UNION ALL
             SELECT min(sequence) AS first FROM posts
             WHERE workflow=?1 AND delivery='' AND target=?4
               AND assigned=0 AND sequence>?5 AND expires>?6
         ))",
        params![run.definition.name, run.key, step.name, channel, after, now],
        |row| {
            Ok(Post {
                sequence: row.get(0)?,
                id: row.get(1)?,
                direct: row.get(2)?,
                bytes: row.get(3)?,
            })
        },
    )
    .optional()
    .map_err(database)
}

/// One non-subscribing scan. Keep one per outstanding wait and schema.
/// Reopening starts at the oldest unassigned post, including prior skips.
pub struct Mailbox<'a> {
    shared: &'a mut Shared,
    run: &'a Run,
    channel: Option<&'a str>,
    after: i64,
}

/// Reading a candidate neither removes it nor advances the workflow.
pub enum Mail<'a, 'store> {
    Empty,
    /// A previous reservation survives a restart and sender expiry.
    Reserved(Value),
    Review(Candidate<'a, 'store>),
}

pub struct Candidate<'a, 'store> {
    mailbox: &'a mut Mailbox<'store>,
    post: Post,
    value: Value,
}

impl Shared {
    /// Poll buffered direct and channel posts instead of eagerly subscribing
    /// with [`Self::listen`]. Broadcasts require a subscription. Use the same
    /// channel when recovering a reservation.
    ///
    /// # Errors
    /// Rejects non-signal waits or invalid channel names. Each poll and
    /// reservation rechecks the stored run.
    pub fn mailbox<'a>(
        &'a mut self,
        run: &'a Run,
        channel: Option<&'a str>,
    ) -> Result<Mailbox<'a>> {
        waiting(run, channel)?;
        Ok(Mailbox {
            shared: self,
            run,
            channel,
            after: 0,
        })
    }
}

pub(super) fn current(shared: &Shared, run: &Run) -> Result<storage::Lock> {
    let name = &run.definition.name;
    let path = shared.store.path(name, &run.key);
    let guard = storage::lock(&shared.store.root, &storage::identity(&path))?;
    if &shared.store.load(name, &run.key)? != run {
        return Err(conflict());
    }
    Ok(guard)
}

// An open push subscription can take a post while the host is reviewing
// candidates. Never silently convert it to a filtered wait.
fn reserved(db: &Connection, run: &Run, channel: Option<&str>) -> Result<Option<Value>> {
    let step = run.current().ok_or_else(conflict)?;
    let saved: Option<Option<Vec<u8>>> = db
        .query_row(
            "SELECT CASE WHEN revision=?3 AND step=?4 AND channel IS ?5 THEN message END
         FROM listeners WHERE workflow=?1 AND delivery=?2 AND revision>=?3",
            params![
                run.definition.name,
                run.key,
                integer(run.revision)?,
                step.name,
                channel
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(database)?;
    match saved {
        None => Ok(None),
        Some(None) => Err(conflict()),
        Some(Some(bytes)) => decode(&bytes).map(Some),
    }
}

impl<'store> Mailbox<'store> {
    /// Inspect one live post in arrival order. Dropping it advances only
    /// this cursor. Poll again after new input. Use a nondecreasing clock.
    ///
    /// # Errors
    /// Refuses stale receipts, competing subscriptions and storage errors.
    pub fn poll(&mut self, now_ms: u64) -> Result<Mail<'_, 'store>> {
        let now = integer(now_ms)?;
        let _guard = current(self.shared, self.run)?;
        let db = self.shared.db.transaction().map_err(database)?;
        super::super::verify(&db, &self.shared.owner)?;
        if let Some(value) = reserved(&db, self.run, self.channel)? {
            return Ok(Mail::Reserved(value));
        }
        let post = oldest(&db, self.run, self.channel, self.after, now)?;
        db.commit().map_err(database)?;
        let Some(post) = post else {
            return Ok(Mail::Empty);
        };
        let value = decode(&post.bytes)?;
        self.after = post.sequence;
        Ok(Mail::Review(Candidate {
            mailbox: self,
            post,
            value,
        }))
    }

    /// Expire a timed wait only after rejecting all earlier candidates.
    /// Recheck for arrivals while serializing with run advancement.
    ///
    /// # Errors
    /// Refuses a stale or early timeout, a subscription, an assigned
    /// message, unreviewed live mail or storage failure.
    pub fn expire(&mut self, now_ms: u64) -> Result<Run> {
        let now = integer(now_ms)?;
        let store = Store {
            root: self.shared.store.root.clone(),
        };
        let run = self.run;
        store.update(run, |next| {
            if !matches!(
                run.current().ok_or_else(conflict)?.kind,
                Kind::TimedInbox(_)
            ) {
                return Err(conflict());
            }
            next.expire(now_ms)?;
            self.shared.write(|db, _| {
                if reserved(db, run, self.channel)?.is_some()
                    || oldest(db, run, self.channel, self.after, now)?.is_some()
                {
                    return Err(conflict());
                }
                Ok(())
            })
        })
    }
}

impl Candidate<'_, '_> {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.post.id
    }

    #[must_use]
    pub fn direct(&self) -> bool {
        self.post.direct
    }

    #[must_use]
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// Reserve the reviewed value without advancing the run. A lost race
    /// or expired post returns false. Continue polling in either case.
    ///
    /// # Errors
    /// Rejects a changed wait, a competing subscription or storage failure.
    pub fn reserve(&mut self, now_ms: u64) -> Result<bool> {
        let now = integer(now_ms)?;
        let run = self.mailbox.run;
        let channel = self.mailbox.channel;
        let step = run.current().ok_or_else(conflict)?;
        let revision = integer(run.revision)?;
        let address = params![run.definition.name, run.key, revision];
        let _guard = current(self.mailbox.shared, run)?;
        self.mailbox.shared.write(|db, _| {
            if reserved(db, run, channel)?.is_some() {
                return Ok(false);
            }
            if db
                .execute(
                    "UPDATE posts SET assigned=1 WHERE sequence=?1 AND assigned=0 AND expires>?2
                 AND id=?3 AND message=?4 AND workflow=?5 AND
                 ((delivery=?6 AND target=?7) OR (delivery='' AND target=?8))",
                    params![
                        self.post.sequence,
                        now,
                        self.post.id,
                        self.post.bytes,
                        run.definition.name,
                        run.key,
                        step.name,
                        channel
                    ],
                )
                .map_err(database)?
                == 0
            {
                return Ok(false);
            }
            db.execute(
                "DELETE FROM listeners WHERE workflow=?1 AND delivery=?2 AND revision<?3",
                address,
            )
            .map_err(database)?;
            db.execute(
                "INSERT INTO listeners(workflow,delivery,step,revision,channel,message)
                 VALUES (?1,?2,?3,?4,?5,?6)",
                params![
                    run.definition.name,
                    run.key,
                    step.name,
                    revision,
                    channel,
                    self.post.bytes
                ],
            )
            .map_err(database)?;
            Ok(true)
        })
    }
}
