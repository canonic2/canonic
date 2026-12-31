//! Registration through a configuration host and its portable server definition.
use super::{APPROVALS, launch_command};
use crate::{Context, Error, Result, Scope};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A choice that writes a server definition into an agent manager's folder
/// instead of an agent's own file; the manager then publishes it to every
/// agent each developer chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConfigHost {
    pub id: &'static str,
    pub name: &'static str,
    /// The folder in the project or home folder: `.hub`.
    pub folder: &'static str,
    /// The project folder the host reads instead when `folder` has no
    /// `config.yml`; user scope always uses `folder`.
    pub grouped: Option<&'static str>,
    /// The command that creates the configuration marker.
    pub init: &'static str,
}

impl ConfigHost {
    /// How the manager publishes a written definition in `scope`; the
    /// commands carry `--scope user` because they default to project scope.
    #[must_use]
    pub fn publish(&self, scope: Scope) -> String {
        let (agents, flag) = match scope {
            Scope::Project => ("each developer's agents", ""),
            Scope::User => ("your agents", " --scope user"),
        };
        format!(
            "{} publishes it to {agents}: run `{} setup{flag}` now and after each change",
            self.name, self.id
        )
    }

    /// Shell-quoted terminal command to publish definitions in `scope` for `project_root`.
    #[must_use]
    pub fn publish_command(&self, scope: Scope, project_root: &Path) -> String {
        match scope {
            Scope::User => format!("{} setup --scope user", self.id),
            Scope::Project => format!(
                "{} setup --project {}",
                self.id,
                shell_quote(&project_root.to_string_lossy())
            ),
        }
    }

    /// Active configuration directory under `base` for `scope`, honoring `grouped`
    /// in project scope when `<folder>/config.yml` is absent and `<grouped>/config.yml` exists.
    #[must_use]
    pub fn folder_in(&self, base: &Path, scope: Scope) -> PathBuf {
        let mut folder = base.join(self.folder);
        if scope == Scope::Project
            && let Some(grouped) = self.grouped
            && !folder.join("config.yml").is_file()
            && base.join(grouped).join("config.yml").is_file()
        {
            folder = base.join(grouped);
        }
        folder
    }

    /// Shared MCP server definition path (`<folder>/mcp/<product>.yml`) under `base`.
    #[must_use]
    pub fn definition_path_in(&self, base: &Path, scope: Scope, product: &str) -> PathBuf {
        self.folder_in(base, scope)
            .join("mcp")
            .join(format!("{product}.yml"))
    }

    /// Private local binary-pin layer path (`<folder>/local/mcp/<product>.yml`) under `base`.
    #[must_use]
    pub fn local_definition_path_in(&self, base: &Path, scope: Scope, product: &str) -> PathBuf {
        self.folder_in(base, scope)
            .join("local")
            .join("mcp")
            .join(format!("{product}.yml"))
    }

    /// Render the private local binary-pin YAML layer (`<folder>/local/mcp/<product>.yml`).
    #[must_use]
    pub fn render_local_pin(&self, product: &str, binary: &str) -> String {
        let quoted = Value::String(binary.to_owned()).to_string();
        format!(
            "# Written by `{product} setup --agent {id}`; keep this file uncommitted.\nschema_version: 1\nconnection:\n  command: {quoted}\n",
            id = self.id,
        )
    }
}

fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_./:-".contains(&byte))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// Canonic Hub workspace/configuration manager host.
pub const HUB: ConfigHost = ConfigHost {
    id: "hub",
    name: "Hub",
    folder: ".hub",
    grouped: Some(".config/hub"),
    init: "hub setup",
};

/// The configuration hosts in catalog and default-selection order.
pub const CONFIG_HOSTS: &[&ConfigHost] = &[&HUB];

/// The configuration host an agent ID names, if any.
#[must_use]
pub fn config_host(id: &str) -> Option<&'static ConfigHost> {
    CONFIG_HOSTS.iter().copied().find(|host| host.id == id)
}

/// `<folder>/mcp/<product>.yml` in the project, or in the home folder for user
/// scope, refusing a folder the host does not configure. A project whose
/// `folder` has no marker uses the host's grouped folder when that has one.
pub(crate) fn definition_path(
    host: &ConfigHost,
    context: &Context,
    scope: Scope,
    remove: bool,
) -> Result<PathBuf> {
    let project = scope == Scope::Project;
    if project && context.home.starts_with(&context.root) {
        return Err(Error::selection(format!(
            "{} is your home folder or contains it, not a project; pass --scope user for your personal {} configuration",
            context.root.display(),
            host.name
        )));
    }
    let base = if project {
        &context.root
    } else {
        &context.home
    };
    let grouped = host.grouped.filter(|_| project);
    let folder = host.folder_in(base, scope);
    if !remove && !folder.join("config.yml").is_file() {
        return Err(Error::selection(format!(
            "{} has no {} configuration ({}/config.yml{}); run `{}{}` first",
            base.display(),
            host.name,
            host.folder,
            grouped.map_or(String::new(), |grouped| format!(" or {grouped}/config.yml")),
            host.init,
            if project { "" } else { " --scope user" }
        )));
    }
    Ok(folder.join("mcp").join(format!("{}.yml", context.product)))
}

/// The server definition the host publishes: the same launch as the agents'
/// own entries, with the approved tools allowed and every other tool asking.
pub(crate) fn definition(
    host: &ConfigHost,
    context: &Context,
    scope: Scope,
    approved: &[String],
    remembered: &[String],
    record_offered: bool,
) -> Result<String> {
    let command = launch_command(context, scope)?;
    // JSON strings are YAML double-quoted scalars, so values need no YAML codec.
    let quote = |text: &str| serde_json::to_string(text).expect("serializing a string cannot fail");
    let mut text = format!(
        "# Written by `{product} mcp setup --agent {id}`; rerun it to change this file.\nschema_version: 1\nconnection:\n  transport: stdio\n  command: {}\n  args: [{}]\n",
        quote(command),
        context
            .arguments
            .iter()
            .map(|arg| quote(arg))
            .collect::<Vec<_>>()
            .join(", "),
        product = context.product,
        id = host.id,
    );
    if !approved.is_empty() {
        text.push_str(&permissions_header());
        for tool in approved {
            text.push_str("    ");
            text.push_str(&quote(tool));
            text.push_str(": allow\n");
        }
    }
    // Record the rest of the offered catalog, so a later setup can tell a
    // tool the user left unapproved from one added since. Remembered tools
    // left the catalog unapproved; a comment grants nothing.
    if record_offered {
        let unapproved: Vec<&str> = context
            .tools
            .iter()
            .filter(|tool| !approved.contains(&tool.name))
            .map(|tool| tool.name.as_str())
            .chain(remembered.iter().map(String::as_str))
            .collect();
        text.push_str(UNAPPROVED);
        text.push_str(
            &serde_json::to_string(&unapproved).expect("serializing strings cannot fail"),
        );
        text.push('\n');
    }
    if let Some(group) = &context.prompt_hook {
        text.push_str(&hooks_line(&portable_prompt_hooks(context, group)?)?);
    }
    Ok(text)
}

fn portable_prompt_hooks(context: &Context, group: &Value) -> Result<Vec<Value>> {
    let hooks = prompt_handlers(group)?;
    let mut portable = Vec::new();
    for (index, hook) in hooks.iter().enumerate() {
        let mut claude_codex = json!({
            "agents": ["claude", "codex"],
            "events": ["user_prompt_submit"],
            "command": hook["command"],
        });
        for (native, key) in [("timeout", "timeout"), ("statusMessage", "status_message")] {
            if let Some(value) = hook.get(native) {
                claude_codex[key] = value.clone();
            }
        }
        if let Some(matcher) = group.get("matcher") {
            claude_codex["matcher"] = matcher.clone();
        }
        portable.push(claude_codex);

        let gemini_name = if hooks.len() == 1 {
            format!("{}-user-prompt", context.product)
        } else {
            format!("{}-user-prompt-{}", context.product, index + 1)
        };
        let mut gemini = json!({
            "agents": ["gemini"],
            "events": ["user_prompt_submit"],
            "name": gemini_name,
            "command": hook["command"],
        });
        if let Some(timeout) = hook.get("timeout") {
            gemini["timeout"] = timeout.clone();
        }
        if let Some(message) = hook.get("statusMessage") {
            gemini["description"] = message.clone();
        }
        if let Some(matcher) = group.get("matcher") {
            gemini["matcher"] = matcher.clone();
        }
        portable.push(gemini);

        if group.get("matcher").is_none() {
            let mut copilot = json!({
                "agents": ["copilot-cli"],
                "events": ["user_prompt_submit"],
                "command": hook["command"],
            });
            if let Some(timeout) = hook.get("timeout") {
                copilot["timeout"] = timeout.clone();
            }
            portable.push(copilot);
        }
    }
    Ok(portable)
}

/// The lines that open a definition's approvals. They apply only to agents that
/// enforce them natively; the host keeps every other agent asking instead of
/// refusing its publication.
fn permissions_header() -> String {
    let agents: Vec<_> = APPROVALS
        .iter()
        .filter(|id| config_host(id).is_none())
        .map(|id| format!("\"{id}\""))
        .collect();
    format!(
        "permissions:\n  agents: [{}]\n  tools:\n",
        agents.join(", ")
    )
}

fn hooks_line(hooks: &[Value]) -> Result<String> {
    Ok(format!(
        "hooks: {}\n",
        serde_json::to_string(hooks).map_err(|e| Error::invalid(e.to_string()))?
    ))
}

/// A definition in the form this release writes. Older releases approved tools
/// without naming the agents they apply to, and published prompt hooks only to
/// Claude Code and Codex; any other text is unchanged.
pub(crate) fn definition_in_current_form(context: &Context, source: &str) -> Result<String> {
    let text = source.replacen(
        "\npermissions:\n  tools:\n",
        &format!("\n{}", permissions_header()),
        1,
    );
    let Some(group) = &context.prompt_hook else {
        return Ok(text);
    };
    let hooks = portable_prompt_hooks(context, group)?;
    let older: Vec<_> = hooks
        .iter()
        .filter(|hook| hook["agents"] == json!(["claude", "codex"]))
        .cloned()
        .collect();
    Ok(text.replacen(&hooks_line(&older)?, &hooks_line(&hooks)?, 1))
}

/// The comment that lists the offered tools a definition leaves unapproved.
const UNAPPROVED: &str = "# Offered without approval: ";

/// The tools a definition this library wrote approves and, when it records
/// them, every tool it offered. Reads only setup's own generated lines.
pub(crate) fn definition_approvals(source: &str) -> (Vec<String>, Option<Vec<String>>) {
    let approved: Vec<String> = source
        .lines()
        .filter_map(|line| line.strip_prefix("    ")?.strip_suffix(": allow"))
        .filter_map(|name| serde_json::from_str(name).ok())
        .collect();
    let offered = definition_unapproved(source).map(|mut offered| {
        offered.extend(approved.iter().cloned());
        offered
    });
    (approved, offered)
}

/// The recorded unapproved tools, absent from older definitions.
pub(crate) fn definition_unapproved(source: &str) -> Option<Vec<String>> {
    source
        .lines()
        .find_map(|line| serde_json::from_str(line.strip_prefix(UNAPPROVED)?).ok())
}

const HOST_HOOK_TOKENS: &[&str] = &["{project}", "{agent}", "{event}", "{command}"];

/// The native command-hook subset that both direct hosts and configuration
/// hosts can publish.
pub(crate) fn prompt_handlers(group: &Value) -> Result<&Vec<Value>> {
    let valid_group = group.as_object().is_some_and(|object| {
        object
            .keys()
            .all(|key| matches!(key.as_str(), "hooks" | "matcher"))
            && object.get("matcher").is_none_or(Value::is_string)
    });
    let handlers = group["hooks"].as_array().filter(|hooks| !hooks.is_empty());
    let valid_handlers = handlers.is_some_and(|hooks| {
        hooks.iter().all(|hook| {
            hook.as_object().is_some_and(|object| {
                object.keys().all(|key| {
                    matches!(
                        key.as_str(),
                        "type" | "command" | "timeout" | "statusMessage"
                    )
                })
            }) && hook["type"] == "command"
                && hook["command"]
                    .as_str()
                    .is_some_and(|command| !command.trim().is_empty())
                && hook.get("timeout").is_none_or(|timeout| {
                    timeout
                        .as_u64()
                        .is_some_and(|n| n > 0 && u32::try_from(n).is_ok())
                })
                && hook.get("statusMessage").is_none_or(Value::is_string)
        })
    });
    if !valid_group || !valid_handlers {
        return Err(Error::invalid(
            "Prompt hook requires command handlers with optional timeout, statusMessage and group matcher",
        ));
    }
    // Hub expands these tokens in hook commands and native hosts do
    // not, so one group would run different commands depending on the route.
    if handlers.into_iter().flatten().any(|hook| {
        hook["command"]
            .as_str()
            .is_some_and(|command| HOST_HOOK_TOKENS.iter().any(|token| command.contains(token)))
    }) {
        return Err(Error::invalid(
            "Prompt hook commands cannot contain {project}, {agent}, {event} or {command}; Hub expands them and native hosts do not",
        ));
    }
    handlers.ok_or_else(|| Error::invalid("Prompt hook must contain command hooks"))
}
