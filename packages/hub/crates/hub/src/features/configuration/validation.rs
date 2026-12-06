//! Pure recipe rules for paths, commands, dependency graphs and field relations.

use super::{
    MAX_COMPOSE_PROJECT_PREFIX, MAX_OPERATION_TIMEOUT_MS, MAX_READINESS_TIMEOUT_MS,
    model::{Condition, Kind, Recipe, Sandbox, Service},
    tokens,
};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, (String, String)>;

fn require(ok: bool, field: &str, message: &str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err((field.into(), message.into()))
    }
}

pub(crate) fn validate(recipe: &Recipe) -> Result<Option<super::graph::Graph>> {
    require(
        matches!(recipe.version, 1 | 2),
        "/version",
        "version must be 1 or 2",
    )?;
    if let Some(compose) = &recipe.compose {
        compose_project_prefix(&compose.project_prefix)?;
    }
    for pattern in recipe.checkout.copy.keys() {
        if let Some(reason) = crate::checkout::copy::patterns::invalid(pattern) {
            return Err((
                format!("/checkout/copy/{}", super::pointer(pattern)),
                format!("copy pattern {reason}"),
            ));
        }
    }
    for (field, base) in std::iter::once(("/checkout/base".to_owned(), &recipe.checkout.base))
        .chain(
            recipe
                .checkout
                .bases
                .iter()
                .map(|(id, base)| (format!("/checkout/bases/{}", super::pointer(id)), base)),
        )
    {
        for (key, value) in [("remote", &base.remote), ("branch", &base.branch)] {
            if let Some(value) = value {
                require(
                    !value.is_empty()
                        && value.len() <= 1024
                        && !value.starts_with('-')
                        && !value.chars().any(char::is_control),
                    &format!("{field}/{key}"),
                    "expected a nonempty remote or branch name without control characters or a leading dash",
                )?;
            }
        }
    }
    if let Some(source) = &recipe.checkout.copy_source {
        require(
            !source.is_empty() && source.len() <= 1024 && !source.chars().any(char::is_control),
            "/checkout/copy_source",
            "expected a workspace selector",
        )?;
    }
    require(
        recipe.checkout.location != super::model::Location::Gate
            || recipe.checkout.provider == super::model::Provider::Gate,
        "/checkout/location",
        "gate location requires the Gate checkout provider",
    )?;
    require(
        recipe.services.len() <= 128 && recipe.commands.len() <= 128,
        "/",
        "at most 128 services and 128 commands are allowed",
    )?;
    let ports = declared_ports(recipe)?;
    super::secrets::validate(recipe)?;
    super::hooks::validate(recipe)?;
    environment(&recipe.env, &recipe.inherit_env, "", &ports)?;
    sandbox(recipe.sandbox.as_ref(), "/sandbox")?;
    for (name, service) in &recipe.services {
        let field = format!("/services/{name}");
        service_fields(service, &field, &ports)?;
        sandbox(service.sandbox.as_ref(), &format!("{field}/sandbox"))?;
        require(
            service.sandbox.is_none() || service.kind != Kind::Compose,
            &format!("{field}/sandbox"),
            "Compose groups run in their engine and cannot use a host sandbox",
        )?;
        combined_environment(&recipe.env, &service.env, &field)?;
        if recipe.version == 1 {
            for (dependency, condition) in &service.depends_on {
                dependency_condition(
                    recipe,
                    dependency,
                    *condition,
                    &format!("{field}/depends_on/{dependency}"),
                )?;
            }
        }
    }
    named_commands(recipe, &ports)?;
    if recipe.version == 2 {
        super::graph::Graph::validate(recipe)
            .map(Some)
            .map_err(|error| (error.field, error.message))
    } else {
        require(
            recipe
                .commands
                .values()
                .all(|command| command.depends_on.is_empty()),
            "/commands",
            "command depends_on requires configuration version 2",
        )?;
        graph(recipe).map(|()| None)
    }
}

fn compose_project_prefix(prefix: &str) -> Result<()> {
    let field = "/compose/project_prefix";
    if prefix.len() > MAX_COMPOSE_PROJECT_PREFIX {
        return Err((
            field.into(),
            format!(
                "Compose project prefix must be at most {MAX_COMPOSE_PROJECT_PREFIX} ASCII characters"
            ),
        ));
    }
    let mut bytes = prefix.bytes();
    let alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    require(
        bytes.next().is_some_and(alphanumeric)
            && bytes.all(|byte| alphanumeric(byte) || matches!(byte, b'_' | b'-')),
        field,
        "expected a Compose project prefix starting with a lowercase ASCII letter or digit and containing only lowercase ASCII letters, digits, underscores or hyphens",
    )
}

fn named_commands(recipe: &Recipe, ports: &BTreeSet<String>) -> Result<()> {
    for (name, named_command) in &recipe.commands {
        let field = format!("/commands/{name}");
        require(
            identifier(name),
            "/commands",
            "command IDs must be 1–64 lowercase ASCII letters, digits or hyphens, starting with a letter",
        )?;
        if let Some(compose) = &named_command.compose {
            require(
                named_command.process_groups.is_none(),
                &format!("{field}/process_groups"),
                "process_groups applies to host commands",
            )?;
            require(
                named_command.command.is_empty(),
                &field,
                "choose command or compose",
            )?;
            require(
                recipe
                    .services
                    .get(&compose.target)
                    .is_some_and(|s| s.kind == Kind::Compose),
                &format!("{field}/compose/target"),
                "select a Compose service target",
            )?;
            require(
                named_command.cwd == "."
                    && named_command.env.is_empty()
                    && named_command.inherit_env.is_empty()
                    && named_command.sandbox.is_none()
                    && recipe.sandbox.is_none(),
                &field,
                "Compose commands use the container's cwd and environment and cannot use a host sandbox",
            )?;
            validate_compose_command(compose, &format!("{field}/compose"), Some(ports))?;
        } else {
            command(&named_command.command, &format!("{field}/command"), ports)?;
        }
        relative(&named_command.cwd, &format!("{field}/cwd"))?;
        sandbox(named_command.sandbox.as_ref(), &format!("{field}/sandbox"))?;
        environment(
            &named_command.env,
            &named_command.inherit_env,
            &field,
            ports,
        )?;
        combined_environment(&recipe.env, &named_command.env, &field)?;
        deadline(
            named_command.timeout_ms,
            MAX_OPERATION_TIMEOUT_MS,
            &format!("{field}/timeout_ms"),
        )?;
        let mut unique = BTreeSet::new();
        for dependency in &named_command.requires {
            require(
                unique.insert(dependency),
                &format!("{field}/requires"),
                "duplicate required service",
            )?;
            dependency_condition(
                recipe,
                dependency,
                Condition::Ready,
                &format!("{field}/requires"),
            )?;
        }
    }
    Ok(())
}

/// Configured argv can reference host-side Hub values. Ad hoc argv is literal.
pub(crate) fn validate_compose_command(
    value: &super::model::ComposeCommand,
    field: &str,
    ports: Option<&BTreeSet<String>>,
) -> Result<()> {
    validate_compose_service(&value.service, field)?;
    require(
        !value.steps.is_empty() && value.steps.len() <= 32,
        field,
        "Compose commands require 1–32 steps",
    )?;
    for (index, step) in value.steps.iter().enumerate() {
        let (key, argv) = match step {
            super::model::ComposeStep::Exec(argv) => ("exec", argv),
            super::model::ComposeStep::ExecDirect(argv) => ("exec_direct", argv),
            super::model::ComposeStep::Restart { .. } => continue,
        };
        let field = format!("{field}/steps/{index}/{key}");
        validate_compose_argv(argv, &field)?;
        if let Some(ports) = ports {
            for (index, arg) in argv.iter().enumerate() {
                text(arg, &format!("{field}/{index}"), ports)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_compose_service(service: &str, field: &str) -> Result<()> {
    require(
        !service.is_empty()
            && service.len() <= 128
            && service
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')),
        field,
        "invalid Compose service name",
    )
}

pub(crate) fn validate_compose_argv(argv: &[String], field: &str) -> Result<()> {
    bounds(argv, field)?;
    require(
        argv.iter().all(|arg| !arg.contains('\0')),
        field,
        "container arguments must not contain NUL bytes",
    )
}

fn identifier(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_lowercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

pub(crate) fn variable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_uppercase()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

pub(crate) fn reserved(name: &str) -> bool {
    name.starts_with("HUB_")
        || matches!(
            name,
            "TMPDIR"
                | "TMP"
                | "TEMP"
                | "COMPOSE_PROJECT_NAME"
                | "COMPOSE_FILE"
                | "DOCKER_HOST"
                | "DOCKER_CONTEXT"
        )
}

fn env_variable(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && (name.as_bytes()[0].is_ascii_alphabetic() || name.starts_with('_'))
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn environment(
    env: &BTreeMap<String, String>,
    inherit: &super::model::InheritEnv,
    field: &str,
    ports: &BTreeSet<String>,
) -> Result<()> {
    let env_path = format!("{field}/env");
    require(
        env.iter()
            .map(|(key, value)| key.len() + value.len() + 2)
            .sum::<usize>()
            <= 128 * 1024,
        &env_path,
        "environment exceeds 128 KiB",
    )?;
    for (key, value) in env {
        let path = format!("{env_path}/{key}");
        require(
            env_variable(key) && !reserved(key),
            &path,
            "invalid or reserved environment name",
        )?;
        text(value, &path, ports)?;
    }
    let mut unique = BTreeSet::new();
    let inherit_path = format!("{field}/inherit_env");
    for key in inherit.iter() {
        require(
            env_variable(key) && !reserved(key) && unique.insert(key),
            &inherit_path,
            "invalid, reserved or duplicate inherited environment name",
        )?;
    }
    Ok(())
}

fn text(value: &str, field: &str, ports: &BTreeSet<String>) -> Result<()> {
    tokens::expand(value, ports, None)
        .map(|_| ())
        .map_err(|message| (field.into(), message))
}

fn combined_environment(
    base: &BTreeMap<String, String>,
    local: &BTreeMap<String, String>,
    field: &str,
) -> Result<()> {
    let mut effective: BTreeMap<_, _> = base.iter().collect();
    effective.extend(local.iter());
    require(
        effective
            .iter()
            .map(|(key, value)| key.len() + value.len() + 2)
            .sum::<usize>()
            <= 128 * 1024,
        &format!("{field}/env"),
        "combined configured environment exceeds 128 KiB",
    )
}

fn command(args: &[String], field: &str, ports: &BTreeSet<String>) -> Result<()> {
    bounds(args, field)?;
    for (index, arg) in args.iter().enumerate() {
        text(arg, &format!("{field}/{index}"), ports)?;
    }
    Ok(())
}

fn bounds(args: &[String], field: &str) -> Result<()> {
    require(
        !args.is_empty() && args.len() <= 1024 && !args[0].trim().is_empty(),
        field,
        "command needs an executable and at most 1024 arguments",
    )?;
    require(
        args.iter().map(|arg| arg.len() + 1).sum::<usize>() <= 128 * 1024,
        field,
        "command exceeds 128 KiB",
    )?;
    for (index, arg) in args.iter().enumerate() {
        require(
            arg.len() <= 32 * 1024,
            &format!("{field}/{index}"),
            "argument exceeds 32 KiB",
        )?;
    }
    Ok(())
}

fn relative(value: &str, field: &str) -> Result<()> {
    require(
        !value.is_empty()
            && value.len() <= 4096
            && !value.contains(['\0', '\\', ':'])
            && !value.starts_with('/')
            && !value.split('/').any(|component| component == "..")
            && !value.contains("${hub"),
        field,
        "expected a static checkout-relative path without parent traversal",
    )
}

/// Writable entries are absolute, home-relative or start with a Hub path
/// token; a trailing `*` is the only pattern, and traversal is refused.
fn sandbox(sandbox: Option<&Sandbox>, field: &str) -> Result<()> {
    let Some(sandbox) = sandbox else {
        return Ok(());
    };
    require(
        sandbox.writable.len() <= 64,
        &format!("{field}/writable"),
        "at most 64 writable paths are allowed",
    )?;
    for (index, path) in sandbox.writable.iter().enumerate() {
        let body = path.strip_suffix('*').unwrap_or(path);
        let token = body.strip_prefix("${hub.").and_then(|rest| {
            let (name, _) = rest.split_once('}')?;
            matches!(
                name,
                "checkout" | "paths.data" | "paths.config" | "paths.cache" | "paths.tmp"
            )
            .then_some(())
        });
        require(
            !body.is_empty()
                && path.len() <= 4096
                && !body.contains(['\0', '*'])
                && (body.starts_with('/') || body.starts_with("~/") || token.is_some())
                && body.matches("${").count() == usize::from(token.is_some())
                && !body.split('/').any(|component| component == ".."),
            &format!("{field}/writable/{index}"),
            "expected an absolute, ~/ or ${hub.checkout|paths.*} path without traversal; only a trailing * is allowed",
        )?;
    }
    Ok(())
}

fn deadline(value: Option<u64>, maximum: u64, field: &str) -> Result<()> {
    require(
        value.is_none_or(|value| value > 0 && value <= maximum),
        field,
        "timeout is outside the supported operation bounds",
    )
}

fn member_routes(service: &Service, field: &str) -> Result<()> {
    require(
        service.routes.len() <= 32 && (service.routes.is_empty() || service.kind == Kind::Compose),
        field,
        "member routes require Compose and are limited to 32",
    )?;
    for (name, route) in &service.routes {
        require(
            identifier(name)
                && service.ports.contains_key(&route.port)
                && !route.service.is_empty()
                && route.service.len() <= 128,
            &format!("{field}/routes/{name}"),
            "member route requires an ID, an owned port and a Compose service",
        )?;
    }
    Ok(())
}

fn service_fields(service: &Service, field: &str, ports: &BTreeSet<String>) -> Result<()> {
    member_routes(service, field)?;
    docker_listeners(service, field, ports)?;
    require(
        service.kind == Kind::Compose
            || (service.isolation.is_none()
                && service.volume_drivers.is_empty()
                && !service.ports.automatic()),
        field,
        "isolation, volume_drivers and ports: auto require a Compose group",
    )?;
    require(
        service.volume_drivers.len() <= 128
            && service.volume_drivers.iter().collect::<BTreeSet<_>>().len()
                == service.volume_drivers.len(),
        &format!("{field}/volume_drivers"),
        "expected up to 128 distinct Docker volume drivers",
    )?;
    require(
        service.volume_drivers.iter().all(|driver| {
            !driver.is_empty()
                && driver.len() <= 255
                && driver.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric()
                        || matches!(byte, b'_' | b'-' | b'.' | b'/' | b':' | b'@')
                })
        }),
        &format!("{field}/volume_drivers"),
        "invalid Docker volume driver name",
    )?;
    service_kind_fields(service, field, ports)?;
    for (key, value) in [
        ("env_file", &service.env_file),
        ("compose_env_file", &service.compose_env_file),
    ] {
        if let Some(path) = value {
            relative(path, &format!("{field}/{key}"))?;
            require(
                path != ".",
                &format!("{field}/{key}"),
                "expected a dotenv file path",
            )?;
        }
    }
    compose_resource_fields(service, field)?;
    service_deadlines(service, field)?;
    environment(&service.env, &service.inherit_env, field, ports)?;
    require(
        !service.is_job()
            || (service.ports.is_empty() && service.route.is_none() && service.ready.is_none()),
        field,
        "jobs cannot export ports, routes or readiness",
    )?;
    if let Some(route) = &service.route {
        require(
            service.ports.contains_key(&route.port) && service.ready.is_some(),
            &format!("{field}/route"),
            "routes require a service-owned port and explicit readiness",
        )?;
        // The service ID becomes the first label of the browser host name.
        let name = field.rsplit('/').next().unwrap_or_default();
        require(
            name.len() <= 63 && !name.ends_with('-'),
            &format!("{field}/route"),
            "routed service IDs must be DNS labels: at most 63 characters, not ending in a hyphen",
        )?;
    }
    readiness(service, field, ports)
}

fn service_kind_fields(service: &Service, field: &str, ports: &BTreeSet<String>) -> Result<()> {
    match service.kind {
        Kind::Process => {
            require(
                service.files.is_none()
                    && service.profiles.is_none()
                    && service.compose_env_file.is_none()
                    && service.allow_external_binds.is_empty()
                    && service.compose_allow.is_empty()
                    && service.compose_external.is_none(),
                field,
                "process services cannot declare Compose files or profiles",
            )?;
            command(
                service.command.as_deref().ok_or_else(|| {
                    (
                        format!("{field}/command"),
                        "process command is required".into(),
                    )
                })?,
                &format!("{field}/command"),
                ports,
            )?;
            relative(
                service.cwd.as_deref().unwrap_or("."),
                &format!("{field}/cwd"),
            )?;
            require(
                service.timeout_ms.is_none() || service.is_job(),
                &format!("{field}/timeout_ms"),
                "only jobs have a service lifetime timeout",
            )?;
        }
        Kind::Compose => compose_service_fields(service, field)?,
        Kind::Borrowed => {
            require(
                service.command.is_none()
                    && service.files.is_none()
                    && service.profiles.is_none()
                    && service.lifecycle.is_none()
                    && service.process_groups.is_none()
                    && service.ownership.is_none()
                    && service.compose_env_file.is_none()
                    && service.compose_external.is_none()
                    && service.compose_allow.is_empty()
                    && service.allow_external_binds.is_empty()
                    && service.ports.is_empty()
                    && service.route.is_none()
                    && service.docker_context.is_none(),
                field,
                "borrowed services declare a readiness command and endpoint environment without launch, port, route or Docker settings",
            )?;
            require(
                service
                    .ready
                    .as_ref()
                    .is_some_and(|ready| ready.exec.is_some()),
                &format!("{field}/ready/exec"),
                "a borrowed service requires an explicit readiness command",
            )?;
            require(
                service.env.values().all(|value| !value.contains("${hub")),
                &format!("{field}/env"),
                "borrowed endpoint environment values must be literal",
            )?;
            relative(
                service.cwd.as_deref().unwrap_or("."),
                &format!("{field}/cwd"),
            )?;
        }
    }
    Ok(())
}

fn compose_service_fields(service: &Service, field: &str) -> Result<()> {
    require(
        service.command.is_none()
            && service.cwd.is_none()
            && service.lifecycle.is_none()
            && service.timeout_ms.is_none()
            && service.process_groups.is_none()
            && service.ownership.is_none()
            && service.env_file.is_none(),
        field,
        "Compose groups cannot declare process-only fields",
    )?;
    let files = service.files.as_ref().ok_or_else(|| {
        (
            format!("{field}/files"),
            "Compose file list is required".into(),
        )
    })?;
    require(
        !files.is_empty() && files.len() <= 128,
        &format!("{field}/files"),
        "expected 1–128 Compose files",
    )?;
    for (index, file) in files.iter().enumerate() {
        relative(file, &format!("{field}/files/{index}"))?;
    }
    if let Some(profiles) = &service.profiles {
        require(
            profiles.len() <= 128
                && profiles.iter().all(|name| {
                    !name.is_empty()
                        && name.len() <= 128
                        && name.as_bytes()[0].is_ascii_alphanumeric()
                        && name.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')
                        })
                }),
            &format!("{field}/profiles"),
            "invalid Compose profiles",
        )?;
    }
    Ok(())
}

fn compose_resource_fields(service: &Service, field: &str) -> Result<()> {
    require(
        service.allow_external_binds.len() <= 128
            && service.allow_external_binds.iter().all(|path| {
                path.len() <= 4096
                    && (path.starts_with('/') || path.starts_with("~/"))
                    && !path.chars().any(char::is_control)
                    && !path.split('/').any(|part| matches!(part, "." | ".."))
            }),
        &format!("{field}/allow_external_binds"),
        "expected up to 128 absolute or ~/ paths without dot components",
    )?;
    if let Some(external) = &service.compose_external {
        for (kind, names) in [
            ("volumes", &external.volumes),
            ("networks", &external.networks),
        ] {
            require(
                names.len() <= 128 && names.iter().collect::<BTreeSet<_>>().len() == names.len(),
                &format!("{field}/compose_external/{kind}"),
                "expected up to 128 distinct Docker resource names",
            )?;
            for name in names {
                validate_compose_service(name, &format!("{field}/compose_external/{kind}"))?;
            }
        }
    }
    require(
        service.compose_allow.len() == service.compose_allow.iter().collect::<BTreeSet<_>>().len(),
        &format!("{field}/compose_allow"),
        "Compose effects must be distinct",
    )?;
    Ok(())
}

fn docker_listeners(service: &Service, field: &str, ports: &BTreeSet<String>) -> Result<()> {
    use super::model::Listener;
    let delegated = service.ports.values().any(|port| port.listener.is_some());
    require(
        !delegated || (service.kind == Kind::Process && service.docker_context.is_some()),
        field,
        "Docker listeners require a process service with an explicit docker_context",
    )?;
    if service.kind == Kind::Process {
        require(
            delegated || service.docker_context.is_none(),
            &format!("{field}/docker_context"),
            "a process service needs a Docker listener to select a context",
        )?;
    }
    docker_context(service.docker_context.as_deref(), field)?;
    let mut container_ports = BTreeSet::new();
    for (name, port) in service.ports.iter() {
        let base = format!("{field}/ports/{name}");
        if let Some(target) = &port.container_port {
            let field = format!("{base}/container_port");
            require(
                service.kind == Kind::Compose
                    && target.port > 0
                    && container_ports.insert((&target.service, target.port)),
                &field,
                "container_port requires a unique Compose member and nonzero container port",
            )?;
            validate_compose_service(&target.service, &field)?;
        }
        require(
            port.bind.is_none() || service.kind == Kind::Compose,
            &format!("{base}/bind"),
            "bind applies to Compose target publications",
        )?;
        if let Some(Listener::Docker(labels)) = &port.listener {
            let field = format!("{base}/listener/docker");
            require(
                labels.valid(),
                &field,
                "expected 1–16 Docker label selectors in key=value form",
            )?;
            for expression in labels.expressions() {
                text(expression, &field, ports)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn docker_label(label: &str) -> bool {
    label.len() <= 512
        && label.split_once('=').is_some_and(|(key, value)| {
            !key.is_empty()
                && key
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && !value.is_empty()
                && !value.chars().any(char::is_control)
        })
}

fn service_deadlines(service: &Service, field: &str) -> Result<()> {
    let startup = format!("{field}/startup_timeout_ms");
    require(
        service.startup_timeout_ms.is_none() || service.kind == Kind::Compose,
        &startup,
        "startup timeout requires a Compose group",
    )?;
    deadline(
        service.startup_timeout_ms,
        MAX_OPERATION_TIMEOUT_MS,
        &startup,
    )?;
    deadline(
        service.timeout_ms,
        MAX_OPERATION_TIMEOUT_MS,
        &format!("{field}/timeout_ms"),
    )
}

fn docker_context(context: Option<&str>, field: &str) -> Result<()> {
    require(
        context.is_none_or(|context| {
            !context.is_empty()
                && context.len() <= 128
                && context
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        }),
        &format!("{field}/docker_context"),
        "invalid Docker context name",
    )
}

fn readiness(service: &Service, field: &str, ports: &BTreeSet<String>) -> Result<()> {
    if let Some(ready) = &service.ready {
        let check = format!("{field}/ready");
        require(
            [
                ready.http.is_some(),
                ready.tcp.is_some(),
                ready.exec.is_some(),
                ready.compose.is_some(),
            ]
            .into_iter()
            .filter(|value| *value)
            .count()
                == 1,
            &check,
            "exactly one readiness check is required",
        )?;
        deadline(
            ready.timeout_ms,
            MAX_READINESS_TIMEOUT_MS,
            &format!("{check}/timeout_ms"),
        )?;
        require(
            ready.compose.is_none() || service.kind == Kind::Compose,
            &check,
            "Compose readiness requires a Compose group",
        )?;
        if let Some(super::model::ComposeReadiness::Selected(selection)) = &ready.compose {
            let field = format!("{check}/compose/healthy");
            let names = &selection.healthy;
            require(
                !names.is_empty()
                    && names.len() <= 128
                    && names.iter().collect::<BTreeSet<_>>().len() == names.len(),
                &field,
                "select 1–128 distinct Compose service names",
            )?;
            for name in names {
                validate_compose_service(name, &field)?;
            }
        }
        if let Some(http) = &ready.http {
            text(&http.url, &format!("{check}/http/url"), ports)?;
            // Readiness probes speak plain HTTP; Hub provides no HTTPS client.
            let url = http.url.strip_prefix("http://");
            let authority = url
                .unwrap_or("")
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("");
            let host = authority.split(':').next().unwrap_or("");
            let valid_port = authority.split_once(':').is_none_or(|(_, port)| {
                port.parse::<u16>().is_ok_and(|port| port > 0)
                    || port
                        .strip_prefix("${hub.ports.")
                        .and_then(|port| port.strip_suffix('}'))
                        .is_some_and(|port| ports.contains(port))
            });
            require(
                url.is_some()
                    && matches!(host, "127.0.0.1" | "localhost")
                    && !authority.contains('@')
                    && valid_port
                    && !http.url.chars().any(char::is_whitespace),
                &format!("{check}/http/url"),
                "readiness URL must use plain HTTP on localhost or 127.0.0.1 without user information",
            )?;
        }
        if let Some(tcp) = &ready.tcp {
            require(
                service.ports.contains_key(&tcp.port),
                &format!("{check}/tcp/port"),
                "TCP readiness requires a service-owned port",
            )?;
        }
        if let Some(exec) = &ready.exec {
            command(&exec.command, &format!("{check}/exec/command"), ports)?;
        }
    }
    Ok(())
}

fn dependency_condition(
    recipe: &Recipe,
    name: &str,
    condition: Condition,
    field: &str,
) -> Result<()> {
    let service = recipe
        .services
        .get(name)
        .ok_or_else(|| (field.into(), "unknown service dependency".into()))?;
    require(
        match condition {
            Condition::Ready => !service.is_job() && service.ready.is_some(),
            Condition::Started => !service.is_job(),
            Condition::Completed => service.is_job(),
        },
        field,
        "dependency condition is incompatible with the target service",
    )
}

fn graph(recipe: &Recipe) -> Result<()> {
    fn visit<'a>(
        name: &'a str,
        recipe: &'a Recipe,
        visiting: &mut BTreeSet<&'a str>,
        visited: &mut BTreeSet<&'a str>,
    ) -> bool {
        if visited.contains(name) {
            return true;
        }
        if !visiting.insert(name) {
            return false;
        }
        for dependency in recipe.services[name].depends_on.keys() {
            if !visit(dependency, recipe, visiting, visited) {
                return false;
            }
        }
        visiting.remove(name);
        visited.insert(name);
        true
    }
    let mut visiting = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for name in recipe.services.keys() {
        require(
            visit(name, recipe, &mut visiting, &mut visited),
            "/services",
            "dependency graph contains a cycle",
        )?;
    }
    Ok(())
}

fn declared_ports(recipe: &Recipe) -> Result<BTreeSet<String>> {
    let mut ports = BTreeSet::new();
    let mut fixed = BTreeSet::new();
    for (name, service) in &recipe.services {
        require(
            identifier(name),
            "/services",
            "service IDs must be 1–64 lowercase ASCII letters, digits or hyphens, starting with a letter",
        )?;
        for port in service.ports.keys() {
            require(
                variable(port),
                &format!("/services/{name}/ports"),
                "port names must be uppercase environment names",
            )?;
            require(
                ports.insert(port.clone()),
                &format!("/services/{name}/ports/{port}"),
                "port name is already declared",
            )?;
            // The keys every planned process receives, so a port number never
            // replaces one, XDG directories included.
            require(
                !reserved(port)
                    && !crate::execution::process::plan::BASELINE
                        .iter()
                        .chain(crate::execution::process::plan::TERMINAL)
                        .any(|key| key == port),
                &format!("/services/{name}/ports/{port}"),
                "port name collides with a managed environment key",
            )?;
            if let Some(number) = service.ports[port].fixed {
                require(
                    number > 0 && fixed.insert(number),
                    &format!("/services/{name}/ports/{port}/fixed"),
                    "fixed TCP ports must be nonzero and unique",
                )?;
            }
        }
    }
    require(
        ports.len() <= 256,
        "/services",
        "at most 256 named ports are allowed",
    )?;
    Ok(ports)
}
