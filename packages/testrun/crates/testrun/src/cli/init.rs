//! Human project onboarding; structured/piped use is explicitly noninteractive.
use crate::{
    configuration::{onboarding as model, projects},
    error::{Error, Result},
};
use canonic_tui_kit::{picker::Choice, runtime::prompts};
use clap::Args;
use serde_json::json;
use std::{
    io::{self, IsTerminal},
    path::PathBuf,
};

#[derive(Args)]
pub(super) struct Options {
    /// Configuration root to inspect; defaults to this directory.
    #[arg(long, default_value = ".")]
    root: PathBuf,
    /// Create this configuration file instead of testrun.yml in the root.
    #[arg(long)]
    config: Option<PathBuf>,
    /// Inspect these application directories only; repeat to select several.
    #[arg(long = "path")]
    paths: Vec<PathBuf>,
    /// Project kind for explicit paths; custom namespaced identifiers are accepted.
    #[arg(long, requires = "paths")]
    kind: Option<String>,
    /// Platforms for explicit paths; repeat for several. No platform limits apply.
    #[arg(long = "platform", requires = "paths")]
    platforms: Vec<String>,
    /// Return a discovery and configuration proposal without writing files.
    #[arg(long)]
    dry_run: bool,
    /// Create the reviewed/detected configuration without terminal questions.
    #[arg(long)]
    yes: bool,
}
pub(super) fn run(options: Options, machine: bool) -> Result<()> {
    let root = options
        .root
        .canonicalize()
        .map_err(|_| Error::new("CONFIG_PATH", "Configuration root is unavailable"))?;
    let config = super::config_path(options.config)?;
    let config = config.as_deref();
    if !options.dry_run {
        if options.paths.is_empty() && config.is_none() {
            if let Some(loaded) = crate::configuration::optional(&root, None)? {
                crate::configuration::check(&loaded)?;
                if machine {
                    return super::presentation::print_result(
                        json!({"state":"unchanged","location":loaded.describe()}),
                        true,
                        "Project",
                    );
                }
                return super::presentation::line("Project already configured.");
            }
        } else {
            model::available(&root, config)?;
        }
    }
    let mut discovery = model::discover(&root, &options.paths)?;
    for candidate in &mut discovery.candidates {
        if let Some(kind) = &options.kind {
            candidate.set_kind(kind.clone());
        }
        if !options.platforms.is_empty() {
            candidate.platforms = options.platforms.clone();
        }
    }
    if options.dry_run {
        return super::presentation::print_result(
            model::api::review(&discovery, &discovery.candidates, config)?,
            machine,
            "Testrun project discovery",
        );
    }
    let interactive = !machine && io::stdin().is_terminal() && io::stdout().is_terminal();
    if options.yes {
        if discovery.truncated {
            return Err(Error::new(
                "DISCOVERY_LIMIT",
                "Discovery was incomplete; select explicit --path values or review interactively",
            ));
        }
        if discovery.candidates.is_empty() {
            return Err(Error::new(
                "PROJECT_SELECTION_REQUIRED",
                "No app detected. Use --path to select one, or connect directly without configuration.",
            ));
        }
    } else {
        if !interactive {
            return Err(Error::new(
                "INIT_CONFIRMATION_REQUIRED",
                "Use testrun init --dry-run --json to inspect; create with --yes or run in a terminal",
            ));
        }
        if discovery.candidates.is_empty() && !discovery.truncated && discovery.warnings.is_empty()
        {
            return super::presentation::line(
                "No app detected. Connect directly or use init --path to select an app.",
            );
        }
        if discovery.truncated
            || discovery.candidates.len() != 1
            || discovery.candidates[0].kind == "custom"
        {
            discovery.candidates = select(&discovery)?;
        }
    }
    let review = model::api::review(&discovery, &discovery.candidates, config)?;
    if !options.yes {
        show_plan(&review)?;
        let choice = prompt(prompts::choose(
            "Create Testrun project configuration?",
            vec!["Cancel".into(), "Create reviewed configuration".into()],
            Some(0),
        ))?;
        if choice != Some(1) {
            return Err(cancelled());
        }
    }
    let mut result = model::publish_at(&root, config, &review["configuration"])?;
    if !machine {
        if options.yes {
            for warning in &discovery.warnings {
                super::presentation::line(&format!("Warning · {warning:?}"))?;
            }
        }
        return super::presentation::line("Created project configuration.");
    }
    result["warnings"] = json!(discovery.warnings);
    super::presentation::print_result(result, machine, "Testrun initialized")
}
fn show_plan(review: &serde_json::Value) -> Result<()> {
    use std::io::Write;
    let mut lines = vec![String::from("Testrun project configuration")];
    for (name, project) in review["configuration"]["projects"].as_object().unwrap() {
        let profiles = project["profiles"].as_object().unwrap();
        let summary = profiles
            .iter()
            .map(|(profile, spec)| format!("{profile} ({})", spec["target_kind"].as_str().unwrap()))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{name} · {} · {}  {summary}",
            project["root"], project["kind"]
        ));
        for spec in profiles.values() {
            if let Some(build) = spec.get("build") {
                lines.push(format!("    {} build · {build}", spec["platform"]));
            }
        }
    }
    for warning in review["warnings"].as_array().unwrap() {
        lines.push(format!("Warning · {warning}"));
    }
    if review["truncated"] == true {
        lines.push("Scan incomplete. Only selected projects will be included.".into());
    }
    let writes = &review["writes"];
    lines.push(format!(
        "Create {} and ignore {} in {}.",
        writes[0]["path"], writes[1]["entry"], writes[1]["path"]
    ));
    let summary = prompts::setup::review(&lines.join("\n"));
    write!(io::stdout().lock(), "{summary}").map_err(super::presentation::output_error)
}
fn prompt<T>(result: io::Result<T>) -> Result<T> {
    result.map_err(|error|Error::new("HOST_IO","Project wizard could not display its prompt").details(json!({"cause":error.to_string(),"nextAction":"Use --dry-run --json, then explicit --path/--kind/--platform and --yes"})))
}
fn cancelled() -> Error {
    Error::new(
        "INIT_CANCELLED",
        "Project initialization cancelled; configuration was not created",
    )
}
fn text(title: &str, default: &str) -> Result<String> {
    let mut value = default.to_owned();
    if prompt(prompts::read(
        title,
        &mut value,
        false,
        256,
        &mut |_| Ok(()),
    ))? != prompts::Answer::Submitted
    {
        return Err(cancelled());
    }
    Ok(value)
}
fn select(discovery: &model::Discovery) -> Result<Vec<model::Candidate>> {
    let mut choices: Vec<_> = discovery
        .candidates
        .iter()
        .map(|candidate| {
            let mut choice = Choice::new(&candidate.path, &candidate.path);
            choice.detail = format!("{} · {}", candidate.kind, candidate.evidence.join(", "));
            choice
        })
        .collect();
    choices.push(Choice::new("@manual", "Add a project manually"));
    let marked: Vec<_> = discovery
        .candidates
        .iter()
        .map(|c| c.path.as_str())
        .collect();
    let ids = prompt(prompts::choose_many(
        "Select application projects",
        "Include marked projects in this configuration.",
        choices,
        &marked,
        1,
        "continue",
    ))?
    .ok_or_else(cancelled)?;
    let mut selected = Vec::new();
    for id in ids {
        let mut candidate = if id == "@manual" {
            let path = text(
                "Application directory relative to the configuration root",
                ".",
            )?;
            model::discover(&discovery.root, &[PathBuf::from(path)])?
                .candidates
                .into_iter()
                .next()
                .ok_or_else(|| Error::invalid("Application could not be inspected"))?
        } else {
            discovery
                .candidates
                .iter()
                .find(|candidate| candidate.path == id)
                .cloned()
                .ok_or_else(|| Error::invalid("Unknown project selection"))?
        };
        if id != "@manual" && candidate.kind != "custom" && !candidate.platforms.is_empty() {
            selected.push(candidate);
            continue;
        }
        let mut kinds: Vec<_> = projects::CORE_KINDS
            .iter()
            .map(|kind| Choice::new(*kind, *kind))
            .collect();
        if !projects::CORE_KINDS.contains(&candidate.kind.as_str()) {
            kinds.push(Choice::new(&candidate.kind, &candidate.kind));
        }
        kinds.push(Choice::new("@custom", "Another project kind"));
        let kind = prompt(prompts::choose_choices(
            &format!("Project kind: {}", candidate.path),
            "Choose the framework or workflow.",
            kinds,
            Some(&candidate.kind),
        ))?
        .ok_or_else(cancelled)?;
        candidate.set_kind(if kind == "@custom" {
            text("Project kind identifier", "custom")?
        } else {
            kind
        });
        let choices = ["web", "ios", "android", "macos", "windows", "linux"]
            .into_iter()
            .map(|p| Choice::new(p, p))
            .chain([Choice::new("@custom", "Another platform")])
            .collect();
        let marked: Vec<_> = candidate.platforms.iter().map(String::as_str).collect();
        let platforms = prompt(prompts::choose_many(
            &format!("Platforms: {}", candidate.path),
            "Choose starter profiles. You can add profiles, builds and drivers later.",
            choices,
            &marked,
            0,
            "skip profiles",
        ))?
        .ok_or_else(cancelled)?;
        candidate.platforms = platforms
            .into_iter()
            .map(|platform| {
                if platform == "@custom" {
                    text("Platform identifier", "custom")
                } else {
                    Ok(platform)
                }
            })
            .collect::<Result<_>>()?;
        selected.push(candidate);
    }
    Ok(selected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[test]
    fn onboarding_cli_supports_review_and_unattended_modes_without_creating_on_inspection() {
        for args in [
            vec!["testrun", "init"],
            vec!["testrun", "init", "--dry-run", "--json"],
            vec![
                "testrun",
                "init",
                "--path",
                "apps/web",
                "--kind",
                "vue",
                "--platform",
                "web",
                "--yes",
            ],
        ] {
            assert!(crate::cli::CommandLine::try_parse_from(args).is_ok());
        }
        assert!(
            crate::cli::CommandLine::try_parse_from(["testrun", "init", "--kind", "react"])
                .is_err()
        );
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().into(),
            config: None,
            paths: vec![],
            kind: None,
            platforms: vec![],
            dry_run: false,
            yes: false,
        };
        assert_eq!(
            run(options, true).err().unwrap().code,
            "INIT_CONFIRMATION_REQUIRED"
        );
        assert!(!root.path().join("testrun.yml").exists());
    }
    #[test]
    fn configuration_consuming_commands_accept_a_config_file() {
        for args in [
            vec![
                "testrun",
                "init",
                "--config",
                ".config/testrun.yml",
                "--dry-run",
            ],
            vec!["testrun", "config", "show", "--config", "qa/acme.yml"],
            vec!["testrun", "config", "--config", "qa/acme.yml", "init"],
            vec![
                "testrun",
                "build",
                "start",
                "acme",
                "--config",
                "qa/acme.yml",
            ],
            vec!["testrun", "project", "list", "--config", "qa/acme.yml"],
            vec![
                "testrun",
                "project",
                "status",
                "dev",
                "--config",
                "qa/acme.yml",
            ],
        ] {
            assert!(
                crate::cli::CommandLine::try_parse_from(&args).is_ok(),
                "{args:?}"
            );
        }
        assert!(
            crate::cli::CommandLine::try_parse_from([
                "testrun", "build", "start", "--inline", "{}", "--config", "acme.yml"
            ])
            .is_err()
        );
        let resolved = crate::cli::config_path(Some("qa/acme.yml".into()))
            .unwrap()
            .unwrap();
        assert_eq!(
            resolved,
            std::env::current_dir().unwrap().join("qa/acme.yml")
        );
    }
    #[test]
    fn init_dry_run_reviews_the_selected_destination_without_writing() {
        let root = tempfile::tempdir().unwrap();
        let options = Options {
            root: root.path().into(),
            config: Some(root.path().join(".config/testrun.yml")),
            paths: vec![],
            kind: None,
            platforms: vec![],
            dry_run: true,
            yes: false,
        };
        run(options, true).unwrap();
        assert!(!root.path().join(".config").exists());
        assert!(!root.path().join(".gitignore").exists());
    }
}
