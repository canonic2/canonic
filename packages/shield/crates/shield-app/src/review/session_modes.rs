//! Per-conversation Ask modes and the launch-token ledger.
//!
//! Both live in one private per-user file, never in a project's `.shield/`
//! folder: a mode belongs to one agent conversation (`[agent, session_id]`,
//! the identity session grants use) and an allowing token is single use even
//! across copied projects.
use super::{Context, Error};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

mod explicit;
#[cfg(test)]
mod tests;

/// What a session does with policy Ask and Deny decisions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Mode {
    /// Asks prompt where the host can; a host that cannot prompt applies its
    /// agent's `default_mode` (deny-asks unless the policy files say otherwise).
    #[default]
    Default,
    /// Asks are refused without a prompt and without an approval route.
    DenyAsks,
    /// Asks run; Denies stay refused.
    AllowAsks,
    /// Asks and Denies run; Shield's protected state stays protected.
    AllowAll,
}

impl Mode {
    pub(crate) const ALL: [Self; 4] = [
        Self::Default,
        Self::DenyAsks,
        Self::AllowAsks,
        Self::AllowAll,
    ];

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::DenyAsks => "deny-asks",
            Self::AllowAsks => "allow-asks",
            Self::AllowAll => "allow-all",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.as_str() == text)
    }

    /// Whether this mode runs requests the policy would not run unattended.
    pub(crate) fn loosens(self) -> bool {
        matches!(self, Self::AllowAsks | Self::AllowAll)
    }

    /// Whether switching from `current` to this mode needs the person's
    /// confirmation. `default` is looser than `deny-asks`: it reopens approval
    /// routes, and on a host that cannot prompt it applies the agent's default
    /// mode, which may be allow-asks. Judging the target alone would let an
    /// agent leave deny-asks on its own.
    pub(crate) fn loosens_from(self, current: Self) -> bool {
        let rank = |mode: Self| match mode {
            Self::DenyAsks => 0,
            Self::Default => 1,
            Self::AllowAsks => 2,
            Self::AllowAll => 3,
        };
        rank(self) > rank(current)
    }

    /// Whether policy Asks run without a prompt.
    pub(crate) fn allows_asks(self) -> bool {
        self.loosens()
    }

    /// Whether policy Denies run.
    pub(crate) fn allows_denies(self) -> bool {
        self == Self::AllowAll
    }

    pub(crate) fn effect(self) -> &'static str {
        match self {
            Self::Default => {
                "Policy Asks prompt where the host can; a host that cannot prompt applies its agent's default mode (deny-asks unless the policy files set allow-asks)."
            }
            Self::DenyAsks => {
                "Policy Asks are refused without a prompt and without an approval route."
            }
            Self::AllowAsks => "Policy Asks run without a prompt; policy Denies stay refused.",
            Self::AllowAll => {
                "Policy Asks and Denies run without a prompt. Shield's policy files, state, history and this session's mode stay protected."
            }
        }
    }
}

/// The hook environment variable that carries a launch token.
pub(crate) const TOKEN_ENV: &str = "SHIELD_LAUNCH_TOKEN";
const FILE: &str = "session-modes.json";
const LOCK: &str = "session-modes.lock";
const VERSION: u32 = 1;
/// Age limit for mode records other than deny-asks, and for a claimed tightening token.
const MODE_LIFETIME: u64 = 30 * 86_400_000;
/// An unclaimed launch token is valid this long after issue.
const TOKEN_LIFETIME: u64 = 86_400_000;
/// Settled ledger rows stay this long after expiry, so a reuse reads "used".
const TOKEN_RETAIN: u64 = 86_400_000;
const MAX_SESSIONS: usize = 1024;
const MAX_TOKENS: usize = 256;
const MAX_FILE: u64 = 1024 * 1024;
const TOKEN_PREFIX: &str = "slt1";

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger {
    version: u32,
    #[serde(default)]
    sessions: BTreeMap<String, Entry>,
    #[serde(default)]
    tokens: BTreeMap<String, Token>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    agent: String,
    mode: Mode,
    /// `set` for a CLI or MCP switch, `launch` for a claimed launch token, and
    /// `launch-refused` when a presented token could not be claimed.
    source: String,
    set_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    agent: String,
    mode: Mode,
    digest: String,
    issued: u64,
    expires: u64,
    claimed: Option<u64>,
}

impl Token {
    fn valid_until(&self) -> u64 {
        match self.claimed {
            Some(claimed) if !self.mode.loosens() => claimed.saturating_add(MODE_LIFETIME),
            _ => self.expires,
        }
    }
}

/// A session's mode as a hook applies it, with a notice when a presented
/// launch token could not be claimed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Effective {
    pub(crate) mode: Mode,
    pub(crate) notice: Option<String>,
}

fn key(agent: &str, session: &str) -> String {
    crate::policy::fingerprint(json!([agent, session]).to_string().as_bytes())
}

fn legacy_key(agent: &str, session: &str) -> Option<String> {
    (agent == "copilot-cli").then(|| key("copilot", session))
}

fn lookup<'a>(ledger: &'a Ledger, agent: &str, session: &str, now: u64) -> Option<&'a Entry> {
    ledger
        .sessions
        .get(&key(agent, session))
        .or_else(|| legacy_key(agent, session).and_then(|legacy| ledger.sessions.get(&legacy)))
        .filter(|entry| live(entry, now))
}

/// The per-user state folder: `$HOME/.shield`, or `%LOCALAPPDATA%\.shield`.
#[cfg_attr(
    test,
    expect(
        clippy::unnecessary_wraps,
        reason = "unit tests use a fixed folder; release builds can lack a home folder"
    )
)]
fn directory() -> Result<PathBuf, Error> {
    // Each test process gets its own ledger. A process ID alone is reused
    // across runs, and a later test would inherit a mode an earlier one set,
    // such as allow-all running a policy Deny.
    #[cfg(test)]
    {
        static DIRECTORY: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
        Ok(DIRECTORY
            .get_or_init(|| {
                let unique = random_hex(8).expect("system randomness");
                std::env::temp_dir()
                    .join(format!("shield-unit-modes-{}-{unique}", std::process::id()))
            })
            .clone())
    }
    #[cfg(not(test))]
    {
        #[cfg(windows)]
        let base = std::env::var_os("LOCALAPPDATA");
        #[cfg(not(windows))]
        let base = std::env::var_os("HOME");
        base.map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .map(|path| path.join(".shield"))
            .ok_or(Error::Invalid(
                "session modes need a home folder; set HOME (LOCALAPPDATA on Windows)",
            ))
    }
}

fn read(dir: &Path) -> Result<Ledger, Error> {
    use std::io::Read;
    let path = dir.join(FILE);
    let file = match std::fs::File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Ledger {
                version: VERSION,
                ..Ledger::default()
            });
        }
        Err(error) => return Err(error.into()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(Error::StateCorrupt { path });
    }
    let ledger: Ledger =
        serde_json::from_slice(&bytes).map_err(|_| Error::StateCorrupt { path: path.clone() })?;
    if ledger.version != VERSION {
        return Err(Error::StateFormat {
            path,
            observed: ledger.version.to_string(),
        });
    }
    Ok(ledger)
}

fn create_private(dir: &Path) -> Result<(), Error> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(dir)?;
    #[cfg(windows)]
    crate::windows_security::make_private(dir)?;
    Ok(())
}

/// Runs `change` on the ledger under the per-user lock and saves the result
/// when it reports a change. The lock serializes hooks of every project.
fn update<T>(
    change: impl FnOnce(&mut Ledger, u64) -> Result<(T, bool), Error>,
) -> Result<T, Error> {
    use std::io::Write;
    let dir = directory()?;
    create_private(&dir)?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    lock.lock()?;
    let mut ledger = read(&dir)?;
    let now = super::clock::now_ms()?;
    let changed = prune(&mut ledger, now);
    let (value, wrote) = change(&mut ledger, now)?;
    if changed || wrote {
        let temporary = dir.join(format!(".{FILE}.{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> Result<(), Error> {
            let mut file = options.open(&temporary)?;
            file.write_all(&serde_json::to_vec(&ledger).map_err(std::io::Error::other)?)?;
            super::storage::sync(&file)?;
            super::storage::replace(&temporary, &dir.join(FILE))?;
            #[cfg(unix)]
            super::storage::sync(&std::fs::File::open(&dir)?)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        }
        result?;
    }
    Ok(value)
}

/// Retire stale rows. A deny-asks session keeps its mode until it ends or
/// the person confirms a switch.
fn prune(ledger: &mut Ledger, now: u64) -> bool {
    let before = (ledger.sessions.len(), ledger.tokens.len());
    ledger.sessions.retain(|_, entry| live(entry, now));
    ledger.tokens.retain(|_, token| {
        let until = token.valid_until();
        let retained_until = if token.claimed.is_some() && !token.mode.loosens() {
            until
        } else {
            until.saturating_add(TOKEN_RETAIN)
        };
        now < retained_until
    });
    while ledger.sessions.len() > MAX_SESSIONS {
        if !evict_session(ledger) {
            break;
        }
    }
    before != (ledger.sessions.len(), ledger.tokens.len())
}

fn evict_session(ledger: &mut Ledger) -> bool {
    let oldest = ledger
        .sessions
        .iter()
        .filter(|(_, entry)| entry.mode != Mode::DenyAsks)
        .min_by_key(|(id, entry)| (entry.set_at, *id))
        .map(|(id, _)| id.clone());
    oldest.is_some_and(|id| ledger.sessions.remove(&id).is_some())
}

fn reserve_session(ledger: &mut Ledger, key: &str) -> Result<(), Error> {
    if ledger.sessions.len() >= MAX_SESSIONS
        && !ledger.sessions.contains_key(key)
        && !evict_session(ledger)
    {
        return Err(Error::Invalid(
            "session mode storage is full of deny-asks sessions",
        ));
    }
    Ok(())
}

fn live(entry: &Entry, now: u64) -> bool {
    entry.mode == Mode::DenyAsks || now < entry.set_at.saturating_add(MODE_LIFETIME)
}

/// The mode a hook applies to `[agent, session]`. A session without a mode
/// claims a presented launch token. Invalid or spent tokens leave a notice.
/// If the ledger cannot be checked or a mode cannot be recorded, hold Asks.
pub(crate) fn resolve(agent: &str, session: &str, token: Option<&std::ffi::OsStr>) -> Effective {
    let key = key(agent, session);
    let now = super::clock::best_effort_ms();
    let unavailable = || Effective {
        mode: Mode::DenyAsks,
        notice: Some(match token {
            Some(_) => format!(
                "Shield: the launch token in {TOKEN_ENV} could not be checked or recorded, so this session uses deny-asks."
            ),
            None => {
                "Shield: the session mode could not be checked, so this session uses deny-asks."
                    .into()
            }
        }),
    };
    let Ok(ledger) = directory().and_then(|dir| read(&dir)) else {
        return unavailable();
    };
    if let Some(entry) = lookup(&ledger, agent, session, now) {
        return Effective {
            mode: entry.mode,
            notice: None,
        };
    }
    let Some(token) = token else {
        return Effective {
            mode: Mode::Default,
            notice: None,
        };
    };
    match claim(agent, session, &key, token) {
        Ok(Ok(mode)) => Effective { mode, notice: None },
        Ok(Err(reason)) => Effective {
            mode: Mode::Default,
            notice: Some(format!(
                "Shield: the launch token in {TOKEN_ENV} was not applied ({reason}), so this session uses the default mode."
            )),
        },
        Err(_) => unavailable(),
    }
}

/// Claims `token` for the session `key`, recording the outcome so later
/// calls of the same session neither claim again nor repeat the notice.
fn claim(
    agent: &str,
    session: &str,
    key: &str,
    token: &std::ffi::OsStr,
) -> Result<Result<Mode, &'static str>, Error> {
    let parsed = token.to_str().and_then(parse_token);
    update(|ledger, now| {
        // Another hook of this session may have claimed it since our read.
        // `update` already pruned ended modes.
        if let Some(entry) = lookup(ledger, agent, session, now) {
            return Ok((Ok(entry.mode), false));
        }
        reserve_session(ledger, key)?;
        let outcome = match parsed {
            None => Err("it is malformed"),
            Some((id, secret)) => match ledger
                .tokens
                .get_mut(id)
                .filter(|row| row.digest == crate::policy::fingerprint(secret.as_bytes()))
            {
                None => Err("it is unknown or expired"),
                Some(row) if crate::agents::canonical_id(&row.agent) != agent => {
                    Err("it was issued for another agent")
                }
                Some(row) if row.claimed.is_some() && row.mode.loosens() => {
                    Err("another session already used it")
                }
                Some(row) if now >= row.valid_until() => Err("it is unknown or expired"),
                Some(row) => {
                    row.claimed.get_or_insert(now);
                    Ok(row.mode)
                }
            },
        };
        ledger.sessions.insert(
            key.to_owned(),
            Entry {
                agent: agent.to_owned(),
                mode: *outcome.as_ref().unwrap_or(&Mode::Default),
                source: if outcome.is_ok() {
                    "launch"
                } else {
                    "launch-refused"
                }
                .into(),
                set_at: now,
            },
        );
        Ok((outcome, true))
    })
}

fn parse_token(text: &str) -> Option<(&str, &str)> {
    let mut parts = text.split('.');
    let (prefix, id, secret) = (parts.next()?, parts.next()?, parts.next()?);
    let hex = |s: &str, len| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit());
    (prefix == TOKEN_PREFIX && parts.next().is_none() && hex(id, 32) && hex(secret, 64))
        .then_some((id, secret))
}

fn random_hex(bytes: usize) -> Result<String, Error> {
    use ring::rand::SecureRandom;
    let mut buffer = vec![0_u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut buffer)
        .map_err(|_| Error::Invalid("system randomness unavailable"))?;
    Ok(buffer
        .iter()
        .fold(String::with_capacity(bytes * 2), |mut hex, b| {
            use std::fmt::Write;
            let _ = write!(hex, "{b:02x}");
            hex
        }))
}

/// Issues a launch token for `agent` in `mode`. The caller is
/// responsible for any confirmation the mode needs before calling this.
pub(crate) fn issue(agent: &str, mode: Mode) -> Result<Value, Error> {
    if crate::agents::find(agent).is_none() {
        return Err(Error::Invalid("unknown agent ID"));
    }
    let (id, secret) = (random_hex(16)?, random_hex(32)?);
    let expires = update(|ledger, now| {
        if ledger.tokens.len() >= MAX_TOKENS {
            // Keep every token that can still be used. A spent allowing
            // token is safe to forget because its absence also refuses it.
            let spent = ledger
                .tokens
                .iter()
                .filter(|(_, token)| {
                    token.valid_until() <= now || token.mode.loosens() && token.claimed.is_some()
                })
                .min_by_key(|(id, token)| (token.issued, *id))
                .map(|(id, _)| id.clone());
            let Some(spent) = spent else {
                return Err(Error::Invalid(
                    "launch token storage is full of live tokens",
                ));
            };
            ledger.tokens.remove(&spent);
        }
        let expires = now.saturating_add(TOKEN_LIFETIME);
        ledger.tokens.insert(
            id.clone(),
            Token {
                agent: agent.into(),
                mode,
                digest: crate::policy::fingerprint(secret.as_bytes()),
                issued: now,
                expires,
                claimed: None,
            },
        );
        Ok((expires, true))
    })?;
    Ok(json!({
        "agent": agent,
        "mode": mode.as_str(),
        "variable": TOKEN_ENV,
        "value": format!("{TOKEN_PREFIX}.{id}.{secret}"),
        "expires_at": crate::evidence::format_utc(expires / 1000),
    }))
}

/// Ends the mode of a session that ended.
pub(crate) fn end(agent: &str, session: &str) {
    let key = key(agent, session);
    let legacy = legacy_key(agent, session);
    let present = directory().and_then(|dir| read(&dir)).is_ok_and(|ledger| {
        ledger.sessions.contains_key(&key)
            || legacy
                .as_ref()
                .is_some_and(|legacy| ledger.sessions.contains_key(legacy))
    });
    if present {
        let _ = update(|ledger, _| {
            let mut removed = ledger.sessions.remove(&key).is_some();
            if let Some(legacy) = &legacy {
                removed |= ledger.sessions.remove(legacy).is_some();
            }
            Ok(((), removed))
        });
    }
}

fn stored(agent: &str, session: &str) -> Result<Option<Entry>, Error> {
    let now = super::clock::best_effort_ms();
    Ok(lookup(&read(&directory()?)?, agent, session, now).cloned())
}

/// The session a CLI or MCP call names: its `session_ref`, or the session the
/// MCP host reported for this connection.
fn target(context: &Context, args: &Value) -> Result<(String, String, Option<String>), Error> {
    match args.get("session_ref") {
        Some(Value::String(reference)) => {
            let (agent, session) = super::session_grants::conversation(context, reference)?;
            Ok((agent, session, Some(reference.clone())))
        }
        Some(_) => Err(Error::Invalid("session_ref must be a string")),
        None => match (context.agent.as_deref(), context.session_id.as_deref()) {
            (Some(agent), Some(session)) if crate::agents::find(agent).is_some() => {
                Ok((agent.into(), session.into(), None))
            }
            _ => Err(Error::Invalid(
                "session_unavailable: pass the session_ref a Shield hook reported for this session",
            )),
        },
    }
}

fn fields(args: &Value, allowed: &[&str]) -> Result<(), Error> {
    if args
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err(Error::Invalid("unexpected session mode argument"))
    }
}

fn requested(args: &Value) -> Result<Mode, Error> {
    args["mode"]
        .as_str()
        .and_then(Mode::parse)
        .ok_or(Error::Invalid(
            "mode must be default, deny-asks, allow-asks or allow-all",
        ))
}

/// Why a session's mode has no effect while the project's enforcement is
/// disabled.
const INACTIVE: &str = "Shield enforcement is disabled in this project; run shield enable";

/// Whether modes take effect in `context`'s project, with the reason when
/// they do not. Unreadable state reports the mode active: hooks then refuse
/// rather than skip policy.
fn activity(context: &Context) -> (bool, Option<&'static str>) {
    let enabled = super::mode::current(Path::new(&context.project_root)).unwrap_or(true);
    (enabled, (!enabled).then_some(INACTIVE))
}

fn view(context: &Context, agent: &str, reference: Option<&str>, entry: Option<&Entry>) -> Value {
    let mode = entry.map_or(Mode::Default, |e| e.mode);
    let (active, reason) = activity(context);
    json!({
        "session_ref": reference,
        "agent": agent,
        "mode": mode.as_str(),
        "active": active,
        "reason": reason,
        "source": entry.map(|e| e.source.as_str()),
        "effect": mode.effect(),
        "ends": "when the session ends",
    })
}

/// `session_mode_show`: the mode a session's hooks apply, and whether it is
/// in effect.
pub(crate) fn show(context: &Context, args: &Value) -> Result<Value, Error> {
    fields(args, &["session_ref"])?;
    if super::uses_explicit_policy(Path::new(&context.project_root)) {
        return explicit::show(context, args);
    }
    let (agent, session, reference) = target(context, args)?;
    let entry = stored(&agent, &session)?;
    Ok(view(context, &agent, reference.as_deref(), entry.as_ref()))
}

/// The confirmation a switch needs: `Some` only when it loosens the
/// session's current mode. Tightening and unchanged switches need none.
pub(crate) struct Confirmation {
    pub(crate) message: String,
    pub(crate) arguments: Option<Value>,
}

pub(crate) fn confirmation(context: &Context, args: &Value) -> Result<Option<Confirmation>, Error> {
    fields(args, &["session_ref", "mode"])?;
    if super::uses_explicit_policy(Path::new(&context.project_root)) {
        return explicit::confirmation(context, args);
    }
    let mode = requested(args)?;
    let (agent, session, reference) = target(context, args)?;
    let current = stored(&agent, &session)?.map_or(Mode::Default, |entry| entry.mode);
    if !mode.loosens_from(current) {
        return Ok(None);
    }
    let host = crate::agents::find(&agent).map_or(agent.as_str(), |a| a.spec().label);
    Ok(Some(Confirmation {
        arguments: None,
        message: format!(
            "Switch this {host} session to Shield's {mode} mode?\n\nSession: {}\n{}\n\nThe mode applies to this conversation only and ends when it ends. Agents cannot approve this change.",
            reference.as_deref().unwrap_or(session.as_str()),
            mode.effect(),
            mode = mode.as_str(),
        ),
    }))
}

/// `session_mode_set`: switch a session's mode. A switch that loosens it
/// takes effect only with `confirmed`, which only the person's answer to
/// [`confirmation`] supplies.
///
/// # Errors
/// [`Error::ApprovalRequired`] for an unconfirmed loosening switch.
pub(crate) fn set(context: &Context, args: &Value, confirmed: bool) -> Result<Value, Error> {
    if super::uses_explicit_policy(Path::new(&context.project_root)) {
        return explicit::set(context, args, confirmed);
    }
    fields(args, &["session_ref", "mode"])?;
    let mode = requested(args)?;
    let (agent, session, reference) = target(context, args)?;
    let key = key(&agent, &session);
    let legacy = legacy_key(&agent, &session);
    let (previous, entry) = update(|ledger, now| {
        // `update` already pruned ended modes.
        let current = lookup(ledger, &agent, &session, now);
        let previous = current.map_or(Mode::Default, |e| e.mode);
        if let Some(unchanged) = current.filter(|e| e.mode == mode) {
            return Ok(((previous, unchanged.clone()), false));
        }
        // Rechecked under the lock: the mode may have changed since the
        // confirmation was shown.
        if mode.loosens_from(previous) && !confirmed {
            return Err(Error::ApprovalRequired);
        }
        if let Some(legacy) = &legacy {
            ledger.sessions.remove(legacy);
        }
        reserve_session(ledger, &key)?;
        let entry = Entry {
            agent: agent.clone(),
            mode,
            source: "set".into(),
            set_at: now,
        };
        ledger.sessions.insert(key.clone(), entry.clone());
        Ok(((previous, entry), true))
    })?;
    let mut value = view(context, &agent, reference.as_deref(), Some(&entry));
    value["previous_mode"] = json!(previous.as_str());
    Ok(value)
}

pub(crate) fn require_legacy(context: &Context) -> Result<(), Error> {
    if super::uses_explicit_policy(Path::new(&context.project_root)) {
        return Err(Error::Invalid(
            "explicit project policy uses reviewed rules and exact approvals",
        ));
    }
    Ok(())
}

/// What `status` and `doctor` report: the connection's session mode when the
/// host identified its session, the mode a new session starts in, and whether
/// modes take effect while enforcement is `enabled`.
pub(super) fn summary(context: &Context, state: &super::model::State, explicit: bool) -> Value {
    let enabled = state.settings.enabled();
    let current = match (context.agent.as_deref(), context.session_id.as_deref()) {
        (Some(agent), Some(session)) if explicit => {
            json!(explicit::current(state, agent, session).as_str())
        }
        (Some(agent), Some(session)) => match stored(agent, session) {
            Ok(entry) => json!(entry.map_or(Mode::Default, |e| e.mode).as_str()),
            Err(_) => json!("unavailable"),
        },
        _ => Value::Null,
    };
    json!({
        "session": current,
        "default": Mode::Default.as_str(),
        "active": enabled,
        "reason": (!enabled).then_some(INACTIVE),
        "inspect": "session_mode_show",
    })
}
