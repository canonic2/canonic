//! Opt-in completion notices for local and linked T3 launches. The host
//! owns authorization, the clock, polling and an idempotent caller inbox.
//! Perform network I/O outside the shared state transaction.

use crate::{
    Error, Result,
    dispatch::{Binding, workflow::shared::Entries},
    storage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const KEY: &str = "agent-kit/t3/launch-notices";
const DAY: u64 = 86_400_000;
const MAX_PENDING: usize = 1_024;

/// Identity of the caller and the specific first run it launched. The
/// binding belongs to the caller, even when the launched thread is remote.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Launch {
    pub binding: Binding,
    pub caller: String,
    pub environment: Option<String>,
    pub project: String,
    pub thread: String,
    pub run: String,
}

fn invalid() -> Error {
    Error::invalid("Invalid T3 Code launch notice")
}

fn conflict() -> Error {
    Error::Conflict("T3 Code launch notice changed".into())
}

fn valid(id: &str) -> bool {
    !id.is_empty() && id.trim() == id && id.len() <= 1024 && !id.chars().any(char::is_control)
}

fn terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled" | "interrupted")
}

impl Launch {
    fn check(&self) -> Result<()> {
        let owner = &self.binding;
        if ![
            &owner.agent,
            &owner.account,
            &owner.workspace,
            &owner.environment,
            &self.caller,
            &self.project,
            &self.thread,
            &self.run,
        ]
        .into_iter()
        .all(|id| valid(id))
            || self
                .environment
                .as_ref()
                .is_some_and(|env| !valid(env) || env == &owner.environment)
        {
            return Err(invalid());
        }
        Ok(())
    }

    /// Stable idempotency key for the caller's inbox, scoped to this store.
    #[must_use]
    pub fn key(&self) -> String {
        let name = json!([
            self.binding.environment,
            self.environment,
            self.thread,
            self.run
        ]);
        storage::hex(&Sha256::digest(name.to_string().as_bytes()))
    }
}

/// The named launch may have delegated the final answer to another run.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Completion {
    pub run: String,
    pub status: String,
}

/// A pending observation or a durable result awaiting acknowledgement.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Notice {
    launch: Launch,
    generation: [u8; 16],
    expires: u64,
    next: u64,
    failures: u8,
    result: Option<Completion>,
}

/// A compare-and-set ticket. Recheck the caller and link before every
/// wait and again before delivery. Discard work for a removed caller.
pub struct Ticket(Notice);

/// Observations from one authorized wait or a caller inbox transaction.
#[derive(Clone, Copy)]
pub enum Observation<'a> {
    /// Structured result of the exact named wait, including any result run.
    Wait(&'a Value),
    /// A transient orchestration failure on a linked peer.
    Unavailable,
    /// Permanent refusal, lost authority or a removed caller.
    Discard,
    /// The caller's inbox durably accepted this exact completion.
    Delivered,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u32,
    pending: BTreeMap<String, Notice>,
}

impl Book {
    fn read(db: &Entries<'_>) -> Result<Self> {
        let Some(value) = db.get::<Value>(KEY)? else {
            return Ok(Self {
                version: 1,
                pending: BTreeMap::new(),
            });
        };
        if value["version"] != 1 {
            return Err(Error::invalid(
                "Use a compatible reader for these launch notices",
            ));
        }
        let book: Self = serde_json::from_value(value).map_err(|_| invalid())?;
        if book.pending.len() > MAX_PENDING {
            return Err(invalid());
        }
        for (key, notice) in &book.pending {
            notice.launch.check()?;
            if key != &notice.launch.key()
                || notice.next > notice.expires
                || notice.failures > 9
                || notice
                    .result
                    .as_ref()
                    .is_some_and(|result| !valid(&result.run) || !terminal(&result.status))
            {
                return Err(invalid());
            }
        }
        Ok(book)
    }

    fn write(&self, db: &Entries<'_>) -> Result<()> {
        db.set(KEY, &serde_json::to_value(self).map_err(|_| invalid())?)
    }
}

/// Register when persisting the launch outcome. Returns false for an
/// identical pending launch without changing its deadline. A failed
/// registration never means the launch should be retried.
///
/// # Errors
/// Refuses conflicting ownership, invalid identities, excess pending work
/// and persistence failures.
pub fn watch(db: &Entries<'_>, launch: &Launch, now_ms: u64) -> Result<bool> {
    launch.check()?;
    let mut book = Book::read(db)?;
    let key = launch.key();
    if let Some(previous) = book.pending.get(&key) {
        return if previous.launch == *launch {
            Ok(false)
        } else {
            Err(conflict())
        };
    }
    if book.pending.len() == MAX_PENDING {
        return Err(invalid());
    }
    let mut generation = [0; 16];
    getrandom::fill(&mut generation).map_err(|_| invalid())?;
    book.pending.insert(
        key,
        Notice {
            launch: launch.clone(),
            generation,
            expires: now_ms.checked_add(DAY).ok_or_else(invalid)?,
            next: now_ms,
            failures: 0,
            result: None,
        },
    );
    book.write(db)?;
    Ok(true)
}

/// Recover pending work from one private tenant store, earliest first.
/// Only completed notices have an inbox action. An expired wait still
/// gets a final observation after downtime.
///
/// # Errors
/// Rejects unsupported, unreadable or inconsistent stored state.
pub fn due(db: &Entries<'_>, now_ms: u64) -> Result<Vec<Ticket>> {
    let mut due: Vec<_> = Book::read(db)?
        .pending
        .into_values()
        .filter(|notice| notice.next <= now_ms)
        .map(Ticket)
        .collect();
    due.sort_by_key(|ticket| ticket.0.next);
    Ok(due)
}

impl Ticket {
    #[must_use]
    pub fn launch(&self) -> &Launch {
        &self.0.launch
    }

    #[must_use]
    pub fn completion(&self) -> Option<&Completion> {
        self.0.result.as_ref()
    }

    /// Arguments for an advertised `t3_thread_wait`. Use only on a
    /// peer supporting both named and delegated-work waits.
    #[must_use]
    pub fn wait(&self) -> Option<Value> {
        if self.completion().is_some() {
            return None;
        }
        let launch = self.launch();
        let mut args = json!({"threadId":launch.thread, "runId":launch.run,
            "untilDelegatedWorkSettled":true, "timeoutMs":45_000});
        if let Some(environment) = &launch.environment {
            args["environmentId"] = json!(environment);
        }
        Some(args)
    }

    /// Commit a result or remove a delivered or declined notice. When
    /// possible, write the caller's inbox entry in this same transaction.
    ///
    /// # Errors
    /// Refuses stale tickets, unrelated waits and premature acknowledgements.
    pub fn observe(
        &self,
        db: &Entries<'_>,
        now_ms: u64,
        observation: Observation<'_>,
    ) -> Result<()> {
        let mut book = Book::read(db)?;
        let key = self.launch().key();
        let current = book.pending.get_mut(&key).ok_or_else(conflict)?;
        if *current != self.0 || now_ms < current.next {
            return Err(conflict());
        }
        let remove = match observation {
            Observation::Discard => true,
            Observation::Delivered if current.result.is_some() => true,
            Observation::Wait(reply) if current.result.is_none() => {
                current.waited(reply, now_ms)?
            }
            Observation::Unavailable
                if current.result.is_none() && current.launch.environment.is_some() =>
            {
                let delay = (2_000_u64 << current.failures).min(300_000);
                current.failures = (current.failures + 1).min(9);
                current.retry(now_ms, delay)
            }
            _ => return Err(invalid()),
        };
        if remove {
            book.pending.remove(&key);
        }
        book.write(db)
    }
}

impl Notice {
    fn retry(&mut self, now: u64, delay: u64) -> bool {
        self.next = now.saturating_add(delay).min(self.expires);
        now >= self.expires
    }

    fn waited(&mut self, reply: &Value, now: u64) -> Result<bool> {
        if reply["threadId"] != self.launch.thread || reply["runId"] != self.launch.run {
            return Err(invalid());
        }
        if reply["timedOut"].as_bool().ok_or_else(invalid)? {
            self.failures = 0;
            return Ok(self.retry(now, 1_000));
        }
        let result = reply.get("resultRun").unwrap_or(reply);
        let run = result["runId"]
            .as_str()
            .filter(|s| valid(s))
            .ok_or_else(invalid)?;
        let status = result["status"].as_str().ok_or_else(invalid)?;
        if !terminal(status) {
            return Err(invalid());
        }
        self.result = Some(Completion {
            run: run.into(),
            status: status.into(),
        });
        Ok(false)
    }
}
