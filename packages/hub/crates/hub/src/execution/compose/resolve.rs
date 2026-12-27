//! Resolve installed Compose under explicit engine selection and validate every supported effect.

use super::engine::endpoint_for_admission;
#[cfg(all(test, target_os = "macos"))]
use super::engine::probe;
use super::{
    Command, DeferredBind, Error, GENERATION, Input, OWNER, Plan, Result, Source, Value, storage,
};
use crate::execution::process::model::PortLease;
use crate::features::configuration::model::{
    Compose, ComposeEffect, ComposePort, ComposeReadiness, Isolation, Port, Service,
};
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    time::Duration,
};

const DEFAULT_PROJECT_PREFIX: &str = "hub";

#[derive(Default)]
pub(super) enum Diagnostics<'a> {
    #[default]
    Run,
    PrivateRun,
    Check {
        warnings: &'a mut BTreeSet<String>,
        docker: &'a Command,
    },
}

fn project_name(prefix: &str, owner: &str) -> String {
    format!("{prefix}_{owner:.32}")
}

pub(crate) fn freeze(
    command: &Command,
    service: &Service,
    identity: (&str, &str, &str, &str),
    settings: Option<&Compose>,
) -> Result<Plan> {
    let context = service.docker_context.as_deref().ok_or_else(|| {
        Error::new(
            "compose_context",
            "Compose groups require explicit docker_context",
        )
    })?;
    let (root, workspace, generation, group) = identity;
    let owner = super::super::process::digest(&(root, workspace, group))?;
    let prefix = settings.map_or(DEFAULT_PROJECT_PREFIX, |compose| &compose.project_prefix);
    let project = project_name(prefix, &owner);
    let (require_health, selected_health) = match service
        .ready
        .as_ref()
        .and_then(|ready| ready.compose.as_ref())
    {
        Some(ComposeReadiness::All(_)) => (true, BTreeSet::new()),
        Some(ComposeReadiness::Selected(selection)) => {
            (false, selection.healthy.iter().cloned().collect())
        }
        None => (false, BTreeSet::new()),
    };
    let mut plan = Plan {
        adaptations: BTreeSet::new(),
        member_health: service
            .routes
            .values()
            .map(|route| route.service.clone())
            .collect(),
        source: None,
        snapshots: None,
        snapshot_digests: BTreeMap::new(),
        deferred: BTreeSet::new(),
        replacing: BTreeSet::new(),
        engine: String::new(),
        require_health,
        selected_health,
        startup_timeout_ms: service.startup_timeout_ms,
        endpoint: String::new(),
        context: context.into(),
        directory: command
            .cwd
            .path
            .join(service.files.as_ref().expect("validated files")[0].as_str())
            .parent()
            .expect("file parent")
            .canonicalize()?,
        project,
        owner,
        generation: generation.into(),
        model: Value::Null,
        inputs: Vec::new(),
        volumes: BTreeMap::new(),
    };
    let mut files = Vec::new();
    let mut total = 0;
    for file in service.files.iter().flatten() {
        let file = command.cwd.path.join(file);
        pin(&mut plan, &file, &command.cwd.path)?;
        let mut bytes = Vec::new();
        std::fs::File::open(&file)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 1024 * 1024 {
            return Err(Error::new(
                "compose_input_limit",
                "Compose file exceeds 1 MiB",
            ));
        }
        total += bytes.len();
        if total > 4 * 1024 * 1024 {
            return Err(Error::new(
                "compose_input_limit",
                "ordered Compose inputs exceed 4 MiB for one group",
            ));
        }
        let raw: Value = serde_saphyr::from_slice(&bytes)
            .map_err(|_| Error::new("compose_input", "invalid Compose YAML"))?;
        raw_inputs(&raw)?;
        files.push(
            String::from_utf8(bytes)
                .map_err(|_| Error::new("compose_input", "Compose input must be UTF-8"))?,
        );
    }
    let cache = command
        .environment
        .get("HUB_CACHE_DIR")
        .ok_or_else(|| Error::new("compose_storage", "owned cache path missing"))?;
    plan.source = Some(Source {
        service: service.clone(),
        files,
        cache: storage::binding(Path::new(cache))?,
        group: group.into(),
        commands: Vec::new(),
    });
    Ok(plan)
}

pub(super) fn resolve(
    plan: &mut Plan,
    command: &Command,
    ports: &mut BTreeMap<String, PortLease>,
    cancelled: &impl Fn() -> bool,
    allocate: &mut impl FnMut(&BTreeMap<String, Port>) -> Result<BTreeMap<String, PortLease>>,
    diagnostics: Diagnostics<'_>,
) -> Result<()> {
    plan.verify_inputs()?;
    let mut source = plan
        .source
        .take()
        .ok_or_else(|| Error::new("compose_plan", "frozen Compose inputs missing"))?;
    let show_private = matches!(diagnostics, Diagnostics::PrivateRun);
    let docker = match &diagnostics {
        Diagnostics::Check { docker, .. } => *docker,
        _ => command,
    };
    plan.endpoint = endpoint_for_admission(docker, &plan.context, cancelled, show_private)?;
    if cancelled() {
        return Err(Error::new(
            "runtime_cancelled",
            "Compose preparation cancelled",
        ));
    }
    let info: Value = (|| {
        let output = super::process::run_for_admission(
            docker,
            &plan.endpoint,
            &["info", "--format", "{{json .}}"],
            Duration::from_secs(10),
            cancelled,
            show_private,
        )?;
        serde_json::from_slice(&output)
            .map_err(|_| Error::new("compose_output", "Docker info returned invalid JSON"))
    })()
    .map_err(|mut error| {
        error.code = "compose_engine_unavailable".into();
        error.message = format!(
            "Selected Docker engine cannot be observed. {}",
            error.message
        );
        error
    })?;
    if info["OSType"] != "linux" {
        return Err(Error::new(
            "compose_engine",
            "Compose adapter requires Linux containers",
        ));
    }
    plan.engine = info["ID"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::new("compose_engine", "Docker engine identity missing"))?
        .into();
    storage::verify(&source.cache)?;
    // Keep resource copies outside every declared mount root. Failed
    // preparations retain their temporary owner until all validation succeeds.
    let parent = source
        .cache
        .path
        .parent()
        .ok_or_else(|| Error::new("compose_storage", "workspace state root missing"))?;
    let private = storage::binding(parent)?;
    let temporary = tempfile::Builder::new()
        .prefix(&format!(
            ".hub-compose-{}-{}-",
            plan.generation, source.group
        ))
        .tempdir_in(parent)?;
    let directory = temporary.path();
    resolve_model(
        plan,
        command,
        docker,
        &source,
        directory,
        cancelled,
        &diagnostics,
    )?;
    let service = &mut source.service;
    let mut check_warnings = match diagnostics {
        Diagnostics::Check { warnings, .. } => Some(warnings),
        _ => None,
    };
    lease_publications(&plan.model, service, ports, allocate, &mut check_warnings)?;
    validate_model(
        plan,
        command,
        service,
        &source.commands,
        ports,
        check_warnings.as_deref_mut(),
    )?;
    super::inputs::snapshot(plan, &private, directory)?;
    // Installed Compose's canonical JSON already escapes literal dollars for reuse.
    // Preserve that representation rather than escaping the model a second time.
    plan.verify_inputs()?;
    if check_warnings.is_some() {
        return Ok(());
    }
    plan.snapshots = Some(storage::binding(directory)?);
    let _ = temporary.keep();
    Ok(())
}

fn resolve_model(
    plan: &mut Plan,
    command: &Command,
    docker: &Command,
    source: &Source,
    directory: &Path,
    cancelled: &impl Fn() -> bool,
    diagnostics: &Diagnostics<'_>,
) -> Result<()> {
    use std::fmt::Write as _;

    let service = &source.service;
    let show_private = matches!(diagnostics, Diagnostics::PrivateRun);
    let mut args = vec![
        "compose".to_owned(),
        "--project-name".into(),
        plan.project.clone(),
        "--project-directory".into(),
        plan.directory.to_string_lossy().into(),
    ];
    let env_file = service
        .compose_env_file
        .as_ref()
        .map(|relative| {
            let path = command.cwd.path.join(relative);
            pin(plan, &path, &command.cwd.path)?;
            let raw =
                crate::execution::secrets::dotenv::contents(&command.cwd.path, relative, &path)?;
            let snapshot = directory.join("interpolation.env");
            storage::atomic(&snapshot, &raw)?;
            Ok::<_, Error>(snapshot)
        })
        .transpose()?;
    let interpolation = env_file.as_deref().unwrap_or(Path::new("/dev/null"));
    let check_env = if matches!(diagnostics, Diagnostics::Check { .. }) {
        let path = directory.join("check-interpolation.env");
        let mut env = String::new();
        for (key, value) in &command.environment {
            if !key.starts_with("DOCKER_") && !key.starts_with("COMPOSE_") {
                // Compose expands double-quoted values. Preserve literal dollars.
                let value = value
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n")
                    .replace('\r', "\\r")
                    .replace('$', "$$");
                let _ = writeln!(env, "{key}=\"{value}\"");
            }
        }
        storage::atomic(&path, env.as_bytes())?;
        let path = path.to_string_lossy().into_owned();
        args.extend(["--env-file".into(), path.clone()]);
        Some(path)
    } else {
        None
    };
    args.extend([
        "--env-file".into(),
        interpolation
            .to_str()
            .ok_or_else(|| Error::new("compose_path", "interpolation snapshot path must be UTF-8"))?
            .to_owned(),
    ]);
    if env_file.is_some()
        && let Some(path) = check_env
    {
        args.extend(["--env-file".into(), path]);
    }
    super::literals::verify(plan, docker, directory, cancelled)?;
    for (index, content) in source.files.iter().enumerate() {
        if cancelled() {
            return Err(Error::new(
                "runtime_cancelled",
                "Compose preparation cancelled",
            ));
        }
        let file = directory.join(format!("{index}.yaml"));
        storage::atomic(&file, content.as_bytes())?;
        args.extend(["-f".into(), file.to_string_lossy().into()]);
    }
    for profile in service.profiles.iter().flatten() {
        args.extend(["--profile".into(), profile.clone()]);
    }
    args.extend(["config".into(), "--format".into(), "json".into()]);
    let refs: Vec<_> = args.iter().map(String::as_str).collect();
    plan.model = serde_json::from_slice(&super::process::run_for_admission(
        docker,
        &plan.endpoint,
        &refs,
        Duration::from_secs(30),
        cancelled,
        show_private,
    )?)
    .map_err(|_| Error::new("compose_output", "Compose config returned invalid JSON"))?;
    if let Some(env_file) = env_file {
        std::fs::remove_file(env_file)?;
    }
    Ok(())
}

fn lease_publications(
    model: &Value,
    service: &mut Service,
    ports: &mut BTreeMap<String, PortLease>,
    allocate: &mut impl FnMut(&BTreeMap<String, Port>) -> Result<BTreeMap<String, PortLease>>,
    check_warnings: &mut Option<&mut BTreeSet<String>>,
) -> Result<()> {
    let uses_auto_ports =
        service.ports.automatic() || service.isolation == Some(Isolation::Relaxed);
    let mut lease_publications =
        |ports: &mut BTreeMap<_, _>, declarations: &BTreeMap<_, _>, kind| {
            if declarations.is_empty() {
                return Ok(());
            }
            let leases = allocate(declarations)?;
            if !declarations.keys().eq(leases.keys()) {
                return Err(Error::new(
                    "compose_ports",
                    format!("{kind} publications lack exact leases"),
                ));
            }
            ports.extend(leases);
            Ok(())
        };
    if uses_auto_ports || check_warnings.is_some() {
        let automatic = automatic_publications(model, service, ports)?;
        if !uses_auto_ports && let Some(warnings) = check_warnings.as_deref_mut() {
            for (name, declaration) in &automatic {
                let mapping = declaration
                    .container_port
                    .as_ref()
                    .expect("automatic mapping");
                let (member, target) = (&mapping.service, mapping.port);
                warnings.insert(
                    unsupported(
                        &format!("services/{member}/ports"),
                        &format!("TCP target {target} has no allocated Hub port"),
                        Some(&format!(
                            "ports.{name}.container_port: {{service: {member}, port: {target}}}"
                        )),
                    )
                    .message,
                );
            }
        }
        lease_publications(ports, &automatic, "automatic")?;
        if !automatic.is_empty() {
            service.ports.named_mut().extend(automatic);
        }
    }
    if service.compose_allow.contains(&ComposeEffect::Replicas)
        || service.isolation == Some(Isolation::Relaxed)
        || check_warnings.is_some()
    {
        let extra = replica_publications(model, service, ports)?;
        lease_publications(ports, &extra, "replica")?;
    }
    Ok(())
}

fn raw_inputs(raw: &Value) -> Result<()> {
    if raw.get("models").is_some() {
        return refusal("models");
    }
    for service in raw["services"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
    {
        for field in ["post_start", "pre_start", "pre_stop", "provider"] {
            if service.get(field).is_some() {
                return refusal(&format!("services/*/{field}"));
            }
        }
    }
    for kind in ["volumes", "networks"] {
        for resource in raw[kind].as_object().into_iter().flat_map(|m| m.values()) {
            if resource.get("name").is_some() && resource["external"] != true {
                return refusal(&format!("{kind}/*/name"));
            }
        }
    }
    Ok(())
}

fn refusal<T>(field: &str) -> Result<T> {
    let reason = match field.rsplit('/').next() {
        Some("network_mode") => {
            "Hub can verify ordinary Compose networks or the opted-in host network"
        }
        Some("pid" | "ipc") => "cross-container namespace dependencies are not tracked by Hub",
        Some("driver_opts") => {
            "Hub cannot verify ownership of the resources reached through volume or network driver options"
        }
        Some("post_start" | "pre_start" | "pre_stop") => {
            "Compose lifecycle hooks are outside Hub supervision. Declare a Hub hook for this action."
        }
        Some("name") => {
            "omit a custom owned resource name, or declare an external resource and allowlist it with compose_external"
        }
        _ => "the Compose adapter cannot verify the effects of this setting",
    };
    Err(unsupported(field, reason, None))
}

pub(super) fn fields(value: &Value, allowed: &[&str], path: &str) -> Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::new("compose_model", format!("{path}: expected an object")))?;
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) && !key.starts_with("x-") {
            return refusal(&format!("{path}/{key}"));
        }
    }
    Ok(())
}

pub(super) fn completed_services(model: &Value) -> BTreeSet<String> {
    model["services"]
        .as_object()
        .into_iter()
        .flat_map(|services| services.values())
        .flat_map(|service| service["depends_on"].as_object().into_iter().flatten())
        .filter(|(_, dependency)| dependency["condition"] == "service_completed_successfully")
        .map(|(name, _)| name.clone())
        .collect()
}

/// Both model validation and image provisioning check the services required
/// by group readiness, routes and Compose's internal dependencies.
pub(super) fn healthy_services(
    plan: &Plan,
    model: &Value,
    completed: &BTreeSet<String>,
) -> BTreeSet<String> {
    let mut healthy = plan.selected_health.clone();
    healthy.extend(plan.member_health.iter().cloned());
    for (name, service) in model["services"].as_object().into_iter().flatten() {
        if plan.require_health && !completed.contains(name) {
            healthy.insert(name.clone());
        }
        healthy.extend(
            service["depends_on"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, dependency)| dependency["condition"] == "service_healthy")
                .map(|(name, _)| name.clone()),
        );
    }
    healthy
}

#[cfg(all(test, target_os = "macos"))]
fn validate(
    plan: &mut Plan,
    command: &Command,
    service: &Service,
    ports: &BTreeMap<String, PortLease>,
) -> Result<()> {
    validate_model(plan, command, service, &[], ports, None)
}

#[expect(
    clippy::too_many_lines,
    reason = "The strict Compose subset validates the complete resolved effect graph before any creation"
)]
fn validate_model(
    plan: &mut Plan,
    command: &Command,
    service: &Service,
    commands: &[String],
    ports: &BTreeMap<String, PortLease>,
    mut check_warnings: Option<&mut BTreeSet<String>>,
) -> Result<()> {
    fields(
        &plan.model,
        &[
            "name", "services", "networks", "volumes", "secrets", "configs",
        ],
        "compose",
    )?;
    let mut model = plan.model.clone();
    let services = model["services"]
        .as_object_mut()
        .ok_or_else(|| Error::new("compose_model", "Compose services missing"))?;
    services.retain(|_, spec| active(spec, service));
    if services.is_empty()
        || services
            .values()
            .map(|spec| usize::from(replica_count(spec).unwrap_or(1)))
            .sum::<usize>()
            > 128
    {
        return Err(Error::new(
            "compose_capacity",
            "Compose group requires 1–128 active services",
        ));
    }
    let completed = completed_services(&model);
    for name in &plan.selected_health {
        if model["services"].get(name).is_none() || completed.contains(name) {
            return Err(Error::new(
                "compose_health",
                format!("{name}: selected readiness needs an active, long-running Compose service"),
            ));
        }
    }
    let healthy = healthy_services(plan, &model, &completed);
    let private_networks: BTreeSet<_> = model["networks"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, network)| network["external"] != true)
        .map(|(name, _)| name.clone())
        .collect();
    let services = model["services"]
        .as_object_mut()
        .expect("validated services");
    let mut published = BTreeSet::new();
    let mut adaptations = BTreeSet::new();
    if service.isolation == Some(Isolation::Relaxed) {
        adaptations
            .insert("isolation: relaxed (target opts in to weaker Compose isolation)".into());
    }
    let mut anonymous = BTreeSet::new();
    for (name, spec) in services {
        let field = format!("services/{name}");
        let object = spec
            .as_object_mut()
            .ok_or_else(|| Error::new("compose_model", format!("{field}: expected an object")))?;
        let original_name = object.remove("container_name");
        if original_name.is_some() {
            adaptations.insert(format!(
                "{field}/container_name: use the Compose project name"
            ));
        }
        if object.get("restart").is_some_and(|restart| restart != "no") {
            object.insert("restart".into(), json!("no"));
            adaptations.insert(format!("{field}/restart: set to no"));
        }
        fields(
            spec,
            &[
                "image",
                "build",
                "command",
                "entrypoint",
                "environment",
                "healthcheck",
                "depends_on",
                "ports",
                "volumes",
                "tmpfs",
                "networks",
                "profiles",
                "labels",
                "restart",
                "pull_policy",
                "working_dir",
                "user",
                "hostname",
                "init",
                "read_only",
                "stop_grace_period",
                "stop_signal",
                "platform",
                "expose",
                "mem_limit",
                "shm_size",
                "cpus",
                "pids_limit",
                "secrets",
                "configs",
                "privileged",
                "devices",
                "cap_add",
                "cap_drop",
                "security_opt",
                "pid",
                "ipc",
                "network_mode",
                "scale",
                "deploy",
            ],
            &field,
        )?;
        super::tmpfs::validate(spec, &field)?;
        if let Some(size) = spec.get("shm_size") {
            let error = |reason| unsupported(&format!("{field}/shm_size"), reason, None);
            let bytes = resolved_bytes(size).ok_or_else(|| {
                error("expected a nonnegative byte count in the resolved Compose model")
            })?;
            if bytes > 0 {
                if spec["ipc"] == "host" {
                    return Err(error("host IPC uses the host's shared memory size"));
                }
                if mounts_cover_shared_memory(&spec["volumes"], "target") {
                    return Err(error("a configured volume covers /dev/shm"));
                }
                if super::tmpfs::service_mounts(spec)
                    .any(|(target, _)| covers_shared_memory(target))
                {
                    return Err(error("a configured tmpfs covers /dev/shm"));
                }
            }
        }
        validate_hardening(spec, &field)?;
        validate_hostname(spec, &field)?;
        allowed_effects(spec, service, &field, &mut adaptations, &mut check_warnings)?;
        if let Some(deploy) = spec.get("deploy") {
            fields(deploy, &["mode", "replicas"], &format!("{field}/deploy"))?;
            if deploy.get("mode").is_some_and(|mode| mode != "replicated") {
                return refusal(&format!("{field}/deploy/mode"));
            }
        }
        let replicas = replica_count(spec).ok_or_else(|| {
            unsupported(
                &format!("{field}/scale"),
                "expected one consistent replica count between 1 and 16",
                None,
            )
        })?;
        if replicas > 1 {
            allow_effect(
                service,
                ComposeEffect::Replicas,
                &format!("{field}/scale"),
                &mut adaptations,
                &mut check_warnings,
            )?;
        }
        if spec["network_mode"] == "host" {
            if replicas > 1
                || spec["ports"]
                    .as_array()
                    .is_some_and(|ports| !ports.is_empty())
                || spec["networks"]
                    .as_object()
                    .is_some_and(|networks| !networks.is_empty())
            {
                return Err(unsupported(
                    &format!("{field}/network_mode"),
                    "host networking cannot use a Hub lease, join a Compose network or supervise multiple replicas",
                    None,
                ));
            }
            adaptations.insert(format!(
                "{field}/network_mode: uses the Docker host network without Hub port isolation"
            ));
        }
        if spec["image"].as_str().is_none() && spec.get("build").is_none() {
            return refusal(&format!("{field}/image"));
        }
        if spec["pull_policy"].as_str().is_some_and(|p| {
            !["always", "never", "missing", "if_not_present", "build"].contains(&p)
        }) {
            return refusal(&format!("{field}/pull_policy"));
        }
        for (dependency, condition) in spec["depends_on"].as_object().into_iter().flatten() {
            fields(
                condition,
                &["condition", "required", "restart"],
                &format!("{field}/depends_on/{dependency}"),
            )?;
            if !matches!(
                condition["condition"].as_str(),
                Some("service_started" | "service_healthy" | "service_completed_successfully")
            ) || condition["required"] == false
                || condition["restart"] == true
            {
                return refusal(&format!("{field}/depends_on/{dependency}"));
            }
        }
        if healthy.contains(name)
            && (spec["healthcheck"]["disable"] == true || spec["healthcheck"]["test"][0] == "NONE")
        {
            return Err(Error::new(
                "compose_healthcheck",
                format!(
                    "{field}/healthcheck: healthy readiness or a service_healthy dependency requires an enabled health check"
                ),
            ));
        }
        super::inputs::references(spec, &plan.model, &field)?;
        if let Some(build) = spec.get("build") {
            if spec.get("image").is_some() && spec["image"] != format!("{}-{name}", plan.project) {
                return Err(unsupported(
                    &format!("{field}/image"),
                    "omit image for local builds so Hub can use a workspace-bound tag",
                    None,
                ));
            }
            fields(
                build,
                &[
                    "context",
                    "dockerfile",
                    "args",
                    "target",
                    "labels",
                    "no_cache",
                    "pull",
                ],
                &format!("{field}/build"),
            )?;
            let context = build["context"]
                .as_str()
                .ok_or_else(|| Error::new("compose_build", "local build context required"))?;
            pin(plan, Path::new(context), &command.cwd.path)?;
            let dockerfile =
                Path::new(context).join(build["dockerfile"].as_str().unwrap_or("Dockerfile"));
            pin(plan, &dockerfile, &command.cwd.path)?;
            for ignored in [
                Path::new(context).join(".dockerignore"),
                PathBuf::from(format!("{}.dockerignore", dockerfile.display())),
            ] {
                if ignored.exists() {
                    pin(plan, &ignored, &command.cwd.path)?;
                }
            }
            // Compose project names allow separator sequences that image names reject.
            let namespace = project_name(DEFAULT_PROJECT_PREFIX, &plan.owner);
            spec["image"] = json!(format!("{namespace}-{name}"));
        }
        publications(spec, service, name, ports, &mut published, &mut adaptations)?;
        for mount in spec
            .get_mut("volumes")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if mount["type"] == "tmpfs" {
                continue;
            }
            fields(
                mount,
                &[
                    "type",
                    "source",
                    "target",
                    "read_only",
                    "bind",
                    "volume",
                    "consistency",
                ],
                &format!("{field}/volumes"),
            )?;
            match mount["type"].as_str() {
                Some("bind") => {
                    let source = mount["source"].as_str().ok_or_else(|| {
                        Error::new(
                            "compose_mount",
                            format!("{field}/volumes/bind/source: bind source is required"),
                        )
                    })?;
                    if source == "/var/run/docker.sock"
                        || plan.endpoint.strip_prefix("unix://") == Some(source)
                    {
                        let allowed = mount["read_only"] == true
                            && service
                                .compose_allow
                                .contains(&ComposeEffect::DockerSocketReadonly);
                        if !allowed {
                            allow_effect(
                                service,
                                ComposeEffect::DockerSocket,
                                &format!("{field}/volumes/docker_socket"),
                                &mut adaptations,
                                &mut check_warnings,
                            )?;
                        }
                        adaptations.insert(format!("{field}/volumes/docker_socket: access to the Docker API grants control of the daemon even through a read-only mount"));
                        if let Some(options) = mount.get("bind") {
                            fields(
                                options,
                                &["create_host_path"],
                                &format!("{field}/volumes/bind"),
                            )?;
                        }
                        mount["bind"] = json!({"create_host_path": false});
                        continue;
                    }
                    let owned = ["HUB_DATA_DIR", "HUB_CONFIG_DIR", "HUB_CACHE_DIR"]
                        .into_iter()
                        .filter_map(|key| command.environment.get(key).map(PathBuf::from))
                        .find(|root| Path::new(source).starts_with(root));
                    let target = mount["target"].as_str().unwrap_or_default();
                    if let Some(private) = command
                        .environment
                        .get("HUB_CACHE_DIR")
                        .and_then(|cache| private_state(Path::new(cache)))
                        .filter(|private| {
                            private.starts_with(source)
                                || (Path::new(source).starts_with(private) && owned.is_none())
                        })
                    {
                        return Err(bind_context(
                            Error::new(
                                "compose_unsupported",
                                format!(
                                    "{field}/volumes/bind/source: mounting {source} at {target} would expose Hub's private state in {} to the container. Mount a folder that neither contains nor is inside it; to share Hub's own data, use HUB_DATA_DIR, HUB_CONFIG_DIR or HUB_CACHE_DIR.",
                                    private.display()
                                ),
                            ),
                            &field,
                            source,
                            target,
                        ));
                    }
                    let local = Path::new(source)
                        .starts_with(&command.cwd.path)
                        .then(|| command.cwd.path.clone())
                        .or(owned);
                    // A command that completes first can create a path in these.
                    let preparable = local.is_some() && !commands.is_empty();
                    let root = if let Some(root) = local {
                        root
                    } else if let Some(root) =
                        external_bind_root(service, command, Path::new(source))
                    {
                        if mount["read_only"] != true {
                            return Err(bind_context(
                                Error::new(
                                    "compose_unsupported",
                                    format!(
                                        "{field}/volumes/bind/source: {source}, mounted at {target}, is listed in allow_external_binds and must be read-only. No override: mount it read-only or use a borrowed service."
                                    ),
                                ),
                                &field,
                                source,
                                target,
                            ));
                        }
                        adaptations.insert(format!(
                            "{field}/volumes/bind: uses a shared read-only host path"
                        ));
                        root
                    } else {
                        let at = format!("{field}/volumes/bind/source");
                        let reason = format!(
                            "{source}, mounted at {target}, is outside the checkout and Hub data"
                        );
                        let key = format!("allow_external_binds: [{source}]");
                        if mount["read_only"] == true {
                            permit(
                                service,
                                &at,
                                &reason,
                                &key,
                                &mut adaptations,
                                &mut check_warnings,
                            )
                        } else {
                            Err(unsupported(
                                &at,
                                &format!("{reason}; mount it read-only before allowlisting"),
                                Some(&key),
                            ))
                        }
                        .map_err(|error| bind_context(error, &field, source, target))?;
                        PathBuf::from(source)
                    };
                    pin(plan, Path::new(source), &root).or_else(|error| {
                        if !preparable || error.code != "compose_input_missing" {
                            return Err(error);
                        }
                        if let Some(warnings) = check_warnings.as_deref_mut() {
                            warnings.insert(format!(
                                "{field}/volumes/bind/source: {source} is missing. Hub checks it again before the target starts, once these commands complete: {}",
                                commands.join(", ")
                            ));
                        }
                        defer(plan, Path::new(source), &root, commands)
                    }).map_err(|mut error| {
                        error.message = if error.code == "compose_input_missing" {
                            format!(
                                "{field} bind source {source}, mounted at {target}, is missing. Prepare this path in the workspace before running the Compose target."
                            )
                        } else {
                            format!(
                                "{field} bind source {source}, mounted at {target}: {}",
                                error.message
                            )
                        };
                        bind_context(error, &field, source, target)
                    })?;
                    if let Some(options) = mount.get("bind") {
                        fields(
                            options,
                            &["create_host_path"],
                            &format!("{field}/volumes/bind"),
                        )?;
                    }
                    if mount["bind"]["create_host_path"] != false {
                        mount["bind"] = json!({"create_host_path": false});
                        adaptations.insert(format!(
                            "{field}/volumes/bind: disable automatic host path creation"
                        ));
                    }
                }
                Some("volume") => {
                    if mount["source"].as_str().is_none_or(str::is_empty) {
                        if replicas > 1 {
                            return Err(unsupported(
                                &format!("{field}/volumes"),
                                "an anonymous volume would need separate ownership per replica; declare an intentional named volume",
                                None,
                            ));
                        }
                        let target = mount["target"].as_str().filter(|target| target.starts_with('/'))
                            .ok_or_else(|| Error::new("compose_mount", format!("{field}/volumes/target: absolute volume destination required")))?;
                        let digest = super::super::process::digest(&(name, target))?;
                        let volume = format!("hub_anon_{}", &digest[..24]);
                        adaptations.insert(format!(
                            "{field}/volumes: use workspace volume {volume} for {target}"
                        ));
                        anonymous.insert(volume.clone());
                        mount["source"] = json!(volume);
                    }
                    if let Some(options) = mount.get("volume") {
                        fields(options, &["nocopy"], &format!("{field}/volumes/volume"))?;
                    }
                }
                _ => return refusal(&format!("{field}/volumes/type")),
            }
        }
        for (network_name, network) in spec
            .get_mut("networks")
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            if !network.is_null() {
                fields(network, &["aliases"], &format!("{field}/networks"))?;
            }
            if let Some(alias) = original_name.as_ref().and_then(Value::as_str)
                && private_networks.contains(network_name)
            {
                if network["aliases"].is_null() {
                    network["aliases"] = json!([]);
                }
                let aliases = network["aliases"].as_array_mut().ok_or_else(|| {
                    Error::new(
                        "compose_model",
                        format!("{field}/networks/{network_name}/aliases: expected an array"),
                    )
                })?;
                if !aliases.iter().any(|value| value == alias) {
                    aliases.push(json!(alias));
                }
            }
        }
        let labels = spec
            .as_object_mut()
            .expect("validated service")
            .entry("labels")
            .or_insert_with(|| json!({}));
        if !labels.is_object() {
            return refusal(&format!("{field}/labels"));
        }
        if labels
            .as_object()
            .expect("labels")
            .keys()
            .any(|k| k.starts_with("io.canonic.hub.") || k.starts_with("com.docker.compose."))
        {
            return refusal(&format!("{field}/labels"));
        }
        labels[OWNER] = json!(plan.owner);
        labels[GENERATION] = json!(plan.generation);
        spec.as_object_mut().expect("service").remove("profiles");
    }
    if published.len() != ports.len()
        || service.ports.keys().any(|name| {
            ports
                .get(name)
                .is_none_or(|lease| !published.contains(&lease.port))
        })
    {
        return Err(Error::new(
            "compose_ports",
            "every declared group port must be published exactly once. No override: match each declaration to one resolved TCP publication.",
        ));
    }
    for route in service.routes.values() {
        if !model["services"][&route.service]["ports"]
            .as_array()
            .is_some_and(|values| {
                values.iter().any(|port| {
                    port["published"]
                        .as_str()
                        .and_then(|p| p.split('-').next()?.parse::<u16>().ok())
                        == Some(ports[&route.port].port)
                })
            })
        {
            return Err(Error::new(
                "compose_route",
                "member route port must be published by its selected Compose service",
            ));
        }
    }
    if !anonymous.is_empty() {
        if model["volumes"].is_null() {
            model["volumes"] = json!({});
        }
        let volumes = model["volumes"]
            .as_object_mut()
            .ok_or_else(|| Error::new("compose_model", "volumes: expected an object"))?;
        for volume in anonymous {
            if volumes.contains_key(&volume) {
                return Err(Error::new(
                    "compose_mount",
                    format!(
                        "volumes/{volume}: generated volume name collides with a declared volume"
                    ),
                ));
            }
            let name = format!("{}_{volume}", plan.project);
            volumes.insert(volume, json!({ "name": name }));
        }
    }
    for kind in ["networks", "volumes"] {
        for (name, resource) in model
            .get_mut(kind)
            .and_then(Value::as_object_mut)
            .into_iter()
            .flatten()
        {
            if resource["external"] == true {
                let field = format!("{kind}/{name}");
                fields(resource, &["name", "external"], &field)?;
                let allowed = service.compose_external.as_ref().map(|external| {
                    if kind == "networks" {
                        &external.networks
                    } else {
                        &external.volumes
                    }
                });
                let name = resource["name"].as_str().filter(|name| {
                    !name.is_empty() && !name.starts_with(&format!("{}_", plan.project))
                }).ok_or_else(|| unsupported(&field, "external resource must use a name outside this project's owned namespace", None))?;
                if !allowed.is_some_and(|names| names.iter().any(|allowed| allowed == name)) {
                    let key = format!("compose_external.{kind}: [{name}]");
                    permit(
                        service,
                        &field,
                        "external resource must be explicitly allowlisted",
                        &key,
                        &mut adaptations,
                        &mut check_warnings,
                    )?;
                }
                adaptations.insert(format!(
                    "{field}: shared external resource {}",
                    resource["name"]
                ));
                continue;
            }
            fields(
                resource,
                if kind == "networks" {
                    &[
                        "name",
                        "driver",
                        "labels",
                        "external",
                        "ipam",
                        "internal",
                        "attachable",
                        "enable_ipv4",
                        "enable_ipv6",
                    ]
                } else {
                    &["name", "driver", "labels", "external"]
                },
                &format!("{kind}/{name}"),
            )?;
            if kind == "networks" {
                if let Some(ipam) = resource.get("ipam") {
                    fields(
                        ipam,
                        &["driver", "config"],
                        &format!("networks/{name}/ipam"),
                    )?;
                    if ipam["driver"].as_str().is_some_and(|d| d != "default")
                        || ipam["config"].as_array().is_some_and(|c| !c.is_empty())
                    {
                        return refusal(&format!("networks/{name}/ipam"));
                    }
                }
                if resource["enable_ipv6"] == true
                    || resource["enable_ipv4"] == false
                    || resource["attachable"] == true
                {
                    return refusal(&format!("networks/{name}"));
                }
            }
            if resource["name"] != format!("{}_{name}", plan.project) {
                return refusal(&format!("{kind}/{name}"));
            }
            if let Some(driver) = resource["driver"].as_str() {
                if kind == "networks" && driver != "bridge" {
                    return refusal(&format!("{kind}/{name}/driver"));
                }
                if kind == "volumes" && driver != "local" {
                    let field = format!("{kind}/{name}/driver");
                    let key = format!("volume_drivers: [{driver}]");
                    if service
                        .volume_drivers
                        .iter()
                        .any(|allowed| allowed == driver)
                    {
                        adaptations.insert(format!("{field}: enabled by {key}"));
                    } else {
                        permit(
                            service,
                            &field,
                            "custom driver controls volume storage",
                            &key,
                            &mut adaptations,
                            &mut check_warnings,
                        )?;
                    }
                }
            }
            let labels = resource
                .as_object_mut()
                .expect("resource")
                .entry("labels")
                .or_insert_with(|| json!({}));
            if !labels.is_object()
                || labels.as_object().expect("labels").keys().any(|k| {
                    k.starts_with("io.canonic.hub.") || k.starts_with("com.docker.compose.")
                })
            {
                return refusal(&format!("{kind}/{name}/labels"));
            }
            labels[OWNER] = json!(plan.owner);
            if kind == "networks" {
                labels[GENERATION] = json!(plan.generation);
            }
        }
    }
    let used_volumes: BTreeSet<String> = model["services"]
        .as_object()
        .into_iter()
        .flat_map(|s| s.values())
        .flat_map(|s| s["volumes"].as_array().into_iter().flatten())
        .filter(|v| v["type"] == "volume")
        .filter_map(|v| v["source"].as_str().map(str::to_owned))
        .collect();
    let used_networks: BTreeSet<String> = model["services"]
        .as_object()
        .into_iter()
        .flat_map(|s| s.values())
        .flat_map(|s| {
            s["networks"]
                .as_object()
                .into_iter()
                .flat_map(|n| n.keys().cloned())
        })
        .collect();
    for (kind, used) in [("volumes", used_volumes), ("networks", used_networks)] {
        if let Some(resources) = model.get_mut(kind).and_then(Value::as_object_mut) {
            resources.retain(|name, _| used.contains(name));
        }
    }
    for kind in ["secrets", "configs"] {
        let used: BTreeSet<String> = model["services"]
            .as_object()
            .into_iter()
            .flat_map(|services| services.values())
            .flat_map(|service| service[kind].as_array().into_iter().flatten())
            .filter_map(|reference| reference.as_str().or_else(|| reference["source"].as_str()))
            .map(str::to_owned)
            .collect();
        if let Some(resources) = model.get_mut(kind).and_then(Value::as_object_mut) {
            resources.retain(|name, _| used.contains(name));
        }
    }
    plan.model = model;
    plan.adaptations = adaptations;
    Ok(())
}

/// Compose resolves size units and emits a decimal byte string in its JSON model.
pub(super) fn resolved_bytes(value: &Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|bytes| *bytes >= 0)
}

pub(super) fn mounts_cover_shared_memory(mounts: &Value, destination_field: &str) -> bool {
    mounts.as_array().is_some_and(|mounts| {
        mounts
            .iter()
            .filter_map(|mount| mount[destination_field].as_str())
            .any(covers_shared_memory)
    })
}

pub(super) fn covers_shared_memory(target: &str) -> bool {
    matches!(target, "/dev" | "/dev/shm")
}

pub(super) fn optional_boolean(object: &Value, key: &str, field: &str) -> Result<()> {
    if object.get(key).is_some_and(|value| !value.is_boolean()) {
        return Err(unsupported(
            &format!("{field}/{key}"),
            "expected a boolean",
            None,
        ));
    }
    Ok(())
}

fn validate_hardening(spec: &Value, field: &str) -> Result<()> {
    optional_boolean(spec, "read_only", field)?;
    if let Some(value) = spec.get("cap_drop") {
        // `capabilities` accepts null as empty; the model field must be a list.
        let drops = value.as_array().and(capabilities(value)).ok_or_else(|| {
            unsupported(
                &format!("{field}/cap_drop"),
                "expected a list of capability names",
                None,
            )
        })?;
        if !drops.is_empty() && spec["privileged"] == true {
            return Err(unsupported(
                &format!("{field}/cap_drop"),
                "privileged containers ignore capability drops",
                None,
            ));
        }
    }
    if let Some(value) = spec.get("security_opt")
        && !value.as_array().is_some_and(|options| {
            options
                .iter()
                .all(|option| no_new_privileges(option) == Some(true))
        })
    {
        return Err(unsupported(
            &format!("{field}/security_opt"),
            "only enabling no-new-privileges is supported",
            None,
        ));
    }
    Ok(())
}

/// Longest hostname the Linux kernel stores for a container.
const MAX_HOSTNAME: usize = 64;

/// Accepts only a hostname Docker stores exactly as written, so inspection can
/// compare the container's own value with the frozen model.
fn validate_hostname(spec: &Value, field: &str) -> Result<()> {
    let Some(value) = spec.get("hostname") else {
        return Ok(());
    };
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
    };
    if value
        .as_str()
        .is_some_and(|name| name.len() <= MAX_HOSTNAME && name.split('.').all(label))
    {
        return Ok(());
    }
    Err(Error::new(
        "compose_unsupported",
        format!(
            "{field}/hostname: expected a literal hostname of at most {MAX_HOSTNAME} characters, made of dot-separated labels with letters, digits and inner hyphens. Write the resolved name, or omit hostname to use Docker's default."
        ),
    ))
}

fn capability_name(value: &Value) -> Option<&str> {
    let name = value.as_str()?;
    (!name.is_empty()
        && !name.eq_ignore_ascii_case("CAP_")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_'))
    .then_some(name)
}

/// Docker compares Linux capability names case-insensitively with an optional CAP_ prefix.
pub(super) fn capabilities(value: &Value) -> Option<BTreeSet<String>> {
    if value.is_null() {
        return Some(BTreeSet::new());
    }
    value
        .as_array()?
        .iter()
        .map(|value| {
            let mut name = capability_name(value)?.to_ascii_uppercase();
            if name != "ALL" && !name.starts_with("CAP_") {
                name.insert_str(0, "CAP_");
            }
            Some(name)
        })
        .collect()
}

/// `None` means this entry does not configure no-new-privileges.
pub(super) fn no_new_privileges(value: &Value) -> Option<bool> {
    let option = value.as_str()?;
    match option.split_once(['=', ':']) {
        Some(("no-new-privileges", value)) => Some(value == "true"),
        None if option == "no-new-privileges" => Some(true),
        _ => None,
    }
}

fn allowed_effects(
    spec: &Value,
    service: &Service,
    field: &str,
    adaptations: &mut BTreeSet<String>,
    check_warnings: &mut Option<&mut BTreeSet<String>>,
) -> Result<()> {
    // Each setting is absent (inactive), active, or malformed (None).
    let list = |key: &str| {
        spec.get(key).map_or(Some(false), |value| {
            value.as_array().map(|values| !values.is_empty())
        })
    };
    let mode = |key: &str, accepted: &[&str]| {
        spec.get(key).map_or(Some(false), |value| {
            value
                .as_str()
                .filter(|mode| accepted.contains(mode))
                .map(|mode| mode == "host")
        })
    };
    for (key, effect, state) in [
        (
            "privileged",
            ComposeEffect::Privileged,
            spec.get("privileged").map_or(Some(false), Value::as_bool),
        ),
        ("devices", ComposeEffect::Devices, list("devices")),
        ("cap_add", ComposeEffect::CapAdd, list("cap_add")),
        ("pid", ComposeEffect::HostPid, mode("pid", &["", "host"])),
        (
            "ipc",
            ComposeEffect::HostIpc,
            mode("ipc", &["", "host", "private", "shareable"]),
        ),
        (
            "network_mode",
            ComposeEffect::HostNetwork,
            mode("network_mode", &["", "host"]),
        ),
    ] {
        let Some(active) = state else {
            return refusal(&format!("{field}/{key}"));
        };
        if !active {
            continue;
        }
        allow_effect(
            service,
            effect,
            &format!("{field}/{key}"),
            adaptations,
            check_warnings,
        )?;
    }
    Ok(())
}

fn allow_effect(
    service: &Service,
    effect: ComposeEffect,
    field: &str,
    adaptations: &mut BTreeSet<String>,
    check_warnings: &mut Option<&mut BTreeSet<String>>,
) -> Result<()> {
    let key = format!("compose_allow: [{}]", effect.key());
    if service.compose_allow.contains(&effect) {
        adaptations.insert(format!("{field}: enabled by {key}"));
    } else {
        permit(
            service,
            field,
            "weakens container isolation",
            &key,
            adaptations,
            check_warnings,
        )?;
    }
    Ok(())
}

fn permit(
    service: &Service,
    field: &str,
    reason: &str,
    key: &str,
    adaptations: &mut BTreeSet<String>,
    check_warnings: &mut Option<&mut BTreeSet<String>>,
) -> Result<()> {
    if service.isolation == Some(Isolation::Relaxed) {
        adaptations.insert(format!("{field}: isolation: relaxed permits {key}"));
    } else if let Some(warnings) = check_warnings.as_deref_mut() {
        warnings.insert(unsupported(field, reason, Some(key)).message);
    } else {
        return Err(unsupported(field, reason, Some(key)));
    }
    Ok(())
}

pub(super) fn unsupported(field: &str, reason: &str, override_key: Option<&str>) -> Error {
    let next = override_key.map_or_else(
        || "No override: use a borrowed service if the setting is required.".to_owned(),
        |key| format!("To allow this: {key}"),
    );
    Error::new("compose_unsupported", format!("{field}: {reason}. {next}"))
}

/// Identifies the refused mount of the service at `field` for callers that read
/// the error's context instead of its message.
fn bind_context(mut error: Error, field: &str, source: &str, target: &str) -> Error {
    for (key, value) in [
        ("field", format!("{field}/volumes/bind/source").as_str()),
        ("path", source),
        ("mount_target", target),
    ] {
        error.context.insert(key.into(), json!(value));
    }
    error
}

fn external_bind_root(service: &Service, command: &Command, source: &Path) -> Option<PathBuf> {
    service.allow_external_binds.iter().find_map(|allowed| {
        let root = if let Some(relative) = allowed.strip_prefix("~/") {
            Path::new(command.environment.get("HOME")?).join(relative)
        } else {
            PathBuf::from(allowed)
        };
        (root.is_absolute() && source.starts_with(&root)).then_some(root)
    })
}

fn active(spec: &Value, service: &Service) -> bool {
    spec["profiles"].as_array().is_none_or(|profiles| {
        let enabled = service.profiles.as_deref().unwrap_or_default();
        profiles.iter().any(|profile| {
            profile
                .as_str()
                .is_some_and(|name| enabled.iter().any(|value| value == name))
        })
    })
}

fn tcp_publication(port: &Value) -> Option<(u16, Option<u16>)> {
    let target = port["target"]
        .as_u64()
        .and_then(|number| u16::try_from(number).ok())
        .filter(|number| *number != 0 && port["protocol"] == "tcp")?;
    let host = port["published"]
        .as_str()
        .and_then(|number| number.parse().ok());
    Some((target, host))
}

pub(super) fn replica_count(spec: &Value) -> Option<u16> {
    let read = |value: &Value| {
        value
            .as_u64()
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| (1..=16).contains(value))
    };
    let scale = spec.get("scale").map_or(Some(1), read)?;
    let Some(replicas) = spec["deploy"].get("replicas") else {
        return Some(scale);
    };
    let replicas = read(replicas)?;
    (spec.get("scale").is_none() || scale == replicas).then_some(replicas)
}

fn declared_publication<'a>(
    service: &'a Service,
    member: &str,
    target: u16,
    old_host: Option<u16>,
    ports: &BTreeMap<String, PortLease>,
) -> Option<(&'a String, &'a Port)> {
    service
        .ports
        .iter()
        .find(|(_, declaration)| {
            declaration
                .container_port
                .as_ref()
                .is_some_and(|mapping| mapping.service == member && mapping.port == target)
        })
        .or_else(|| {
            service.ports.iter().find(|(name, declaration)| {
                declaration.container_port.is_none()
                    && ports
                        .get(*name)
                        .is_some_and(|lease| Some(lease.port) == old_host)
            })
        })
}

fn automatic_publications(
    model: &Value,
    service: &Service,
    ports: &BTreeMap<String, PortLease>,
) -> Result<BTreeMap<String, Port>> {
    let mut automatic = BTreeMap::new();
    for (member, spec) in model["services"].as_object().into_iter().flatten() {
        if !active(spec, service) {
            continue;
        }
        for port in spec["ports"].as_array().into_iter().flatten() {
            let Some((target, old_host)) = tcp_publication(port) else {
                continue;
            };
            if declared_publication(service, member, target, old_host, ports).is_some() {
                continue;
            }
            let prefix: String = member
                .bytes()
                .map(|byte| {
                    if byte.is_ascii_alphanumeric() {
                        char::from(byte.to_ascii_uppercase())
                    } else {
                        '_'
                    }
                })
                .collect();
            let name = format!("{prefix}_{target}_PORT");
            if !crate::features::configuration::variable_name(&name)
                || crate::features::configuration::reserved_environment(&name)
                || service.ports.contains_key(&name)
                || automatic.contains_key(&name)
            {
                let key =
                    format!("ports.NAME.container_port: {{service: {member}, port: {target}}}");
                return Err(unsupported(
                    &format!("services/{member}/ports"),
                    &format!("automatic port name {name} is invalid or ambiguous"),
                    Some(&key),
                ));
            }
            automatic.insert(
                name,
                Port {
                    container_port: Some(ComposePort {
                        service: member.clone(),
                        port: target,
                    }),
                    ..Port::default()
                },
            );
        }
    }
    if automatic.len() + service.ports.len() > 256 {
        return Err(unsupported(
            "ports",
            "the group exceeds 256 port declarations",
            None,
        ));
    }
    Ok(automatic)
}

fn replica_publications(
    model: &Value,
    service: &Service,
    ports: &BTreeMap<String, PortLease>,
) -> Result<BTreeMap<String, Port>> {
    let mut extra = BTreeMap::new();
    for (member, spec) in model["services"].as_object().into_iter().flatten() {
        let replicas = replica_count(spec).unwrap_or(1);
        if replicas == 1 || !active(spec, service) {
            continue;
        }
        let field = format!("services/{member}/ports");
        for port in spec["ports"].as_array().into_iter().flatten() {
            let Some((target, old_host)) = tcp_publication(port) else {
                continue;
            };
            let Some((name, _)) = declared_publication(service, member, target, old_host, ports)
            else {
                continue;
            };
            let base = ports[name].port;
            for number in 2..=replicas {
                let extra_name = format!("{name}_{number}");
                if !crate::features::configuration::variable_name(&extra_name)
                    || service.ports.contains_key(&extra_name)
                    || extra.contains_key(&extra_name)
                {
                    return Err(unsupported(
                        &field,
                        &format!("replica port name {extra_name} is invalid or ambiguous"),
                        Some("ports.NAME.container_port with a shorter or distinct NAME"),
                    ));
                }
                let fixed = base.checked_add(number - 1).ok_or_else(|| {
                    unsupported(
                        &field,
                        "replica range exceeds port 65535",
                        Some("ports.NAME.fixed with room for the range"),
                    )
                })?;
                extra.insert(
                    extra_name,
                    Port {
                        fixed: Some(fixed),
                        ..Port::default()
                    },
                );
            }
        }
    }
    if extra.len() + ports.len() > 256 {
        return Err(unsupported(
            "ports",
            "the group exceeds 256 port leases including replicas",
            None,
        ));
    }
    Ok(extra)
}

fn publications(
    spec: &mut Value,
    service: &Service,
    member: &str,
    ports: &BTreeMap<String, PortLease>,
    published: &mut BTreeSet<u16>,
    adaptations: &mut BTreeSet<String>,
) -> Result<()> {
    use crate::features::configuration::model::PortBind;

    let field = format!("services/{member}/ports");
    let replicas = replica_count(spec).expect("validated replica count");
    for port in spec
        .get_mut("ports")
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
    {
        fields(
            port,
            &["mode", "host_ip", "target", "published", "protocol"],
            &field,
        )?;
        let Some((target, old_host)) = tcp_publication(port) else {
            return refusal(&field);
        };
        let declared = declared_publication(service, member, target, old_host, ports);
        let Some((name, declaration)) = declared else {
            let key = format!("ports.NAME.container_port: {{service: {member}, port: {target}}}");
            return Err(unsupported(
                &field,
                &format!("TCP target {target} has no allocated Hub port"),
                Some(&key),
            ));
        };
        let host = ports[name].port;
        if !published.insert(host) {
            return Err(Error::new(
                "compose_ports",
                format!("{field}: {name} is published more than once"),
            ));
        }
        let mut last = host;
        for number in 2..=replicas {
            let lease = format!("{name}_{number}");
            last = last.checked_add(1).filter(|port| {
                ports.get(&lease).is_some_and(|lease| lease.port == *port) && published.insert(*port)
            }).ok_or_else(|| Error::new("compose_ports", format!(
                "{field}: replica range for {name} has no distinct lease {lease}. To allow this: choose a free range with ports.{name}.fixed."
            )))?;
        }
        let bind = if declaration.bind == Some(PortBind::Any) {
            adaptations.insert(format!("{field}: {name} is exposed on all IPv4 interfaces"));
            "0.0.0.0"
        } else {
            "127.0.0.1"
        };
        if old_host != Some(host) || port["host_ip"] != bind {
            adaptations.insert(format!(
                "{field}: publish TCP target {target} as {name} on {bind}:{host}"
            ));
        }
        port["published"] = json!(if host == last {
            host.to_string()
        } else {
            adaptations.insert(format!(
                "{field}: {name} reserves {bind}:{host}-{last} for {replicas} replicas"
            ));
            format!("{host}-{last}")
        });
        port["host_ip"] = json!(bind);
    }
    Ok(())
}

pub(super) fn pin(plan: &mut Plan, path: &Path, root: &Path) -> Result<()> {
    plan.inputs.push(input(path, root)?);
    Ok(())
}

/// Leaves a missing bind source for the guard to check when the group starts.
/// A link among its existing folders would redirect it, so that refuses here.
fn defer(plan: &mut Plan, path: &Path, root: &Path, commands: &[String]) -> Result<()> {
    path.ancestors()
        .find(|path| path.symlink_metadata().is_ok())
        .filter(|existing| input(existing, root).is_ok())
        .ok_or_else(redirected)?;
    plan.deferred.insert(DeferredBind {
        path: path.into(),
        root: root.into(),
        commands: commands.to_vec(),
    });
    Ok(())
}

fn redirected() -> Error {
    Error::new(
        "compose_path",
        "Compose input escapes or redirects its declared root",
    )
}

/// The identity of one existing input inside `root`.
pub(super) fn input(path: &Path, root: &Path) -> Result<Input> {
    let canonical = path.canonicalize().map_err(|cause| {
        let code = if cause.kind() == std::io::ErrorKind::NotFound {
            "compose_input_missing"
        } else {
            "compose_input_unavailable"
        };
        let mut error = Error::new(code, format!("Compose input {}: {cause}", path.display()));
        error.context.insert("path".into(), json!(path));
        error
    })?;
    if !canonical.starts_with(root) || canonical != path {
        return Err(redirected());
    }
    let metadata = std::fs::symlink_metadata(&canonical)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(Error::new(
            "compose_path",
            "Compose inputs must be regular files or directories",
        ));
    }
    Ok(Input {
        path: canonical,
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

/// Production cache roots are STATE/workspaces/ID/cache. Protect the entire
/// state tree, including sibling workspaces, if it lies inside the checkout.
fn private_state(cache: &Path) -> Option<&Path> {
    let workspace = cache.parent()?;
    Some(
        workspace
            .parent()
            .filter(|parent| parent.file_name().is_some_and(|name| name == "workspaces"))
            .and_then(Path::parent)
            .unwrap_or(workspace),
    )
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
