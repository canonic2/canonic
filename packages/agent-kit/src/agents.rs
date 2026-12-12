//! Vendor-specific paths and schemas; availability is explicit per scope.
use super::{Context, Error, Result, Scope, Tool};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Json,
    Jsonc,
    Toml,
    Yaml,
}

/// One native MCP configuration file location, root collection key and format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct SurfaceFile {
    /// Path relative to the project root or user home before host overrides.
    pub path: &'static str,
    /// Root collection key holding named server entries (literal key, e.g. `amp.mcpServers`).
    pub key: &'static str,
    /// Document format for this file.
    pub format: Format,
}

/// Scope-specific version caveat that keeps automatic discovery from selecting a host implicitly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VersionRequirement {
    /// Scope where the caveat applies; `None` means both project and user scopes.
    pub scope: Option<Scope>,
    /// Human-readable explanation of the version constraint.
    pub reason: &'static str,
}

/// One coding-agent surface in Canonic's shared catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Surface {
    /// Canonical lowercase identifier (`claude`, `codex`, `agy`, `copilot-cli`, ...).
    pub id: &'static str,
    /// Human-readable display label (`Claude Code`, `Antigravity CLI`, ...).
    pub name: &'static str,
    /// Unambiguous CLI executable names on `PATH` for discovery.
    pub executables: &'static [&'static str],
    /// Project-scope MCP configuration file, or the refusal reason when unavailable.
    pub project: std::result::Result<SurfaceFile, &'static str>,
    /// User-scope MCP configuration file, or the refusal reason when unavailable.
    pub user: std::result::Result<SurfaceFile, &'static str>,
    /// Other surface IDs sharing the same project-scope MCP file.
    pub shares_project_file_with: &'static [&'static str],
    /// Version requirement preventing automatic selection when present for the active scope.
    pub version_requirement: Option<VersionRequirement>,
}

impl Surface {
    /// Native MCP configuration file for `scope`, or the refusal reason when unavailable.
    ///
    /// # Errors
    /// Returns the static unavailability reason when automatic registration is unsupported in `scope`.
    pub const fn file(&self, scope: Scope) -> std::result::Result<SurfaceFile, &'static str> {
        match scope {
            Scope::Project => self.project,
            Scope::User => self.user,
        }
    }

    /// Version caveat active for `scope`, if any.
    #[must_use]
    pub const fn version_requirement_for(&self, scope: Scope) -> Option<&'static str> {
        match self.version_requirement {
            Some(VersionRequirement {
                scope: None,
                reason,
            }) => Some(reason),
            Some(VersionRequirement {
                scope: Some(Scope::Project),
                reason,
            }) if matches!(scope, Scope::Project) => Some(reason),
            Some(VersionRequirement {
                scope: Some(Scope::User),
                reason,
            }) if matches!(scope, Scope::User) => Some(reason),
            _ => None,
        }
    }

    /// Whether `PATH` discovery may preselect this surface automatically in `scope`.
    #[must_use]
    pub const fn auto_discoverable(&self, scope: Scope) -> bool {
        !self.executables.is_empty()
            && self.file(scope).is_ok()
            && self.version_requirement_for(scope).is_none()
    }
}

const fn json_file(path: &'static str, key: &'static str) -> SurfaceFile {
    SurfaceFile {
        path,
        key,
        format: Format::Json,
    }
}

const MCP_SERVERS: &str = "mcpServers";

/// Every known coding-agent surface in canonical order.
pub const SURFACES: &[Surface] = &[
    Surface {
        id: "claude",
        name: "Claude Code",
        executables: &["claude"],
        project: Ok(json_file(".mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".claude.json", MCP_SERVERS)),
        shares_project_file_with: &["copilot-cli"],
        version_requirement: None,
    },
    Surface {
        id: "codex",
        name: "Codex",
        executables: &["codex"],
        project: Ok(SurfaceFile {
            path: ".codex/config.toml",
            key: "mcp_servers",
            format: Format::Toml,
        }),
        user: Ok(SurfaceFile {
            path: ".codex/config.toml",
            key: "mcp_servers",
            format: Format::Toml,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "copilot-vscode",
        name: "GitHub Copilot in VS Code",
        executables: &[],
        project: Ok(SurfaceFile {
            path: ".vscode/mcp.json",
            key: "servers",
            format: Format::Jsonc,
        }),
        user: Err(
            "Select the VS Code profile's MCP configuration manually; automatic user scope is unavailable",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "copilot-cli",
        name: "GitHub Copilot CLI",
        // Also names an unrelated infrastructure CLI.
        executables: &[],
        project: Ok(json_file(".mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".copilot/mcp-config.json", MCP_SERVERS)),
        shares_project_file_with: &["claude"],
        version_requirement: None,
    },
    Surface {
        id: "cursor",
        name: "Cursor",
        executables: &[],
        project: Ok(json_file(".cursor/mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".cursor/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "gemini",
        name: "Gemini CLI",
        executables: &["gemini"],
        project: Ok(json_file(".gemini/settings.json", MCP_SERVERS)),
        user: Ok(json_file(".gemini/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "agy",
        name: "Antigravity CLI",
        executables: &["agy"],
        project: Ok(json_file(".agents/mcp_config.json", MCP_SERVERS)),
        user: Ok(json_file(".gemini/config/mcp_config.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "kilo",
        name: "Kilo Code",
        executables: &[],
        project: Ok(SurfaceFile {
            path: ".kilo/kilo.jsonc",
            key: "mcp",
            format: Format::Jsonc,
        }),
        user: Ok(SurfaceFile {
            path: ".config/kilo/kilo.jsonc",
            key: "mcp",
            format: Format::Jsonc,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "kiro",
        name: "Kiro",
        executables: &[],
        project: Ok(json_file(".kiro/settings/mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".kiro/settings/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "kimi",
        name: "Kimi Code",
        executables: &["kimi"],
        project: Ok(json_file(".kimi-code/mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".kimi-code/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "opencode",
        name: "OpenCode",
        executables: &["opencode"],
        project: Ok(json_file("opencode.json", "mcp")),
        user: Ok(json_file(".config/opencode/opencode.json", "mcp")),
        shares_project_file_with: &[],
        version_requirement: Some(VersionRequirement {
            scope: None,
            reason: "Select opencode explicitly for OpenCode 1.x. OpenCode 2.x uses mcp.servers and must be configured manually.",
        }),
    },
    Surface {
        id: "qwen",
        name: "Qwen Code",
        executables: &["qwen"],
        project: Ok(json_file(".qwen/settings.json", MCP_SERVERS)),
        user: Ok(json_file(".qwen/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "amp",
        name: "Amp",
        executables: &["amp"],
        project: Ok(json_file(".amp/settings.json", "amp.mcpServers")),
        user: Ok(json_file(".config/amp/settings.json", "amp.mcpServers")),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "droid",
        name: "Factory Droid",
        executables: &["droid"],
        project: Ok(json_file(".factory/mcp.json", MCP_SERVERS)),
        user: Ok(json_file(".factory/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "windsurf",
        name: "Windsurf",
        executables: &[],
        project: Err(
            "Windsurf/Devin project MCP registration is unverified; user scope must be selected explicitly",
        ),
        user: Ok(json_file(".config/devin/mcp_config.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "cline",
        name: "Cline",
        executables: &[],
        project: Err(
            "cline: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Err(
            "cline: automatic registration for this scope is unverified; configure this host manually",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "cline-cli",
        name: "Cline CLI",
        executables: &["cline"],
        project: Err(
            "cline-cli: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Ok(json_file(
            ".cline/data/settings/cline_mcp_settings.json",
            MCP_SERVERS,
        )),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "augment",
        name: "Augment",
        executables: &[],
        project: Err(
            "augment: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Err(
            "augment: automatic registration for this scope is unverified; configure this host manually",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
    },
    Surface {
        id: "augment-cli",
        name: "Augment CLI",
        executables: &["auggie"],
        // Auggie 1.x; earlier releases document only the user file.
        project: Ok(json_file(".augment/settings.json", MCP_SERVERS)),
        user: Ok(json_file(".augment/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: Some(VersionRequirement {
            scope: Some(Scope::Project),
            reason: "Select augment-cli explicitly for Auggie 1.x prerelease at project scope. For Auggie 0.x, use user scope.",
        }),
    },
    Surface {
        id: "goose",
        name: "Goose",
        // Also names an unrelated database migration CLI.
        executables: &[],
        project: Err(
            "goose: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Ok(SurfaceFile {
            path: ".config/goose/config.yaml",
            key: "extensions",
            format: Format::Yaml,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
    },
];

/// Every known coding-agent surface in canonical order.
#[must_use]
pub const fn surfaces() -> &'static [Surface] {
    SURFACES
}

/// Look up one coding-agent surface by its canonical identifier.
#[must_use]
pub fn surface(id: &str) -> Option<&'static Surface> {
    SURFACES.iter().find(|candidate| candidate.id == id)
}

/// Ordered setup identifiers and their unambiguous CLI discovery names:
/// configuration hosts first, then each coding-agent surface.
pub fn catalog() -> impl Iterator<Item = (&'static str, &'static [&'static str])> {
    CONFIG_HOSTS
        .iter()
        .map(|host| (host.id, &[][..]))
        .chain(SURFACES.iter().map(|s| (s.id, s.executables)))
}

pub(crate) struct Destination {
    pub path: PathBuf,
    pub format: Format,
    pub key: &'static str,
    pub entry: Value,
    pub surfaces: Vec<String>,
}

/// Resolve an agent's configuration file, MCP server key and format for `scope`,
/// honoring explicit home/XDG overrides and existing JSONC alternatives.
///
/// # Errors
/// Returns an error if the agent ID is unknown, unsupported in `scope`, or
/// multiple ambiguous configuration files exist.
pub fn destination_file(
    root: &Path,
    home: &Path,
    agent_homes: &std::collections::BTreeMap<String, PathBuf>,
    id: &str,
    scope: Scope,
) -> Result<(PathBuf, &'static str, Format)> {
    let project = scope == Scope::Project;
    let Some(surface) = surface(id) else {
        return Err(Error::selection(format!(
            "Unknown agent {id}; choose one of {}",
            catalog()
                .map(|(candidate, _)| candidate)
                .collect::<Vec<_>>()
                .join(", ")
        )));
    };
    let file = surface.file(scope).map_err(Error::selection)?;
    let base = if project { root } else { home };
    let mut path = base.join(file.path);
    if !project {
        path = user_path(home, agent_homes, id, path)?;
    }
    let (path, format) = existing_alternate(root, id, project, path, file.format)?;
    if path.to_str().is_none() {
        return Err(Error::invalid("Agent configuration path is not Unicode"));
    }
    Ok((path, file.key, format))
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
    let (path, key, format) = destination_file(
        &context.root,
        &context.home,
        &context.agent_homes,
        id,
        scope,
    )?;
    let surface = surface(id).expect("destination_file admitted known surface");
    // Project files are often committed, so they name the command for PATH
    // lookup instead of this user's install path; user files keep the path.
    let program = launch_command(context, scope)?;
    let shared_surfaces = if project && !surface.shares_project_file_with.is_empty() {
        SURFACES
            .iter()
            .filter(|candidate| {
                candidate.id == surface.id
                    || surface.shares_project_file_with.contains(&candidate.id)
            })
            .map(|candidate| candidate.id.to_owned())
            .collect()
    } else {
        vec![id.into()]
    };
    Ok(Destination {
        path,
        key,
        format,
        entry: entry(context, id, program),
        surfaces: shared_surfaces,
    })
}

/// A user-scope path after the agent's native home and XDG overrides, so setup
/// never writes a default file the agent ignores.
fn user_path(
    home: &Path,
    agent_homes: &std::collections::BTreeMap<String, PathBuf>,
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
        let dir = crate::claude::UserConfigDir::resolve(
            home,
            agent_homes.get("claude").map(PathBuf::as_path),
        )?;
        return Ok(dir.state_dir().join(crate::claude::STATE_FILE));
    }
    if let Some(directory) = agent_homes.get(id) {
        absolute(directory)?;
        path = match id {
            "cline-cli" => directory.clone(),
            // GEMINI_CLI_HOME replaces the folder holding `.gemini`.
            "gemini" => directory.join(".gemini/settings.json"),
            _ => directory.join(
                path.file_name()
                    .ok_or_else(|| Error::invalid("Agent configuration path has no file name"))?,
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

/// Prefers an existing supported alternative file, and refuses ambiguous ones.
fn existing_alternate(
    root: &Path,
    id: &str,
    project: bool,
    mut path: PathBuf,
    mut format: Format,
) -> Result<(PathBuf, Format)> {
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
            format = Format::Jsonc;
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
        format = if path.extension().is_some_and(|ext| ext == "jsonc") {
            Format::Jsonc
        } else {
            Format::Json
        };
    }
    Ok((path, format))
}

/// The server entry in the agent's own schema.
fn entry(context: &Context, id: &str, program: &str) -> Value {
    crate::entries::encode_stdio(
        id,
        &context.product,
        program,
        &context.arguments,
        None,
        &std::collections::BTreeMap::new(),
    )
    .expect("stdio entry without env references cannot fail")
}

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

pub(crate) fn supports_project_directory(id: &str) -> bool {
    matches!(
        id,
        "codex" | "copilot-vscode" | "gemini" | "qwen" | "kimi" | "opencode" | "kilo"
    )
}

pub(crate) fn project_directory(entry: &mut Value, id: &str, context: &Context) {
    if supports_project_directory(id) {
        entry["cwd"] = json!(context.root);
    }
}

pub(crate) fn launch_command(context: &Context, scope: Scope) -> Result<&str> {
    if let Some(command) = &context.launch_command {
        return Ok(command);
    }
    if scope == Scope::Project {
        return Ok(&context.product);
    }
    context
        .program
        .to_str()
        .ok_or_else(|| Error::invalid("Executable path is not Unicode"))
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

/// Agents whose tool approvals setup writes: Codex in its server entry, Claude
/// Code as `permissions.allow` rules in a separate settings file, and Hub in
/// the definition it publishes.
pub(crate) const APPROVALS: &[&str] = &[HUB.id, "claude", "codex"];

/// Codex asks before every tool except those approved here. The entry names
/// every offered tool; remembered tools left the catalog unapproved and stay
/// listed as `prompt`, which grants nothing and lets a later setup keep them
/// unapproved if they return.
pub(crate) fn codex_approvals(
    entry: &mut Value,
    tools: &[Tool],
    approved: &[String],
    remembered: &[String],
) {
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
        .chain(
            remembered
                .iter()
                .map(|name| (name.clone(), json!({"approval_mode":"prompt"}))),
        )
        .collect::<serde_json::Map<_, _>>()
        .into();
}

/// Claude Code's settings file for permission rules. Project rules go in the
/// personal, uncommitted local settings, like the absolute launch path.
pub(crate) fn claude_settings(context: &Context, scope: Scope) -> PathBuf {
    match scope {
        Scope::Project => context.root.join(".claude/settings.local.json"),
        Scope::User => crate::claude::UserConfigDir::resolve(
            &context.home,
            context.agent_homes.get("claude").map(PathBuf::as_path),
        )
        .unwrap_or_else(|_| crate::claude::UserConfigDir::Home(context.home.clone()))
        .settings_dir()
        .join("settings.json"),
    }
}

/// Claude Code's permission rule for one tool of this product's server.
#[must_use]
pub fn claude_rule(product: &str, tool: &str) -> String {
    format!("mcp__{product}__{tool}")
}
