//! The binary under test: declared in `cli.binaries`, built by its explicit
//! command, then recorded by path, digest and version. A bare program name
//! is never looked up on PATH unless its declaration opts in.

use super::config::{Binary, CliProject};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Mutex;

/// A resolved executable.
#[derive(Clone, Debug)]
pub(crate) struct Resolved {
    pub(crate) name: Option<String>,
    pub(crate) path: PathBuf,
    pub(crate) digest: String,
    pub(crate) version: Option<String>,
    /// `declared`, `path` (explicit path) or `path_lookup`.
    pub(crate) source: &'static str,
    pub(crate) built: bool,
}

impl Resolved {
    pub(crate) fn describe(&self) -> Value {
        json!({"name":self.name,"path":self.path,"sha256":self.digest,"version":self.version,"source":self.source,"built":self.built})
    }
}

/// Binaries resolved during one run or session; each declared binary is
/// built at most once.
#[derive(Clone, Default)]
pub(crate) struct Binaries {
    resolved: Arc<Mutex<BTreeMap<String, Resolved>>>,
}

impl Binaries {
    /// Resolves `program`: a declared binary name, or an explicit path
    /// relative to the application root. `build` runs the declared build
    /// command first.
    pub(crate) async fn resolve(
        &self,
        project: &CliProject,
        program: &str,
        build: bool,
    ) -> Result<Resolved> {
        if let Some(binary) = project.config.binaries.get(program) {
            let mut resolved = self.resolved.lock().await;
            if let Some(found) = resolved.get(program) {
                return Ok(found.clone());
            }
            let found = declared(project, program, binary, build).await?;
            resolved.insert(program.to_owned(), found.clone());
            return Ok(found);
        }
        if program.contains('/') || program.contains('\\') {
            let path = project.root.join(program);
            let path = path.canonicalize().map_err(|_| {
                Error::new("BINARY_NOT_FOUND", format!("`{program}` does not exist"))
                    .details(json!({"path":path}))
            })?;
            return explicit(&path, "path", None, false);
        }
        Err(Error::new(
            "BINARY_NOT_DECLARED",
            format!("`{program}` is neither a declared binary nor a path; Testrun does not look programs up on PATH"),
        )
        .details(json!({
            "declared":project.config.binaries.keys().collect::<Vec<_>>(),
            "recovery":format!("Declare it under cli.binaries with its built path, add `path_lookup: true` to test the copy on PATH, or pass a path such as ./{program}"),
        })))
    }
    /// The executable a fixture setup command invokes: a declared binary, an
    /// explicit path or a PATH lookup. Setup tools may come from PATH; their
    /// digest still keys the cache.
    pub(crate) async fn setup(&self, project: &CliProject, program: &str) -> Result<Resolved> {
        if project.config.binaries.contains_key(program)
            || program.contains('/')
            || program.contains('\\')
        {
            return self.resolve(project, program, true).await;
        }
        let path = crate::isolation::guard::which(program).ok_or_else(|| {
            Error::new(
                "BINARY_NOT_FOUND",
                format!("Setup program `{program}` is not on PATH"),
            )
        })?;
        explicit(&path, "path_lookup", None, false)
    }
    /// Declared binaries by name, resolved (and built) for linking into the
    /// run root's `bin` directory.
    pub(crate) async fn declared_all(
        &self,
        project: &CliProject,
        build: bool,
    ) -> Result<Vec<Resolved>> {
        let mut all = Vec::new();
        for name in project.config.binaries.keys() {
            all.push(self.resolve(project, name, build).await?);
        }
        Ok(all)
    }
}

async fn declared(
    project: &CliProject,
    name: &str,
    binary: &Binary,
    build: bool,
) -> Result<Resolved> {
    let mut built = false;
    if build && let Some(command) = &binary.build {
        run_build(project, name, command).await?;
        built = true;
    }
    let path = if binary.path_lookup && !binary.path.contains('/') && !binary.path.contains('\\') {
        crate::isolation::guard::which(&binary.path).ok_or_else(|| {
            Error::new(
                "BINARY_NOT_FOUND",
                format!("`{}` is not on PATH", binary.path),
            )
        })?
    } else {
        let path = project.root.join(&binary.path);
        path.canonicalize().map_err(|_| {
            Error::new(
                "BINARY_NOT_FOUND",
                format!("Binary `{name}` was not found at {}", binary.path),
            )
            .details(json!({"path":path,"recovery":if binary.build.is_some() {"Check that the build command writes this path"} else {"Add a build command or build it first"}}))
        })?
    };
    let source = if binary.path_lookup && !binary.path.contains('/') {
        "path_lookup"
    } else {
        "declared"
    };
    let mut resolved = explicit(&path, source, Some(name.to_owned()), built)?;
    if let Some(arguments) = &binary.version {
        resolved.version = version(project, &path, arguments).await;
    }
    Ok(resolved)
}

fn explicit(
    path: &Path,
    source: &'static str,
    name: Option<String>,
    built: bool,
) -> Result<Resolved> {
    if !path.is_file() {
        return Err(Error::new("BINARY_NOT_FOUND", "The program is not a file")
            .details(json!({"path":path})));
    }
    Ok(Resolved {
        name,
        path: path.to_owned(),
        digest: crate::fixture::file_digest(path)?,
        version: None,
        source,
        built,
    })
}

async fn run_build(
    project: &CliProject,
    name: &str,
    command: &super::config::SetupCommand,
) -> Result<()> {
    let program = crate::isolation::guard::which(&command.command[0])
        .or_else(|| {
            let local = project.root.join(&command.command[0]);
            local.is_file().then_some(local)
        })
        .ok_or_else(|| {
            Error::new(
                "BINARY_BUILD_FAILED",
                format!("Build program `{}` is not on PATH", command.command[0]),
            )
        })?;
    let mut process = tokio::process::Command::new(program);
    process
        .args(&command.command[1..])
        .envs(&command.env)
        .current_dir(&project.root)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let output = tokio::time::timeout(
        std::time::Duration::from_millis(command.timeout_ms),
        process.output(),
    )
    .await
    .map_err(|_| {
        Error::new(
            "BINARY_BUILD_FAILED",
            format!("Building `{name}` exceeded {} ms", command.timeout_ms),
        )
    })?
    .map_err(|error| {
        Error::new(
            "BINARY_BUILD_FAILED",
            format!("Cannot run the build for `{name}`: {error}"),
        )
    })?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(Error::new(
            "BINARY_BUILD_FAILED",
            format!("Building `{name}` failed with {}", output.status),
        )
        .details(json!({"command":command.command,"stderr":super::tail(&stderr, 4096)})));
    }
    Ok(())
}

/// Runs the declared version arguments. This executes the binary under test,
/// so it runs isolated like a goal: its own throwaway run root (HOME, XDG,
/// TMPDIR and working directory), the allowlisted environment, the project's
/// write guard and a process group. Running it with the host environment
/// would let a CLI that writes config or caches on first run write into the
/// real home.
async fn version(project: &CliProject, path: &Path, arguments: &[String]) -> Option<String> {
    let root = crate::isolation::RunRoot::create(&super::runs_root().ok()?, "version").ok()?;
    root.populate(None).ok()?;
    let mut argv = vec![path.to_string_lossy().into_owned()];
    argv.extend(arguments.iter().cloned());
    let prepared = crate::isolation::prepare(crate::isolation::Request {
        argv,
        root: &root,
        spec: &project.config.environment,
        profile: crate::isolation::Profile::Command,
        extra: &BTreeMap::new(),
        writable: project.writable(),
        ports: Vec::new(),
        binary_dirs: path.parent().map(Path::to_owned).into_iter().collect(),
        cwd: root.work(),
    })
    .await
    .ok()?;
    let outcome =
        super::command::run_once(prepared, None, std::time::Duration::from_secs(10)).await;
    let _ = root.remove();
    let text = String::from_utf8_lossy(&outcome.ok()?.stdout).into_owned();
    text.lines()
        .find(|line| !line.trim().is_empty())
        .map(|line| line.trim().chars().take(200).collect())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::program::config::decode;

    /// The version probe runs the binary under test, so it gets a run root
    /// and the allowlisted environment like any goal: never the host HOME,
    /// host variables or Testrun's own working directory.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn version_probe_runs_isolated() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let acme = dir.path().join("acme");
        std::fs::write(
            &acme,
            "#!/bin/sh\necho \"acme 1.0|$HOME|$(pwd)|${LOGNAME:-unset}${USER:-unset}\"\ntouch \"$HOME/.acme-probe\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&acme, std::fs::Permissions::from_mode(0o755)).unwrap();
        let project = CliProject {
            name: Some("acme".into()),
            root: dir.path().to_owned(),
            config: decode(&json!({"binaries":{"acme":{"path":"./acme","version":["--version"]}}}))
                .unwrap(),
            goals: Default::default(),
        };
        let resolved = Binaries::default()
            .resolve(&project, "acme", false)
            .await
            .unwrap();
        let version = resolved.version.expect("the probe printed a version");
        let parts: Vec<&str> = version.split('|').collect();
        assert_eq!(parts[0], "acme 1.0");
        let home = Path::new(parts[1]);
        assert_ne!(
            Some(home.as_os_str()),
            std::env::var_os("HOME").as_deref(),
            "the probe never sees the host HOME"
        );
        assert!(!home.as_os_str().is_empty());
        assert!(!home.exists(), "the probe's run root is removed afterwards");
        let cwd = Path::new(parts[2]);
        assert_ne!(cwd, std::env::current_dir().unwrap());
        assert_ne!(cwd, dir.path().canonicalize().unwrap());
        assert_eq!(
            parts[3], "unsetunset",
            "host variables outside the allowlist are dropped"
        );
    }
}
