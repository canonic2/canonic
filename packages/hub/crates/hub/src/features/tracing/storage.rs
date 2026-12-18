#[cfg(target_os = "macos")]
use super::settings;
#[cfg(any(target_os = "macos", test))]
use super::{Coverage, Tags, Tokens, derived_id, model_id};
use super::{Kind, Outcome, Source, Span, VERSION};
use crate::workspaces::{Error, Result, model, storage};
use fs2::FileExt as _;
#[cfg(any(target_os = "macos", test))]
use std::time::Instant;
use std::{
    fs::{self, File},
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

const DIRECTORY: &str = "agent-traces";
const MAX_BYTES: u64 = 16 * 1024;

/// The instant at which this process stops waiting for the store lock. A
/// native hook runs under the host's timeout, so it gives up with `trace_busy`
/// and loses that one event instead of holding up the agent. Only macOS sets it.
static GIVE_UP: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
pub(super) fn wait_for_lock_until(deadline: std::time::Instant) {
    let _ = GIVE_UP.set(deadline);
}

#[cfg(any(target_os = "macos", test))]
pub(crate) struct Launch<'a> {
    pub(crate) workspace: &'a str,
    pub(crate) execution: &'a str,
    pub(crate) agent: &'a str,
    pub(crate) requested_model: Option<&'a str>,
    pub(crate) tags: Tags,
    /// Provenance supplied by Hub's caller observation, never a request field.
    pub(crate) parent: Option<&'a str>,
    pub(crate) relay: bool,
    /// Verified, consumed continuation from the same relay connection.
    pub(crate) resumed_session: Option<&'a str>,
}

#[cfg(any(target_os = "macos", test))]
pub(crate) struct Capture {
    root: PathBuf,
    session: Span,
    turn: Option<Span>,
    started: Instant,
    resumed: bool,
    _leases: Vec<File>,
}

#[cfg(any(target_os = "macos", test))]
impl Capture {
    #[cfg(target_os = "macos")]
    pub(crate) fn begin(root: &Path, launch: Launch<'_>) -> Result<Option<Self>> {
        let config = settings(root)?;
        if config.disabled {
            return Ok(None);
        }
        let caller = crate::workspaces::closure::caller::Caller::current();
        let parent = if launch.relay {
            let state = storage::Store::snapshot(root)?;
            caller.direct_agent(&state)
        } else {
            None
        };
        let parent = match parent {
            Some(parent) => Some(parent),
            None => super::native_sessions::parent(root, caller.trace_process())?,
        };
        let launch = Launch {
            parent: parent.as_deref().or(launch.parent),
            ..launch
        };
        let project = storage::root_id(root)?;
        let store = Store::open(root, true)?.expect("write opens trace store");
        Self::admit(root, &store, project, &config.tags, launch).map(Some)
    }

    pub(super) fn admit(
        root: &Path,
        store: &Store,
        project: String,
        defaults: &Tags,
        launch: Launch<'_>,
    ) -> Result<Self> {
        let started = Instant::now();
        validate_id(launch.execution)?;
        validate_id(launch.workspace)?;
        let resumed = launch
            .resumed_session
            .map(|id| store.read(id))
            .transpose()?
            .flatten();
        if resumed.as_ref().is_some_and(|span| {
            span.kind != Kind::Session
                || span.workspace_id != launch.workspace
                || span.project_id != project
                || span.agent != launch.agent
                || span.source != Source::HubRelay
        }) {
            return Err(invalid());
        }
        let parent = launch
            .parent
            .map(|id| store.read(id))
            .transpose()?
            .flatten();
        let inherited = resumed.as_ref().or(parent.as_ref()).map(|span| &span.tags);
        let (tags, omitted_tags) = launch
            .tags
            .with_fallbacks(inherited, resumed.is_none().then_some(defaults));
        let requested_model = model_id(launch.requested_model);
        let is_resume = resumed.is_some();
        let mut session = resumed.unwrap_or_else(|| {
            let (id, source) = if launch.relay {
                let id = derived_id(&format!("agent-session:{}", launch.execution));
                (id, Source::HubRelay)
            } else {
                (launch.execution.to_owned(), Source::HubTerminal)
            };
            let mut session = Span::session(id, project, launch.workspace, launch.agent, source);
            if let Some(parent) = &parent {
                session.trace_id.clone_from(&parent.trace_id);
                session.parent_span_id = Some(parent.id.clone());
            }
            session.tags.clone_from(&tags);
            session.omitted_tags = omitted_tags;
            session.requested_model.clone_from(&requested_model);
            session
        });
        let turn = launch.relay.then(|| Span {
            tags,
            requested_model,
            omitted_tags,
            ..session.child(launch.execution.to_owned(), Kind::Turn)
        });
        if (!is_resume && store.read(&session.id)?.is_some())
            || (turn.is_some() && store.read(launch.execution)?.is_some())
        {
            return Err(Error::new(
                "trace_replay",
                "The trace already contains this launch",
            ));
        }
        let mut leases = vec![store.lease(&session.id)?];
        if let Some(turn) = &turn {
            leases.push(store.lease(&turn.id)?);
        }
        session.outcome = Outcome::Incomplete;
        session.ended_at = None;
        session.elapsed_ms = None;
        store.write(&session)?;
        if let Some(turn) = &turn {
            store.write(turn)?;
        }
        Ok(Self {
            root: root.to_owned(),
            session,
            turn,
            started,
            resumed: is_resume,
            _leases: leases,
        })
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session.id
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn identify(&self, value: &mut serde_json::Map<String, serde_json::Value>) {
        value.insert("trace_id".into(), serde_json::json!(self.session.trace_id));
        value.insert(
            "span_id".into(),
            serde_json::json!(self.turn.as_ref().unwrap_or(&self.session).id),
        );
    }

    /// Settles work that supplied no usage evidence.
    pub(crate) fn settle(self, outcome: Outcome) -> Result<()> {
        self.finish(outcome, Coverage::Unknown, Tokens::default(), None)
    }

    pub(crate) fn finish(
        mut self,
        outcome: Outcome,
        coverage: Coverage,
        tokens: Tokens,
        observed_model: Option<&str>,
    ) -> Result<()> {
        let elapsed = self.started.elapsed();
        // A disconnect must release ownership even while inspection holds the
        // trace lock. The durable intent remains available for recovery.
        let wait = !matches!(outcome, Outcome::Cancelled | Outcome::Interrupted);
        let store = Store::open_locked(&self.root, false, wait)?.ok_or_else(invalid)?;
        // A configured host hook may have supplied additional evidence.
        self.session = store.read(&self.session.id)?.ok_or_else(invalid)?;
        if let Some(turn) = &mut self.turn {
            *turn = store.read(&turn.id)?.ok_or_else(invalid)?;
        }
        self.session.finish(outcome, elapsed);
        if self.resumed {
            // An idle interval between turns is not measured wall work.
            self.session.elapsed_ms = None;
        }
        let measured = self.turn.as_mut().unwrap_or(&mut self.session);
        measured.finish(outcome, elapsed);
        if let Some(model) = model_id(observed_model) {
            measured.observed_model = Some(model);
        }
        if coverage != Coverage::Unknown {
            measured.tokens = tokens;
            measured.token_coverage = coverage;
        }
        if let Some(turn) = &self.turn {
            store.write(turn)?;
        }
        store.write(&self.session)
    }
}

pub(super) struct Store {
    path: PathBuf,
    _lock: File,
}

#[cfg(target_os = "macos")]
pub(crate) fn terminal_identity(root: &Path, id: &str, result: &mut serde_json::Value) {
    let identity = Store::open(root, false)
        .and_then(|store| store.map(|store| store.read(id)).transpose())
        .map(Option::flatten);
    match identity {
        Ok(Some(span)) => {
            result["trace_id"] = serde_json::json!(span.trace_id);
            result["span_id"] = serde_json::json!(span.id);
        }
        Err(error) => {
            result["trace_status"] = serde_json::json!("unavailable");
            result["trace_error"] = serde_json::json!(error.code);
        }
        Ok(None) => {
            let status = if settings(root).is_ok_and(|settings| settings.disabled) {
                "disabled"
            } else {
                "unavailable"
            };
            result["trace_status"] = serde_json::json!(status);
        }
    }
}

impl Store {
    /// Small private indexes use a separate filename namespace so retained
    /// span scans never treat them as spans. Older readers ignore these files.
    pub(super) fn index<T: serde::de::DeserializeOwned>(
        &self,
        namespace: &str,
        id: &str,
    ) -> Result<Option<T>> {
        let path = self.index_path(namespace, id)?;
        if missing(&path)? {
            return Ok(None);
        }
        let bytes = Self::index_bytes(&path)?;
        let header: serde_json::Value = storage::decode(&bytes)?;
        if header["version"] != 1 {
            return Err(Error::new(
                "trace_version",
                "The trace index requires a compatible Hub version",
            ));
        }
        serde_json::from_value(header["value"].clone())
            .map(Some)
            .map_err(|_| invalid())
    }

    #[cfg(any(target_os = "macos", test))]
    pub(super) fn write_index<T: serde::Serialize>(
        &self,
        namespace: &str,
        id: &str,
        value: &T,
    ) -> Result<()> {
        let path = self.index_path(namespace, id)?;
        let bytes = storage::encode(&serde_json::json!({"version":1,"value":value}))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        if !missing(&path)? {
            let existing = Self::index_bytes(&path)?;
            let header: serde_json::Value = storage::decode(&existing)?;
            if header["version"] != 1 {
                return Err(Error::new(
                    "trace_version",
                    "The trace index requires a compatible Hub version",
                ));
            }
            if existing == bytes {
                return Ok(());
            }
        }
        storage::atomic(&path, &bytes)
    }

    fn index_path(&self, namespace: &str, id: &str) -> Result<PathBuf> {
        validate_id(id)?;
        if namespace.is_empty()
            || !namespace
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
        {
            return Err(invalid());
        }
        Ok(self.path.join(format!("{namespace}-{id}.json")))
    }

    fn index_bytes(path: &Path) -> Result<Vec<u8>> {
        storage::regular(path)?;
        let mut bytes = Vec::new();
        storage::options()
            .read(true)
            .open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        Ok(bytes)
    }

    pub(super) fn open(root: &Path, create: bool) -> Result<Option<Self>> {
        Self::open_locked(root, create, true)
    }

    fn open_locked(root: &Path, create: bool, wait: bool) -> Result<Option<Self>> {
        let path = root.join(DIRECTORY);
        if create {
            storage::private_directory(root)?;
            storage::directory(&path)?;
        } else if missing(&path)? {
            return Ok(None);
        }
        storage::private_directory(&path)?;
        let lock = lock_file(&path.join("lock"), create)?;
        if let Some(&deadline) = GIVE_UP.get().filter(|_| wait) {
            Self::lock_before(&lock, deadline)?;
        } else if wait {
            fs2::FileExt::lock_exclusive(&lock)?;
        } else if let Err(error) = lock.try_lock_exclusive() {
            return Err(if error.kind() == ErrorKind::WouldBlock {
                busy()
            } else {
                error.into()
            });
        }
        Ok(Some(Self { path, _lock: lock }))
    }

    /// Flock has no timed wait, so retry with a short backoff until `deadline`.
    fn lock_before(lock: &File, deadline: std::time::Instant) -> Result<()> {
        let mut pause = std::time::Duration::from_millis(1);
        loop {
            match lock.try_lock_exclusive() {
                Ok(()) => return Ok(()),
                Err(error) if error.kind() != ErrorKind::WouldBlock => return Err(error.into()),
                Err(_) => {}
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(busy());
            }
            std::thread::sleep(pause.min(left));
            pause = (pause * 2).min(std::time::Duration::from_millis(50));
        }
    }

    fn record(&self, id: &str) -> PathBuf {
        self.path.join(format!("{id}.json"))
    }

    pub(super) fn read(&self, id: &str) -> Result<Option<Span>> {
        let Some(mut span) = self.raw(id)? else {
            return Ok(None);
        };
        span.trace_id = self.resolve_trace(&span.trace_id)?;
        Ok(Some(span))
    }

    fn raw(&self, id: &str) -> Result<Option<Span>> {
        #[derive(serde::Deserialize)]
        struct Header {
            version: u32,
        }

        validate_id(id)?;
        let path = self.record(id);
        if missing(&path)? {
            return Ok(None);
        }
        storage::regular(&path)?;
        let mut bytes = Vec::new();
        File::open(path)?
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(invalid());
        }
        let version = storage::decode::<Header>(&bytes)
            .map_err(|_| invalid())?
            .version;
        if !(1..=VERSION).contains(&version) {
            return Err(Error::new(
                "trace_version",
                "The trace requires a compatible Hub version",
            ));
        }
        let span = storage::decode::<Span>(&bytes).map_err(|_| invalid())?;
        if !span.valid(id) {
            return Err(invalid());
        }
        Ok(Some(span))
    }

    /// Native operation evidence can join an already-admitted unlinked trace.
    /// Resolve the small alias chain instead of scanning/re-writing every span.
    pub(super) fn resolve_trace(&self, id: &str) -> Result<String> {
        validate_id(id)?;
        let mut current = id.to_owned();
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..128 {
            if !seen.insert(current.clone()) {
                return Err(invalid());
            }
            let Some(next) = self.index::<String>("trace-alias", &current)? else {
                return Ok(current);
            };
            validate_id(&next)?;
            current = next;
        }
        Err(invalid())
    }

    #[cfg(any(unix, test))]
    pub(super) fn write(&self, span: &Span) -> Result<()> {
        let span = Span {
            version: VERSION,
            ..span.clone()
        };
        let bytes = storage::encode(&span)?;
        if bytes.len() as u64 > MAX_BYTES || !span.valid(&span.id) {
            return Err(invalid());
        }
        storage::atomic(&self.record(&span.id), &bytes)
    }

    #[cfg(any(unix, test))]
    pub(super) fn lease(&self, id: &str) -> Result<File> {
        let file = lock_file(&self.path.join(format!("{id}.lease")), true)?;
        file.try_lock_exclusive()
            .map_err(|_| Error::new("trace_busy", "This trace span is active"))?;
        Ok(file)
    }

    pub(super) fn active(&self, id: &str) -> Result<bool> {
        let path = self.path.join(format!("{id}.lease"));
        if missing(&path)? {
            #[cfg(target_os = "macos")]
            return super::native_sessions::active(self, id);
            #[cfg(not(target_os = "macos"))]
            return Ok(false);
        }
        let lease = lock_file(&path, false)?;
        match lease.try_lock_exclusive() {
            Ok(()) => {
                #[cfg(target_os = "macos")]
                return super::native_sessions::active(self, id);
                #[cfg(not(target_os = "macos"))]
                Ok(false)
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => Ok(true),
            Err(error) => Err(error.into()),
        }
    }

    fn host_thread_active(&self, span: &Span) -> Result<bool> {
        if !matches!(span.source, Source::HostThread | Source::Native)
            || span.outcome != Outcome::Incomplete
        {
            return Ok(false);
        }
        match span.kind {
            Kind::Session => Ok(true),
            Kind::Turn => match &span.parent_span_id {
                Some(id) => Ok(self
                    .read(id)?
                    .is_some_and(|session| session.outcome == Outcome::Incomplete)),
                None => Ok(false),
            },
            _ => Ok(false),
        }
    }

    pub(super) fn candidates(&self, after: Option<&str>, limit: usize) -> Result<Vec<String>> {
        let mut ids = std::collections::BinaryHeap::<String>::new();
        for entry in fs::read_dir(&self.path)? {
            let path = entry?.path();
            let Some(id) = record_id(&path) else {
                continue;
            };
            if after.is_some_and(|after| id <= after)
                || (ids.len() == limit && ids.peek().is_some_and(|last| id >= last.as_str()))
            {
                continue;
            }
            ids.push(id.to_owned());
            if ids.len() > limit {
                ids.pop();
            }
        }
        Ok(ids.into_sorted_vec())
    }

    pub(super) fn prune(&self, cutoff: u64, apply: bool) -> Result<usize> {
        let mut count = 0;
        let mut retained = std::collections::BTreeSet::new();
        let mut unknown = false;
        for entry in fs::read_dir(&self.path)? {
            let path = entry?.path();
            let Some(id) = record_id(&path) else { continue };
            let Ok(Some(span)) = self.raw(id) else {
                unknown = true;
                continue;
            };
            if span.ended_at.unwrap_or(span.started_at) >= cutoff
                || self.active(span.owner_span_id.as_deref().unwrap_or(id))?
                || self.host_thread_active(&span)?
            {
                retained.insert(span.trace_id.clone());
                continue;
            }
            if apply {
                fs::remove_file(&path)?;
                let lease = self.path.join(format!("{id}.lease"));
                if !missing(&lease)? {
                    fs::remove_file(lease)?;
                }
            }
            count += 1;
        }
        if apply {
            self.prune_indexes(retained, unknown)?;
            storage::sync(&File::open(&self.path)?)?;
        }
        Ok(count)
    }

    fn prune_indexes(
        &self,
        retained: std::collections::BTreeSet<String>,
        mut unknown: bool,
    ) -> Result<()> {
        let mut needed = std::collections::BTreeSet::new();
        for mut trace in retained {
            for hop in 0..128 {
                if !needed.insert(trace.clone()) {
                    break;
                }
                match self.index::<String>("trace-alias", &trace) {
                    Ok(Some(next)) if model::valid_id(&next) => {
                        trace = next;
                        if hop == 127 {
                            unknown = true;
                        }
                    }
                    Ok(None) => break,
                    _ => {
                        unknown = true;
                        break;
                    }
                }
            }
        }
        for entry in fs::read_dir(&self.path)? {
            let path = entry?.path();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let Some((namespace, id)) = path
                .file_stem()
                .and_then(|name| name.to_str())
                .and_then(|name| name.rsplit_once('-'))
            else {
                continue;
            };
            if !model::valid_id(id)
                || !matches!(
                    namespace,
                    "trace-alias"
                        | "native-process"
                        | "native-span"
                        | "claude-cursor"
                        | "hook-host"
                )
            {
                continue;
            }
            let Ok(Some(value)) = self.index::<serde_json::Value>(namespace, id) else {
                continue;
            };
            // Preserve unsupported index versions and unknown span formats.
            // An alias stays while any surviving raw trace needs its chain.
            let stale = if namespace == "trace-alias" {
                !unknown && !needed.contains(id) && value.as_str().is_some_and(model::valid_id)
            } else {
                value["owner"]
                    .as_str()
                    .filter(|owner| model::valid_id(owner))
                    .is_some_and(|owner| matches!(self.raw(owner), Ok(None)))
            };
            if stale {
                fs::remove_file(path)?;
            }
        }
        Ok(())
    }
}

fn record_id(path: &Path) -> Option<&str> {
    path.file_stem()
        .and_then(|name| name.to_str())
        .filter(|name| {
            path.extension()
                .is_some_and(|extension| extension == "json")
                && model::valid_id(name)
        })
}

fn invalid() -> Error {
    Error::new(
        "trace_invalid",
        "The trace record is invalid or unavailable",
    )
}

fn busy() -> Error {
    Error::new("trace_busy", "The project trace store is busy")
}

pub(super) fn validate_id(id: &str) -> Result<()> {
    if !model::valid_id(id) {
        return Err(Error::new(
            "trace_id",
            "A trace or span ID requires 32 lowercase hexadecimal digits",
        ));
    }
    Ok(())
}

fn missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error.into()),
    }
}

fn lock_file(path: &Path, create: bool) -> Result<File> {
    if create && missing(path)? {
        match storage::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => return Ok(file),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    storage::regular(path)?;
    Ok(storage::options().read(true).write(true).open(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const PROJECT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const FIRST: &str = "11111111111111111111111111111111";
    const SECOND: &str = "22222222222222222222222222222222";
    const CHILD: &str = "cccccccccccccccccccccccccccccccc";
    const TURN: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const RESUME: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

    fn launch<'a>(workspace: &'a str, execution: &'a str, relay: bool) -> Launch<'a> {
        Launch {
            workspace,
            execution,
            agent: "codex",
            requested_model: Some("model-requested"),
            tags: Tags::default(),
            parent: None,
            relay,
            resumed_session: None,
        }
    }

    fn admit(root: &Path, launch: Launch<'_>) -> Result<Capture> {
        let store = Store::open(root, true)?.expect("trace store");
        let defaults = Tags::try_from(BTreeMap::from([("experiment".into(), "code-tool".into())]))
            .expect("valid defaults");
        Capture::admit(root, &store, PROJECT.into(), &defaults, launch)
    }

    #[test]
    fn delegated_and_resumed_turns_keep_direct_parentage_and_individual_usage() {
        let folder = tempfile::tempdir().expect("temporary directory");
        let root = folder.path().join("state");
        storage::directory(&root).expect("private project state");
        let mut terminal = launch(FIRST, FIRST, false);
        terminal.tags = Tags::try_from(BTreeMap::from([("library".into(), "graphify".into())]))
            .expect("valid tags");
        let owner = admit(&root, terminal).expect("terminal session");

        let mut relay = launch(SECOND, TURN, true);
        relay.parent = Some(FIRST);
        relay.tags = Tags::try_from(BTreeMap::from([("library".into(), "serena".into())]))
            .expect("valid tags");
        let run = admit(&root, relay).expect("relay turn");
        let session = run.session_id().to_owned();

        let mut child = launch(FIRST, CHILD, false);
        child.parent = Some(TURN);
        let child = admit(&root, child).expect("grandchild session");
        assert_eq!(child.session.parent_span_id.as_deref(), Some(TURN));
        assert_eq!(child.session.trace_id, FIRST);
        assert_eq!(child.session.tags.as_map()["library"], "serena");
        assert_eq!(child.session.tags.as_map()["experiment"], "code-tool");

        let tokens = Tokens {
            input: Some(20),
            ..Tokens::default()
        };
        run.finish(
            Outcome::Completed,
            Coverage::Partial,
            tokens,
            Some("provider/model-observed"),
        )
        .expect("settle native observation");
        let mut followup = launch(SECOND, RESUME, true);
        followup.resumed_session = Some(&session);
        let next = admit(&root, followup).expect("verified continuation");
        assert_eq!(next.session_id(), session);
        assert_eq!(
            next.turn.as_ref().expect("turn").parent_span_id.as_deref(),
            Some(session.as_str())
        );
        drop(next);
        drop(owner);

        let store = Store::open(&root, false)
            .expect("read after restart")
            .expect("trace store");
        let turn = store.read(TURN).expect("read turn").expect("retained turn");
        assert_eq!(turn.tokens, tokens);
        assert_eq!(turn.requested_model.as_deref(), Some("model-requested"));
        assert_eq!(
            turn.observed_model.as_deref(),
            Some("provider/model-observed")
        );
        assert_eq!(turn.token_coverage, Coverage::Partial);
        assert_eq!(
            store
                .read(&session)
                .expect("read session")
                .expect("retained session")
                .tokens,
            Tokens::default()
        );
        assert_eq!(
            store
                .read(RESUME)
                .expect("read turn")
                .expect("retained intent")
                .outcome,
            Outcome::Incomplete
        );
        drop(store);
        assert_eq!(
            admit(&root, launch(FIRST, FIRST, false))
                .err()
                .expect("replay refused")
                .code,
            "trace_replay"
        );
    }

    #[test]
    fn tags_accept_short_identifiers_only() {
        assert!(serde_json::from_str::<Tags>(r#"{"library":"serena"}"#).is_ok());
        assert!(serde_json::from_str::<Tags>(r#"{"library":"text with spaces"}"#).is_err());
        assert!(serde_json::from_str::<Tags>(r#"{"":"serena"}"#).is_err());
    }

    #[test]
    fn old_spans_migrate_on_write_and_newer_indexes_are_preserved() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let span = Span::session(
            FIRST.into(),
            PROJECT.into(),
            SECOND,
            "claude",
            Source::Native,
        );
        let mut old = serde_json::to_value(&span).unwrap();
        old["version"] = serde_json::json!(1);
        old.as_object_mut().unwrap().remove("measurement");
        storage::atomic(&store.record(FIRST), &storage::encode(&old).unwrap()).unwrap();
        let retained = store.read(FIRST).unwrap().unwrap();
        assert_eq!(retained.version, 1);
        assert_eq!(retained.measurement, None);
        store.write(&retained).unwrap();
        assert_eq!(store.read(FIRST).unwrap().unwrap().version, VERSION);
        old["version"] = serde_json::json!(0);
        storage::atomic(&store.record(FIRST), &storage::encode(&old).unwrap()).unwrap();
        assert_eq!(store.read(FIRST).unwrap_err().code, "trace_version");
        let path = store.index_path("native-process", FIRST).unwrap();
        let future = br#"{"version":2,"value":{"future":true}}"#;
        storage::atomic(&path, future).unwrap();
        assert_eq!(
            store
                .write_index("native-process", FIRST, &true)
                .unwrap_err()
                .code,
            "trace_version"
        );
        assert_eq!(storage::read(&path).unwrap(), future);
        assert!(store.index_path("../escape", FIRST).is_err());
        assert!(
            store
                .candidates(None, 10)
                .unwrap()
                .iter()
                .all(|id| id == FIRST)
        );
    }

    #[test]
    fn retention_removes_orphan_native_indexes_but_keeps_needed_trace_aliases() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("state");
        storage::directory(&root).unwrap();
        let store = Store::open(&root, true).unwrap().unwrap();
        let retired = Span {
            outcome: Outcome::Completed,
            ..Span::session(
                FIRST.into(),
                PROJECT.into(),
                SECOND,
                "claude",
                Source::Native,
            )
        };
        let mut active = Span::session(
            SECOND.into(),
            PROJECT.into(),
            SECOND,
            "codex",
            Source::Native,
        );
        active.trace_id = FIRST.into();
        store.write(&retired).unwrap();
        store.write(&active).unwrap();
        store.write_index("trace-alias", FIRST, &CHILD).unwrap();
        store.write_index("native-span",FIRST,&serde_json::json!({"owner":FIRST,"project":PROJECT,"process":{"pid":0,"birth_seconds":0,"birth_micros":0}})).unwrap();
        store
            .write_index("claude-cursor", TURN, &serde_json::json!({"owner":FIRST}))
            .unwrap();
        store
            .write_index(
                "hook-host",
                TURN,
                &serde_json::json!({"owner":FIRST,"anchor":null}),
            )
            .unwrap();
        let cutoff = model::now().saturating_add(1);
        assert_eq!(store.prune(cutoff, true).unwrap(), 1);
        assert!(
            store
                .index::<String>("trace-alias", FIRST)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .index::<serde_json::Value>("native-span", FIRST)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .index::<serde_json::Value>("claude-cursor", TURN)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .index::<serde_json::Value>("hook-host", TURN)
                .unwrap()
                .is_none()
        );
        active.outcome = Outcome::Completed;
        store.write(&active).unwrap();
        assert_eq!(store.prune(cutoff, true).unwrap(), 1);
        assert!(
            store
                .index::<String>("trace-alias", FIRST)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn tag_overflow_keeps_capture_and_prefers_the_child_assignment() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        storage::directory(&root).expect("private state");
        let mut parent = launch(FIRST, FIRST, false);
        let mut tags = (0..15)
            .map(|n| (format!("tag{n:02}"), "assigned".to_owned()))
            .collect::<BTreeMap<_, _>>();
        tags.insert("experiment".into(), "code-tool".into());
        parent.tags = Tags::try_from(tags).expect("bounded parent tags");
        let parent = admit(&root, parent).expect("capture parent");
        let mut child = launch(SECOND, CHILD, false);
        child.parent = Some(parent.session_id());
        child.tags = Tags::try_from(BTreeMap::from([("library".into(), "serena".into())]))
            .expect("valid child assignment");
        let child = admit(&root, child).expect("capture child despite tag overflow");
        assert_eq!(child.session.tags.as_map().len(), 16);
        assert_eq!(child.session.tags.as_map()["library"], "serena");
        assert_eq!(child.session.omitted_tags, 1);
        assert_eq!(child.session.trace_id, parent.session.trace_id);
    }

    #[test]
    fn prune_previews_and_deletes_only_inactive_spans_before_cutoff() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        storage::directory(&root).expect("private state");
        let retired = admit(&root, launch(FIRST, FIRST, false)).expect("capture first session");
        let active = admit(&root, launch(SECOND, CHILD, false)).expect("capture active session");
        retired
            .finish(
                Outcome::Completed,
                Coverage::Unknown,
                Tokens::default(),
                None,
            )
            .expect("settle first session");
        let store = Store::open(&root, false)
            .expect("open trace store")
            .expect("existing trace store");
        let cutoff = model::now().saturating_add(1);
        assert_eq!(store.prune(cutoff, false).expect("preview prune"), 1);
        assert!(store.read(FIRST).expect("read previewed span").is_some());
        assert_eq!(store.prune(cutoff, true).expect("apply prune"), 1);
        assert!(store.read(FIRST).expect("read removed span").is_none());
        assert!(
            store
                .read(active.session_id())
                .expect("read active span")
                .is_some()
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_with_a_lock_deadline_gives_up_on_a_held_store_and_reopens_it_later() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        storage::directory(&root).expect("private state");
        let held = Store::open(&root, true)
            .expect("create trace store")
            .expect("store");
        let deadline = Instant::now() + std::time::Duration::from_millis(100);
        wait_for_lock_until(deadline);
        let refused = Store::open(&root, false).err().expect("held store refuses");
        assert_eq!(refused.code, "trace_busy");
        assert!(Instant::now() >= deadline);
        drop(held);
        assert!(Store::open(&root, false).expect("free store").is_some());
    }

    #[test]
    fn a_contended_store_leaves_the_interrupted_intent_and_releases_its_lease() {
        let temp = tempfile::tempdir().expect("temporary folder");
        let root = temp.path().join("state");
        storage::directory(&root).expect("private state");
        let capture = admit(&root, launch(FIRST, FIRST, false)).expect("capture session");
        let store = Store::open(&root, false)
            .expect("read trace store")
            .expect("existing store");
        assert_eq!(
            capture
                .settle(Outcome::Interrupted)
                .expect_err("lock busy")
                .code,
            "trace_busy"
        );
        assert!(!store.active(FIRST).expect("lease released"));
        assert_eq!(
            store
                .read(FIRST)
                .expect("read intent")
                .expect("retained intent")
                .outcome,
            Outcome::Incomplete
        );
    }
}
