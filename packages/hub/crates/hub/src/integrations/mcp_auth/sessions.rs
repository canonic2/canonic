//! The manager's OAuth sessions: loading them at start, handing out access
//! tokens, one refresh per session at a time, the refresh and logout
//! schedule, and logout. Remote logins and local grants live in `grants`.

use super::{
    key::SessionKey,
    oauth::{self, Challenge, OAuthError},
    protocol::View,
    record::{self, Outcome, Record, Records, Refresh, Retired, State},
    schedule,
    settings::{SessionMode, Settings},
    store::{CredentialStore, Secret},
};
use anyhow::{Context, Result};
use canonic_supervisor_kit::core::Admission;
use std::{
    collections::{BTreeMap, HashMap},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use zeroize::Zeroizing;

/// How often the scheduler rechecks the wall clock, so sleep cannot hide a deadline.
const SCHEDULER_TICK: u64 = 60;
/// How often a session's last use is written while it stays in use.
const USE_WRITE_INTERVAL: u64 = 10 * 60;
/// How often a locked credential store is retried.
const STORE_RETRY: u64 = 30;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) use super::private_wire::{Bearer, Inventory, Need};
use super::private_wire::{Retry, Runtime};

struct Session {
    id: String,
    record: Mutex<Record>,
    /// Absent while the session needs login or waits for the credential store.
    secret: Mutex<Option<Secret>>,
    /// Held for the whole of a refresh, so only one runs at a time.
    refreshing: Mutex<()>,
    retry: Mutex<Retry>,
    /// Why the credential store last refused this session's tokens, while it waits.
    store_failure: Mutex<Option<String>>,
    /// The last use written to the record, which paces use writes.
    written_use: AtomicU64,
}

impl Session {
    /// The answer to a request while the credential store refuses the tokens.
    fn waiting(&self) -> Need {
        let failure = lock(&self.store_failure);
        Need::Unavailable(format!(
            "Hub cannot load this login yet and keeps retrying: {}",
            failure
                .as_deref()
                .unwrap_or("the credential store is not ready")
        ))
    }
}

struct Residence {
    hold: Option<canonic_supervisor_kit::core::Hold>,
    requests: usize,
}
pub(super) struct RpcScope(Arc<Sessions>);
impl Drop for RpcScope {
    fn drop(&mut self) {
        let mut residence = lock(&self.0.stored_hold);
        residence.requests -= 1;
        if residence.requests == 0 && self.0.count.load(Ordering::SeqCst) == 0 {
            residence.hold.take();
        }
    }
}

pub(crate) struct Sessions {
    pub(super) authority: Arc<super::authority::Authority>,
    records: Records,
    store: Arc<dyn CredentialStore>,
    settings: Settings,
    http: oauth::Http,
    admission: Admission,
    table: Mutex<BTreeMap<String, Arc<Session>>>,
    transactions: Mutex<HashMap<String, std::sync::Weak<Mutex<()>>>>,
    /// Stored sessions; the exit policy keeps the manager while this is nonzero.
    count: Arc<AtomicUsize>,
    stored_hold: Mutex<Residence>,
    /// The last challenge a server sent for a session that needs a login, such
    /// as the scopes it asked for; the next login uses it.
    challenges: Mutex<HashMap<String, Challenge>>,
    wake: (Mutex<bool>, Condvar),
    stopping: AtomicBool,
    /// Local access token digests and the sessions they belong to.
    grant_index: Mutex<HashMap<String, String>>,
}

impl Sessions {
    pub(super) fn new(
        records: Records,
        store: Arc<dyn CredentialStore>,
        settings: Settings,
        admission: Admission,
        authority: Arc<super::authority::Authority>,
    ) -> Arc<Self> {
        Arc::new(Self {
            authority,
            records,
            store,
            settings,
            http: oauth::Http::with_tls(
                Duration::from_secs(30),
                "Hub",
                "hub",
                crate::integrations::tls::ureq().build(),
                true,
            ),
            admission,
            table: Mutex::new(BTreeMap::new()),
            transactions: Mutex::new(HashMap::new()),
            count: Arc::new(AtomicUsize::new(0)),
            stored_hold: Mutex::new(Residence {
                hold: None,
                requests: 0,
            }),
            challenges: Mutex::new(HashMap::new()),
            wake: (Mutex::new(false), Condvar::new()),
            stopping: AtomicBool::new(false),
            grant_index: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn count(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.count)
    }

    pub(super) fn inventory(&self) -> Inventory {
        Inventory {
            sessions: lock(&self.table)
                .values()
                .map(|session| Runtime {
                    id: session.id.clone(),
                    last_used: lock(&session.record).last_used,
                    retry: *lock(&session.retry),
                })
                .collect(),
            challenges: lock(&self.challenges).clone(),
        }
    }

    pub(super) fn validate_inventory(
        home: &super::home::Home,
        inventory: &Inventory,
    ) -> Result<()> {
        let loaded = Records::new(home.clone()).load_all()?;
        anyhow::ensure!(
            loaded.problems.is_empty() && loaded.retired.is_empty(),
            "Auth inventory has unreadable or retired records"
        );
        let ids: std::collections::BTreeSet<_> = loaded.records.iter().map(Record::id).collect();
        let received: std::collections::BTreeSet<_> = inventory
            .sessions
            .iter()
            .map(|runtime| runtime.id.clone())
            .collect();
        anyhow::ensure!(
            ids == received && received.len() == inventory.sessions.len(),
            "Auth inventory differs from stored sessions"
        );
        Ok(())
    }

    pub(super) fn restore(&self, inventory: Inventory) -> Result<()> {
        let table = lock(&self.table);
        anyhow::ensure!(
            table.len() == inventory.sessions.len(),
            "Auth activation inventory differs"
        );
        for runtime in inventory.sessions {
            let session = table
                .get(&runtime.id)
                .ok_or_else(|| anyhow::anyhow!("Unknown auth activation session"))?;
            lock(&session.record).last_used = runtime.last_used;
            *lock(&session.retry) = runtime.retry;
        }
        *lock(&self.challenges) = inventory.challenges;
        Ok(())
    }

    /// The key, rather than a replaceable Session allocation, owns serialization.
    /// Weak entries disappear after active operations finish, including failed logins.
    fn transaction(&self, id: &str) -> Arc<Mutex<()>> {
        let mut entries = lock(&self.transactions);
        entries.retain(|_, entry| entry.strong_count() != 0);
        if let Some(entry) = entries.get(id).and_then(std::sync::Weak::upgrade) {
            return entry;
        }
        let entry = Arc::new(Mutex::new(()));
        entries.insert(id.into(), Arc::downgrade(&entry));
        entry
    }

    fn current(&self, session: &Session) -> bool {
        self.session(&session.id)
            .is_some_and(|current| std::ptr::eq(current.as_ref(), session))
    }

    fn update_count(&self, count: usize) {
        self.count.store(count, Ordering::SeqCst);
        let mut held = lock(&self.stored_hold);
        if count == 0 && held.requests == 0 || self.stopping.load(Ordering::SeqCst) {
            held.hold.take();
        } else if held.hold.is_none() {
            // Stored sessions are obligations for explicit/version retirement,
            // not merely a custom idle-policy hint.
            held.hold = self.admission.hold().ok();
        }
    }

    /// Explicit stop may release stored logins without logging them out.
    /// Automatic version retirement still sees their normal obligation.
    pub(super) fn retire_stored_if_empty(&self) -> bool {
        let mut residence = lock(&self.stored_hold);
        if residence.requests != 0 {
            return false;
        }
        let retired = match residence.hold.as_ref() {
            Some(hold) => self.admission.retire_if_only_hold(hold),
            None => self.admission.retire_if_empty(),
        };
        if retired {
            residence.hold.take();
        }
        retired
    }

    pub(super) fn begin_rpc(
        self: &Arc<Self>,
        hold: canonic_supervisor_kit::core::Hold,
    ) -> RpcScope {
        let mut residence = lock(&self.stored_hold);
        residence.requests += 1;
        if residence.hold.is_none() {
            residence.hold = Some(hold);
        }
        RpcScope(Arc::clone(self))
    }

    pub(super) fn pending_rpcs(&self) -> usize {
        lock(&self.stored_hold).requests
    }

    fn operation_hold(&self) -> canonic_supervisor_kit::Result<canonic_supervisor_kit::core::Hold> {
        let residence = lock(&self.stored_hold);
        residence
            .hold
            .as_ref()
            .map_or_else(|| self.admission.hold(), |hold| Ok(hold.split()))
    }

    /// Whether same-user clients may connect without a local OAuth grant.
    pub(crate) fn shared(&self, key: &SessionKey) -> bool {
        self.settings.policy(&key.resource).session_mode == SessionMode::Shared
    }

    /// Load every record and its tokens. A record without tokens needs login;
    /// a locked store leaves its sessions waiting. One failure never stops the others.
    pub(crate) fn load(&self) -> Result<Vec<String>> {
        let _writer = self.authority.enter()?;
        let loaded = self.records.load_all()?;
        let mut problems = loaded.problems;
        self.remove_retired(&loaded.retired, &mut problems);
        let mut table = lock(&self.table);
        for record in loaded.records {
            let session = self.open(record, &mut problems);
            self.index(&session);
            table.insert(session.id.clone(), Arc::new(session));
        }
        self.update_count(table.len());
        Ok(problems)
    }

    /// Delete each retired API-key record's stored key, then the record, and
    /// report it. A store that refuses keeps both for the next start.
    fn remove_retired(&self, retired: &[Retired], problems: &mut Vec<String>) {
        for login in retired {
            let removed = self
                .store
                .delete(&login.id)
                .map_err(anyhow::Error::from)
                .and_then(|()| self.records.delete(&login.id));
            problems.push(match removed {
                Ok(()) => format!(
                    "Removed the API key Hub held for {}; Hub no longer holds API keys, so configure the key in each agent",
                    login.resource
                ),
                Err(error) => format!(
                    "Could not remove the API key Hub held for {}: {error:#}",
                    login.resource
                ),
            });
        }
    }

    /// A session from its record and stored secret. A record without a secret
    /// needs login; a locked store leaves the session waiting.
    fn open(&self, mut record: Record, problems: &mut Vec<String>) -> Session {
        let id = record.id();
        // Intent is written before a refresh leaves the process. After loss,
        // the old token may have been consumed even if its response never arrived.
        // Never infer permission to replay it from an unchanged credential entry.
        let pending = self.records.pending(&id).unwrap_or(true);
        let remote_pending = self.records.remote_pending(&id).unwrap_or(true);
        if pending {
            record.grants.clear();
        }
        if remote_pending {
            record.state = State::NeedsLogin;
            problems.push(format!(
                "Session {id}: interrupted credential change requires a new login"
            ));
        }
        let mut store_failure = None;
        let secret = if remote_pending {
            None
        } else {
            match self.store.read(&id) {
                Ok(Some(secret)) if record.state != State::NeedsLogin => {
                    record.state = State::Ready;
                    Some(secret)
                }
                Ok(Some(_)) => None,
                Ok(None) => {
                    record.state = State::NeedsLogin;
                    None
                }
                Err(error) => {
                    problems.push(format!("Session {id}: {error}"));
                    store_failure = Some(error.to_string());
                    record.state = State::WaitingForStore;
                    None
                }
            }
        };
        let recovered = self.records.save(&record).and_then(|()| {
            if pending && !remote_pending {
                self.records.finish(&id, record::Intent::Grants)?;
            }
            Ok(())
        });
        if let Err(error) = recovered {
            problems.push(format!("Session {id}: {error:#}"));
        }
        Session {
            id,
            written_use: AtomicU64::new(record.last_used),
            record: Mutex::new(record),
            secret: Mutex::new(secret),
            refreshing: Mutex::new(()),
            retry: Mutex::new(Retry::default()),
            store_failure: Mutex::new(store_failure),
        }
    }

    fn session(&self, id: &str) -> Option<Arc<Session>> {
        lock(&self.table).get(id).cloned()
    }

    fn notify(&self) {
        *lock(&self.wake.0) = true;
        self.wake.1.notify_all();
    }

    /// Stop the scheduler; the manager is draining.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        lock(&self.stored_hold).hold.take();
        self.notify();
    }

    /// Check availability without refreshing or reading credentials.
    pub(crate) fn readiness(&self, key: &SessionKey) -> Result<(), Need> {
        let session = self.session(&key.id()).ok_or(Need::Login)?;
        match lock(&session.record).state {
            State::NeedsLogin => Err(Need::Login),
            State::WaitingForStore => Err(session.waiting()),
            State::Ready => Ok(()),
        }
    }

    /// The access token to send for `key`, refreshing an expired one first.
    pub(super) fn authorized_bearer(
        &self,
        key: &SessionKey,
        token: Option<&str>,
        has_authorization: bool,
        same_user: bool,
    ) -> Result<Bearer, Need> {
        for _ in 0..2 {
            let transaction = self.transaction(&key.id());
            let changing = lock(&transaction);
            match token {
                Some(token) if self.authorize(token).as_ref() == Some(key) => {
                    self.readiness(key)?;
                }
                None if !has_authorization && self.shared(key) && same_user => {
                    self.readiness(key)?;
                }
                Some(_) | None => return Err(Need::Login),
            }
            let session = self.session(&key.id()).ok_or(Need::Login)?;
            if !schedule::expired(&lock(&session.record), record::now()) {
                let token = lock(&session.secret)
                    .as_ref()
                    .map(|secret| Zeroizing::new(secret.access_token.clone()))
                    .ok_or(Need::Login)?;
                return Ok(Bearer {
                    id: session.id.clone(),
                    token,
                });
            }
            drop(changing);
            self.refresh(&session, Why::Expired)?;
            // Refresh queues outside the key lock. Recheck the local grant after
            // it settles, since logout or local revocation may have won meanwhile.
        }
        Err(Need::Unavailable(
            "The remote access token expires too soon".into(),
        ))
    }

    /// The access token to send for `key`, refreshing an expired one first.
    pub(crate) fn bearer(&self, key: &SessionKey) -> Result<Bearer, Need> {
        let session = self.session(&key.id()).ok_or(Need::Login)?;
        let (state, expired) = {
            let record = lock(&session.record);
            (record.state, schedule::expired(&record, record::now()))
        };
        match state {
            State::NeedsLogin => return Err(Need::Login),
            State::WaitingForStore => return Err(session.waiting()),
            State::Ready => {}
        }
        if expired {
            return self.refresh(&session, Why::Expired);
        }
        let token = lock(&session.secret)
            .as_ref()
            .map(|secret| Zeroizing::new(secret.access_token.clone()))
            .ok_or(Need::Login)?;
        Ok(Bearer {
            id: session.id.clone(),
            token,
        })
    }

    /// The server rejected `bearer`: refresh the session once, unless another
    /// request already did.
    pub(crate) fn rejected(&self, bearer: &Bearer) -> Result<Bearer, Need> {
        let session = self.session(&bearer.id).ok_or(Need::Login)?;
        self.refresh(&session, Why::Rejected(&bearer.token))
    }

    /// Record that a request used the session.
    pub(crate) fn used(&self, id: &str) {
        self.used_at(id, record::now());
    }

    /// Record a use at `now`. The record is written when the last written use
    /// is older than the write interval, measured from that write, so steady
    /// use still reaches the record.
    fn used_at(&self, id: &str, now: u64) {
        let Ok(_writer) = self.authority.enter() else {
            return;
        };
        let transaction = self.transaction(id);
        let _changing = lock(&transaction);
        let Some(session) = self.session(id) else {
            return;
        };
        let mut record = lock(&session.record);
        let written = session.written_use.load(Ordering::SeqCst);
        let stale = now.saturating_sub(written) >= USE_WRITE_INTERVAL;
        record.last_used = now;
        if stale {
            let snapshot = record.clone();
            drop(record);
            match self.records.save(&snapshot) {
                Ok(()) => session.written_use.store(now, Ordering::SeqCst),
                Err(error) => eprintln!("hub mcp auth manager: {error:#}"),
            }
            self.notify();
        }
    }

    /// Whether `reason` no longer holds. Callers queue on the refresh lock, and
    /// a refresh that ran while one waited has usually already satisfied it.
    fn satisfied(&self, session: &Session, current: &Secret, reason: Why<'_>, now: u64) -> bool {
        let record = lock(&session.record);
        match reason {
            Why::Rejected(observed) => current.access_token != observed,
            Why::Expired => !schedule::expired(&record, now),
            Why::Due => {
                let policy = self.settings.policy(&record.key.resource);
                schedule::next_refresh(&record, &policy).is_none_or(|at| at > now)
            }
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "One rotating-token transaction orders intent, provider consumption, secret publication and local usability"
    )]
    fn refresh(&self, session: &Session, reason: Why<'_>) -> Result<Bearer, Need> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| Need::Unavailable("Credential authority is changing".into()))?;
        let transaction = self.transaction(&session.id);
        let _changing = lock(&transaction);
        if !self.current(session) {
            return Err(Need::Login);
        }
        let _refreshing = lock(&session.refreshing);
        let current = lock(&session.secret).clone();
        let Some(current) = current else {
            return Err(Need::Login);
        };
        let now = record::now();
        if self.satisfied(session, &current, reason, now) {
            return Ok(Bearer {
                id: session.id.clone(),
                token: Zeroizing::new(current.access_token.clone()),
            });
        }
        // A request never waits on a provider that just failed: within the
        // backoff it gets an answer at once. The schedule already waits it out.
        if !matches!(reason, Why::Due) && lock(&session.retry).at > now {
            return Err(Need::Unavailable(
                "The login could not be refreshed recently; Hub retries it shortly".into(),
            ));
        }
        let Some(refresh_token) = current.refresh_token.clone().map(Zeroizing::new) else {
            self.needs_login(session, Outcome::NeedsLogin);
            return Err(Need::Login);
        };
        let record = lock(&session.record).clone();
        let (Some(registered), Some(authorization)) = (&record.client, &record.authorization)
        else {
            self.needs_login(session, Outcome::NeedsLogin);
            return Err(Need::Login);
        };
        let client = oauth::Client {
            client_id: registered.client_id.clone(),
            client_secret: current.client_secret.clone().map(Zeroizing::new),
            redirect_uri: registered.redirect_uri.clone(),
        };
        self.records
            .begin(&session.id, record::Intent::Refresh)
            .map_err(|_| {
                Need::Unavailable("Cannot durably prepare the credential refresh".into())
            })?;
        let result = oauth::refresh(
            &self.http,
            authorization,
            &client,
            &refresh_token,
            &record.key.resource,
        );
        let now = record::now();
        match result {
            Ok(tokens) => {
                let secret = Secret {
                    access_token: tokens.access_token.to_string(),
                    refresh_token: tokens
                        .refresh_token
                        .as_ref()
                        .map(|token| token.to_string())
                        .or_else(|| Some(refresh_token.to_string())),
                    client_secret: current.client_secret.clone(),
                };
                // Store first: a rotated token set that is not stored is never used.
                if let Err(error) = self.store.write(&session.id, &secret) {
                    eprintln!(
                        "hub mcp auth manager: Session {}: the refreshed tokens could not be stored: {error}",
                        session.id
                    );
                    self.needs_login(session, Outcome::StoreFailure);
                    return Err(Need::Login);
                }
                {
                    let mut record = lock(&session.record);
                    record.state = State::Ready;
                    record.issued_at = now;
                    record.expires_at =
                        tokens.expires_in.map(|seconds| now.saturating_add(seconds));
                    if let Some(scope) = &tokens.scope {
                        record.scopes = scope.split_whitespace().map(str::to_owned).collect();
                    }
                    record.last_refresh = Some(Refresh {
                        at: now,
                        outcome: Outcome::Refreshed,
                    });
                    if self.records.save(&record).is_err()
                        || self
                            .records
                            .finish(&session.id, record::Intent::Refresh)
                            .is_err()
                    {
                        drop(record);
                        self.needs_login(session, Outcome::StoreFailure);
                        return Err(Need::Login);
                    }
                }
                let token = Zeroizing::new(secret.access_token.clone());
                *lock(&session.secret) = Some(secret);
                *lock(&session.retry) = Retry::default();
                self.notify();
                Ok(Bearer {
                    id: session.id.clone(),
                    token,
                })
            }
            Err(OAuthError::Grant(_)) => {
                // No token from an ended grant is kept or reused.
                let _ = self.store.delete(&session.id);
                self.needs_login(session, Outcome::NeedsLogin);
                Err(Need::Login)
            }
            Err(OAuthError::OutcomeUnknown) => {
                // A transport failure may follow provider-side token consumption.
                // Retain intent and revoke local usability instead of backing off
                // and sending that same rotating refresh token again.
                self.needs_login(session, Outcome::ProviderError);
                Err(Need::Login)
            }
            Err(error) => {
                if self
                    .records
                    .finish(&session.id, record::Intent::Refresh)
                    .is_err()
                {
                    self.needs_login(session, Outcome::StoreFailure);
                    return Err(Need::Login);
                }
                Err(self.refresh_failed(session, &error, now))
            }
        }
    }

    /// Record a temporary or provider failure and back off before retrying.
    fn refresh_failed(&self, session: &Session, error: &OAuthError, now: u64) -> Need {
        let outcome = match error {
            OAuthError::Temporary(_) => Outcome::TemporaryFailure,
            _ => Outcome::ProviderError,
        };
        {
            let mut record = lock(&session.record);
            record.last_refresh = Some(Refresh { at: now, outcome });
            self.save(&record);
        }
        let mut retry = lock(&session.retry);
        retry.at = now.saturating_add(schedule::backoff(retry.failures));
        retry.failures = retry.failures.saturating_add(1);
        drop(retry);
        self.notify();
        Need::Unavailable(format!("The login could not be refreshed: {error}"))
    }

    fn needs_login(&self, session: &Session, outcome: Outcome) {
        *lock(&session.secret) = None;
        let mut record = lock(&session.record);
        record.state = State::NeedsLogin;
        // Agents' local grants end with the login they stood for.
        self.unindex(&record.grants);
        record.grants.clear();
        record.last_refresh = Some(Refresh {
            at: record::now(),
            outcome,
        });
        self.save(&record);
    }

    fn save(&self, record: &Record) {
        if let Err(error) = self.records.save(record) {
            eprintln!("hub mcp auth manager: {error:#}");
        }
    }

    /// A request for `key` needs a login. Keep the server's challenge, such as
    /// the scopes it asked for, for that login. `ended` marks a session whose
    /// tokens the server keeps rejecting as needing one.
    pub(crate) fn login_needed(
        &self,
        key: &SessionKey,
        challenge: Option<Challenge>,
        ended: bool,
    ) -> Result<(), String> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| "Credential authority is changing".to_owned())?;
        let id = key.id();
        let transaction = self.transaction(&id);
        let _changing = lock(&transaction);
        if let Some(challenge) = challenge {
            lock(&self.challenges).insert(id.clone(), challenge);
        }
        if ended && let Some(session) = self.session(&id) {
            // A failed record replacement cannot restore this rejected login.
            if !self.records.pending(&id).unwrap_or(true) {
                self.records
                    .begin(&id, record::Intent::Logout)
                    .map_err(|_| "Cannot durably end the rejected login".to_owned())?;
            }
            self.needs_login(&session, Outcome::NeedsLogin);
            self.notify();
        }
        Ok(())
    }

    /// Store a completed login's tokens, then its record, and serve it.
    #[cfg(test)]
    fn store_login(&self, login: &Completed<'_>) -> Result<(), String> {
        let transaction = self.transaction(&login.key.id());
        let _changing = lock(&transaction);
        self.store_login_locked(login)
    }

    fn store_login_locked(&self, login: &Completed<'_>) -> Result<(), String> {
        let _writer = self
            .authority
            .enter()
            .map_err(|_| "Credential authority is changing".to_owned())?;
        let &Completed {
            registered,
            key,
            client,
            discovery,
            tokens,
            created,
        } = login;
        let id = key.id();
        let account = oauth::account(&self.http, discovery, tokens);
        self.records
            .begin_login(&id)
            .map_err(|_| "The login publication could not be prepared durably".to_owned())?;
        // Code exchange/account discovery have not replaced the credential.
        // Only publication may invalidate the old session, and must do so
        // before a possibly successful secret write becomes uncertain.
        if let Some(existing) = self.session(&id) {
            self.needs_login(&existing, Outcome::NeedsLogin);
        }
        let secret = Secret {
            access_token: tokens.access_token.to_string(),
            refresh_token: tokens.refresh_token.as_ref().map(|token| token.to_string()),
            client_secret: client
                .client_secret
                .as_ref()
                .map(|secret| secret.to_string()),
        };
        self.store
            .write(&id, &secret)
            .map_err(|error| format!("The login could not be stored: {error}"))?;
        let now = record::now();
        let record = Record {
            schema_version: record::SCHEMA_VERSION,
            key: key.clone(),
            state: State::Ready,
            client: Some(record::Client {
                client_id: client.client_id.clone(),
                redirect_uri: client.redirect_uri.clone(),
                registered,
            }),
            authorization: Some(discovery.authorization.clone()),
            account,
            scopes: tokens.scope.as_deref().map_or_else(
                || discovery.scopes.clone(),
                |scope| scope.split_whitespace().map(str::to_owned).collect(),
            ),
            issued_at: now,
            expires_at: tokens.expires_in.map(|seconds| now.saturating_add(seconds)),
            created_at: created.unwrap_or(now),
            last_used: now,
            last_refresh: None,
            grants: Vec::new(),
            legacy_secret_header: None,
            legacy_folder: None,
        };
        if let Err(error) = self.records.save(&record) {
            let _ = self.store.delete(&id);
            return Err(format!("{error:#}"));
        }
        self.records.settle(&id).map_err(|_| {
            "The completed login could not settle an earlier credential change".to_owned()
        })?;
        let session = Arc::new(Session {
            id: id.clone(),
            written_use: AtomicU64::new(record.last_used),
            record: Mutex::new(record),
            secret: Mutex::new(Some(secret)),
            refreshing: Mutex::new(()),
            retry: Mutex::new(Retry::default()),
            store_failure: Mutex::new(None),
        });
        {
            let mut table = lock(&self.table);
            if let Some(old) = table.insert(id, session) {
                self.unindex(&lock(&old.record).grants);
            }
            self.update_count(table.len());
        }
        self.admission.wake();
        self.notify();
        Ok(())
    }

    fn registered_client(
        &self,
        existing: Option<&Session>,
        discovery: &oauth::Discovery,
        redirect_uri: String,
    ) -> Result<oauth::Client, String> {
        if let Some(session) = existing {
            let record = lock(&session.record);
            if let Some(registered) = record
                .client
                .as_ref()
                .filter(|client| client.registered && client.redirect_uri == redirect_uri)
            {
                let secret = lock(&session.secret)
                    .as_ref()
                    .and_then(|secret| secret.client_secret.clone());
                return Ok(oauth::Client {
                    client_id: registered.client_id.clone(),
                    client_secret: secret.map(Zeroizing::new),
                    redirect_uri,
                });
            }
        }
        let endpoint = discovery.registration_endpoint.as_deref().ok_or_else(|| {
            "The server has no preregistered OAuth client in its entry and its authorization server does not support client registration".to_owned()
        })?;
        oauth::register(&self.http, endpoint, &redirect_uri).map_err(|error| error.to_string())
    }

    /// Delete the tokens and the record, then revoke the tokens where supported.
    /// Returns whether a session existed. Revocation is best effort and runs
    /// afterwards, so a slow provider does not hold up the answer; an
    /// admission hold keeps the manager running until it ends.
    pub(crate) fn logout(self: &Arc<Self>, key: &SessionKey) -> Result<bool> {
        self.logout_expected(key, None)
    }

    fn logout_expected(
        self: &Arc<Self>,
        key: &SessionKey,
        expected: Option<&Arc<Session>>,
    ) -> Result<bool> {
        let writer = self.authority.enter()?;
        let id = key.id();
        let transaction = self.transaction(&id);
        let _changing = lock(&transaction);
        let current = self.session(&id);
        if let Some(expected) = expected
            && !current.as_ref().is_some_and(|current| {
                Arc::ptr_eq(current, expected)
                    && matches!(self.due(current, record::now()), Due::Logout)
            })
        {
            return Ok(false);
        }
        let Some(session) = current else {
            let existed = self.records.load(&id)?.is_some();
            if !self.records.pending(&id)? {
                self.records.begin(&id, record::Intent::Logout)?;
            }
            self.store
                .delete(&id)
                .map_err(|error| anyhow::anyhow!("{error}"))?;
            self.records.delete(&id)?;
            self.records.settle(&id)?;
            return Ok(existed);
        };
        let refreshing = lock(&session.refreshing);
        let record = lock(&session.record).clone();
        if !self.records.pending(&id)? {
            self.records.begin(&id, record::Intent::Logout)?;
        }
        self.unindex(&record.grants);
        let secret = lock(&session.secret).take();
        lock(&session.record).state = State::NeedsLogin;
        self.store
            .delete(&id)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        self.records.delete(&id)?;
        self.records.settle(&id)?;
        {
            let mut table = lock(&self.table);
            table.remove(&id);
            self.update_count(table.len());
        }
        drop(refreshing);
        if let Some(secret) = secret {
            self.revoke_later(record, secret, writer);
        }
        self.admission.wake();
        self.notify();
        Ok(true)
    }

    /// Revoke a logged-out session's tokens on a thread the manager waits for.
    /// Without a hold, as while stopping, it revokes before returning.
    fn revoke_later(
        self: &Arc<Self>,
        record: Record,
        secret: Secret,
        writer: canonic_supervisor_kit::core::Permit,
    ) {
        let Ok(hold) = self.operation_hold() else {
            self.revoke(&record, &secret);
            return;
        };
        let sessions = Arc::clone(self);
        let spawned = thread::Builder::new()
            .name("hub-revoke".into())
            .spawn(move || {
                let _writer = writer;
                let _hold = hold;
                sessions.revoke(&record, &secret);
            });
        if let Err(error) = spawned {
            eprintln!("hub mcp auth manager: revocation thread failed: {error}");
        }
    }

    /// Best-effort revocation of an OAuth session's tokens.
    fn revoke(&self, record: &Record, secret: &Secret) {
        let (Some(registered), Some(authorization)) = (&record.client, &record.authorization)
        else {
            return;
        };
        let client = oauth::Client {
            client_id: registered.client_id.clone(),
            client_secret: secret.client_secret.clone().map(Zeroizing::new),
            redirect_uri: registered.redirect_uri.clone(),
        };
        if let Some(refresh) = &secret.refresh_token {
            let _ = oauth::revoke(&self.http, authorization, &client, refresh, "refresh_token");
        }
        let _ = oauth::revoke(
            &self.http,
            authorization,
            &client,
            &secret.access_token,
            "access_token",
        );
    }

    #[cfg(test)]
    pub(crate) fn views(&self) -> Vec<View> {
        let sessions: Vec<_> = lock(&self.table).values().cloned().collect();
        let mut views: Vec<_> = sessions.iter().map(|session| self.view(session)).collect();
        views.sort_by(|a, b| a.key.cmp(&b.key));
        views
    }

    pub(crate) fn page(
        &self,
        page: &crate::features::pagination::Arguments,
        projects: Option<&[String]>,
        user_only: bool,
    ) -> crate::workspaces::Result<serde_json::Value> {
        use crate::features::pagination;
        let scope = pagination::scope(
            "mcp_auth_list",
            &(self.records.directory(), projects, user_only),
        )?;
        let start = pagination::start(&scope, page)?
            .map(String::from_utf8)
            .transpose()
            .map_err(|_| canonic_mcp_kit::page::Error::InvalidCursor)?;
        let table = lock(&self.table);
        let rows = table
            .range::<String, _>((
                start
                    .as_ref()
                    .map_or(std::ops::Bound::Unbounded, std::ops::Bound::Excluded),
                std::ops::Bound::Unbounded,
            ))
            .filter(|(_, session)| {
                let record = lock(&session.record);
                super::commands::selected(&record.key, projects, user_only)
            })
            .map(|(id, session)| (id.as_bytes().to_vec(), session));
        pagination::collect(
            &scope,
            page,
            rows,
            |session| Ok(serde_json::to_value(self.view(session))?),
            "hub mcp auth show",
        )
    }

    pub(crate) fn find(&self, key: &SessionKey) -> Option<View> {
        let session = self.session(&key.id())?;
        Some(self.view(&session))
    }

    /// Why a session waiting for the credential store cannot load its tokens.
    pub(crate) fn store_failure(&self, key: &SessionKey) -> Option<String> {
        let session = self.session(&key.id())?;
        if lock(&session.record).state != State::WaitingForStore {
            return None;
        }
        lock(&session.store_failure).clone()
    }

    fn view(&self, session: &Session) -> View {
        let retry = lock(&session.retry).at;
        view_of(&lock(&session.record), &self.settings, retry)
    }

    /// Run the refresh and logout schedule until the manager stops.
    pub(crate) fn schedule(self: &Arc<Self>) -> Result<()> {
        let sessions = Arc::clone(self);
        thread::Builder::new()
            .name("hub-schedule".into())
            .spawn(move || sessions.run_schedule())
            .context("Start the refresh schedule")?;
        Ok(())
    }

    fn run_schedule(self: &Arc<Self>) {
        while !self.stopping.load(Ordering::SeqCst) {
            let now = record::now();
            let mut next = now + SCHEDULER_TICK;
            let sessions: Vec<_> = lock(&self.table).values().cloned().collect();
            for session in sessions {
                if self.stopping.load(Ordering::SeqCst) {
                    return;
                }
                let due = self.due(&session, now);
                // A refresh or logout under way holds the manager: stopping
                // it after the provider rotated a token but before Hub
                // stored it would leave the session needing a new login.
                let _hold = match due {
                    Due::Logout | Due::Refresh => match self.admission.hold() {
                        Ok(hold) => Some(hold),
                        Err(_) => return,
                    },
                    Due::Load | Due::At(_) => None,
                };
                match due {
                    Due::Logout => {
                        let key = lock(&session.record).key.clone();
                        if let Err(error) = self.logout_expected(&key, Some(&session)) {
                            eprintln!("hub mcp auth manager: {error:#}");
                        }
                    }
                    Due::Refresh => {
                        let _ = self.refresh(&session, Why::Due);
                    }
                    Due::Load => self.reload(&session),
                    Due::At(at) => next = next.min(at),
                }
            }
            let wait = Duration::from_secs(next.saturating_sub(record::now()).max(1));
            let mut woken = lock(&self.wake.0);
            if !*woken {
                woken = self
                    .wake
                    .1
                    .wait_timeout(woken, wait)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0;
            }
            *woken = false;
        }
    }

    fn due(&self, session: &Session, now: u64) -> Due {
        let record = lock(&session.record);
        let policy = self.settings.policy(&record.key.resource);
        let logout = schedule::logout_at(&record, &policy);
        if logout <= now {
            return Due::Logout;
        }
        let retry = lock(&session.retry).at;
        let next = match record.state {
            State::Ready => schedule::next_refresh(&record, &policy).map(|at| at.max(retry)),
            State::WaitingForStore => Some(retry),
            State::NeedsLogin => None,
        };
        match next {
            Some(at) if at <= now => {
                if record.state == State::WaitingForStore {
                    Due::Load
                } else {
                    Due::Refresh
                }
            }
            Some(at) => Due::At(at.min(logout)),
            None => Due::At(logout),
        }
    }

    /// Retry loading tokens from a store that was locked.
    fn reload(&self, session: &Session) {
        let Ok(_writer) = self.authority.enter() else {
            return;
        };
        let transaction = self.transaction(&session.id);
        let _changing = lock(&transaction);
        if !self.current(session) {
            return;
        }
        if self.records.remote_pending(&session.id).unwrap_or(true) {
            self.needs_login(session, Outcome::NeedsLogin);
            return;
        }
        let result = self.store.read(&session.id);
        let mut record = lock(&session.record);
        if self.records.pending(&session.id).unwrap_or(true) {
            self.unindex(&record.grants);
            record.grants.clear();
        }
        match result {
            Ok(Some(secret)) => {
                record.state = State::Ready;
                *lock(&session.secret) = Some(secret);
            }
            Ok(None) => record.state = State::NeedsLogin,
            Err(error) => {
                let failure = error.to_string();
                let mut last = lock(&session.store_failure);
                // Retries go on for as long as the store refuses; log only a change.
                if last.as_ref() != Some(&failure) {
                    eprintln!("hub mcp auth manager: Session {}: {failure}", session.id);
                    *last = Some(failure);
                }
                lock(&session.retry).at = record::now() + STORE_RETRY;
                return;
            }
        }
        if lock(&session.store_failure).take().is_some() {
            eprintln!(
                "hub mcp auth manager: Session {}: the credential store answers again",
                session.id
            );
        }
        if let Err(error) = self
            .records
            .save(&record)
            .and_then(|()| self.records.finish(&session.id, record::Intent::Grants))
        {
            eprintln!("hub mcp auth manager: local grant recovery: {error:#}");
        }
    }
}

/// Why a refresh was asked for; rechecked once the caller holds the refresh lock.
#[derive(Clone, Copy)]
enum Why<'a> {
    /// The server rejected this access token.
    Rejected(&'a str),
    /// The record says the access token expired.
    Expired,
    /// The schedule says the refresh is due.
    Due,
}

/// A login approved in the browser and exchanged for tokens.
struct Completed<'a> {
    /// Whether Hub registered the client itself, rather than an entry naming it.
    registered: bool,
    key: &'a SessionKey,
    client: &'a oauth::Client,
    discovery: &'a oauth::Discovery,
    tokens: &'a oauth::Tokens,
    created: Option<u64>,
}

enum Due {
    Logout,
    Refresh,
    Load,
    At(u64),
}

/// What `list` and `show` report for a record; `retry` delays the next refresh
/// after a failure.
pub(crate) fn view_of(record: &Record, settings: &Settings, retry: u64) -> View {
    let policy = settings.policy(&record.key.resource);
    View {
        id: record.id(),
        key: record.key.clone(),
        state: record.state,
        adapter: record.key.adapter,
        client_id: record
            .client
            .as_ref()
            .map(|client| client.client_id.clone()),
        account: record
            .account
            .as_deref()
            .and_then(oauth::display_account_label)
            .map(str::to_owned),
        scopes: record.scopes.clone(),
        expires_at: record.expires_at,
        last_used: record.last_used,
        last_refresh: record.last_refresh.as_ref().map(|refresh| refresh.at),
        last_outcome: record.last_refresh.as_ref().map(|refresh| refresh.outcome),
        next_refresh: (record.state == State::Ready)
            .then(|| schedule::next_refresh(record, &policy))
            .flatten()
            .map(|at| at.max(retry)),
        logout_at: schedule::logout_at(record, &policy),
        grants: record.grants.len(),
    }
}

mod grants;
pub(crate) use crate::integrations::mcp_auth::sessions::grants::{
    GrantError, Issued, Remote, RemoteData, token as grants_token,
};

#[cfg(test)]
mod tests;
