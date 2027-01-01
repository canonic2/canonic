//! Source predicate admission, domain inventory and path-reference syntax.
use super::{
    Error, Mismatch, VERIFIED_MAIN_CHECKOUT, VERIFIED_SESSION_TEMP, argument_rules,
    command_environment, executable_blake3, git_fast_import_pipeline, selectors,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
#[expect(
    clippy::too_many_lines,
    reason = "single closed domain/predicate inventory validates source without recursive dispatch"
)]
pub(super) fn validate_predicates(
    value: &Value,
    domain: &str,
    requirements: bool,
    allow: bool,
) -> Result<(), Error> {
    let (identities, predicates): (&[&str], &[&str]) = match domain {
        "argv" => (
            &["executable"],
            &[
                "arguments",
                "targets",
                "possible_effects",
                "argument_paths",
                "executable_location",
                "graphql",
            ],
        ),
        "shell" => (&["source", "dialect"], &["source", "dialect_version"]),
        "file" => (
            &["action"],
            &["sources", "destination", "recursive", "targets"],
        ),
        "web" => (&["action"], &["url", "query", "method", "request_fields"]),
        "mcp" => (
            &["server", "tool"],
            &["arguments", "fields", "connection", "field_paths"],
        ),
        _ => return Err(Error::Contract("unsupported rule domain")),
    };
    let mut allowed = vec!["cwd", "environment"];
    allowed.extend_from_slice(predicates);
    if requirements && domain == "argv" {
        allowed.extend([
            "docker_isolated_bind",
            command_environment::KEY,
            executable_blake3::KEY,
            git_fast_import_pipeline::KEY,
        ]);
    }
    if !requirements {
        allowed.push("domain");
        allowed.extend_from_slice(identities);
    }
    selectors::fields(value, &allowed)?;
    if !requirements {
        for &identity in identities {
            if value.get(identity).is_none() {
                return Err(Error::Schema(Mismatch::missing_field(identity)));
            }
        }
    }
    for (key, operand) in value.as_object().ok_or(Error::Syntax)? {
        match key.as_str() {
            "domain" => {}
            "executable" if operand.get("root").is_some() => reference(operand)?,
            "executable" | "source" | "query" | "server" | "tool" => {
                selectors::text(operand, key != "source" && key != "query")?;
            }
            "dialect" => enum_selector(
                operand,
                &["posix", "bash", "powershell", "cmd", "unsupported"],
            )?,
            "dialect_version" => {
                if selectors::exact(operand).is_none() {
                    return Err(Error::Syntax);
                }
                selectors::text(operand, true)?;
            }
            "action" => enum_selector(
                operand,
                if domain == "file" {
                    &["read", "write", "copy", "move", "remove"]
                } else {
                    &["search", "fetch", "request"]
                },
            )?,
            "arguments" if domain == "argv" => {
                argument_rules::validate(operand)?;
                if operand["kind"] == "risk_tokens" && allow {
                    return Err(Error::Contract("risk tokens cannot allow"));
                }
            }
            "arguments" => {
                if !operand.is_object() || value.get("fields").is_some() {
                    return Err(Error::Syntax);
                }
            }
            "fields" | "request_fields" | "connection" => selectors::field_map(operand)?,
            "environment" => environment(operand)?,
            command_environment::KEY => command_environment::validate(operand)?,
            executable_blake3::KEY => executable_blake3::validate(operand)?,
            git_fast_import_pipeline::KEY => git_fast_import_pipeline::validate(operand)?,
            "cwd" | "destination" => path_predicate(operand)?,
            "sources" => quantified(operand, allow)?,
            "targets" => targets(operand, allow)?,
            "argument_paths" => argument_paths(operand)?,
            "executable_location" => executable_location(operand, allow)?,
            "docker_isolated_bind" => docker_isolated_bind(operand)?,
            "graphql" => crate::graphql::validate(operand)?,
            "field_paths" => field_paths(operand)?,
            "recursive" => {
                if !operand.is_boolean() {
                    return Err(Error::Syntax);
                }
            }
            "possible_effects" => {
                selectors::strings(operand, true, true)?;
                serde_json::from_value::<Vec<crate::effects::Effect>>(operand.clone())
                    .map_err(|_| Error::Contract("invalid effect"))?;
            }
            "url" => url_predicate(operand)?,
            "method" => method(operand)?,
            _ => return Err(Error::Syntax),
        }
    }
    if domain == "shell"
        && allow
        && value
            .get("source")
            .is_some_and(|s| selectors::exact(s).is_none())
    {
        return Err(Error::Contract(
            "source patterns cannot grant whole-shell Allow",
        ));
    }
    Ok(())
}

pub(super) fn validate_hostname_request(conditions: &Value) -> Result<(), Error> {
    let url = &conditions["url"];
    let single = |key: &str| url[key].as_array().filter(|values| values.len() == 1);
    let host = single("hosts").and_then(|hosts| hosts[0].as_str());
    if !host.is_some_and(crate::http_client::local::local_name)
        || url["subdomains"] == true
        || single("schemes").is_none()
        || single("ports").is_none()
        || selectors::exact(&url["path"]).is_none()
    {
        return Err(Error::Contract(
            "hostname resolution requires a single literal localhost URL with scheme, host, port and exact path in conditions",
        ));
    }
    Ok(())
}

fn field_paths(operand: &Value) -> Result<(), Error> {
    let fields = operand.as_object().ok_or(Error::Syntax)?;
    if fields.is_empty() || fields.len() > 256 {
        return Err(Error::Limit);
    }
    for (pointer, selection) in fields {
        selectors::pointer_validate(pointer)?;
        selectors::fields(
            selection,
            &[
                "path",
                "recursive",
                "absolute",
                "relative_to",
                "each",
                "accept",
            ],
        )?;
        // The verified main checkout stands only for Gate's explicit project
        // directory, never for its contents or for array items.
        if let Some(accept) = selection.get("accept")
            && (accept != VERIFIED_MAIN_CHECKOUT
                || pointer != "/project"
                || selection["recursive"] == true
                || selection.get("each").is_some())
        {
            return Err(Error::Syntax);
        }
        path_predicate(&selection["path"])?;
        if let Some(each) = selection.get("each") {
            selectors::pointer_validate(each.as_str().ok_or(Error::Syntax)?)?;
        }
        for key in ["recursive", "absolute"] {
            if selection.get(key).is_some_and(|value| !value.is_boolean()) {
                return Err(Error::Syntax);
            }
        }
        if selection
            .get("relative_to")
            .is_some_and(|value| !matches!(value.as_str(), Some("cwd" | "project")))
        {
            return Err(Error::Syntax);
        }
    }
    Ok(())
}

fn enum_selector(value: &Value, allowed: &[&str]) -> Result<(), Error> {
    if let Some(s) = value.as_str()
        && allowed.contains(&s)
    {
        return Ok(());
    }
    selectors::fields(value, &["one_of"])?;
    selectors::strings(&value["one_of"], true, true)?;
    if value["one_of"]
        .as_array()
        .ok_or(Error::Syntax)?
        .iter()
        .any(|v| !allowed.contains(&v.as_str().unwrap_or_default()))
    {
        return Err(Error::Syntax);
    }
    Ok(())
}

fn executable_location(value: &Value, allow: bool) -> Result<(), Error> {
    selectors::fields(value, &["path", "marker", "resolve"])?;
    let path = &value["path"];
    path_predicate(path)?;
    let within = &path["within"];
    if !matches!(within["root"].as_str(), Some("project" | "read" | "write"))
        || within.get("path").is_some()
    {
        return Err(Error::Contract(
            "executable location requires an approved root",
        ));
    }
    if allow && within["root"] == "read" {
        return Err(Error::Contract(
            "executable_location in an Allow rule requires path.within with root: project or write",
        ));
    }
    if value.get("resolve").is_some_and(|mode| mode != "folder") {
        return Err(Error::Contract(
            "executable_location resolve can only be folder; omit it to check the resolved file",
        ));
    }
    if let Some(marker) = value.get("marker") {
        selectors::fields(marker, &["file", "levels_above"])?;
        let file = marker["file"].as_str().ok_or(Error::Syntax)?;
        selectors::literal(file, true)?;
        if matches!(file, "." | "..")
            || file.contains(['/', '\\', ':'])
            || file.ends_with(['.', ' '])
            || file.chars().any(char::is_control)
            || !marker["levels_above"]
                .as_u64()
                .is_some_and(|n| (1..=16).contains(&n))
        {
            return Err(Error::Contract("invalid executable location marker"));
        }
    }
    Ok(())
}

fn argument_paths(value: &Value) -> Result<(), Error> {
    selectors::fields(
        value,
        &["grammar", "options", "operands", "operand_indices"],
    )?;
    if let Some(indices) = value.get("operand_indices") {
        let indices = indices.as_array().ok_or(Error::Syntax)?;
        if value.get("operands").is_none() || indices.is_empty() {
            return Err(Error::Contract(
                "operand_indices needs at least one index and an operands path check",
            ));
        }
        let mut seen = BTreeSet::new();
        for index in indices {
            let index = index
                .as_u64()
                .filter(|index| *index < 256)
                .ok_or(Error::Syntax)?;
            if !seen.insert(index) {
                return Err(Error::Contract("operand_indices must be unique"));
            }
        }
    }
    let grammar = &value["grammar"];
    argument_rules::validate(grammar)?;
    if grammar["kind"] != "options" {
        return Err(Error::Contract(
            "argument paths require a complete options grammar",
        ));
    }
    let options = value
        .get("options")
        .map(|v| v.as_object().ok_or(Error::Syntax))
        .transpose()?;
    if options.is_none_or(serde_json::Map::is_empty) && value.get("operands").is_none() {
        return Err(Error::Contract("argument paths require a path selection"));
    }
    if let Some(options) = options {
        if options.len() > 256 {
            return Err(Error::Limit);
        }
        for (name, selection) in options {
            let declared = [grammar, &grammar["leading"]].iter().any(|phase| {
                phase["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|v| v.as_str().or_else(|| v["name"].as_str()) == Some(name.as_str()))
            });
            if !declared {
                return Err(Error::Contract(
                    "argument path option must declare a required value",
                ));
            }
            argument_path(selection)?;
            path_folder(value, selection)?;
        }
    }
    if let Some(selection) = value.get("operands") {
        argument_path(selection)?;
        path_folder(value, selection)?;
    }
    Ok(())
}

/// The options naming the folder a selection resolves from. Each has its own
/// path check, which resolves from the request's folder, and the grammar must
/// recognize every use of it.
fn path_folder(paths: &Value, selection: &Value) -> Result<(), Error> {
    let Some(names) = selection.get("relative_to") else {
        return Ok(());
    };
    let names = names.as_array().ok_or(Error::Syntax)?;
    if names.is_empty() || names.len() > 256 {
        return Err(Error::Limit);
    }
    let grammar = &paths["grammar"];
    let fixed_prefix = grammar["prefix"].as_array().is_some_and(|words| {
        words.iter().all(|word| {
            super::agent_outputs::literals(word)
                .is_some_and(|words| words.iter().all(|word| !word.starts_with('-')))
        })
    });
    if grammar["unknown_options"] == "skip" || !fixed_prefix {
        return Err(Error::Contract(
            "relative_to needs a grammar that refuses unknown options, with literal prefix words that are not options",
        ));
    }
    let mut seen = BTreeSet::new();
    for name in names {
        let name = name.as_str().ok_or(Error::Syntax)?;
        if !seen.insert(name) {
            return Err(Error::Contract("relative_to options must be unique"));
        }
        if paths["options"]
            .get(name)
            .is_none_or(|folder| folder.get("relative_to").is_some())
        {
            return Err(Error::Contract(
                "relative_to must name options with their own path check, without relative_to",
            ));
        }
    }
    Ok(())
}

fn docker_isolated_bind(value: &Value) -> Result<(), Error> {
    selectors::fields(
        value,
        &[
            "context",
            "image",
            "command",
            "source",
            "target",
            "environment",
        ],
    )?;
    for key in ["context", "image", "target"] {
        if !value[key].as_str().is_some_and(|name| {
            !name.is_empty()
                && !name.starts_with('-')
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"/_.-:@".contains(&b))
        }) {
            return Err(Error::Contract(
                "isolated Docker run requires literal operands",
            ));
        }
    }
    if !value["target"].as_str().is_some_and(|path| {
        path.starts_with('/')
            && path
                .split('/')
                .skip(1)
                .all(|part| !matches!(part, "" | "." | ".."))
    }) {
        return Err(Error::Contract(
            "isolated Docker mount requires an absolute target",
        ));
    }
    let command = value["command"].as_array().ok_or(Error::Syntax)?;
    if command.is_empty() || command.len() > 256 {
        return Err(Error::Contract(
            "isolated Docker run requires literal entrypoint arguments",
        ));
    }
    for argument in command {
        if !argument.is_string() {
            return Err(Error::Syntax);
        }
        selectors::text(argument, false)?;
    }
    path_predicate(&value["source"])?;
    if let Some(environment) = value.get("environment") {
        selectors::strings(environment, true, true)?;
        if environment.as_array().is_some_and(|entries| {
            entries.iter().any(|entry| {
                !entry
                    .as_str()
                    .and_then(|value| value.split_once('='))
                    .is_some_and(|(name, _)| {
                        !name.is_empty()
                            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    })
            })
        }) {
            return Err(Error::Contract(
                "isolated Docker run requires literal environment assignments",
            ));
        }
    }
    Ok(())
}

fn argument_path(value: &Value) -> Result<(), Error> {
    selectors::fields(
        value,
        &["path", "recursive", "kind", "accept", "relative_to"],
    )?;
    path_predicate(&value["path"])?;
    if value.get("recursive").is_some_and(|v| !v.is_boolean()) {
        return Err(Error::Syntax);
    }
    if let Some(accept) = value.get("accept") {
        match accept.as_str() {
            // A Git directory argument names one repository, not a tree to walk.
            Some(VERIFIED_MAIN_CHECKOUT) => {
                if value["recursive"] == true || value.get("kind").is_some() {
                    return Err(Error::Contract(
                        "an argument path accepting a verified main checkout names one nonrecursive Git directory",
                    ));
                }
            }
            // Session-temp opt-in extends a bare project containment check.
            Some(VERIFIED_SESSION_TEMP) => {
                if value["path"]["within"]["root"] != "project"
                    || value["path"]["within"].get("path").is_some()
                {
                    return Err(Error::Contract(
                        "an argument path accepting verified_session_temp requires path.within with bare root: project",
                    ));
                }
            }
            _ => {
                return Err(Error::Contract("unsupported argument path accept value"));
            }
        }
    }
    if value
        .get("kind")
        .is_some_and(|v| v != "file" || value["recursive"] == true)
    {
        return Err(Error::Contract(
            "argument path kind must be a nonrecursive file",
        ));
    }
    Ok(())
}
fn environment(value: &Value) -> Result<(), Error> {
    selectors::fields(value, &["exact", "fields", "unset_or_empty"])?;
    if value.as_object().is_none_or(|v| v.len() != 1) {
        return Err(Error::Syntax);
    }
    if let Some(names) = value.get("unset_or_empty") {
        let names = names.as_array().ok_or(Error::Syntax)?;
        if names.is_empty() || names.len() > 256 {
            return Err(Error::Limit);
        }
        for name in names {
            if !name.as_str().is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 256
                    && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
            }) {
                return Err(Error::Contract(
                    "expected a literal environment variable name",
                ));
            }
        }
    } else if let Some(exact) = value.get("exact") {
        let values: BTreeMap<String, String> =
            serde_json::from_value(exact.clone()).map_err(|_| Error::Syntax)?;
        if values.len() > 256 {
            return Err(Error::Limit);
        }
        for (name, text) in values {
            selectors::literal(&name, true)?;
            selectors::literal(&text, false)?;
        }
    } else {
        let fields = value["fields"].as_object().ok_or(Error::Syntax)?;
        if fields.is_empty() || fields.len() > 256 {
            return Err(Error::Limit);
        }
        for (name, selector) in fields {
            selectors::literal(name, true)?;
            selectors::text(selector, false)?;
        }
    }
    Ok(())
}
fn reference(value: &Value) -> Result<(), Error> {
    selectors::fields(value, &["root", "path"])?;
    let path = value
        .get("path")
        .map(|v| v.as_str().ok_or(Error::Syntax))
        .transpose()?;
    if let Some(path) = path {
        selectors::literal(path, true)?;
    }
    match value["root"].as_str() {
        Some("project" | "read" | "write" | "session_temp")
            if path.is_none_or(|s| {
                !std::path::Path::new(s).is_absolute()
                    && !std::path::Path::new(s).components().any(|c| {
                        matches!(
                            c,
                            std::path::Component::ParentDir | std::path::Component::Prefix(_)
                        )
                    })
            }) =>
        {
            Ok(())
        }
        Some("absolute") if path.is_some_and(|s| std::path::Path::new(s).is_absolute()) => Ok(()),
        _ => Err(Error::Contract("invalid path reference")),
    }
}
pub(super) fn path_predicate(value: &Value) -> Result<(), Error> {
    selectors::fields(
        value,
        &["exact", "within", "outside", "reaches", "exclude", "match"],
    )?;
    if ["exact", "within", "outside", "reaches"]
        .iter()
        .filter(|k| value.get(**k).is_some())
        .count()
        != 1
    {
        return Err(Error::Syntax);
    }
    for key in ["exact", "within", "outside", "reaches"] {
        if let Some(v) = value.get(key) {
            reference(v)?;
        }
    }
    if value.get("within").is_none()
        && (value.get("exclude").is_some() || value.get("match").is_some())
    {
        return Err(Error::Syntax);
    }
    if let Some(items) = value.get("exclude") {
        let items = items.as_array().ok_or(Error::Syntax)?;
        if items.len() > 256 {
            return Err(Error::Limit);
        }
        for item in items {
            reference(item)?;
        }
    }
    if let Some(selector) = value.get("match") {
        selectors::text(selector, false)?;
    }
    Ok(())
}
fn quantifier(value: &Value, allow: bool) -> Result<(), Error> {
    let all = value.get("all");
    let any = value.get("any");
    if all.is_some() == any.is_some() || (allow && any.is_some()) {
        return Err(Error::Contract("invalid path quantifier for Allow"));
    }
    path_predicate(all.or(any).ok_or(Error::Syntax)?)
}
fn quantified(value: &Value, allow: bool) -> Result<(), Error> {
    selectors::fields(value, &["all", "any"])?;
    quantifier(value, allow)
}
fn url_predicate(value: &Value) -> Result<(), Error> {
    selectors::fields(value, &["schemes", "hosts", "ports", "path", "subdomains"])?;
    if value.get("subdomains").is_some_and(|v| !v.is_boolean()) {
        return Err(Error::Syntax);
    }
    selectors::strings(&value["schemes"], true, true)?;
    selectors::strings(&value["hosts"], true, true)?;
    for scheme in value["schemes"].as_array().ok_or(Error::Syntax)? {
        if !matches!(scheme.as_str(), Some("http" | "https")) {
            return Err(Error::Syntax);
        }
    }
    for host in value["hosts"].as_array().ok_or(Error::Syntax)? {
        let host = host.as_str().ok_or(Error::Syntax)?;
        let parsed = url::Url::parse(&format!("https://{host}/")).map_err(|_| Error::Syntax)?;
        if parsed.host_str() != Some(host)
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.port().is_some()
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(Error::Contract("noncanonical URL host"));
        }
    }
    if let Some(ports) = value.get("ports") {
        let ports = ports.as_array().ok_or(Error::Syntax)?;
        let mut seen = BTreeSet::new();
        if ports.len() > 256 {
            return Err(Error::Limit);
        }
        if ports.is_empty() {
            return Err(Error::Contract("nonempty list required"));
        }
        for port in ports {
            let port = port.as_u64().ok_or(Error::Syntax)?;
            if !(1..=65535).contains(&port) || !seen.insert(port) {
                return Err(Error::Syntax);
            }
        }
    }
    if let Some(path) = value.get("path") {
        selectors::text(path, false)?;
    }
    Ok(())
}

fn targets(operand: &Value, allow: bool) -> Result<(), Error> {
    let items: Vec<_> = operand
        .as_array()
        .map_or_else(|| vec![operand], |v| v.iter().collect());
    if items.is_empty() || items.len() > 256 {
        return Err(Error::Limit);
    }
    for target in items {
        selectors::fields(target, &["action", "all", "any"])?;
        enum_selector(&target["action"], &["read", "write", "remove"])?;
        if !target["action"].is_string() {
            return Err(Error::Syntax);
        }
        quantifier(target, allow)?;
    }
    Ok(())
}
fn method(operand: &Value) -> Result<(), Error> {
    selectors::text(operand, true)?;
    let values = if let Some(s) = selectors::exact(operand) {
        vec![s]
    } else {
        operand["one_of"]
            .as_array()
            .ok_or(Error::Syntax)?
            .iter()
            .map(|v| v.as_str().ok_or(Error::Syntax))
            .collect::<Result<_, _>>()?
    };
    if values
        .iter()
        .any(|s| !s.bytes().all(|b| b.is_ascii_uppercase() || b == b'-'))
    {
        return Err(Error::Syntax);
    }
    Ok(())
}
