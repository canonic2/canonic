//! Read-only listener evidence for a process that delegates publication to Docker.

use super::Command;
#[cfg(unix)]
use super::{Error, Result, engine, process};
use crate::features::configuration::model::DockerLabels;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(unix)]
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    command: Command,
    context: String,
    ports: BTreeMap<u16, Selector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    engine: Option<Engine>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub(crate) enum Selector {
    Exact(String),
    Labels(DockerLabels),
}

impl Selector {
    #[cfg(unix)]
    pub(crate) fn new(
        labels: &DockerLabels,
        expand: &impl Fn(&str) -> Result<String>,
    ) -> Result<Self> {
        let label = labels.label.as_deref().map(expand).transpose()?;
        if labels.labels.is_empty() && labels.label_prefix.is_none() {
            return Ok(Self::Exact(label.unwrap_or_default()));
        }
        Ok(Self::Labels(DockerLabels {
            label,
            labels: labels
                .labels
                .iter()
                .map(|value| expand(value))
                .collect::<Result<_>>()?,
            label_prefix: labels.label_prefix.as_deref().map(expand).transpose()?,
        }))
    }

    #[cfg(unix)]
    fn valid(&self) -> bool {
        match self {
            Self::Exact(label) => crate::features::configuration::docker_label(label),
            Self::Labels(labels) => labels.valid(),
        }
    }

    #[cfg(unix)]
    fn filter(&self) -> Option<&str> {
        match self {
            Self::Exact(label) => Some(label),
            Self::Labels(labels) => labels.exact().next().map(String::as_str).or_else(|| {
                labels
                    .label_prefix
                    .as_deref()
                    .and_then(|label| label.split_once('=').map(|(key, _)| key))
            }),
        }
    }

    #[cfg(any(unix, test))]
    fn matches(&self, labels: &BTreeMap<String, String>) -> bool {
        let matches = |expression: &str, prefix: bool| {
            expression.split_once('=').is_some_and(|(key, value)| {
                labels.get(key).is_some_and(|actual| {
                    if prefix {
                        actual.starts_with(value)
                    } else {
                        actual == value
                    }
                })
            })
        };
        match self {
            Self::Exact(label) => matches(label, false),
            Self::Labels(selector) => {
                selector.exact().all(|exact| matches(exact, false))
                    && selector
                        .label_prefix
                        .as_ref()
                        .is_none_or(|label| matches(label, true))
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Engine {
    endpoint: String,
    id: String,
}

impl Plan {
    pub(crate) fn publishes(&self, port: u16) -> bool {
        self.ports.contains_key(&port)
    }

    #[cfg(unix)]
    pub(crate) fn new(
        command: Command,
        context: String,
        ports: BTreeMap<u16, Selector>,
    ) -> Result<Self> {
        if ports.is_empty() || !ports.values().all(Selector::valid) {
            return Err(Error::new(
                "docker_listener",
                "expanded Docker label is invalid",
            ));
        }
        Ok(Self {
            command,
            context,
            ports,
            engine: None,
        })
    }

    #[cfg(unix)]
    pub(crate) fn resolve(&mut self, cancelled: &impl Fn() -> bool) -> Result<bool> {
        if self.engine.is_some() {
            return Ok(false);
        }
        let endpoint = engine::endpoint(&self.command, &self.context, cancelled)?;
        let id = self.engine_id(&endpoint, Duration::from_secs(10), cancelled)?;
        self.engine = Some(Engine { endpoint, id });
        Ok(true)
    }

    #[cfg(unix)]
    fn engine_id(
        &self,
        endpoint: &str,
        timeout: Duration,
        cancelled: &impl Fn() -> bool,
    ) -> Result<String> {
        let bytes = process::run(
            &self.command,
            endpoint,
            &["info", "--format", "{{json .ID}}"],
            timeout,
            cancelled,
        )?;
        serde_json::from_slice::<String>(&bytes)
            .ok()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::new("docker_listener", "Docker engine identity missing"))
    }

    #[cfg(unix)]
    fn inspect(
        &self,
        deadline: Instant,
        cancelled: &impl Fn() -> bool,
    ) -> Result<BTreeMap<u16, &'static str>> {
        let engine = self
            .engine
            .as_ref()
            .filter(|engine| engine.endpoint.starts_with("unix:///"))
            .ok_or_else(|| Error::new("docker_listener", "resolved Docker engine missing"))?;
        let budget = || deadline.saturating_duration_since(Instant::now());
        if self.engine_id(&engine.endpoint, budget(), cancelled)? != engine.id {
            return Err(Error::new(
                "docker_listener",
                "Docker engine identity changed",
            ));
        }
        let mut ids = BTreeSet::new();
        for label in self
            .ports
            .values()
            .filter_map(Selector::filter)
            .collect::<BTreeSet<_>>()
        {
            let bytes = process::run(
                &self.command,
                &engine.endpoint,
                &[
                    "container",
                    "ls",
                    "--quiet",
                    "--no-trunc",
                    "--filter",
                    &format!("label={label}"),
                ],
                budget(),
                cancelled,
            )?;
            let output = std::str::from_utf8(&bytes)
                .map_err(|_| Error::new("docker_listener", "invalid Docker container inventory"))?;
            for id in output.lines() {
                if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(Error::new("docker_listener", "invalid Docker container ID"));
                }
                ids.insert(id.to_owned());
                if ids.len() > 128 {
                    return Err(Error::new(
                        "docker_listener",
                        "Docker listener inventory exceeds 128 containers",
                    ));
                }
            }
        }
        let mut containers = Vec::new();
        let ids = ids.into_iter().collect::<Vec<_>>();
        for batch in ids.chunks(32) {
            let mut args = vec![
                "container",
                "inspect",
                "--format",
                r#"{"labels":{{json .Config.Labels}},"running":{{.State.Running}},"paused":{{.State.Paused}},"ports":{{json .NetworkSettings.Ports}}}"#,
            ];
            args.extend(batch.iter().map(String::as_str));
            let bytes = process::run(&self.command, &engine.endpoint, &args, budget(), cancelled)?;
            let count = containers.len();
            for line in bytes
                .split(|&byte| byte == b'\n')
                .filter(|line| !line.is_empty())
            {
                containers.push(serde_json::from_slice::<Container>(line).map_err(|_| {
                    Error::new("docker_listener", "invalid Docker listener inspection")
                })?);
            }
            if containers.len() - count != batch.len() {
                return Err(Error::new(
                    "docker_listener_inventory_changed",
                    "Docker listener inventory changed during inspection",
                ));
            }
        }
        Ok(self
            .ports
            .iter()
            .map(|(&port, label)| (port, status(port, label, &containers)))
            .collect())
    }
}

#[cfg(any(unix, test))]
#[derive(Deserialize)]
struct Container {
    labels: Option<BTreeMap<String, String>>,
    running: bool,
    paused: bool,
    ports: Option<BTreeMap<String, Option<Vec<Binding>>>>,
}

#[cfg(any(unix, test))]
#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Binding {
    host_ip: String,
    host_port: String,
}

#[cfg(any(unix, test))]
fn status(port: u16, selector: &Selector, containers: &[Container]) -> &'static str {
    let mut matches = 0;
    let mut ipv4 = false;
    let mut wildcard = false;
    for container in containers {
        if !container.running
            || container.paused
            || container
                .labels
                .as_ref()
                .is_none_or(|labels| !selector.matches(labels))
        {
            continue;
        }
        for (_, bindings) in container
            .ports
            .iter()
            .flatten()
            .filter(|(target, _)| target.ends_with("/tcp"))
        {
            let mut found = false;
            for binding in bindings
                .iter()
                .flatten()
                .filter(|binding| binding.host_port.parse::<u16>() == Ok(port))
            {
                match binding.host_ip.as_str() {
                    "127.0.0.1" => ipv4 = true,
                    "::1" => (),
                    "0.0.0.0" => {
                        ipv4 = true;
                        wildcard = true;
                    }
                    "::" => wildcard = true,
                    _ => return "unsafe_bind",
                }
                found = true;
            }
            matches += usize::from(found);
        }
    }
    match matches {
        0 => "waiting",
        1 => match (ipv4, wildcard) {
            (true, false) => "verified",
            (false, false) => "verified_ipv6",
            (true, true) => "verified_wildcard",
            (false, true) => "verified_wildcard_ipv6",
        },
        _ => "foreign",
    }
}

/// A generation's bounded observation worker. Docker calls never block the
/// coordinator's control loop, and unsuccessful samples cannot verify a port.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct Observer {
    task: Option<Inspection>,
    next: Option<Instant>,
    interval: Duration,
    ports: BTreeMap<u16, &'static str>,
}

#[cfg(unix)]
struct Inspection {
    handle: std::thread::JoinHandle<Result<BTreeMap<u16, &'static str>>>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(unix)]
impl Observer {
    pub(crate) fn poll(&mut self, plan: &Plan) -> bool {
        let now = Instant::now();
        let sample = self
            .task
            .take_if(|task| task.handle.is_finished())
            .map(|task| {
                task.handle.join().unwrap_or_else(|_| {
                    Err(Error::new("docker_listener", "inspection worker failed"))
                })
            });
        let changed = self.record(now, sample);
        if self.task.is_none() && self.next.is_none_or(|next| now >= next) {
            let plan = plan.clone();
            let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let worker = cancelled.clone();
            let handle = std::thread::spawn(move || {
                plan.inspect(Instant::now() + Duration::from_secs(2), &|| {
                    worker.load(std::sync::atomic::Ordering::Acquire)
                })
            });
            self.task = Some(Inspection { handle, cancelled });
        }
        changed
    }

    fn record(
        &mut self,
        now: Instant,
        sample: Option<Result<BTreeMap<u16, &'static str>>>,
    ) -> bool {
        let Some(sample) = sample else { return false };
        let ports = sample.unwrap_or_default();
        let changed = self.ports != ports;
        let minimum = Duration::from_millis(500);
        self.interval = if !changed
            && !ports.is_empty()
            && ports
                .values()
                .all(|status| crate::execution::routing::ports::verified_loopback(status).is_some())
        {
            (self.interval * 2).clamp(minimum, Duration::from_secs(5))
        } else {
            minimum
        };
        self.ports = ports;
        self.next = Some(now + self.interval);
        changed
    }

    pub(crate) fn status(&self, plan: &Plan, port: u16) -> Option<&'static str> {
        plan.publishes(port)
            .then(|| self.ports.get(&port).copied().unwrap_or("waiting"))
    }
}

#[cfg(unix)]
impl Drop for Observer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.cancelled
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn delegated_docker_listener_withdraws_evidence_until_a_fresh_sample() {
        let mut observer = Observer::default();
        let now = Instant::now();
        let sample = || Some(Ok(BTreeMap::from([(4820, "verified")])));
        let missed = || Some(Err(Error::new("compose_timeout", "observation timed out")));
        assert!(!observer.record(now, missed()));
        assert!(observer.ports.is_empty());
        assert!(observer.record(now, sample()));
        assert!(observer.record(now, missed()));
        assert!(!observer.record(now + Duration::from_secs(2), missed()));
        assert!(!observer.record(now + Duration::from_secs(3), None));
        assert!(observer.ports.is_empty());
        assert!(observer.record(now + Duration::from_secs(4), sample()));
        assert!(observer.record(
            now + Duration::from_secs(5),
            Some(Err(Error::new(
                "docker_listener",
                "Docker engine identity changed"
            )))
        ));
        assert!(observer.ports.is_empty());
    }

    #[test]
    fn delegated_docker_listener_requires_exact_loopback_tcp_publication() {
        let mut container = json!({
            "labels":{"example.project":"one"},
            "running":true, "paused":false,
            "ports":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"4820"}]}
        });
        let inspect = |container: &serde_json::Value, label: &str| {
            status(
                4820,
                &Selector::Exact(label.into()),
                &[serde_json::from_value(container.clone()).unwrap()],
            )
        };
        assert_eq!(inspect(&container, "example.project=one"), "verified");
        assert_eq!(inspect(&container, "example.project=two"), "waiting");
        container["paused"] = json!(true);
        assert_eq!(inspect(&container, "example.project=one"), "waiting");
        container["paused"] = json!(false);
        for (host, expected) in [
            ("::1", "verified_ipv6"),
            ("0.0.0.0", "verified_wildcard"),
            ("::", "verified_wildcard_ipv6"),
        ] {
            container["ports"]["8080/tcp"][0]["HostIp"] = json!(host);
            assert_eq!(
                inspect(&container, "example.project=one"),
                expected,
                "{host}"
            );
        }
        container["ports"]["8080/tcp"] = json!([
            {"HostIp":"::1","HostPort":"4820"},
            {"HostIp":"127.0.0.1","HostPort":"4820"}
        ]);
        assert_eq!(inspect(&container, "example.project=one"), "verified");
        container["ports"] = json!({"8080/udp":[{"HostIp":"127.0.0.1","HostPort":"4820"}]});
        assert_eq!(inspect(&container, "example.project=one"), "waiting");
    }

    #[cfg(unix)]
    #[test]
    fn delegated_docker_listener_drop_cancels_without_waiting_for_the_check() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
            mpsc,
        };

        let (release, waiting) = mpsc::channel();
        let (dropped, done) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let handle = std::thread::spawn(move || {
            waiting.recv().unwrap();
            Ok(BTreeMap::new())
        });
        let mut observer = Observer::default();
        observer.task = Some(Inspection {
            handle,
            cancelled: Arc::clone(&cancelled),
        });
        let owner = std::thread::spawn(move || {
            drop(observer);
            dropped.send(()).unwrap();
        });
        let before_release = done.recv_timeout(Duration::from_secs(1));
        release.send(()).unwrap();
        owner.join().unwrap();
        before_release.unwrap();
        assert!(cancelled.load(Ordering::Acquire));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn delegated_docker_listener_checks_engine_and_bounded_container_inventory() {
        use std::{fmt::Write as _, fs, os::unix::fs::PermissionsExt};
        let root = assert_fs::TempDir::new_in("/private/tmp").unwrap();
        let executable = root.join("docker-fixture");
        fs::write(&executable, r#"#!/bin/sh
case "$1 $2 $3 $4" in
    'context inspect fixture ') printf '%s' '[{"Endpoints":{"docker":{"Host":"unix:///fixture"}}}]' ;;
    '--host unix:///fixture info --format') cat "$FIXTURE/engine" ;;
    '--host unix:///fixture container ls')
        test "$5 $6 $7 $8" = '--quiet --no-trunc --filter label=example.project=one' || exit 3
        cat "$FIXTURE/ids" ;;
    '--host unix:///fixture container inspect') cat "$FIXTURE/inspection" ;;
    *) exit 2 ;;
esac
"#).unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let command = Command {
            executable: crate::execution::process::plan::executable_receipt(&executable).unwrap(),
            arguments: Vec::new(),
            cwd: super::super::storage::binding(root.path()).unwrap(),
            environment: BTreeMap::from([
                ("PATH".into(), "/usr/bin:/bin".into()),
                ("FIXTURE".into(), root.path().display().to_string()),
            ]),
            program: None,
            sandbox: None,
        };
        let mut plan = Plan::new(
            command,
            "fixture".into(),
            BTreeMap::from([(4820, Selector::Exact("example.project=one".into()))]),
        )
        .unwrap();
        let sample = |plan: &Plan| plan.inspect(Instant::now() + Duration::from_secs(5), &|| false);
        fs::write(root.join("engine"), "\"engine-a\"").unwrap();
        assert!(plan.resolve(&|| false).unwrap());
        fs::write(root.join("ids"), format!("{}\n", "a".repeat(64))).unwrap();
        fs::write(root.join("inspection"), json!({"labels":{"example.project":"one"},"running":true,"paused":false,"ports":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":"4820"}]}}).to_string()).unwrap();
        assert_eq!(sample(&plan).unwrap()[&4820], "verified");
        fs::write(root.join("inspection"), "").unwrap();
        assert!(
            sample(&plan)
                .unwrap_err()
                .message
                .contains("inventory changed")
        );
        fs::write(root.join("ids"), "short-id\n").unwrap();
        assert!(
            sample(&plan)
                .unwrap_err()
                .message
                .contains("invalid Docker container ID")
        );
        let mut ids = String::new();
        for id in 0..129 {
            writeln!(ids, "{id:064x}").unwrap();
        }
        fs::write(root.join("ids"), ids).unwrap();
        assert!(sample(&plan).unwrap_err().message.contains("exceeds 128"));
        fs::write(root.join("engine"), "\"engine-b\"").unwrap();
        assert!(
            sample(&plan)
                .unwrap_err()
                .message
                .contains("engine identity changed")
        );
    }
}
