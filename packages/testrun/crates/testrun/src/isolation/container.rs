//! The opt-in container tier: the program runs in a Docker or Podman
//! container with the run root mounted at the same path, the binary's
//! directory mounted read-only and network off unless hosts are allowed.
//!
//! The binary under test must run inside the image, which on macOS and
//! Windows hosts means a Linux build.

use super::Request;
use crate::error::{Error, Result};
use crate::program::config::ContainerSpec;
use std::collections::BTreeMap;

/// The container runtime: the configured one, or Docker, then Podman.
pub(crate) fn runtime(spec: &ContainerSpec) -> Result<String> {
    if let Some(runtime) = &spec.runtime {
        return super::guard::which(runtime)
            .map(|_| runtime.clone())
            .ok_or_else(|| missing(runtime));
    }
    ["docker", "podman"]
        .into_iter()
        .find(|name| super::guard::which(name).is_some())
        .map(str::to_owned)
        .ok_or_else(|| missing("docker or podman"))
}

fn missing(name: &str) -> Error {
    Error::new(
        "CONTAINER_UNAVAILABLE",
        format!("Container isolation needs {name} on PATH"),
    )
    .details(serde_json::json!({"recovery":"Install Docker or Podman, or use isolation: auto"}))
}

/// A started container, named so it can be removed when the run ends.
///
/// Stopping a run kills the runtime client's process group, but a killed
/// `docker run` or `podman run` client leaves its container running: only
/// `rm -f` by name stops it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Container {
    runtime: String,
    name: String,
}

impl Container {
    /// The host argv that force-removes the container.
    fn remove_argv(&self) -> Vec<String> {
        vec![
            self.runtime.clone(),
            "rm".into(),
            "-f".into(),
            self.name.clone(),
        ]
    }
    /// Force-removes the container if it still exists, within a bounded
    /// time; a container that already exited and was removed is a no-op.
    pub(crate) async fn remove(&self) {
        let argv = self.remove_argv();
        let mut command = tokio::process::Command::new(&argv[0]);
        command
            .args(&argv[1..])
            .env_clear()
            .envs(host_env(&BTreeMap::new()))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let _ = tokio::time::timeout(std::time::Duration::from_secs(20), command.status()).await;
    }
}

/// The host-side argv that runs `request.argv` in a uniquely named
/// container, and that container for removal when the run stops.
pub(crate) fn launch(
    spec: &ContainerSpec,
    request: &Request<'_>,
    env: &BTreeMap<String, String>,
) -> Result<(Vec<String>, Container)> {
    let container = Container {
        runtime: runtime(spec)?,
        name: format!("testrun-{}", uuid::Uuid::new_v4().simple()),
    };
    Ok((command(&container, spec, request, env), container))
}

fn command(
    container: &Container,
    spec: &ContainerSpec,
    request: &Request<'_>,
    env: &BTreeMap<String, String>,
) -> Vec<String> {
    let root = request.root.path().to_string_lossy().into_owned();
    let mut argv = vec![
        container.runtime.clone(),
        "run".into(),
        "--rm".into(),
        "-i".into(),
    ];
    // The name lets a stop remove the container its killed client leaves
    // running; `--init` makes signals reach the program, which as PID 1
    // would ignore those it has no handler for, and reaps its children.
    argv.extend(["--name".into(), container.name.clone(), "--init".into()]);
    if matches!(request.profile, super::Profile::Terminal) {
        argv.push("-t".into());
    }
    argv.extend([
        "--network".into(),
        if request.spec.network.allow.is_empty() {
            "none"
        } else {
            "bridge"
        }
        .into(),
    ]);
    argv.extend(["-v".into(), format!("{root}:{root}")]);
    for directory in &request.binary_dirs {
        let directory = directory.to_string_lossy();
        argv.extend(["-v".into(), format!("{directory}:{directory}:ro")]);
    }
    argv.extend(["-w".into(), request.cwd.to_string_lossy().into_owned()]);
    #[cfg(unix)]
    {
        // SAFETY: read-only queries of the calling user identity.
        let (uid, gid) = unsafe { (libc::geteuid(), libc::getegid()) };
        argv.extend(["--user".into(), format!("{uid}:{gid}")]);
    }
    for (name, value) in env {
        // The host PATH means nothing inside the image.
        if name != "PATH" {
            argv.extend(["-e".into(), format!("{name}={value}")]);
        }
    }
    argv.push(spec.image.clone());
    argv.extend(request.argv.iter().cloned());
    argv
}

/// The environment of the runtime client itself on the host.
pub(crate) fn host_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut host = BTreeMap::new();
    for name in [
        "PATH",
        "HOME",
        "DOCKER_HOST",
        "DOCKER_CONFIG",
        "XDG_RUNTIME_DIR",
        "SystemRoot",
    ] {
        if let Some(value) = std::env::var_os(name) {
            host.insert(name.to_owned(), value.to_string_lossy().into_owned());
        }
    }
    if let Some(term) = env.get("TERM") {
        host.insert("TERM".into(), term.clone());
    }
    host
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::program::config::EnvironmentSpec;

    /// Every container is named, runs under an init process, and is removed
    /// by that name, so a stop that kills the client also ends the container.
    #[test]
    fn containers_are_named_initialized_and_removable_by_name() {
        let base = tempfile::tempdir().unwrap();
        let root = crate::isolation::RunRoot::create(base.path(), "container").unwrap();
        let spec = EnvironmentSpec::default();
        let extra = BTreeMap::new();
        let request = Request {
            argv: vec!["/bin/acme".into(), "--flag".into()],
            root: &root,
            spec: &spec,
            profile: crate::isolation::Profile::Terminal,
            extra: &extra,
            writable: Vec::new(),
            ports: Vec::new(),
            binary_dirs: Vec::new(),
            cwd: root.work(),
        };
        let image = ContainerSpec {
            image: "example.com/acme:1".into(),
            runtime: Some("docker".into()),
        };
        let container = Container {
            runtime: "docker".into(),
            name: "testrun-0123".into(),
        };
        let argv = command(&container, &image, &request, &BTreeMap::new());
        assert_eq!(&argv[..4], ["docker", "run", "--rm", "-i"]);
        let name = argv
            .iter()
            .position(|arg| arg == "--name")
            .expect("named container");
        assert_eq!(argv[name + 1], "testrun-0123");
        assert!(argv.iter().any(|arg| arg == "--init"));
        let image_at = argv
            .iter()
            .position(|arg| arg == "example.com/acme:1")
            .unwrap();
        assert!(name < image_at && argv.iter().position(|arg| arg == "--init").unwrap() < image_at);
        assert_eq!(&argv[image_at + 1..], ["/bin/acme", "--flag"]);
        assert_eq!(
            container.remove_argv(),
            ["docker", "rm", "-f", "testrun-0123"]
        );
    }
}
