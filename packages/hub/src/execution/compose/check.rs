//! Resolve and validate Compose targets without starting them or claiming host leases.

use super::{Command, Error, Result, resolve};
use crate::execution::{
    coordination::executions::target_environment_keys,
    process::{model::PortLease, plan},
};
use crate::features::configuration::{
    Configuration,
    model::{Kind, Port},
};
use crate::workspaces::{client::inherited, model::id, storage};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) fn check_configuration(root: &Path, config: &Configuration) -> Result<Vec<Value>> {
    check(root, config, || {
        let checkout = root.canonicalize()?;
        let paths: Vec<_> = std::env::var_os("PATH")
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|path| {
                path.is_absolute()
                    && !path
                        .canonicalize()
                        .is_ok_and(|path| path.starts_with(&checkout))
            })
            .collect();
        if paths.is_empty() {
            return Err(Error::new(
                "compose_unavailable",
                "Docker requires an absolute host PATH",
            ));
        }
        let mut environment = BTreeMap::new();
        if let Ok(home) = std::env::var("HOME") {
            environment.insert("HOME".into(), home);
        }
        environment.insert(
            "PATH".into(),
            std::env::join_paths(&paths)
                .map_err(|_| Error::new("compose_unavailable", "invalid host PATH"))?
                .into_string()
                .map_err(|_| Error::new("compose_unavailable", "host PATH must be UTF-8"))?,
        );
        let docker = plan::command(
            &["docker".into()],
            &storage::binding(Path::new("/"))?,
            &environment,
            &|text| Ok(text.to_owned()),
        )?;
        if docker.executable.path.starts_with(&checkout) {
            return Err(Error::new(
                "compose_unavailable",
                "Docker executable must be installed outside the checkout",
            ));
        }
        Ok(docker)
    })
}

#[expect(
    clippy::too_many_lines,
    reason = "One temporary workspace owns the placeholder leases and the reports for every Compose target"
)]
fn check(
    root: &Path,
    config: &Configuration,
    host_docker: impl FnOnce() -> Result<Command>,
) -> Result<Vec<Value>> {
    let groups: Vec<_> = config
        .recipe
        .services
        .iter()
        .filter(|(_, service)| service.kind == Kind::Compose)
        .map(|(name, _)| name.as_str())
        .collect();
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    let docker = host_docker()?;
    let graph = config
        .recipe
        .graph()
        .map_err(|error| Error::new("configuration_error", error.message))?;
    let temp = tempfile::tempdir()?;
    let scratch = storage::binding(temp.path())?;
    for name in ["config", "data", "cache"] {
        storage::directory(&scratch.path.join(name))?;
    }
    let checkout = storage::binding(root)?;
    let root_id = id()?;
    let workspace = id()?;
    let mut leases = BTreeMap::new();
    let fixed: BTreeSet<_> = config
        .recipe
        .services
        .values()
        .flat_map(|service| {
            service
                .ports
                .values()
                .filter_map(|declaration| declaration.fixed)
        })
        .collect();
    // A primary placeholder may become the first port in a 16-port replica range.
    let mut free = (1..=u16::MAX - 15)
        .rev()
        .step_by(16)
        .filter(|port| fixed.range(*port..=*port + 15).next().is_none());
    let lease = |name: &str,
                 service: &str,
                 generation: &str,
                 declaration: &Port,
                 free: &mut dyn Iterator<Item = u16>| {
        Ok::<_, Error>(PortLease {
            name: name.into(),
            service: service.into(),
            address: "127.0.0.1".into(),
            port: declaration.fixed.or_else(|| free.next()).ok_or_else(|| {
                Error::new("port_capacity", "too many Compose publications to check")
            })?,
            fixed: declaration.fixed.is_some(),
            token: id()?,
            root_id: root_id.clone(),
            workspace_id: workspace.clone(),
            generation_id: generation.into(),
            directory: scratch.clone(),
        })
    };
    let mut generations = BTreeMap::new();
    for (name, service) in &config.recipe.services {
        let generation = id()?;
        for (port, declaration) in service.ports.iter() {
            leases.insert(
                port.clone(),
                lease(port, name, &generation, declaration, &mut free)?,
            );
        }
        generations.insert(name.as_str(), generation);
    }
    let mut warnings = Vec::new();
    let mut errors = Vec::new();
    for target in groups {
        let mut available = free.clone();
        let mut target_warnings = BTreeSet::new();
        let resolved = (|| {
            let visible = graph
                .visible_ports(target)
                .map_err(|error| Error::new("configuration_error", error.message))?;
            let (owned, borrowed) = visible
                .iter()
                .map(|name| (name.clone(), leases[name].clone()))
                .partition(|(_, lease)| lease.service == target);
            let generation = &generations[target];
            let environment = inherited(&target_environment_keys(config, [target].into_iter()))?;
            let mut node = plan::build_node(
                plan::Context {
                    root_id: root_id.clone(),
                    project_id: root_id.clone(),
                    workspace_id: workspace.clone(),
                    generation_id: generation.clone(),
                    checkout: checkout.clone(),
                    git_entries: Vec::new(),
                    data: scratch.path.clone(),
                },
                &config.recipe,
                &environment,
                owned,
                &plan::NodeBindings {
                    inspection_docker: Some(&docker),
                    resolved_port_env: BTreeMap::new(),
                    hooks_approved: false,
                    target,
                    execution: None,
                    borrowed,
                    borrowed_env: BTreeMap::new(),
                },
            )?;
            let service = node.services.get_mut(target).expect("built Compose target");
            resolve(
                service.compose.as_mut().expect("built Compose plan"),
                &service.command,
                &mut node.ports,
                &|| false,
                &mut |ports| {
                    ports
                        .iter()
                        .map(|(name, declaration)| {
                            Ok((
                                name.clone(),
                                lease(name, target, generation, declaration, &mut available)?,
                            ))
                        })
                        .collect()
                },
                super::resolve::Diagnostics::Check {
                    warnings: &mut target_warnings,
                    docker: &docker,
                },
            )
        })();
        warnings.extend(
            target_warnings
                .into_iter()
                .map(|message| json!({"target":target,"message":message})),
        );
        if let Err(error) = resolved {
            errors.push(json!({"target":target,"code":error.code,"message":error.message}));
        }
    }
    if errors.is_empty() {
        return Ok(warnings);
    }
    let mut error = Error::new(
        "compose_configuration",
        "Compose configuration has errors that prevent execution",
    );
    error.context.insert("errors".into(), json!(errors));
    error.context.insert("warnings".into(), json!(warnings));
    Err(error)
}

#[cfg(target_os = "macos")]
#[test]
fn lenient_check_resolves_without_starting_or_leasing() {
    use std::{fs, os::unix::fs::PermissionsExt};

    let temp = tempfile::tempdir().unwrap();
    let host = tempfile::tempdir().unwrap();
    let docker = host.path().join("docker");
    fs::write(&docker, r#"#!/bin/sh
[ "$PATH" = /usr/bin:/bin ] && [ -z "$PROJECT_VALUE" ] || exit 94
case "$*" in
  'context inspect '*) echo '[{"Endpoints":{"docker":{"Host":"unix:///fixture.sock"}}}]' ;;
  *'info --format'*) echo '{"ID":"fixture","OSType":"linux"}' ;;
  *dollar-probe*) echo '{"services":{"probe":{"environment":{"HUB_LITERAL":"hub$$literal $${HUB_DOLLAR_PROBE_UNSET}"}}}}' ;;
  *'compose --project-name acme_'*'config --format json'*) echo '{"services":{"db":{"image":"example/db","cap_drop":["ALL"],"security_opt":["no-new-privileges:true"],"cap_add":["NET_ADMIN"],"pid":"host","scale":2,"ports":[{"target":5432,"published":"5432","protocol":"tcp"}]}}}' ;;
  *) exit 93 ;;
esac
"#).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(temp.path().join("docker"), "#!/bin/sh\nexit 95\n").unwrap();
    fs::set_permissions(
        temp.path().join("docker"),
        fs::Permissions::from_mode(0o700),
    )
    .unwrap();
    fs::write(temp.path().join("compose.yml"), "services: {}\n").unwrap();
    let config = Configuration::parse(&format!(
        "version: 2\ncompose: {{project_prefix: acme}}\nenv: {{PATH: '{}', PROJECT_VALUE: fixture}}\nservices:\n  stack:\n    kind: compose\n    docker_context: fixture\n    files: [compose.yml]\n",
        temp.path().display(),
    ), None, &BTreeMap::new()).unwrap();
    let warnings = check(temp.path(), &config, || {
        plan::command(
            &[docker.to_string_lossy().into_owned()],
            &storage::binding(Path::new("/"))?,
            &BTreeMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
            &|text| Ok(text.to_owned()),
        )
    })
    .unwrap();
    assert_eq!(warnings.len(), 4, "{warnings:?}");
    assert!(warnings.iter().all(|warning| warning["target"] == "stack"));
    for setting in [
        "compose_allow: [cap_add]",
        "compose_allow: [host_pid]",
        "compose_allow: [replicas]",
        "ports.DB_5432_PORT.container_port",
    ] {
        assert!(
            warnings
                .iter()
                .any(|warning| warning["message"].as_str().unwrap().contains(setting))
        );
    }
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 2);
}
