//! The `cli` block of a version-2 project: binaries under test, fixtures,
//! environment isolation, goal locations, redactions and suite defaults.
//!
//! A project opts into command-line testing by declaring this block. Every
//! field is optional, so `cli: {}` selects the defaults. Configuration-free
//! connects still work with an explicit executable path.

use crate::error::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The parsed `cli` block.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CliConfig {
    #[serde(default)]
    pub(crate) binaries: BTreeMap<String, Binary>,
    #[serde(default)]
    pub(crate) fixtures: BTreeMap<String, FixtureSpec>,
    #[serde(default)]
    pub(crate) environment: EnvironmentSpec,
    #[serde(default)]
    pub(crate) terminal: super::capture::Profile,
    /// Goal locations for projects that do not set `goals.paths`.
    pub(crate) goals: Option<Vec<String>>,
    /// Project placeholders: `[NAME]` → regular expression.
    #[serde(default)]
    pub(crate) redact: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) suite: SuiteSpec,
}

/// The project's `goals` block: where its goals live, for every target, and
/// the argument values they share.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GoalsConfig {
    paths: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) args: BTreeMap<String, String>,
}

/// The JSON schema of the `goals` block.
pub(crate) fn goals_schema() -> Value {
    object(json!({"paths":goal_paths(),"args":env()}), &[])
}

fn goal_paths() -> Value {
    json!({"type":"array","minItems":1,"maxItems":64,"items":text()})
}

fn decode_goals(value: &Value) -> Result<GoalsConfig> {
    let goals: GoalsConfig = serde_json::from_value(value.clone())
        .map_err(|error| Error::new("CONFIG_INVALID", format!("Invalid goals block: {error}")))?;
    if let Some(name) = goals
        .args
        .keys()
        .find(|name| !crate::goal::arguments::valid_name(name))
    {
        return Err(invalid(
            "/goals/args".into(),
            format!("`{name}` is not an argument name; use letters, digits, `-` and `_`"),
        ));
    }
    Ok(goals)
}

/// A binary under test: built by an explicit command, then recorded by path,
/// digest and version.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binary {
    /// Path relative to the application root, or a bare name when
    /// `path_lookup` is true.
    pub(crate) path: String,
    pub(crate) build: Option<SetupCommand>,
    /// Arguments that print the version, such as `[--version]`.
    pub(crate) version: Option<Vec<String>>,
    #[serde(default)]
    pub(crate) path_lookup: bool,
}

/// A command run with exact argv, used for builds and fixture setup.
#[derive(Clone, Debug, Deserialize, serde::Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetupCommand {
    pub(crate) command: Vec<String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default = "default_setup_timeout")]
    pub(crate) timeout_ms: u64,
}

fn default_setup_timeout() -> u64 {
    600_000
}

/// A fixture: a static tree, inline files and setup commands, optionally
/// extending another fixture; or a worker-scoped service.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FixtureSpec {
    pub(crate) tree: Option<String>,
    #[serde(default)]
    pub(crate) files: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) setup: Vec<SetupCommand>,
    pub(crate) extends: Option<String>,
    #[serde(default)]
    pub(crate) params: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    pub(crate) service: Option<ServiceSpec>,
}

/// A worker-scoped service with an ephemeral port.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ServiceSpec {
    /// Exact argv; `{port}` is replaced by the allocated port.
    pub(crate) command: Vec<String>,
    /// The variable goals receive the service URL in.
    pub(crate) env_var: String,
    /// URL template; defaults to `http://127.0.0.1:{port}`.
    pub(crate) url: Option<String>,
    #[serde(default = "default_ready_timeout")]
    pub(crate) ready_timeout_ms: u64,
}

fn default_ready_timeout() -> u64 {
    30_000
}

/// How a goal's HOME starts.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HomeMode {
    /// An empty, writable HOME inside the run root.
    #[default]
    Seeded,
    /// HOME names a path that does not exist.
    Strict,
}

/// The isolation tier.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IsolationMode {
    /// The write guard where the host provides one, otherwise environment
    /// isolation; the result reports which applied.
    #[default]
    Auto,
    /// Environment isolation only: run root, allowlisted environment and a
    /// process group.
    Environment,
    /// Require the write guard; refuse where it is unavailable.
    Guard,
    /// Run inside a container.
    Container,
}

/// Environment and isolation settings shared by every goal of the project.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvironmentSpec {
    #[serde(default)]
    pub(crate) env: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) inherit_env: Vec<String>,
    #[serde(default)]
    pub(crate) home: HomeMode,
    #[serde(default)]
    pub(crate) isolation: IsolationMode,
    /// Extra writable paths outside the run root, relative to the
    /// application root or absolute.
    #[serde(default)]
    pub(crate) writable: Vec<String>,
    #[serde(default)]
    pub(crate) network: NetworkSpec,
    pub(crate) container: Option<ContainerSpec>,
}

/// Hosts reachable through the Testrun proxy while the guard denies network.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NetworkSpec {
    #[serde(default)]
    pub(crate) allow: Vec<String>,
}

/// The opt-in container tier.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContainerSpec {
    pub(crate) image: String,
    pub(crate) runtime: Option<String>,
}

/// Suite defaults that CLI flags and MCP arguments override.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SuiteSpec {
    pub(crate) retries: Option<u32>,
    pub(crate) jobs: Option<u32>,
    pub(crate) timeout_ms: Option<u64>,
    pub(crate) baseline: Option<String>,
    #[serde(default)]
    pub(crate) fail_on_flaky: bool,
    /// Days a failed run root is kept for inspection.
    pub(crate) keep_failed_days: Option<u32>,
}

/// A project with a `cli` or `goals` block, resolved against its application
/// root.
#[derive(Clone, Debug)]
pub(crate) struct CliProject {
    pub(crate) name: Option<String>,
    pub(crate) root: PathBuf,
    pub(crate) config: CliConfig,
    pub(crate) goals: GoalsConfig,
}

impl CliProject {
    /// A configuration-free project rooted at `root`.
    pub(crate) fn unconfigured(root: PathBuf) -> Self {
        Self {
            name: None,
            root,
            config: CliConfig::default(),
            goals: GoalsConfig::default(),
        }
    }
    /// Where the project's goals live.
    pub(crate) fn goal_paths(&self) -> Vec<String> {
        self.goals
            .paths
            .clone()
            .or_else(|| self.config.goals.clone())
            .unwrap_or_else(|| vec!["goals".to_owned()])
    }
    /// The project as JSON for results.
    pub(crate) fn describe(&self) -> Value {
        json!({"project":self.name,"applicationRoot":self.root})
    }
    /// The extra writable paths of `environment.writable`, made absolute.
    pub(crate) fn writable(&self) -> Vec<PathBuf> {
        self.config
            .environment
            .writable
            .iter()
            .map(|path| self.root.join(path))
            .collect()
    }
}

fn text() -> Value {
    json!({"type":"string","minLength":1,"maxLength":16384})
}
fn strings() -> Value {
    json!({"type":"array","maxItems":128,"items":text()})
}
fn env() -> Value {
    json!({"type":"object","maxProperties":128,"additionalProperties":{"type":"string","maxLength":16384}})
}
fn object(properties: Value, required: &[&str]) -> Value {
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}
fn setup() -> Value {
    object(
        json!({"command":{"type":"array","minItems":1,"maxItems":128,"items":{"type":"string","maxLength":16384}},"env":env(),"timeout_ms":{"type":"integer","minimum":1000,"maximum":3600000}}),
        &["command"],
    )
}

/// The JSON schema of the `cli` block. A local overlay accepts the same
/// shape without required fields.
pub(crate) fn schema(local: bool) -> Value {
    let required = |fields: &'static [&'static str]| if local { &[][..] } else { fields };
    let binary = object(
        json!({"path":text(),"build":setup(),"version":strings(),"path_lookup":{"type":"boolean"}}),
        required(&["path"]),
    );
    let service = object(
        json!({"command":{"type":"array","minItems":1,"maxItems":128,"items":text()},"env_var":text(),"url":text(),"ready_timeout_ms":{"type":"integer","minimum":100,"maximum":600000}}),
        required(&["command", "env_var"]),
    );
    let fixture = object(
        json!({"tree":text(),"files":{"type":"object","maxProperties":1024,"additionalProperties":{"type":"string","maxLength":1048576}},"setup":{"type":"array","maxItems":64,"items":setup()},"extends":text(),"params":env(),"env":env(),"service":service}),
        &[],
    );
    let environment = object(
        json!({"env":env(),"inherit_env":strings(),"home":{"enum":["seeded","strict"]},"isolation":{"enum":["auto","environment","guard","container"]},"writable":strings(),"network":object(json!({"allow":strings()}),&[]),"container":object(json!({"image":text(),"runtime":{"enum":["docker","podman"]}}),required(&["image"]))}),
        &[],
    );
    let suite = object(
        json!({"retries":{"type":"integer","minimum":0,"maximum":5},"jobs":{"type":"integer","minimum":1,"maximum":64},"timeout_ms":{"type":"integer","minimum":1000,"maximum":3600000},"baseline":text(),"fail_on_flaky":{"type":"boolean"},"keep_failed_days":{"type":"integer","minimum":0,"maximum":365}}),
        &[],
    );
    object(
        json!({
            "binaries":{"type":"object","maxProperties":32,"additionalProperties":binary},
            "fixtures":{"type":"object","maxProperties":256,"additionalProperties":fixture},
            "environment":environment,
            "terminal":super::capture::Profile::schema(),
            "goals":goal_paths(),
            "redact":{"type":"object","maxProperties":64,"additionalProperties":text()},
            "suite":suite,
        }),
        &[],
    )
}

/// Decodes and checks a `cli` block value.
pub(crate) fn decode(value: &Value) -> Result<CliConfig> {
    canonic_mcp_kit::schema::validate(&schema(false), value)
        .map_err(|error| Error::new("CONFIG_INVALID", error.message))?;
    let config: CliConfig = serde_json::from_value(value.clone())
        .map_err(|error| Error::new("CONFIG_INVALID", format!("Invalid cli block: {error}")))?;
    validate(&config)?;
    Ok(config)
}

fn invalid(pointer: String, message: impl Into<String>) -> Error {
    Error::new("CONFIG_INVALID", message).details(json!({"pointer":pointer}))
}

fn validate(config: &CliConfig) -> Result<()> {
    for (name, binary) in &config.binaries {
        if !crate::configuration::projects::name(name) {
            return Err(invalid(
                format!("/cli/binaries/{name}"),
                "Binary names use lowercase letters, digits and hyphens",
            ));
        }
        let bare = !binary.path.contains('/') && !binary.path.contains('\\');
        if bare && !binary.path_lookup {
            return Err(invalid(
                format!("/cli/binaries/{name}/path"),
                "A bare program name needs `path_lookup: true`; use a path relative to the application root to test a built binary",
            ));
        }
    }
    validate_fixtures(config)?;
    for name in config
        .environment
        .env
        .keys()
        .chain(&config.environment.inherit_env)
    {
        if !crate::configuration::variable(name) {
            return Err(invalid(
                "/cli/environment".into(),
                format!("`{name}` is not an environment variable name"),
            ));
        }
    }
    if config.environment.isolation == IsolationMode::Container
        && config.environment.container.is_none()
    {
        return Err(invalid(
            "/cli/environment/container".into(),
            "Container isolation needs `container.image`",
        ));
    }
    validate_redactions(config)
}

fn validate_fixtures(config: &CliConfig) -> Result<()> {
    for (name, fixture) in &config.fixtures {
        let pointer = format!("/cli/fixtures/{name}");
        if !crate::configuration::projects::name(name) {
            return Err(invalid(
                pointer,
                "Fixture names use lowercase letters, digits and hyphens",
            ));
        }
        for path in fixture.files.keys() {
            if !crate::goal::syntax::safe_relative_path(path) {
                return Err(invalid(
                    format!("{pointer}/files"),
                    format!(
                        "Inline fixture file `{path}` must be a relative path inside the run root"
                    ),
                ));
            }
        }
        if let Some(parent) = &fixture.extends
            && !config.fixtures.contains_key(parent)
        {
            return Err(invalid(
                format!("{pointer}/extends"),
                format!("Fixture `{parent}` is not declared"),
            ));
        }
        if let Some(service) = &fixture.service {
            if !crate::configuration::variable(&service.env_var) {
                return Err(invalid(
                    format!("{pointer}/service/env_var"),
                    "Use an environment variable name",
                ));
            }
            if fixture.tree.is_some()
                || !fixture.files.is_empty()
                || !fixture.setup.is_empty()
                || fixture.extends.is_some()
            {
                return Err(invalid(
                    pointer,
                    "A service fixture declares only `service`, `params` and `env`",
                ));
            }
        }
    }
    for name in config.fixtures.keys() {
        let mut seen = vec![name.as_str()];
        let mut next = config.fixtures[name].extends.as_deref();
        while let Some(parent) = next {
            if seen.contains(&parent) {
                return Err(invalid(
                    format!("/cli/fixtures/{name}/extends"),
                    "Fixture `extends` forms a cycle",
                ));
            }
            seen.push(parent);
            next = config
                .fixtures
                .get(parent)
                .and_then(|f| f.extends.as_deref());
        }
    }
    Ok(())
}

fn validate_redactions(config: &CliConfig) -> Result<()> {
    for (placeholder, pattern) in &config.redact {
        let inner = placeholder
            .strip_prefix('[')
            .and_then(|p| p.strip_suffix(']'));
        if !inner.is_some_and(|name| {
            !name.is_empty()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b == b'_' || b.is_ascii_digit())
        }) {
            return Err(invalid(
                "/cli/redact".into(),
                format!("Placeholder `{placeholder}` must look like `[NAME]` in capitals"),
            ));
        }
        if crate::snapshot::BUILT_IN.contains(&placeholder.as_str()) {
            return Err(invalid(
                "/cli/redact".into(),
                format!("`{placeholder}` is a built-in placeholder"),
            ));
        }
        regex::Regex::new(pattern).map_err(|error| {
            invalid(
                "/cli/redact".into(),
                format!("Invalid pattern for `{placeholder}`: {error}"),
            )
        })?;
    }
    Ok(())
}

/// The blocks that make a project one for a program target.
pub(crate) const PROGRAMS: &[&str] = &["cli"];
/// The blocks that make a project one for suites.
pub(crate) const SUITES: &[&str] = &["cli", "goals"];

/// Loads the CLI project for `root`: the named project, or the only project
/// with one of `blocks`. Returns a configuration-free project when the
/// configuration declares none.
pub(crate) fn load(
    root: &Path,
    config: Option<&Path>,
    project: Option<&str>,
    blocks: &[&str],
) -> Result<CliProject> {
    if !root.is_absolute() {
        return Err(Error::invalid("Use an absolute project directory"));
    }
    let name = match project {
        Some(name) => name.to_owned(),
        None => {
            let loaded = match crate::configuration::load_at(root, config) {
                Ok(loaded) => loaded,
                // Only a missing default file lists candidates.
                Err(error)
                    if config.is_none()
                        && error
                            .details
                            .as_ref()
                            .is_some_and(|details| details.get("candidates").is_some()) =>
                {
                    return Ok(CliProject::unconfigured(root.to_owned()));
                }
                Err(error) => return Err(error),
            };
            let candidates: Vec<String> = loaded.value["projects"]
                .as_object()
                .into_iter()
                .flatten()
                .filter(|(_, project)| blocks.iter().any(|block| project.get(block).is_some()))
                .map(|(name, _)| name.clone())
                .collect();
            match candidates.as_slice() {
                [] => return Ok(CliProject::unconfigured(root.to_owned())),
                [only] => only.clone(),
                _ => {
                    return Err(Error::new(
                        "PROJECT_REQUIRED",
                        format!(
                            "Several projects declare a {} block; select one with project",
                            blocks.join(" or ")
                        ),
                    )
                    .details(json!({"projects":candidates})));
                }
            }
        }
    };
    let selected = crate::configuration::projects::select_at(root, config, &name)?;
    let (cli, goals) = (&selected.project.cli, &selected.project.goals);
    if cli.is_none() && goals.is_none() {
        return Err(Error::new(
            "CLI_NOT_CONFIGURED",
            "The selected project has no cli or goals block; add `cli: {}` to test command-line programs",
        ));
    }
    let at = |error| crate::configuration::projects::argument(error, &name);
    let config = cli.as_ref().map(decode).transpose().map_err(at)?;
    let goals = goals.as_ref().map(decode_goals).transpose().map_err(at)?;
    Ok(CliProject {
        config: config.unwrap_or_default(),
        goals: goals.unwrap_or_default(),
        root: selected.root,
        name: Some(name),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_defaults_and_full_blocks() {
        let config = decode(&json!({})).unwrap();
        assert_eq!(config.environment.isolation, IsolationMode::Auto);
        let config = decode(&json!({
            "binaries":{"acme":{"path":"target/debug/acme","build":{"command":["cargo","build"]},"version":["--version"]}},
            "fixtures":{"base":{"files":{"a.txt":"a\n"}},"repo":{"extends":"base","setup":[{"command":["git","init"]}],"params":{"branch":"main"}},
                        "api":{"service":{"command":["acme-mock","--port","{port}"],"env_var":"ACME_API_URL"}}},
            "environment":{"home":"strict","isolation":"guard","network":{"allow":["example.com"]}},
            "redact":{"[VERSION]":"\\d+\\.\\d+\\.\\d+"}
        }))
        .unwrap();
        assert_eq!(config.fixtures["repo"].extends.as_deref(), Some("base"));
        assert_eq!(config.environment.home, HomeMode::Strict);
    }

    /// Goals belong to the project, not to its CLI settings; a path set in
    /// the `cli` block still counts when `goals` names none.
    #[test]
    fn goals_are_a_project_setting() {
        let dir = tempfile::tempdir().unwrap();
        let load_with = |blocks: &str| {
            std::fs::write(
                dir.path().join("testrun.yml"),
                format!("version: 2\nprojects:\n  acme:\n    root: .\n    kind: web\n{blocks}"),
            )
            .unwrap();
            load(dir.path(), None, None, SUITES)
        };
        let project = load_with("    goals:\n      args:\n        url: http://a\n").unwrap();
        assert_eq!(project.name.as_deref(), Some("acme"));
        assert_eq!(project.goal_paths(), ["goals"]);
        assert_eq!(project.goals.args["url"], "http://a");
        let cli = "    cli:\n      goals: [README.md]\n";
        assert_eq!(load_with(cli).unwrap().goal_paths(), ["README.md"]);
        let both = format!("{cli}    goals:\n      paths: [qa]\n");
        assert_eq!(load_with(&both).unwrap().goal_paths(), ["qa"]);
        let error = load_with("    goals:\n      args:\n        a b: x\n").unwrap_err();
        assert_eq!(error.code, "CONFIG_INVALID", "{error}");
        // One machine's values stay in its own file.
        std::fs::write(
            dir.path().join("testrun.local.yml"),
            "version: 2\nprojects:\n  acme:\n    goals:\n      args:\n        url: http://mine\n",
        )
        .unwrap();
        let shared = "    goals:\n      args:\n        url: http://a\n        team: core\n";
        let project = load_with(shared).unwrap();
        assert_eq!(project.goals.args["url"], "http://mine");
        assert_eq!(project.goals.args["team"], "core");
    }

    /// Goals added to a web project leave program targets on the project
    /// with a `cli` block.
    #[test]
    fn programs_ignore_projects_that_only_have_goals() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("testrun.yml"),
            "version: 2\nprojects:\n  tool:\n    root: .\n    kind: cli\n    cli: {}\n  web:\n    root: .\n    kind: web\n    goals: {}\n",
        )
        .unwrap();
        let project = load(dir.path(), None, None, PROGRAMS).unwrap();
        assert_eq!(project.name.as_deref(), Some("tool"));
        let error = load(dir.path(), None, None, SUITES).unwrap_err();
        assert_eq!(error.code, "PROJECT_REQUIRED");
    }

    #[test]
    fn refuses_unsafe_or_inconsistent_blocks() {
        for (value, needle) in [
            (json!({"binaries":{"acme":{"path":"acme"}}}), "path_lookup"),
            (
                json!({"fixtures":{"a":{"extends":"b"},"b":{"extends":"a"}}}),
                "cycle",
            ),
            (
                json!({"fixtures":{"a":{"files":{"../x":"y"}}}}),
                "inside the run root",
            ),
            (json!({"redact":{"[CWD]":"x"}}), "built-in"),
            (json!({"redact":{"VERSION":"x"}}), "[NAME]"),
            (
                json!({"environment":{"isolation":"container"}}),
                "container.image",
            ),
            (json!({"unknown":1}), ""),
        ] {
            let error = decode(&value).unwrap_err();
            assert_eq!(error.code, "CONFIG_INVALID");
            assert!(error.message.contains(needle), "{}", error.message);
        }
        assert!(decode(&json!({"binaries":{"git":{"path":"git","path_lookup":true}}})).is_ok());
    }
}
