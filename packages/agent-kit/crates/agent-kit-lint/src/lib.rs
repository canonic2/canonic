//! Static analysis of project agent instructions, skills, rules and definitions (agent asset analysis).
//!
//! Coordinates discovery (the sole filesystem I/O adapter) with pure domain checks
//! for hygiene, frontmatter/TOML schema, local links/includes, and host size budgets.

pub use discover::normalize_path;
mod discover;
mod frontmatter;
mod gitignore;
mod hygiene;
mod limits;
mod links;

use canonic_agent_kit_core::HostIdentity;
use serde::Serialize;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// Finding severity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

/// Static-analysis finding category.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Size,
    Frontmatter,
    Links,
    Hygiene,
}

/// Coding-agent hosts with enforced or advisory instruction/asset limits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Host {
    Agy,
    Claude,
    Codex,
    Gemini,
}

impl Host {
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Agy => HostIdentity::AGY.id,
            Self::Claude => HostIdentity::CLAUDE.id,
            Self::Codex => HostIdentity::CODEX.id,
            Self::Gemini => HostIdentity::GEMINI.id,
        }
    }

    #[must_use]
    pub fn parse(id: &str) -> Option<Self> {
        [Self::Agy, Self::Claude, Self::Codex, Self::Gemini]
            .into_iter()
            .find(|host| host.id() == id)
    }

    /// Validate explicit `--agent` flags before filesystem traversal.
    ///
    /// # Errors
    /// Returns an error if a requested agent ID is unknown.
    pub fn parse_explicit(explicit: &[String]) -> std::result::Result<Vec<Self>, String> {
        let mut selected = BTreeSet::new();
        for raw in explicit {
            let Some(host) = Self::parse(raw) else {
                return Err(format!(
                    "unknown lint agent '{raw}'; supported agents: agy, claude, codex, gemini"
                ));
            };
            selected.insert(host);
        }
        Ok(selected.into_iter().collect())
    }

    /// Infer hosts from discovered assets when `--agent` is omitted.
    pub(crate) fn infer(assets: &[Asset]) -> Vec<Self> {
        let mut inferred = BTreeSet::new();
        for asset in assets {
            if let Some(host) = asset.host_hint {
                inferred.insert(host);
            }
            let name = asset.file_name();
            if matches!(name, "AGENTS.md" | "AGENTS.override.md")
                || asset.display_path.starts_with(".agents/")
                || asset.display_path.starts_with(".agent/")
            {
                inferred.insert(Self::Agy);
                inferred.insert(Self::Codex);
            }
        }
        if inferred.is_empty() {
            vec![Self::Agy, Self::Claude, Self::Codex]
        } else {
            inferred.into_iter().collect()
        }
    }
}

/// Classification of one discovered asset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AssetKind {
    Instruction,
    Rule,
    Skill,
    AgentMarkdown,
    AgentToml,
    BundleFile,
}

/// File content loaded during discovery so domain checks perform no filesystem I/O.
#[derive(Clone, Debug)]
pub(crate) enum Content {
    Text(String),
    Empty,
    TooLarge { bytes: u64 },
    InvalidUtf8,
    Unreadable,
    BinarySkipped,
}

/// One discovered asset ready for pure domain analysis.
#[derive(Clone, Debug)]
pub(crate) struct Asset {
    pub(crate) abs_path: PathBuf,
    pub(crate) display_path: String,
    pub(crate) bundle_rel_path: Option<String>,
    pub(crate) kind: AssetKind,
    pub(crate) scope_root: String,
    pub(crate) host_hint: Option<Host>,
    pub(crate) from_explicit_path: bool,
    pub(crate) content: Content,
}

impl Asset {
    #[must_use]
    pub(crate) fn file_name(&self) -> &str {
        self.abs_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
    }

    #[must_use]
    pub(crate) fn text(&self) -> Option<&str> {
        match &self.content {
            Content::Text(text) => Some(text.as_str()),
            _ => None,
        }
    }
}

/// One static-analysis finding reported by agent asset analysis.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub severity: Severity,
    pub category: Category,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<Host>,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub message: String,
}

/// Options controlling one agent asset analysis run.
#[derive(Clone, Debug, Default)]
pub struct Options {
    pub paths: Vec<PathBuf>,
    pub agents: Vec<String>,
    pub min_severity: Option<Severity>,
    pub strict: bool,
}

/// Summary counts in the agent asset analysis report.
#[derive(Clone, Debug, Serialize)]
pub struct Summary {
    pub files_scanned: usize,
    pub errors: usize,
    pub warnings: usize,
    pub truncated: bool,
}

/// Complete structured report for callers.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    pub root: String,
    pub agents: Vec<&'static str>,
    pub strict: bool,
    pub passed: bool,
    pub summary: Summary,
    pub findings: Vec<Finding>,
}

/// Run static analysis and return the typed [`Report`].
///
/// # Errors
/// Returns an error for an invalid host selection or a failed project scan.
pub fn analyze(project_root: &Path, options: &Options) -> Result<Report, String> {
    // Validate explicit agent IDs before scanning so invalid CLI/MCP arguments fail fast with exit 2.
    let explicit_hosts = if options.agents.is_empty() {
        None
    } else {
        Some(Host::parse_explicit(&options.agents)?)
    };
    let scan = discover::scan(project_root, &options.paths)?;
    let hosts = explicit_hosts.unwrap_or_else(|| Host::infer(&scan.assets));

    let mut findings = Vec::new();
    hygiene::check_discovery(&scan, &mut findings);
    let docs = frontmatter::check(&scan.assets, &mut findings);
    hygiene::check_duplicates(&scan.assets, &docs, &mut findings);

    let resolver =
        |from: &Path, target: &str, read_text: bool| scan.resolve_target(from, target, read_text);
    let expanded = links::check(&scan.assets, &docs, &resolver, &mut findings);
    limits::check(
        &scan.canonical_root,
        &scan.assets,
        &docs,
        &expanded,
        &hosts,
        &mut findings,
    );

    if let Some(min) = options.min_severity {
        findings.retain(|finding| finding.severity <= min);
    }
    findings.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.line.cmp(&b.line))
            .then_with(|| a.severity.cmp(&b.severity))
            .then_with(|| a.code.cmp(b.code))
    });

    let errors = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .count();
    let warnings = findings
        .iter()
        .filter(|f| f.severity == Severity::Warning)
        .count();
    let passed = errors == 0 && (!options.strict || warnings == 0);

    Ok(Report {
        root: discover::normalize_path(&scan.canonical_root),
        agents: hosts.iter().map(|h| h.id()).collect(),
        strict: options.strict,
        passed,
        summary: Summary {
            files_scanned: scan.assets.len(),
            errors,
            warnings,
            truncated: scan.truncated,
        },
        findings,
    })
}
