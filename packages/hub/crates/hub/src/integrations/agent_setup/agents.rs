//! Vendor-specific paths and schemas; availability is explicit per scope.
use super::{Context, Error, Result, Scope, Tool};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub(crate) use crate::integrations::hosts::Format;

/// Every setup choice with its CLI discovery names: Hub first, then each host
/// surface from Hub's one host catalog.
pub(crate) fn catalog() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    std::iter::once((HUB, &[][..])).chain(
        crate::integrations::hosts::SURFACES
            .iter()
            .map(|surface| (surface.id, surface.executables)),
    )
}

pub(crate) struct Destination {
    pub(crate) path: PathBuf,
    pub(crate) format: Format,
    pub(crate) key: &'static str,
    pub(crate) entry: Value,
    pub(crate) surfaces: Vec<String>,
}

pub(crate) fn destination(context: &Context, id: &str, scope: Scope) -> Result<Destination> {
    if context.root.to_str().is_none() {
        return Err(Error::invalid(
            "Project path is not Unicode; agent configuration cannot represent it",
        ));
    }
    let project = scope == Scope::Project;
    // From home (or above it), several agents' project files are their user
    // files; project scope must never write user configuration.
    if project && context.home.starts_with(&context.root) {
        return Err(Error::selection(format!(
            "{} is your home folder or contains it, not a project; run setup from inside a project, or pass --scope user to configure this OS user's agents",
            context.root.display()
        )));
    }
    let (path, key, format) = file(
        &context.root,
        &context.home,
        &context.agent_homes,
        id,
        project,
    )?;
    Ok(Destination {
        path,
        key,
        format,
        entry: entry(context, id, project)?,
        surfaces: {
            let mut surfaces = vec![id.to_owned()];
            if project {
                surfaces.extend(
                    crate::integrations::hosts::get(id)
                        .expect("file admitted catalog host")
                        .shares_project_file_with
                        .iter()
                        .map(|id| (*id).to_owned()),
                );
            }
            surfaces.sort();
            surfaces.dedup();
            surfaces
        },
    })
}

/// The agent's actual configuration file for project or user scope, the key
/// holding its MCP servers and its format, following home and XDG overrides
/// and existing JSONC alternatives, and refusing ambiguous alternatives.
pub(crate) fn file(
    root: &Path,
    home: &Path,
    agent_homes: &BTreeMap<String, PathBuf>,
    id: &str,
    project: bool,
) -> Result<(PathBuf, &'static str, Format)> {
    let base = if project { root } else { home };
    let (relative, key, mut format) = host_file(id, project)?;
    let mut path = base.join(relative);
    if !project {
        path = user_path(home, agent_homes, id, path)?;
    }
    // Prefer an existing supported JSONC file, and refuse ambiguous alternatives.
    if matches!(id, "opencode" | "amp") {
        let alternate = path.with_extension("jsonc");
        if path.exists() && alternate.exists() {
            return Err(Error::invalid(format!(
                "Both {} and {} exist; choose one host configuration first",
                path.display(),
                alternate.display()
            )));
        }
        if alternate.exists() {
            path = alternate;
        }
    }
    if id == "kilo" {
        let candidates = if project {
            vec![
                root.join(".kilo/kilo.jsonc"),
                root.join(".kilo/kilo.json"),
                root.join("kilo.jsonc"),
                root.join("kilo.json"),
            ]
        } else {
            vec![path.clone(), path.with_extension("json")]
        };
        let existing: Vec<_> = candidates.into_iter().filter(|p| p.exists()).collect();
        if existing.len() > 1 {
            return Err(Error::invalid(
                "Multiple Kilo project configurations exist; resolve their precedence before setup",
            ));
        }
        if let Some(existing) = existing.into_iter().next() {
            path = existing;
        }
    }
    if path.to_str().is_none() {
        return Err(Error::invalid("Agent configuration path is not Unicode"));
    }
    if path.extension().is_some_and(|ext| ext == "jsonc") {
        format = Format::Jsonc;
    }
    Ok((path, key, format))
}

/// The agent's configuration file relative to the project or home folder,
/// the key holding its MCP servers, and the file's format.
fn host_file(id: &str, project: bool) -> Result<(&'static str, &'static str, Format)> {
    let surface = crate::integrations::hosts::get(id).ok_or_else(|| {
        Error::selection(format!(
            "Unknown agent {id}; choose one of {}",
            crate::integrations::hosts::ids()
                .collect::<Vec<_>>()
                .join(", ")
        ))
    })?;
    let scope = if project {
        crate::integrations::hosts::Scope::Project
    } else {
        crate::integrations::hosts::Scope::User
    };
    let file = surface.file(scope).map_err(Error::selection)?;
    Ok((file.path, file.key, file.format))
}

/// A user-scope file moved by the agent's native home or XDG override, so
/// setup never writes a default file the agent ignores.
fn user_path(
    home: &Path,
    agent_homes: &BTreeMap<String, PathBuf>,
    id: &str,
    mut path: PathBuf,
) -> Result<PathBuf> {
    let absolute = |directory: &PathBuf| {
        if directory.is_absolute() {
            Ok(())
        } else {
            Err(Error::invalid("Agent home override must be absolute"))
        }
    };
    // Cline CLI: the settings path wins, then the data folder, then its home.
    if id == "cline-cli" && !agent_homes.contains_key("cline-cli") {
        if let Some(data) = agent_homes.get("cline-data") {
            absolute(data)?;
            path = data.join("settings/cline_mcp_settings.json");
        } else if let Some(dir) = agent_homes.get("cline-dir") {
            absolute(dir)?;
            path = dir.join("data/settings/cline_mcp_settings.json");
        }
    }
    if id == "claude" {
        let dir = canonic_agent_kit::claude::UserConfigDir::resolve(
            home,
            agent_homes.get("claude").map(PathBuf::as_path),
        )
        .map_err(|error| Error::invalid(error.to_string()))?;
        return Ok(dir.state_dir().join(canonic_agent_kit::claude::STATE_FILE));
    }
    if let Some(directory) = agent_homes.get(id) {
        absolute(directory)?;
        path = match id {
            "cline-cli" => directory.clone(),
            // GEMINI_CLI_HOME replaces the folder holding `.gemini`.
            "gemini" => directory.join(".gemini/settings.json"),
            _ => directory.join(
                path.file_name()
                    .expect("every host file path ends in a file name"),
            ),
        };
    }
    if matches!(id, "opencode" | "kilo" | "goose" | "windsurf")
        && let Some(config) = agent_homes.get("xdg").filter(|p| p.is_absolute())
    {
        path = config.join(match id {
            "opencode" => "opencode/opencode.json",
            "kilo" => "kilo/kilo.jsonc",
            "windsurf" => "devin/mcp_config.json",
            _ => "goose/config.yaml",
        });
    }
    #[cfg(windows)]
    if id == "goose" {
        path = agent_homes
            .get("roaming")
            .cloned()
            .unwrap_or_else(|| home.join("AppData/Roaming"))
            .join("Block/goose/config/config.yaml");
    }
    Ok(path)
}

/// The product's server entry in the agent's own schema.
fn entry(context: &Context, id: &str, project: bool) -> Result<Value> {
    // Project files are often committed, so they name the command for PATH
    // lookup instead of this user's install path; user files keep the path.
    let program = if project {
        context.product.as_str()
    } else {
        context
            .program
            .to_str()
            .ok_or_else(|| Error::invalid("Executable path is not Unicode"))?
    };
    // No entry names a folder: the agent starts the server in its own working
    // folder, the project root when the agent is started there, so a moved,
    // renamed or copied project keeps a working registration.
    crate::integrations::hosts::entry(
        id,
        &context.product,
        &crate::integrations::hosts::NativeConnection::Stdio {
            command: program,
            args: &context.arguments,
            cwd: None,
            env: &BTreeMap::new(),
        },
    )
    .map_err(|error| Error::selection(error.to_string()))
}

/// The choice that writes a Hub server definition instead of an agent's own
/// file; Hub then publishes it to every agent each developer chose.
pub(crate) const HUB: &str = "hub";

/// `.hub/mcp/<product>.yml` in the project, or in `~/.hub` for user scope,
/// refusing a folder Hub does not configure.
pub(crate) fn hub_definition_path(context: &Context, scope: Scope) -> Result<PathBuf> {
    let project = scope == Scope::Project;
    if project && context.home.starts_with(&context.root) {
        return Err(Error::selection(format!(
            "{} is your home folder or contains it, not a project; pass --scope user for your personal Hub configuration",
            context.root.display()
        )));
    }
    let base = if project {
        &context.root
    } else {
        &context.home
    };
    if !base.join(".hub/config.yml").is_file() {
        return Err(Error::selection(format!(
            "{} has no Hub agent configuration (.hub/config.yml); run `hub setup{}` first",
            base.display(),
            if project { "" } else { " --scope user" }
        )));
    }
    Ok(base
        .join(".hub/mcp")
        .join(format!("{}.yml", context.product)))
}

/// The server definition Hub publishes: the same launch as the agents' own
/// entries, with the approved tools allowed and every other tool asking.
pub(crate) fn hub_definition(
    context: &Context,
    scope: Scope,
    approved: &[String],
) -> Result<String> {
    let command = if scope == Scope::Project {
        context.product.clone()
    } else {
        context
            .program
            .to_str()
            .ok_or_else(|| Error::invalid("Executable path is not Unicode"))?
            .to_owned()
    };
    // JSON strings are YAML double-quoted scalars, so values need no YAML codec.
    let quote = |text: &str| serde_json::to_string(text).expect("serializing a string cannot fail");
    let mut text = format!(
        "# Written by `{product} mcp setup --agent hub`; rerun it to change this file.\nschema_version: 1\nconnection:\n  transport: stdio\n  command: {}\n  args: [{}]\n",
        quote(&command),
        context
            .arguments
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(", "),
        product = context.product,
    );
    if !approved.is_empty() {
        let hosts = crate::integrations::hosts::tool_approval_hosts()
            .map(quote)
            .collect::<Vec<_>>()
            .join(", ");
        text.push_str("permissions:\n  agents: [");
        text.push_str(&hosts);
        text.push_str("]\n  tools:\n");
        for tool in approved {
            text.push_str("    ");
            text.push_str(&quote(tool));
            text.push_str(": allow\n");
        }
    }
    Ok(text)
}

/// Agents whose tool approvals setup writes: Codex in its server entry, Claude
/// Code as `permissions.allow` rules in a separate settings file, and Hub in
/// the definition it publishes.
pub(crate) fn approval_choices() -> impl Iterator<Item = &'static str> {
    std::iter::once(HUB).chain(crate::integrations::hosts::tool_approval_hosts())
}

/// Codex asks before every tool except those approved here.
pub(crate) fn codex_approvals(entry: &mut Value, tools: &[Tool], approved: &[String]) {
    entry["default_tools_approval_mode"] = json!("prompt");
    entry["tools"] = tools
        .iter()
        .map(|tool| {
            let mode = if approved.contains(&tool.name) {
                "approve"
            } else {
                "prompt"
            };
            (tool.name.clone(), json!({"approval_mode":mode}))
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
}

/// Claude Code's settings file for permission rules. Project rules go in the
/// personal, uncommitted local settings, like the absolute launch path.
pub(crate) fn claude_settings(context: &Context, scope: Scope) -> PathBuf {
    match scope {
        Scope::Project => context.root.join(".claude/settings.local.json"),
        Scope::User => canonic_agent_kit::claude::UserConfigDir::resolve(
            &context.home,
            context.agent_homes.get("claude").map(PathBuf::as_path),
        )
        .unwrap_or_else(|_| canonic_agent_kit::claude::UserConfigDir::Home(context.home.clone()))
        .settings_dir()
        .join("settings.json"),
    }
}

/// Claude Code's permission rule for one tool of this product's server.
pub(crate) fn claude_rule(product: &str, tool: &str) -> String {
    format!("mcp__{product}__{tool}")
}
