//! Fixtures: declared starting states for command-line goals.
//!
//! A fixture is a static tree, inline files and setup commands, optionally
//! extending another fixture, with parameters substituted as `{{name}}` in
//! setup arguments, setup environment and inline file contents. Preparation
//! freezes the result in a content-addressed cache keyed by the full input
//! digest: the resolved specification chain, tree and file contents, setup
//! commands and environment, platform, the digest of every program setup
//! invokes directly and, when there is setup, of every declared binary (setup
//! finds them first on PATH). A changed input or rebuilt binary therefore prepares again; an
//! unchanged one reuses the frozen tree without running setup. Each goal
//! then gets a copy-on-write clone of the tree as its working directory.

pub(crate) use crate::isolation::clone;
pub(crate) mod service;

use crate::error::{Error, Result};
use crate::program::binary::Binaries;
use crate::program::config::{CliProject, FixtureSpec, SetupCommand};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Bumped when the cached tree layout or digest input changes; older
/// entries are then simply never matched and age out.
const FORMAT: u32 = 3;
/// Cache entries unused this long are deleted.
const RETENTION: Duration = Duration::from_secs(14 * 24 * 3600);
/// A staging directory outside the per-digest layout this old is abandoned.
const STAGING_ORPHAN_AGE: Duration = Duration::from_secs(24 * 3600);

/// A prepared fixture ready to clone.
#[derive(Clone, Debug)]
pub(crate) struct Prepared {
    pub(crate) name: String,
    pub(crate) digest: String,
    pub(crate) tree: PathBuf,
    pub(crate) reused: bool,
    pub(crate) env: BTreeMap<String, String>,
}

impl Prepared {
    pub(crate) fn describe(&self) -> Value {
        json!({"name":self.name,"digest":self.digest,"reused":self.reused})
    }
}

/// The fixture cache directory under the data root.
pub(crate) fn cache_root() -> Result<PathBuf> {
    cache_root_at(&crate::managed::data_root()?)
}

fn cache_root_at(root: &Path) -> Result<PathBuf> {
    // Fixtures can run before any goal or manager. Create their shared data
    // root privately so later connections do not refuse state we created.
    let root = canonic_supervisor_kit::endpoint::prepare_directory(root)
        .map_err(|error| canonic_driver_kit_host::runtime_error::failure(&error))?;
    Ok(root.join("cli").join("fixtures"))
}

/// The resolved chain, base first, with effective parameters.
struct Resolved<'a> {
    chain: Vec<(&'a str, &'a FixtureSpec)>,
    params: BTreeMap<String, String>,
}

fn resolve<'a>(
    project: &'a CliProject,
    name: &str,
    overrides: &[(String, String)],
) -> Result<Resolved<'a>> {
    let fixtures = &project.config.fixtures;
    let mut chain = Vec::new();
    let mut next = Some(name);
    while let Some(current) = next {
        let (key, spec) = fixtures.get_key_value(current).ok_or_else(|| {
            Error::new(
                "FIXTURE_NOT_FOUND",
                format!("Fixture `{current}` is not declared in the project's cli.fixtures"),
            )
            .details(json!({"declared":fixtures.keys().collect::<Vec<_>>()}))
        })?;
        if spec.service.is_some() && current != name {
            return Err(Error::new(
                "CONFIG_INVALID",
                "A fixture cannot extend a service fixture",
            ));
        }
        chain.push((key.as_str(), spec));
        next = spec.extends.as_deref();
    }
    chain.reverse();
    let mut params = BTreeMap::new();
    for (_, spec) in &chain {
        params.extend(spec.params.clone());
    }
    for (key, value) in overrides {
        if !params.contains_key(key) {
            return Err(Error::invalid(format!(
                "Fixture `{name}` has no parameter `{key}`; declared: {}",
                params.keys().cloned().collect::<Vec<_>>().join(", ")
            )));
        }
        params.insert(key.clone(), value.clone());
    }
    Ok(Resolved { chain, params })
}

/// Replaces `{{name}}` with parameter values.
pub(crate) fn substitute(text: &str, params: &BTreeMap<String, String>) -> String {
    let mut result = text.to_owned();
    for (key, value) in params {
        result = result.replace(&format!("{{{{{key}}}}}"), value);
    }
    result
}

/// Prepares fixture `name` with parameter overrides, reusing the cache when
/// its digest matches.
pub(crate) async fn prepare(
    project: &CliProject,
    name: &str,
    overrides: &[(String, String)],
    binaries: &Binaries,
) -> Result<Prepared> {
    let resolved = resolve(project, name, overrides)?;
    if resolved
        .chain
        .last()
        .is_some_and(|(_, spec)| spec.service.is_some())
    {
        return Err(Error::invalid(format!(
            "`{name}` is a service fixture; services start with the goal's worker and need no preparation"
        )));
    }
    let mut env = BTreeMap::new();
    for (_, spec) in &resolved.chain {
        for (key, value) in &spec.env {
            env.insert(key.clone(), substitute(value, &resolved.params));
        }
    }
    let (digest, input) = digest(project, &resolved, &env, binaries).await?;
    let cache = cache_root()?;
    fs::create_dir_all(&cache).map_err(|error| io("create the fixture cache", &cache, &error))?;
    sweep_once(&cache);
    let entry = cache.join(&digest);
    let tree = entry.join("tree");
    let complete = entry.join("complete");
    let lock_path = lock_path(&cache, &digest);
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|error| io("open the fixture lock", &lock_path, &error))?;
    let lock = tokio::task::spawn_blocking(move || lock.lock().map(|()| lock))
        .await
        .map_err(|_| Error::new("INTERNAL", "Fixture lock wait stopped"))?
        .map_err(|error| io("lock the fixture", &lock_path, &error))?;
    let reused = complete.exists();
    if !reused {
        let _ = fs::remove_dir_all(&entry);
        // Staging lives under the digest so the sweep can tell, by this lock,
        // whether a build is still running; see `sweep`.
        let staging = cache.join(".staging").join(&digest);
        let _ = crate::isolation::root::remove_tree(&staging);
        let built = build(project, &resolved, &env, binaries, &staging, &entry).await;
        let _ = fs::remove_dir(&staging);
        built?;
        fs::write(
            entry.join("fixture.json"),
            serde_json::to_vec_pretty(&input).unwrap_or_default(),
        )
        .map_err(|error| io("record the fixture", &entry, &error))?;
        fs::write(&complete, b"").map_err(|error| io("publish the fixture", &entry, &error))?;
    }
    let _ = fs::write(entry.join("used"), b"");
    drop(lock);
    Ok(Prepared {
        name: name.to_owned(),
        digest,
        tree,
        reused,
        env,
    })
}

async fn digest(
    project: &CliProject,
    resolved: &Resolved<'_>,
    env: &BTreeMap<String, String>,
    binaries: &Binaries,
) -> Result<(String, Value)> {
    let mut chain = Vec::new();
    let mut tools = BTreeMap::new();
    for (name, spec) in &resolved.chain {
        let tree = match &spec.tree {
            Some(path) => Some(tree_digest(&tree_path(project, path)?)?),
            None => None,
        };
        let files: BTreeMap<&String, String> = spec
            .files
            .iter()
            .map(|(path, contents)| {
                (
                    path,
                    hex(&Sha256::digest(
                        substitute(contents, &resolved.params).as_bytes(),
                    )),
                )
            })
            .collect();
        let setup: Vec<Value> = spec
            .setup
            .iter()
            .map(|command| {
                let command = substituted(command, &resolved.params);
                json!({"command":command.command,"env":command.env})
            })
            .collect();
        for command in &spec.setup {
            if let Some(program) = command.command.first() {
                tools.insert(
                    program.clone(),
                    binaries.setup(project, program).await?.digest,
                );
            }
        }
        chain.push(json!({"name":name,"tree":tree,"files":files,"setup":setup}));
    }
    if has_setup(resolved) {
        // Setup can reach any declared binary through PATH (a shell, a
        // script, another declared binary), so every one keys the cache;
        // keying only argv[0] would reuse a tree built by an older binary.
        for declared in binaries.declared_all(project, true).await? {
            if let Some(name) = declared.name {
                tools.insert(name, declared.digest);
            }
        }
    }
    let environment = &project.config.environment;
    // Declared host variables key the cache by digest: a changed value
    // prepares again, and the record keeps no host secret. The host `PATH`
    // itself is ambient; what setup finds on it is keyed above by digest.
    let inherited: BTreeMap<&String, Option<String>> = environment
        .inherit_env
        .iter()
        .map(|name| {
            let value = std::env::var(name).ok();
            (
                name,
                value.map(|value| hex(&Sha256::digest(value.as_bytes()))),
            )
        })
        .collect();
    let input = json!({
        "format":FORMAT,
        "platform":format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "chain":chain,
        "params":resolved.params,
        "env":env,
        "binaries":tools,
        "environment":{"env":environment.env,"inherited":inherited,"home":environment.home,"isolation":environment.isolation},
    });
    Ok((hex(&Sha256::digest(input.to_string().as_bytes())), input))
}

fn has_setup(resolved: &Resolved<'_>) -> bool {
    resolved
        .chain
        .iter()
        .any(|(_, spec)| !spec.setup.is_empty())
}

fn substituted(command: &SetupCommand, params: &BTreeMap<String, String>) -> SetupCommand {
    SetupCommand {
        command: command
            .command
            .iter()
            .map(|arg| substitute(arg, params))
            .collect(),
        env: command
            .env
            .iter()
            .map(|(k, v)| (k.clone(), substitute(v, params)))
            .collect(),
        timeout_ms: command.timeout_ms,
    }
}

fn tree_path(project: &CliProject, path: &str) -> Result<PathBuf> {
    let candidate = project.root.join(path);
    let resolved = candidate.canonicalize().map_err(|_| {
        Error::new(
            "FIXTURE_NOT_FOUND",
            format!("Fixture tree `{path}` does not exist"),
        )
        .details(json!({"path":candidate}))
    })?;
    if !resolved.is_dir() {
        return Err(Error::new(
            "CONFIG_INVALID",
            format!("Fixture tree `{path}` must be a directory"),
        ));
    }
    Ok(resolved)
}

/// Digest of a directory tree: paths, kinds, executable bits and contents.
pub(crate) fn tree_digest(root: &Path) -> Result<String> {
    let mut hasher = Sha256::new();
    let mut stack = vec![PathBuf::new()];
    while let Some(relative) = stack.pop() {
        let directory = root.join(&relative);
        let mut entries: Vec<_> = fs::read_dir(&directory)
            .map_err(|error| io("read the fixture tree", &directory, &error))?
            .filter_map(std::result::Result::ok)
            .collect();
        entries.sort_by_key(fs::DirEntry::file_name);
        for entry in entries.into_iter().rev() {
            let path = relative.join(entry.file_name());
            let full = root.join(&path);
            let metadata =
                fs::symlink_metadata(&full).map_err(|error| io("inspect", &full, &error))?;
            let label = path.to_string_lossy().replace('\\', "/");
            if metadata.is_dir() {
                hasher.update(format!("d {label}\n"));
                stack.push(path);
            } else if metadata.file_type().is_symlink() {
                let target =
                    fs::read_link(&full).map_err(|error| io("read link", &full, &error))?;
                hasher.update(format!("l {label} {}\n", target.to_string_lossy()));
            } else {
                hasher.update(format!(
                    "f {label} {} {}\n",
                    executable(&metadata),
                    file_digest(&full)?
                ));
            }
        }
    }
    Ok(hex(&hasher.finalize()))
}

#[cfg(unix)]
fn executable(metadata: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o111 != 0
}
#[cfg(windows)]
fn executable(_metadata: &fs::Metadata) -> bool {
    false
}

/// SHA-256 of a file, memoized per process by path, size and modification
/// time so repeated preparation does not rehash unchanged inputs.
pub(crate) fn file_digest(path: &Path) -> Result<String> {
    use std::sync::{Mutex, OnceLock};
    type Key = (PathBuf, u64, Option<SystemTime>);
    static MEMO: OnceLock<Mutex<std::collections::HashMap<Key, String>>> = OnceLock::new();
    let metadata = fs::metadata(path).map_err(|error| io("inspect", path, &error))?;
    let key = (path.to_owned(), metadata.len(), metadata.modified().ok());
    let memo = MEMO.get_or_init(Mutex::default);
    if let Some(digest) = memo
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
    {
        return Ok(digest.clone());
    }
    let mut file = fs::File::open(path).map_err(|error| io("read", path, &error))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = std::io::Read::read(&mut file, &mut buffer)
            .map_err(|error| io("read", path, &error))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hex(&hasher.finalize());
    let mut memo = memo
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if memo.len() > 65_536 {
        memo.clear();
    }
    memo.insert(key, digest.clone());
    Ok(digest)
}

async fn build(
    project: &CliProject,
    resolved: &Resolved<'_>,
    env: &BTreeMap<String, String>,
    binaries: &Binaries,
    staging: &Path,
    entry: &Path,
) -> Result<()> {
    let root = crate::isolation::RunRoot::create(staging, "fixture")?;
    root.populate(None)?;
    if has_setup(resolved) {
        // Setup sees the declared binaries first on PATH, as goals do, so
        // `[sh, -c, "acme init"]` runs the binary under test rather than a
        // host copy. `digest` keys the cache on all of them for this reason.
        for declared in binaries.declared_all(project, true).await? {
            if let Some(name) = &declared.name {
                root.link_binary(name, &declared.path)?;
            }
        }
    }
    let work = root.work();
    for (_, spec) in &resolved.chain {
        if let Some(path) = &spec.tree {
            clone::copy_into(&tree_path(project, path)?, &work)?;
        }
        for (path, contents) in &spec.files {
            write_inline(&work, path, &substitute(contents, &resolved.params))?;
        }
    }
    for (name, spec) in &resolved.chain {
        for command in &spec.setup {
            let command = substituted(command, &resolved.params);
            let mut extra = env.clone();
            extra.extend(command.env.clone());
            let outcome = run_setup(project, &root, &command, &extra, binaries).await?;
            if outcome.code != Some(0) {
                return Err(Error::new(
                    "FIXTURE_SETUP_FAILED",
                    format!("Setup of fixture `{name}` failed: `{}` exited with {}", command.command.join(" "), outcome.describe_status()),
                )
                .details(json!({"fixture":name,"command":command.command,"exitCode":outcome.code,"stdout":tail(&outcome.stdout),"stderr":tail(&outcome.stderr),"violations":outcome.violations})));
            }
        }
    }
    fs::create_dir_all(entry).map_err(|error| io("create the cache entry", entry, &error))?;
    fs::rename(&work, entry.join("tree"))
        .map_err(|error| io("publish the fixture tree", entry, &error))?;
    root.remove()
}

fn tail(bytes: &[u8]) -> String {
    crate::program::tail(&String::from_utf8_lossy(bytes), 4096).to_owned()
}

/// Writes an inline file below `work`, creating parent directories.
pub(crate) fn write_inline(work: &Path, path: &str, contents: &str) -> Result<()> {
    if !crate::goal::syntax::safe_relative_path(path) {
        return Err(Error::invalid(format!(
            "Inline file `{path}` must stay inside the run root"
        )));
    }
    let target = work.join(path);
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).map_err(|error| io("create", parent, &error))?;
    }
    fs::write(&target, contents).map_err(|error| io("write", &target, &error))
}

fn sweep_once(cache: &Path) {
    static SWEPT: std::sync::Once = std::sync::Once::new();
    SWEPT.call_once(|| sweep(cache));
}

/// Removes abandoned staging directories and entries unused for
/// [`RETENTION`]. The cache is shared by every Testrun process on the data
/// root (manager, MCP servers, CLI suites, parallel CI jobs), so nothing is
/// removed without first taking its per-digest lock: a build in progress
/// holds that lock for its whole staging lifetime, and a preparation touches
/// `used` under it, so a held lock or a fresh `used` means another process
/// still needs the directory. Removing without the lock deletes another
/// process's build mid-setup or an entry it is about to clone.
fn sweep(cache: &Path) {
    let staging = cache.join(".staging");
    if let Ok(entries) = fs::read_dir(&staging) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(digest) = name.to_str().filter(|name| is_digest(name)) else {
                // Not a per-digest staging directory (an earlier layout): no
                // lock protects it, so only age marks it abandoned.
                let stale = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| SystemTime::now().duration_since(t).ok())
                    .is_some_and(|age| age > STAGING_ORPHAN_AGE);
                if stale {
                    let _ = crate::isolation::root::remove_tree(&entry.path());
                }
                continue;
            };
            if let Some(_lock) = try_lock(cache, digest) {
                let _ = crate::isolation::root::remove_tree(&entry.path());
            }
        }
    }
    let Ok(entries) = fs::read_dir(cache) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(digest) = name.to_str().filter(|name| is_digest(name)) else {
            continue;
        };
        let used = entry.path().join("used");
        let old = || {
            fs::metadata(&used)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| SystemTime::now().duration_since(t).ok())
                .is_some_and(|age| age > RETENTION)
        };
        if !old() {
            continue;
        }
        // Recheck under the lock: a preparation may have reused the entry
        // between the first check and the lock.
        if let Some(_lock) = try_lock(cache, digest)
            && old()
        {
            let _ = crate::isolation::root::remove_tree(&entry.path());
        }
    }
}

fn is_digest(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn lock_path(cache: &Path, digest: &str) -> PathBuf {
    cache.join(format!("{digest}.lock"))
}

/// The per-digest lock, when no other holder has it.
fn try_lock(cache: &Path, digest: &str) -> Option<fs::File> {
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path(cache, digest))
        .ok()?;
    lock.try_lock().ok()?;
    Some(lock)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    crate::hex::encode(bytes)
}

fn io(action: &str, path: &Path, error: &std::io::Error) -> Error {
    Error::new("FIXTURE_IO", format!("Cannot {action}: {error}")).details(json!({"path":path}))
}

/// Runs one fixture setup command in `root`'s working directory, isolated
/// like the goals that will use the fixture.
async fn run_setup(
    project: &CliProject,
    root: &crate::isolation::RunRoot,
    command: &SetupCommand,
    extra: &BTreeMap<String, String>,
    binaries: &Binaries,
) -> Result<crate::program::command::Outcome> {
    let mut argv = command.command.clone();
    argv[0] = binaries
        .setup(project, &argv[0])
        .await?
        .path
        .to_string_lossy()
        .into_owned();
    let prepared = crate::isolation::prepare(crate::isolation::Request {
        argv,
        root,
        spec: &project.config.environment,
        profile: crate::isolation::Profile::Command,
        extra,
        writable: project.writable(),
        ports: Vec::new(),
        binary_dirs: Vec::new(),
        cwd: root.work(),
    })
    .await?;
    crate::program::command::run_once(prepared, None, Duration::from_millis(command.timeout_ms))
        .await
}

#[cfg(test)]
mod tests;
