//! Stateless domain/predicate checks over current request facts; no policy authority.
use super::{
    Error, Facts, Input, Provider, argument_rules, command_environment, executable_blake3,
    selectors,
};
use serde_json::{Value, json};
use std::path::Path;

pub(super) fn domain_matches(
    c: &Value,
    input: &Input,
    patterns: &dyn Provider,
) -> Result<bool, Error> {
    Ok(match input {
        Input::Argv { executable, .. } if c["domain"] == "argv" => {
            c["executable"].get("root").is_some()
                || selectors::executable_matches(&c["executable"], executable, patterns)?
        }
        Input::Shell { dialect, .. } if c["domain"] == "shell" => {
            selectors::matches(&c["dialect"], dialect, patterns)?
        }
        Input::File { action, .. } if c["domain"] == "file" => {
            selectors::matches(&c["action"], action, patterns)?
        }
        Input::Web { action, .. } if c["domain"] == "web" => {
            selectors::matches(&c["action"], action, patterns)?
        }
        Input::Mcp { server, tool, .. } if c["domain"] == "mcp" => {
            selectors::matches(&c["server"], server, patterns)?
                && selectors::matches(&c["tool"], tool, patterns)?
        }
        _ => false,
    })
}

pub(super) struct Failure<'a> {
    pub(super) key: String,
    pub(super) code: &'static str,
    pub(super) assignment: Option<&'a str>,
    pub(super) evidence: Option<Value>,
}

impl Failure<'_> {
    pub(super) fn new(key: &str, code: &'static str) -> Self {
        Self {
            key: key.into(),
            code,
            assignment: None,
            evidence: None,
        }
    }
}

pub(super) fn checks<'a>(
    value: &Value,
    facts: &Facts<'a>,
    patterns: &dyn Provider,
    explain_locations: bool,
) -> Result<Vec<Failure<'a>>, Error> {
    let mut failures = Vec::new();
    let fields = value.as_object().ok_or(Error::Syntax)?;
    // Cheap conjuncts can establish a miss without initializing semantic work.
    for (key, predicate) in fields.iter().filter(|(k, _)| k.as_str() != "graphql") {
        if key == command_environment::KEY {
            if let Some((name, code)) = command_environment::check(predicate, facts, patterns)? {
                failures.push(Failure {
                    key: key.clone(),
                    code,
                    assignment: (name.len() <= command_environment::MAX_NAME_LENGTH)
                        .then_some(name),
                    evidence: None,
                });
            }
            continue;
        }
        let observer = facts.locations.filter(|_| {
            explain_locations
                && matches!(
                    key.as_str(),
                    "cwd"
                        | "targets"
                        | "sources"
                        | "destination"
                        | "argument_paths"
                        | "field_paths"
                        | "executable_location"
                )
        });
        if let Some(observer) = observer {
            observer.begin_location_check();
        }
        let codes = predicate_codes(key, predicate, facts, patterns);
        let mut evidence = observer.and_then(super::resources::Resources::finish_location_check);
        let start = failures.len();
        for code in codes? {
            if !failures[start..].iter().any(|failure| failure.code == code) {
                let mut failure = Failure::new(key, code);
                if code == "location_outside" {
                    failure.evidence = evidence.take();
                }
                failures.push(failure);
            }
        }
    }
    if (failures.is_empty() || !fields.contains_key("domain"))
        && let Some(predicate) = fields.get("graphql")
    {
        for code in predicate_codes("graphql", predicate, facts, patterns)? {
            failures.push(Failure::new("graphql", code));
        }
    }
    Ok(failures)
}

fn predicate_codes(
    key: &str,
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Vec<&'static str>, Error> {
    let mut codes = Vec::new();
    match key {
        "executable" if predicate.get("root").is_some() => codes.extend(
            facts
                .locations
                .map_or(Some("evidence_unavailable"), |l| l.executable(predicate)),
        ),
        "domain" | "action" | "dialect" | "server" | "tool" | "executable" => {}
        "cwd" => codes.extend(if facts.known_cwd {
            facts
                .locations
                .map_or(Ok(Some("evidence_unavailable")), |l| {
                    l.cwd(predicate, patterns)
                })?
        } else {
            Some("evidence_unavailable")
        }),
        "environment" if predicate.get("unset_or_empty").is_some() => {
            codes.extend(unset_or_empty(&predicate["unset_or_empty"], facts)?);
        }
        "environment" => codes.extend(environment_predicate(predicate, facts, patterns)?),
        "arguments" => match facts.input {
            Input::Argv { arguments, .. } if facts.known_arguments => {
                codes.extend(argument_rules::matches(predicate, arguments, patterns)?.failures);
            }
            Input::Argv { arguments, .. }
                if ["any", "prefix", "risk_tokens"]
                    .contains(&predicate["kind"].as_str().unwrap_or_default()) =>
            {
                codes.extend(
                    argument_rules::matches_with_evidence(predicate, arguments, patterns, false)?
                        .failures,
                );
            }
            Input::Mcp { arguments, .. } => {
                if !selectors::arguments_match(predicate, arguments) {
                    codes.push("predicate_mismatch");
                }
            }
            _ => codes.push("evidence_unavailable"),
        },
        "argument_paths" => codes.extend(argument_paths(predicate, facts, patterns)?),
        "executable_location" => codes.extend(executable_location(predicate, facts, patterns)?),
        key if key == executable_blake3::KEY => {
            codes.extend(check_executable_blake3(predicate, facts)?);
        }
        "docker_isolated_bind" => {
            codes.extend(docker_isolated_bind(predicate, facts, patterns)?);
        }
        key if key == super::git_fast_import_pipeline::KEY => {
            codes.extend(super::git_fast_import_pipeline::evaluate(
                predicate, facts, patterns,
            )?);
        }
        "graphql" => codes.extend(graphql(predicate, facts, patterns)?.map(|f| f.code)),
        "field_paths" => codes.extend(field_paths(predicate, facts, patterns)?),
        "targets" | "sources" | "destination" if !facts.known_arguments => {
            codes.push("evidence_unavailable");
        }
        "targets" | "sources" | "destination" => codes.extend(
            facts
                .locations
                .map_or(Ok(Some("evidence_unavailable")), |l| {
                    l.predicate(key, predicate, patterns)
                })?,
        ),
        "possible_effects" => {
            if let Input::Argv { .. } = facts.input {
                let effects: Vec<crate::effects::Effect> =
                    serde_json::from_value(predicate.clone()).map_err(|_| Error::Syntax)?;
                if facts
                    .effects
                    .is_none_or(|h| !effects.iter().any(|e| h.may(*e)))
                {
                    codes.push("evidence_unavailable");
                }
            } else {
                codes.push("evidence_unavailable");
            }
        }
        _ => return typed_codes(key, predicate, facts, patterns),
    }
    Ok(codes)
}

fn environment_predicate(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Vec<&'static str>, Error> {
    let Some(environment) = &facts.context.environment else {
        return Ok(vec!["evidence_unavailable"]);
    };
    let mut codes = Vec::new();
    if let Some(exact) = predicate.get("exact") {
        if *exact != json!(environment) {
            codes.push("predicate_mismatch");
        }
        return Ok(codes);
    }
    for (name, selector) in predicate["fields"].as_object().ok_or(Error::Syntax)? {
        if let Some(v) = environment.get(name) {
            if !selectors::matches(selector, v, patterns)? {
                codes.push("predicate_mismatch");
            }
        } else {
            codes.push("field_missing");
        }
    }
    Ok(codes)
}

fn executable_location(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    // Partial shell analysis lacks the operation's filesystem state and
    // protected working files, even when it knows the executable token.
    if !facts.known_arguments || !facts.known_cwd {
        return Ok(Some("evidence_unavailable"));
    }
    facts
        .locations
        .map_or(Ok(Some("evidence_unavailable")), |locations| {
            locations.executable_location(predicate, patterns)
        })
}

fn check_executable_blake3(
    predicate: &Value,
    facts: &Facts<'_>,
) -> Result<Option<&'static str>, Error> {
    let expected = predicate.as_str().ok_or(Error::Syntax)?;
    if !facts.known_arguments || !facts.known_cwd {
        return Ok(Some("evidence_unavailable"));
    }
    Ok(facts
        .locations
        .map_or(Some("evidence_unavailable"), |locations| {
            locations.executable_blake3(expected)
        }))
}

fn unset_or_empty(names: &Value, facts: &Facts<'_>) -> Result<Option<&'static str>, Error> {
    let reported = facts.context.environment.as_ref();
    let observed = facts
        .context
        .working_files
        .as_ref()
        .and_then(|files| files.nonempty_environment.as_deref());
    if reported.is_none() && observed.is_none() {
        return Ok(Some("evidence_unavailable"));
    }
    for name in names.as_array().ok_or(Error::Syntax)? {
        let name = name.as_str().ok_or(Error::Syntax)?;
        let matches_name =
            |key: &str| key == name || (cfg!(windows) && key.eq_ignore_ascii_case(name));
        if reported.is_some_and(|env| {
            env.iter()
                .any(|(key, value)| matches_name(key) && !value.is_empty())
        }) || observed.is_some_and(|env| env.iter().any(|key| matches_name(key)))
        {
            return Ok(Some("predicate_mismatch"));
        }
    }
    Ok(None)
}

fn docker_isolated_bind(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    let Input::Argv {
        executable,
        arguments,
        ..
    } = facts.input
    else {
        return Ok(Some("evidence_unavailable"));
    };
    let Some(locations) = facts
        .locations
        .filter(|_| facts.known_arguments && facts.known_cwd)
    else {
        return Ok(Some("evidence_unavailable"));
    };
    let Some(source) = crate::effects::isolated_bind_source(executable, arguments, predicate)
    else {
        return Ok(Some("predicate_mismatch"));
    };
    locations.project_file(source, &predicate["source"], patterns)
}

pub(super) fn graphql(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<crate::graphql::Failure>, Error> {
    let unavailable = || {
        let mut failure = crate::graphql::Failure::new("carrier", "arguments unavailable");
        failure.code = "evidence_unavailable";
        failure
    };
    let Input::Argv { arguments, .. } = facts.input else {
        return Ok(Some(unavailable()));
    };
    if !facts.known_arguments {
        return Ok(Some(unavailable()));
    }
    if arguments.first().map(String::as_str) != Some("api") {
        return Ok(Some(crate::graphql::Failure::new(
            "carrier",
            "not a GitHub API command",
        )));
    }
    let state = patterns.analysis()?;
    state.borrow_mut().check(
        predicate,
        arguments,
        facts.context.environment.as_ref(),
        patterns,
        &|| patterns.checkpoint(),
    )
}

fn field_paths(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Vec<&'static str>, Error> {
    let mut codes = Vec::new();
    let Input::Mcp { arguments, .. } = facts.input else {
        return Ok(vec!["evidence_unavailable"]);
    };
    let locations = facts.locations.filter(|_| facts.known_cwd);
    let check = |pointer,
                 value: &Value,
                 selection: &Value,
                 codes: &mut Vec<&'static str>|
     -> Result<(), Error> {
        let Some(locations) = locations else {
            codes.push("evidence_unavailable");
            return Ok(());
        };
        let Some(path) = value.as_str() else {
            codes.push("predicate_mismatch");
            return Ok(());
        };
        if !std::path::Path::new(path).is_absolute()
            && (selection["absolute"] == true || selection.get("relative_to").is_none())
        {
            codes.push("predicate_mismatch");
            return Ok(());
        }
        codes.extend(locations.field_path(pointer, path, selection, patterns)?);
        Ok(())
    };
    let mut remaining = 128usize;
    for (pointer, selection) in predicate.as_object().ok_or(Error::Syntax)? {
        let Some(value) = arguments.pointer(pointer) else {
            codes.push("field_missing");
            continue;
        };
        if let Some(each) = selection["each"].as_str() {
            let Some(items) = value.as_array() else {
                return Ok(vec!["predicate_mismatch"]);
            };
            let Some(budget) = remaining.checked_sub(items.len()) else {
                return Ok(vec!["evidence_unavailable"]);
            };
            remaining = budget;
            for item in items {
                patterns.checkpoint()?;
                if let Some(path) = item.pointer(each) {
                    check(None, path, selection, &mut codes)?;
                }
            }
        } else {
            check(Some(pointer.as_str()), value, selection, &mut codes)?;
        }
    }
    Ok(codes)
}

fn argument_paths(
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    let Input::Argv { arguments, .. } = facts.input else {
        return Ok(Some("evidence_unavailable"));
    };
    if !facts.known_arguments || !facts.known_cwd {
        return Ok(Some("evidence_unavailable"));
    }
    let grammar = &predicate["grammar"];
    let parsed = argument_rules::matches(grammar, arguments, patterns)?;
    if let Some(code) = parsed.failures.first() {
        return Ok(Some(*code));
    }
    let Some(locations) = facts.locations else {
        return Ok(Some("evidence_unavailable"));
    };
    let options = &predicate["options"];
    let chains = |name: &str| locations.chains_argument_directory(name);
    let cwd = Path::new(&facts.context.cwd);
    if chains("-C") && !valid_chained_directory_grammar(cwd, grammar) {
        return Ok(Some("evidence_unavailable"));
    }
    let mut unknown = false;
    let mut check = |path: Option<&str>, selection: Option<&Value>| -> Result<_, Error> {
        let failure = match (path, selection) {
            (Some(path), Some(selection))
                if selection["accept"] == super::VERIFIED_MAIN_CHECKOUT =>
            {
                locations.git_dir_argument(path, &selection["path"], patterns)?
            }
            (Some(path), Some(selection)) => locations.argument_path(
                path,
                &selection["path"],
                super::resources::ArgumentPathOptions {
                    recursive: selection["recursive"] == true,
                    existing_file: selection["kind"] == "file",
                    accept_session_temp: selection["accept"] == super::VERIFIED_SESSION_TEMP,
                },
                patterns,
            )?,
            _ => Some("evidence_unavailable"),
        };
        if failure == Some("evidence_unavailable") {
            unknown = true;
            Ok(None)
        } else {
            Ok(failure)
        }
    };
    let mut directory = None;
    for record in parsed.records.iter().filter(|record| chains(&record.name)) {
        let base = directory.as_deref().unwrap_or(cwd);
        let Some(path) = record
            .value
            .as_deref()
            .and_then(|path| super::directories::literal_path(base, path))
        else {
            return Ok(Some("evidence_unavailable"));
        };
        if let Some(code) = check(path.to_str(), options.get(&record.name))? {
            return Ok(Some(code));
        }
        directory = Some(path);
    }
    // Make processes every directory switch before it uses the other paths.
    let mut check_from_folder = |path: Option<&str>, selection: &Value| {
        // Chained directory options already set the base.
        let records = parsed.records.iter().filter(|record| !chains(&record.name));
        let base = directory.as_deref();
        let Some(paths) = resolved_paths(path, selection, records, cwd, base) else {
            return check(None, Some(selection));
        };
        for path in &paths {
            if let Some(code) = check(Some(path), Some(selection))? {
                return Ok(Some(code));
            }
        }
        Ok(None)
    };
    for record in parsed.records.iter().filter(|record| !chains(&record.name)) {
        if let Some(selection) = options.get(&record.name)
            && let Some(code) = check_from_folder(record.value.as_deref(), selection)?
        {
            return Ok(Some(code));
        }
    }
    if let Some(selection) = predicate.get("operands") {
        for operand in selected_operands(&parsed.operands, &predicate["operand_indices"]) {
            let Some(operand) = operand else {
                return Ok(Some("argument_mismatch"));
            };
            if let Some(code) = check_from_folder(Some(operand), selection)? {
                return Ok(Some(code));
            }
        }
    }
    Ok(unknown.then_some("evidence_unavailable"))
}

fn valid_chained_directory_grammar(cwd: &Path, grammar: &Value) -> bool {
    cwd.is_absolute()
        && grammar["unknown_options"] != "skip"
        && grammar["parse"] != "stop_at_operand"
        && !grammar["prefix"].as_array().is_some_and(|prefix| {
            prefix
                .iter()
                .any(|word| word.as_str().is_none_or(|word| word.starts_with('-')))
        })
}

/// The paths an argument may name, all of which have to pass, or `None` when
/// its folder is unknown. The folder comes from an option in the selection's
/// `relative_to`, or from the final `directory` of chained options.
fn resolved_paths<'a>(
    path: Option<&str>,
    selection: &Value,
    records: impl Iterator<Item = &'a argument_rules::Record>,
    cwd: &Path,
    directory: Option<&Path>,
) -> Option<Vec<String>> {
    let path = path?;
    let folder = if Path::new(path).is_absolute() {
        None
    } else {
        named_folder(&selection["relative_to"], records, directory.unwrap_or(cwd)).ok()?
    };
    let Some(base) = folder.as_deref().or(directory) else {
        return Some(vec![path.to_owned()]);
    };
    let joined = super::directories::literal_path(base, path)?;
    let joined = joined.to_str()?;
    let mut paths = vec![joined.to_owned()];
    // Joining as text drops `..` before following links. Tools do either.
    if folder.is_some() {
        let text = super::directories::lexical(joined);
        if text != Path::new(joined) {
            paths.push(text.to_str()?.to_owned());
        }
    }
    Some(paths)
}

/// The folder set by the one option in `names` a command uses, resolved from
/// `base`. Tools differ on which of several folders applies, so a repeated
/// option is an error, as is a folder that isn't a plain path.
fn named_folder<'a>(
    names: &Value,
    records: impl Iterator<Item = &'a argument_rules::Record>,
    base: &Path,
) -> Result<Option<std::path::PathBuf>, ()> {
    let Some(names) = names.as_array() else {
        return Ok(None);
    };
    let mut used = records.filter(|record| names.iter().any(|name| *name == record.name));
    match (used.next(), used.next()) {
        (None, _) => Ok(None),
        (Some(record), None) => record
            .value
            .as_deref()
            .and_then(|folder| super::directories::literal_path(base, folder))
            .filter(|folder| folder.is_absolute())
            .map(Some)
            .ok_or(()),
        _ => Err(()),
    }
}

/// Every operand, or one entry per `operand_indices` index: `None` when absent.
fn selected_operands<'a>(operands: &'a [String], indices: &Value) -> Vec<Option<&'a str>> {
    let Some(indices) = indices.as_array() else {
        return operands
            .iter()
            .map(|operand| Some(operand.as_str()))
            .collect();
    };
    indices
        .iter()
        .map(|index| {
            let index = usize::try_from(index.as_u64()?).ok()?;
            operands.get(index).map(String::as_str)
        })
        .collect()
}
fn typed_codes(
    key: &str,
    predicate: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Vec<&'static str>, Error> {
    let mut codes = Vec::new();
    match key {
        "source" => {
            if let Input::Shell { source, .. } = facts.input {
                if !selectors::matches(predicate, source, patterns)? {
                    codes.push("predicate_mismatch");
                }
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "dialect_version" => {
            if let Input::Shell {
                dialect_version: Some(version),
                ..
            } = facts.input
            {
                if !selectors::matches(predicate, version, patterns)? {
                    codes.push("predicate_mismatch");
                }
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "recursive" => {
            if let Input::File { recursive, .. } = facts.input {
                if predicate.as_bool() != Some(*recursive) {
                    codes.push("predicate_mismatch");
                }
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "fields" => {
            if let Input::Mcp { arguments, .. } = facts.input {
                codes.extend(selectors::fields_match(predicate, arguments, patterns)?);
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "connection" => {
            if let Input::Mcp {
                connection: Some(connection),
                ..
            } = facts.input
            {
                codes.extend(selectors::fields_match(predicate, connection, patterns)?);
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "request_fields" => {
            if let Input::Web { conditions, .. } = facts.input {
                codes.extend(selectors::fields_match(predicate, conditions, patterns)?);
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "query" | "method" => {
            if let Input::Web { query, method, .. } = facts.input {
                if let Some(v) = if key == "query" { query } else { method } {
                    if !selectors::matches(predicate, v, patterns)? {
                        codes.push("predicate_mismatch");
                    }
                } else {
                    codes.push("field_missing");
                }
            } else {
                codes.push("evidence_unavailable");
            }
        }
        "url" => {
            if let Input::Web { url: Some(url), .. } = facts.input {
                codes.extend(url_matches(predicate, url, patterns)?);
            } else {
                codes.push("field_missing");
            }
        }
        _ => return Err(Error::Contract("unknown prepared predicate")),
    }
    Ok(codes)
}

fn url_matches(
    predicate: &Value,
    input: &str,
    patterns: &dyn Provider,
) -> Result<Option<&'static str>, Error> {
    if input.chars().any(char::is_control) || input.contains('\\') || !input.contains("://") {
        return Ok(Some("predicate_mismatch"));
    }
    let Ok(url) = url::Url::parse(input) else {
        return Ok(Some("predicate_mismatch"));
    };
    let scheme = predicate["schemes"]
        .as_array()
        .ok_or(Error::Syntax)?
        .iter()
        .any(|s| s.as_str() == Some(url.scheme()));
    let host = predicate["hosts"]
        .as_array()
        .ok_or(Error::Syntax)?
        .iter()
        .filter_map(Value::as_str)
        .any(|base| {
            url.host_str() == Some(base)
                || predicate["subdomains"] == true
                    && matches!(url::Host::parse(base), Ok(url::Host::Domain(_)))
                    && url.host_str().is_some_and(|host| {
                        host.strip_suffix(base)
                            .is_some_and(|prefix| prefix.ends_with('.'))
                    })
        });
    let port = predicate.get("ports").is_none_or(|p| {
        p.as_array().is_some_and(|v| {
            v.iter()
                .any(|n| n.as_u64() == url.port_or_known_default().map(u64::from))
        })
    });
    if !scheme || !host || !port {
        return Ok(Some("predicate_mismatch"));
    }
    if let Some(path) = predicate.get("path")
        && !selectors::matches(path, url.path(), patterns)?
    {
        return Ok(Some("predicate_mismatch"));
    }
    Ok(None)
}
