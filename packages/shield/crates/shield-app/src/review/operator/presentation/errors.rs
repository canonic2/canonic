//! Operator recovery guidance: a few lines for people, and the cause and every
//! recovery step for JSON errors beside their existing code and message.
use crate::{
    cli::{
        Cli, PublicCommand,
        public::{
            History, HistoryCommand, Pack, PackCommand, Request, RequestCommand, Rule, RuleCommand,
            SuggestionCommand,
        },
    },
    review::Error,
};
use std::io::{self, IsTerminal, Write};

/// What failed, why and how to recover. Humans see a few lines of it; JSON
/// errors carry the cause and every recovery step.
struct Report {
    heading: String,
    message: &'static str,
    context: Vec<(String, String)>,
    help: Vec<String>,
    /// The underlying reason explains this failure better than `message`.
    detailed: bool,
    details: String,
}
impl Report {
    fn new(heading: &str, message: &'static str, help: &[&str]) -> Self {
        Self {
            heading: heading.into(),
            message,
            context: vec![],
            help: help.iter().map(|s| (*s).into()).collect(),
            detailed: false,
            details: String::new(),
        }
    }
    /// A report whose cause line is the underlying reason.
    fn detailed(heading: &str, message: &'static str, help: &[&str]) -> Self {
        Self {
            detailed: true,
            ..Self::new(heading, message, help)
        }
    }
    fn field(&mut self, key: &str, value: impl Into<String>) {
        self.context.push((key.into(), value.into()));
    }
    fn context(&self, key: &str) -> Option<&str> {
        self.context
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }
    /// The one-line cause: the classification's explanation, or the
    /// underlying reason when it says more.
    fn cause(&self) -> String {
        let mut cause = if self.detailed && !self.details.is_empty() {
            let mut chars = self.details.chars();
            chars.next().map_or_else(String::new, |first| {
                format!(
                    "{}{}.",
                    first.to_uppercase(),
                    chars.as_str().trim_end_matches('.')
                )
            })
        } else {
            self.message.to_owned()
        };
        if let Some(file) = self.context("File") {
            cause = format!(
                "{} Check {file}.",
                cause.trim_end_matches('.').to_owned() + "."
            );
        }
        cause
    }
}
fn report(command: &PublicCommand, error: &Error) -> Report {
    if let Some(mismatch) = error.engine_mismatch() {
        let mut report = Report::detailed(
            "A pack needs another Shield version",
            "Shield cannot apply the project's policy files until it runs a version the pack accepts.",
            &[],
        );
        report.details = mismatch.error.to_string();
        report.help.push(format!("{}.", mismatch.recovery()));
        return report;
    }
    if let Some(refusal) = error.pack_format() {
        let mut report = Report::new(
            "The project's packs need re-adding",
            "Shield cannot load packs saved before pack format 2; agent requests ask until they are re-added.",
            &[],
        );
        report
            .help
            .push(format!("{}.", crate::policy::PACK_FORMAT_RECOVERY));
        report.details = refusal.to_string();
        return report;
    }
    let mut result = classify(command, error);
    result.details = match error {
        Error::Cancelled => String::new(),
        Error::Invalid(reason) => (*reason).into(),
        Error::Io(error) => error.to_string(),
        other => other.to_string(),
    };
    result
}
/// The cause and recovery steps that JSON errors carry beside their code and message.
pub(in crate::review::operator) fn recovery(
    command: &PublicCommand,
    error: &Error,
) -> serde_json::Value {
    let report = report(command, error);
    serde_json::json!({"details":report.cause(),"recovery":report.help})
}
fn invalid_policy_files(problem: &str) -> Report {
    let mut report = Report::detailed(
        "The policy files are invalid",
        "Shield cannot apply the project's policy files; agent requests ask until they are fixed.",
        &["Resolve the reported policy file problem, then run shield doctor and retry."],
    );
    report.field("Problem", problem);
    report
}

#[expect(
    clippy::too_many_lines,
    reason = "one table maps every public command's errors to a report"
)]
fn classify(command: &PublicCommand, error: &Error) -> Report {
    match error {
        Error::Cancelled => Report::new("Cancelled", "The pending change was not confirmed.", &[]),
        Error::Invalid(reason) | Error::HookOwnership(reason) => invalid(command, reason),
        Error::McpAliasConflict { .. } => Report::detailed(
            "MCP server conflict",
            "Shield cannot replace this MCP server.",
            &[
                "Restore an edited Shield entry, rename a different server, or remove only an obsolete entry. Then retry shield setup.",
            ],
        ),
        Error::McpBinding { problem, .. } => Report::detailed(
            "MCP server entry",
            "Shield cannot use this MCP server's entry.",
            &[problem.recovery()],
        ),
        Error::McpConfiguration { .. } => Report::detailed(
            "MCP configuration is unreadable",
            "Shield could not read one of the agent's MCP configuration files.",
            &[crate::failure_cause::OUTSIDE_SANDBOX],
        ),
        Error::CommandCoverage { .. } | Error::Superseded { .. } | Error::RuleLayer { .. } => {
            invalid(command, &error.to_string())
        }
        Error::WebReviewOffered => Report::new(
            "Site save review already offered",
            "This domain's save review was already offered in this session.",
            &["Continue following active policy without repeating the save offer."],
        ),
        Error::RegistryRevoked {
            source_identity,
            pack,
            version,
            digest,
        } => revoked(source_identity, pack, version, digest),
        Error::Ambiguous { .. } => ambiguous(command),
        // Only agent connections receive this; the terminal is the operator.
        Error::Missing | Error::AgentNotConnected => missing(command),
        Error::ProjectMissing { .. } => Report::detailed(
            "The selected project folder was not found",
            "Shield has no project to open at this path.",
            &["Correct --project, or run the command inside an existing project."],
        ),
        Error::CacheUnavailable => Report::new(
            "Compiled policy folder is unusable",
            "Shield compiles the policy files into a private folder and could not use it.",
            &[
                "Run shield doctor to find the cause, then retry.",
                "To use another folder, run shield mcp setup --cache-dir with an absolute path.",
            ],
        ),
        Error::PolicyFiles(cause) => invalid_policy_files(&cause.to_string()),
        Error::PolicyFileConflict(_) | Error::PolicyRule { .. } => {
            invalid_policy_files(&error.to_string())
        }
        Error::Locked
            if matches!(
                command,
                PublicCommand::History(History {
                    command: HistoryCommand::List { .. } | HistoryCommand::Show { .. }
                }) | PublicCommand::Suggestion(SuggestionCommand::List { .. })
            ) =>
        {
            Report::new(
                "Request history is busy",
                "Other Shield processes are using it, so nothing was read. Its entries are intact.",
                &["Retry the command."],
            )
        }
        Error::Locked => Report::new(
            "Another Shield operation is writing",
            "The project state is locked by its current writer.",
            &["Wait for that operation to finish, then retry."],
        ),
        Error::StaleSetup => Report::new(
            "The interrupted setup is out of date",
            "The saved changes no longer match this project.",
            &["Review cancellation with shield mcp setup --pending cancel, then run shield setup."],
        ),
        Error::StaleSnapshot if matches!(command, PublicCommand::Setup { .. }) => Report::new(
            "The project changed during setup",
            "The saved settings or policy changed.",
            &[
                "Run shield setup in a terminal to review the current settings or cancel an interrupted setup.",
            ],
        ),
        Error::StaleSnapshot => Report::new(
            "The project changed during this operation",
            "The request's policy revision is no longer current.",
            &["Inspect shield status, then retry and review the current policy."],
        ),
        Error::StateRecreated => Report::new(
            "This project's Shield state was recreated",
            "The folder's review state was deleted and created again while this command ran.",
            &["Retry the command."],
        ),
        Error::RequiredPack { pack, dependents } => required_pack(pack, dependents),
        Error::Update(_) => Report::detailed(
            "Shield update failed",
            "The release check or installation could not finish.",
            &["Check the installer message and run shield --version before retrying."],
        ),
        Error::RegistryRead(_) => Report::detailed(
            "Registry download failed",
            "Shield could not retrieve the required registry resource.",
            &["Check the connection, source address and published resource, then retry."],
        ),
        Error::UnsupportedReleases(pack) => unsupported_releases(pack),
        Error::StateCorrupt { path } => corrupt_state(path),
        Error::StateFormat { path, observed } => state_format(path, observed),
        // Only the agent's MCP group approval refuses this way.
        Error::Grouped { reason, .. } => Report::new(
            "The requests cannot be approved together",
            reason,
            &["Nothing was approved."],
        ),
        Error::ApprovalFormTooLong { .. } => Report::detailed(
            "The approval form is too long",
            "Nothing was approved.",
            &[
                "Use the suggested request_approve arguments; review the remaining requests separately.",
            ],
        ),
        Error::Dependency(error) => dependency(error),
        Error::Policy(error) => policy(error),
        Error::Io(error) => io_report(error),
        Error::ApprovalRequired => Report::new(
            "Operator approval is required",
            "An inspection or proposal cannot write this change to the policy files.",
            &["Review the pending proposal with shield policy review in an operator terminal."],
        ),
        Error::EnforcementDisabled => Report::new(
            "Shield enforcement is disabled",
            "Session modes have no effect while enforcement is disabled, so no launch token was issued.",
            &["Run shield enable, then create the token again."],
        ),
        Error::PageItemTooLarge(_) => Report::detailed(
            "Item exceeds the transport limit",
            "Read the item alone with the named tool.",
            &[],
        ),
        Error::InvalidCursor => {
            Report::new("Invalid cursor", "Restart the list without a cursor.", &[])
        }
        Error::CandidateUnavailable => Report::new(
            "Inspection result is no longer available",
            "The retained diagnostic handle cannot be used for this query.",
            &["Run the inspection again to obtain current results."],
        ),
        Error::Overloaded => Report::new(
            "Shield's connection capacity is full",
            "This connection cannot retain more inspection work.",
            &["Finish outstanding work or reconnect, then retry."],
        ),
        Error::Capacity {
            kind,
            pending,
            retained,
            limit,
        } => capacity(*kind, *pending, *retained, *limit),
    }
}

fn ambiguous(command: &PublicCommand) -> Report {
    if matches!(command, PublicCommand::Setup { .. }) {
        Report::detailed(
            "Choose the agent to set up",
            "Shield detected several supported agents.",
            &[
                "Run shield setup with --agent and one of the listed IDs. Repeat --agent to select several.",
            ],
        )
    } else {
        Report::detailed(
            "The pack reference is ambiguous",
            "Several packs match this reference.",
            &["Retry with one of the listed references."],
        )
    }
}

fn state_format(path: &std::path::Path, observed: &str) -> Report {
    let mut report = Report::new(
        "Shield cannot read this checkpoint format",
        "This CLI supports schemas 1 and 2 and retained historical formats.",
        &[
            "Keep the checkpoint unchanged; do not delete it or re-enroll the project.",
            "Use a Shield version that supports this format.",
        ],
    );
    report.field("Checkpoint", path.display().to_string());
    report.field("Observed schema", observed.to_owned());
    report
}

fn required_pack(pack: &str, dependents: &[String]) -> Report {
    let name = |id: &str| super::pack_name(&serde_json::Value::String(id.to_owned()));
    let mut report = Report::new(
        &format!(
            "{} is still required by {}",
            name(pack),
            dependents
                .iter()
                .map(|id| name(id))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "Removing it would break that dependency.",
        &["Remove or change the packs that depend on it first; see shield pack list."],
    );
    report.field("Pack", pack.to_owned());
    report.field("Required by", dependents.join(", "));
    report
}

fn revoked(source: &str, pack: &str, version: &str, digest: &str) -> Report {
    let mut report = Report::new(
        "A policy artifact is revoked",
        "Signed registry metadata revoked this exact artifact; affected policy cannot run.",
        &[
            "Use shield pack list to identify the selection, then update or remove the affected pack.",
            "The policy remains available for inspection and repair; its review is still recorded.",
        ],
    );
    report.field("Source", source.to_owned());
    report.field("Pack", format!("{pack}@{version}"));
    report.field("Artifact SHA-256", digest.to_owned());
    report
}

fn corrupt_state(path: &std::path::Path) -> Report {
    let mut report = Report::new(
        "Corrupt review state",
        "The checkpoint could not be decoded as a valid review state.",
        &["Preserve the checkpoint for recovery; do not delete it or re-enroll the project."],
    );
    report.field("Checkpoint", path.display().to_string());
    report
}

fn dependency(error: &canonic_registry_kit::resolution::Error) -> Report {
    match error {
        canonic_registry_kit::resolution::Error::Limit => Report::new(
            "Dependency resolution reached its limit",
            "The dependency graph exceeds the bounded resolver's capacity.",
            &["Reduce the requested dependency closure or choose a simpler release selection."],
        ),
        canonic_registry_kit::resolution::Error::Unenrolled(source) => {
            let mut r = Report::new(
                &format!(
                    "A dependency needs registry {}, which is not enrolled",
                    super::short(&serde_json::Value::String(source.clone()))
                ),
                "This release depends on a pack from a registry this project has not added.",
                &["Add that registry with shield registry add, then retry."],
            );
            r.field("Source identity", source.clone());
            r
        }
        _ => Report::detailed(
            "Pack dependencies could not be resolved",
            "No complete selection can be installed under the requested versions and enrolled sources.",
            &[
                "Check versions with shield pack info and shield pack list, then retry.",
                "Resolve version conflicts or enroll the required source, then retry.",
            ],
        ),
    }
}

fn policy(error: &crate::policy::Error) -> Report {
    match error {
        crate::policy::Error::Interrupted => Report::new(
            "Operation interrupted",
            "Shield did not produce a completed result.",
            &["Retry when the operation can finish."],
        ),
        crate::policy::Error::Limit => Report::new(
            "A resource limit was reached",
            "The supplied policy or request exceeds a supported bound.",
            &["Reduce the input size or complexity, then retry."],
        ),
        // A registry or proposed pack, not the project's saved policy.
        crate::policy::Error::Engine { required, .. } => {
            let mut report = Report::detailed(
                "The pack needs another Shield version",
                "This Shield cannot use the pack.",
                &[],
            );
            report.help.push(format!(
                "Install a Shield that satisfies {required}, or choose a pack release that supports this Shield."
            ));
            report
        }
        // A full or unwritable cache folder, not a policy mistake.
        crate::policy::Error::Contract(
            crate::review::integrations::project_sources::UNSAVED_PACK,
        ) => Report::new(
            "Shield could not save a pack",
            "The pack could not be written to your user cache folder, so nothing changed.",
            &[
                "Check that your home or configured cache folder exists, is writable and has free space, then retry.",
            ],
        ),
        _ => Report::detailed(
            "Policy needs correction",
            "The supplied policy does not satisfy Shield's structured v1 contract.",
            &[
                "Inspect the policy's rule, setting and requirement fields.",
                "Validate the corrected files before confirming the change.",
            ],
        ),
    }
}

fn capacity(
    kind: crate::review::CapacityKind,
    pending: usize,
    retained: usize,
    limit: usize,
) -> Report {
    use crate::review::CapacityKind;
    let mut r = match kind {
        CapacityKind::ReadRequests | CapacityKind::RunRequests => Report::new(
            &format!("Too many open {}s", kind.noun()),
            "Pending and approved requests that have not expired count toward this bound.",
            &[],
        ),
        CapacityKind::RetainedProposals => Report::new(
            "Retained policy proposal storage is full",
            "It cannot be cleared yet, so new proposals cannot be saved.",
            &[],
        ),
        CapacityKind::Proposals => Report::new(
            &format!("Too many {}s are waiting", kind.noun()),
            "Shield retains a bounded number of these until they are reviewed.",
            &[],
        ),
    };
    if let Some(route) = kind.operator_route() {
        r.help
            .push(format!("Run {route} to review them, then retry."));
    }
    r.field("Pending", pending.to_string());
    r.field("Retained", retained.to_string());
    r.field("Limit", limit.to_string());
    r
}
fn unsupported_releases(pack: &str) -> Report {
    let mut r = Report::new(
        &format!(
            "{} has no release for Shield {}",
            super::pack_name(&serde_json::Value::String(pack.into())),
            env!("CARGO_PKG_VERSION")
        ),
        "Every release this request allows needs a different Shield version or policy format.",
        &["Update Shield, or request another release, then retry."],
    );
    r.field("Pack", pack);
    r
}
fn invalid(command: &PublicCommand, reason: &str) -> Report {
    if reason.contains("interactive TUI") {
        return Report::new(
            "The terminal cannot host this interaction",
            "Interactive prompts require terminal stdin/stdout and cursor control.",
            &["Run the command in a cursor-capable terminal without redirecting stdin/stdout."],
        );
    }
    if reason.contains("operator terminal") || reason.contains("JSON is read-only") {
        return Report::new(
            "Interactive confirmation is required",
            "Policy-changing commands need confirmation from the operator.",
            &[
                "Run the command in an interactive terminal without --json.",
                "Use --json for inspection; it cannot confirm a change.",
            ],
        );
    }
    if reason.contains("no enrolled project") {
        return Report::new(
            "Shield is not initialized here",
            "No enrolled project was found for the selected directory.",
            &[
                "Run shield setup in the intended project.",
                "To use another enrolled project, select it with --project PATH.",
            ],
        );
    }
    if reason.contains("unowned") || reason.contains("manually changed") {
        let mut r = Report::new(
            "Existing Shield configuration needs review",
            "An existing entry does not match the recorded or generated Shield configuration. Mismatched entries are not overwritten.",
            &[
                "Inspect the indicated file and resolve the conflicting entry.",
                retry(command),
            ],
        );
        let files = if reason.contains("Codex") && reason.contains("MCP") {
            ".codex/config.toml"
        } else if reason.contains("MCP") {
            ".mcp.json"
        } else {
            ".claude/settings.local.json, .codex/hooks.json"
        };
        r.field("File", files);
        return r;
    }
    if reason.contains("project already initialized") {
        return Report::new(
            "This project is already initialized",
            "Agent changes use the existing enrollment rather than reinitializing policy.",
            &["Run shield mcp setup to configure agents."],
        );
    }
    if reason.contains("changed during")
        || reason.contains("changed after")
        || reason.contains("repair plan changed")
    {
        return Report::new(
            "Configuration changed during review",
            "The captured files or state no longer match this operation's review.",
            &[
                "Inspect the current files and shield doctor, then repeat the review.",
                "Run shield setup to resume a confirmed partial setup.",
            ],
        );
    }
    invalid_source(reason)
}
fn invalid_source(reason: &str) -> Report {
    if reason.contains("alias already enrolled") {
        return Report::new(
            "This registry alias is already registered",
            "Each alias names one registry in its scope.",
            &["Choose another alias, or remove the existing one with shield registry remove."],
        );
    }
    if reason.contains("signature")
        || reason.contains("signing")
        || reason.contains("rollback")
        || reason.contains("different bytes")
        || reason.contains("digest mismatch")
        || reason.contains("unsigned")
    {
        return Report::detailed(
            "Registry verification failed",
            "The release or catalog could not be accepted under its source and integrity binding.",
            &[
                "Check the registry's published release metadata, then retry.",
                "Retry after correcting the source registration or publication.",
            ],
        );
    }
    if reason.contains("registry") || reason.contains("catalog") {
        return Report::detailed(
            "Registry input needs correction",
            "The registry address, metadata or response does not meet Shield's requirements.",
            &[
                "Check the registry with shield registry list; see shield registry --help for input.",
                "Use shield registry --help for supported registration input.",
            ],
        );
    }
    if reason.contains("linked")
        || reason.contains("cannot be links")
        || reason.contains("escapes project")
    {
        return Report::detailed(
            "Configuration path is not permitted",
            "Shield requires contained regular configuration files, with valid ownership.",
            &["Use a regular file inside the project instead of a link or outside path."],
        );
    }
    if reason.contains("configuration") || reason.contains("config") || reason.contains("artifact")
    {
        return Report::detailed(
            "Project configuration needs correction",
            "Shield could not use the supplied configuration or retained artifact.",
            &[
                "Correct the selected config.yml or its artifacts, then review with shield policy review.",
                "Correct the policy files; the next request uses them once they are valid.",
            ],
        );
    }
    Report::detailed(
        "The command could not finish",
        "Shield rejected the supplied input or current state.",
        &["Correct the input described above, then retry; see the command's --help."],
    )
}
fn retry(command: &PublicCommand) -> &'static str {
    if matches!(command, PublicCommand::Init { .. }) {
        "Retry shield init after resolving the conflict."
    } else {
        "Retry the setup or command after resolving the conflict."
    }
}
fn missing(command: &PublicCommand) -> Report {
    let first = |items: &[String]| items.first().cloned();
    let (heading, message, help, reference) = match command {
        PublicCommand::Request(Request {
            command:
                RequestCommand::Approve { requests }
                | RequestCommand::Deny { requests }
                | RequestCommand::Show { requests },
        }) => (
            "Request is not available",
            "The request may have been used, closed when its agent session ended, or belong to another project.",
            "Run shield request list and select a current request; request a fresh attempt when needed.",
            first(requests),
        ),
        PublicCommand::History(History {
            command: HistoryCommand::Show { entries, .. },
        }) => (
            "History entry is not available",
            "This entry is not retained in the selected project's history.",
            "Run shield history list to select an available entry.",
            first(entries),
        ),
        PublicCommand::Rule(Rule {
            command: RuleCommand::Edit { id, .. },
        }) => (
            "Rule was not found",
            "No current project rule has this identifier.",
            "Run shield rule list to select the exact rule identifier.",
            Some(id.clone()),
        ),
        PublicCommand::Rule(Rule {
            command: RuleCommand::Remove { ids, .. },
        }) => (
            "Rule was not found",
            "No current project rule has this identifier.",
            "Run shield rule list to select the exact rule identifier.",
            first(ids),
        ),
        PublicCommand::Pack(Pack {
            command: PackCommand::Remove { references, .. } | PackCommand::Show { references },
        }) => (
            "Installed pack was not found",
            "No retained selection matches this reference.",
            "Run shield pack list to select a current pack reference.",
            first(references),
        ),
        PublicCommand::Pack(Pack {
            command: PackCommand::Update { references },
        }) if !references.is_empty() => (
            "Installed pack was not found",
            "No retained selection matches this reference.",
            "Run shield pack list to select a current pack reference.",
            first(references),
        ),
        PublicCommand::Pack(Pack {
            command: PackCommand::Configure { reference, .. },
        }) => (
            "Installed pack was not found",
            "No retained selection matches this reference.",
            "Run shield pack list to select a current pack reference.",
            Some(reference.clone()),
        ),
        PublicCommand::Pack(Pack {
            command: PackCommand::Add { references, .. },
        }) => (
            "Permission pack was not found",
            "No available release matches this reference in the selected source.",
            "Use shield pack search to find the publisher/name and source, then retry.",
            first(references),
        ),
        PublicCommand::Pack(Pack {
            command: PackCommand::Info { reference, .. },
        }) => (
            "Permission pack was not found",
            "No available release matches this reference in the selected source.",
            "Use shield pack search to find the publisher/name and source, then retry.",
            Some(reference.clone()),
        ),
        _ => (
            "Requested object is not available",
            "Shield could not locate the object needed for this operation.",
            "Inspect the current project and the command's --help, then retry.",
            None,
        ),
    };
    let mut r = Report::new(heading, message, &[help]);
    if let Some(reference) = reference {
        r.field("Reference", reference);
    }
    r
}
fn io_report(error: &io::Error) -> Report {
    if error.to_string().contains("cursor position") || error.to_string().contains("cursor report")
    {
        return Report::new(
            "The terminal did not provide a usable cursor position",
            "Shield cannot safely anchor its interactive prompt.",
            &["Retry in a terminal that supports cursor position reports."],
        );
    }
    if error.to_string().contains("window too small") {
        return Report::new(
            "The terminal is too small",
            "There is not enough visible space for this interaction.",
            &["Enlarge the terminal and retry."],
        );
    }
    match error.kind() {
        io::ErrorKind::PermissionDenied if crate::failure_cause::sandboxed(error) => {
            Report::detailed(
                "Shield could not access a file",
                "The operating system did not permit it, as in a sandboxed command.",
                &[crate::failure_cause::OUTSIDE_SANDBOX],
            )
        }
        io::ErrorKind::PermissionDenied => Report::detailed(
            "Shield could not access a file",
            "The current user lacks the required filesystem access.",
            &[
                "Check ownership and permissions of the project and its cache, then retry.",
                "Use the intended user account and retry; inspect the original I/O details.",
            ],
        ),
        io::ErrorKind::NotFound => Report::detailed(
            "A required file or directory is missing",
            "Shield could not open a path needed by this operation.",
            &[
                "Check the selected project; shield doctor reports what needs repair.",
                "Use shield doctor in an enrolled project to identify repair needs.",
            ],
        ),
        _ => Report::detailed(
            "An input/output operation failed",
            "Shield could not complete the required I/O.",
            &["Check the terminal, project and cache, then retry."],
        ),
    }
}
/// Prints a human error to stderr: what failed, why, and one way to fix it.
pub(in crate::review::operator) fn print(input: &Cli, error: &Error) {
    let report = report(&input.command, error);
    let mut stderr = io::stderr().lock();
    let styled = stderr.is_terminal()
        && std::env::var_os("NO_COLOR").is_none()
        && std::env::var("TERM").is_ok_and(|v| !v.is_empty() && v != "dumb");
    let _ =
        stderr.write_all(compact(&report, matches!(error, Error::Cancelled), styled).as_bytes());
}
/// At most four lines: the failure and the value it concerns, the cause and
/// one recovery step.
fn compact(report: &Report, cancelled: bool, styled: bool) -> String {
    use std::fmt::Write;
    let clean = |s: &str| super::label(&serde_json::Value::String(s.into()));
    if cancelled {
        return "Cancelled; nothing changed.\n".into();
    }
    let prefix = if styled {
        canonic_tui_kit::output::Role::Error
            .paint(canonic_tui_kit::runtime::profile::detect(), "Error:")
    } else {
        "Error:".to_owned()
    };
    let mut output = format!("{prefix} {}", clean(&report.heading));
    if let Some(reference) = report.context("Reference") {
        let _ = write!(output, ": {}", clean(reference));
    }
    let _ = writeln!(output, "\n{}", clean(&report.cause()));
    if let Some(help) = report.help.first() {
        let _ = writeln!(output, "{}", clean(help));
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    fn init() -> PublicCommand {
        PublicCommand::Init {
            agents: vec![],
            no_setup: false,
            no_baseline: false,
            baseline: false,
        }
    }
    fn pack(command: PackCommand) -> PublicCommand {
        PublicCommand::Pack(Pack { command })
    }
    fn approve(request: &str) -> PublicCommand {
        PublicCommand::Request(Request {
            command: RequestCommand::Approve {
                requests: vec![request.into()],
            },
        })
    }
    #[test]
    fn stale_pending_review_points_to_cancellation_and_fresh_setup() {
        use clap::Parser;
        let cli = Cli::try_parse_from(["shield", "mcp", "setup", "--pending", "review"]).unwrap();
        let output = compact(&report(&cli.command, &Error::StaleSetup), false, false);
        assert!(
            output.contains("shield mcp setup --pending cancel"),
            "{output}"
        );
        assert!(output.contains("then run shield setup"), "{output}");
        let cli = Cli::try_parse_from(["shield", "setup", "--json"]).unwrap();
        let guidance = recovery(&cli.command, &Error::StaleSnapshot);
        assert!(
            guidance["recovery"][0]
                .as_str()
                .unwrap()
                .contains("in a terminal")
        );
        let changed = compact(&report(&init(), &Error::StaleSnapshot), false, false);
        assert!(!changed.contains("--pending cancel"));
    }

    #[test]
    fn mcp_connections_conflict_points_to_the_server_instead_of_policy() {
        let error = Error::McpAliasConflict {
            alias: "acme".into(),
            path: ".mcp.json",
            fields: Vec::new(),
            declared: None,
        };
        let output = compact(&report(&init(), &error), false, false);
        assert!(output.contains("acme") && output.contains(".mcp.json"));
        assert!(output.contains("rename") && !output.contains("config.yml"));
        assert!(!output.contains("Project configuration needs correction"));
        assert!(
            recovery(&init(), &error)["details"]
                .as_str()
                .unwrap()
                .contains(".mcp.json")
        );
    }

    #[test]
    fn terminal_prerequisites_explain_recovery_without_plain_input() {
        let command = init();
        let output = compact(
            &report(
                &command,
                &Error::Invalid(
                    "interactive TUI requires terminal stdin/stdout and a cursor-capable TERM",
                ),
            ),
            false,
            false,
        );
        assert!(output.contains("cursor-capable terminal"), "{output}");
        assert!(output.contains("without redirecting"), "{output}");
        let output = compact(
            &io_report(&io::Error::other("The cursor position could not be read")),
            false,
            false,
        );
        assert!(
            output.contains("supports cursor position reports"),
            "{output}"
        );
    }
    #[test]
    fn configuration_conflict_has_file_context_and_no_unrelated_registry_route() {
        let command = init();
        let output = compact(
            &report(
                &command,
                &Error::Invalid("Shield hook group is unowned or manually changed"),
            ),
            false,
            false,
        );
        assert!(output.contains("Existing Shield configuration needs review"));
        assert!(output.contains(".claude/settings.local.json"));
        assert!(!output.contains("registry connection"));
        assert!(!output.contains("--no-baseline"));
        assert!(!output.contains("invalid review input or state"));
    }
    #[test]
    fn setup_policy_failure_keeps_the_named_file_and_cause_in_terminal_and_json() {
        let error = Error::PolicyFiles(Box::new(Error::PolicyRule {
            file: ".shield/personal.yml".into(),
            layer: "local",
            rule: Some("acme-personal".into()),
            pack: None,
            source: Box::new(crate::policy::Error::Contract(
                "trust_execution requires bounded operands",
            )),
        }));
        let output = compact(&report(&init(), &error), false, false);
        let recovery = recovery(&init(), &error).to_string();
        for output in [output, recovery] {
            for expected in [
                ".shield/personal.yml",
                "local",
                "acme-personal",
                "trust_execution requires bounded operands",
            ] {
                assert!(output.contains(expected), "{expected}: {output}");
            }
        }
    }
    #[test]
    fn missing_request_uses_approval_recovery_and_escapes_untrusted_reference() {
        let command = approve("request-\u{1b}[2J\u{202e}");
        let output = compact(&report(&command, &Error::Missing), false, false);
        assert!(output.contains("shield request list"));
        assert!(!output.contains("shield pack list"));
        assert!(!output.contains('\u{1b}'));
        assert!(!output.contains('\u{202e}'));
    }
    #[test]
    fn configuring_a_missing_pack_points_to_the_installed_packs() {
        let command = pack(PackCommand::Configure {
            reference: "acme/unknown".into(),
            set: vec![],
            unset: vec![],
            overrides: vec![],
            clear: vec![],
            local: false,
        });
        let output = compact(&report(&command, &Error::Missing), false, false);
        assert!(
            output.starts_with("Error: Installed pack was not found: acme/unknown\n"),
            "{output}"
        );
        assert!(output.contains("Run shield pack list"), "{output}");
    }
    #[test]
    fn failed_policy_validation_is_not_reported_as_a_registry_connection_failure() {
        let command = init();
        let output = compact(
            &report(
                &command,
                &Error::Policy(crate::policy::Error::Contract("invalid requirement")),
            ),
            false,
            false,
        );
        assert!(output.contains("Policy needs correction"));
        assert!(output.contains("invalid requirement"));
        assert!(!output.contains("registry connection"));
    }
    #[test]
    fn pack_for_another_shield_version_names_versions_and_recovery() {
        let engine = || crate::policy::Error::Engine {
            pack: "acme/tools".into(),
            required: ">9999.0.0".into(),
            running: "0.1.0".into(),
            newer: true,
        };
        // The saved policy files: restart the outdated process or install.
        // A registry or proposed pack: only installing helps.
        for (error, restart) in [
            (Error::PolicyFiles(Box::new(Error::Policy(engine()))), true),
            (Error::Policy(engine()), false),
        ] {
            let output = compact(&report(&init(), &error), false, false);
            assert!(output.lines().count() <= 4, "{output}");
            assert!(
                output.contains(
                    "Pack acme/tools requires Shield >9999.0.0, newer than the running Shield 0.1.0."
                ),
                "{output}"
            );
            assert_eq!(
                output.contains("Restart or reconnect the Shield MCP server"),
                restart,
                "{output}"
            );
            assert!(
                output.contains("install a Shield that satisfies >9999.0.0")
                    || output.contains("Install a Shield that satisfies >9999.0.0"),
                "{output}"
            );
            assert!(!output.contains("Fix the named file"), "{output}");
            assert!(!output.contains("Policy needs correction"), "{output}");
        }
    }
    #[test]
    fn ambiguous_references_list_bounded_alternatives() {
        let command = pack(PackCommand::Remove {
            references: vec!["test".into()],
            local: false,
        });
        let names: Vec<String> = (0..10).map(|i| format!("acme-{i}/acme/test")).collect();
        let error = Error::ambiguous("installed reference is ambiguous", names);
        let output = compact(&report(&command, &error), false, false);
        assert!(output.lines().count() <= 4, "{output}");
        assert!(
            output.contains("acme-0/acme/test, acme-1/acme/test"),
            "{output}"
        );
        assert!(output.contains("acme-7/acme/test and 2 more"), "{output}");
        assert!(!output.contains("acme-8/acme/test"), "{output}");
    }
    #[test]
    fn history_errors_name_the_missing_project_and_busy_readers() {
        use clap::Parser;
        let list = Cli::try_parse_from(["shield", "history", "list"])
            .unwrap()
            .command;
        let folder = assert_fs::TempDir::new().unwrap();
        let gone = folder.path().join("removed");
        let error = crate::review::selected_folder(&gone).unwrap_err();
        assert_eq!(error.code(), "project-not-found");
        let output = compact(&report(&list, &error), false, false);
        assert!(output.contains(gone.to_str().unwrap()), "{output}");
        assert!(output.contains("does not exist"), "{output}");
        assert!(output.contains("--project"), "{output}");
        assert!(!output.contains("doctor"), "{output}");
        let suggestions = Cli::try_parse_from(["shield", "suggestion", "list"])
            .unwrap()
            .command;
        for command in [&list, &suggestions] {
            let busy = compact(&report(command, &Error::Locked), false, false);
            assert!(busy.contains("Request history is busy"), "{busy}");
            assert!(busy.contains("Retry"), "{busy}");
        }
    }

    #[test]
    fn every_classification_fits_the_four_line_budget() {
        let commands = [
            PublicCommand::Status(crate::cli::public::InspectionArgs::default()),
            pack(PackCommand::Add {
                references: vec!["acme/git".into()],
                set: vec![],
                defaults: false,
                local: false,
            }),
            approve("run-1"),
        ];
        let mut errors = classified_errors();
        let full = Error::Capacity {
            kind: crate::review::CapacityKind::RetainedProposals,
            pending: 0,
            retained: 1024,
            limit: 1024,
        };
        let retained = compact(&report(&commands[0], &full), false, false);
        assert!(!retained.contains("retry"), "{retained}");
        errors.insert(1, full);
        for command in &commands {
            for error in &errors {
                let output = compact(
                    &report(command, error),
                    matches!(error, Error::Cancelled),
                    false,
                );
                assert!(output.lines().count() <= 4, "{output}");
                assert!(
                    !output.contains("Code:") && !output.contains("Operation:"),
                    "{output}"
                );
            }
        }
        let pack = errors
            .iter()
            .find(|e| matches!(e, Error::RequiredPack { .. }))
            .unwrap();
        let required = compact(&report(&commands[0], pack), false, false);
        assert!(
            required.starts_with("Error: acme/git is still required by acme/workflow\n"),
            "{required}"
        );
    }

    /// One error of every classification family, with long and terminal variants.
    fn classified_errors() -> Vec<Error> {
        let reasons = [
            "operator terminal required; run this command interactively",
            "no enrolled project; run shield setup",
            "Shield MCP entry is unowned or manually changed",
            "project already initialized",
            "repair plan changed during review",
            "registry alias already enrolled",
            "registry catalog signature invalid",
            "invalid registry catalog",
            "linked integration configuration",
            "invalid project configuration",
            "something else entirely",
        ];
        let mut errors: Vec<Error> = reasons.iter().map(|r| Error::Invalid(r)).collect();
        errors.extend([
            Error::Cancelled,
            Error::Missing,
            Error::ProjectMissing {
                path: "/acme/worktrees/gone".into(),
            },
            Error::Locked,
            Error::StaleSnapshot,
            Error::CacheUnavailable,
            Error::RegistryRead("registry HTTPS acquisition failed".into()),
            Error::RequiredPack {
                pack: "0123456789abcdef/acme/git".into(),
                dependents: vec!["0123456789abcdef/acme/workflow".into()],
            },
            Error::Dependency(canonic_registry_kit::resolution::Error::Conflict),
            Error::Dependency(canonic_registry_kit::resolution::Error::Unenrolled(
                "0123456789abcdef".into(),
            )),
            Error::Policy(crate::policy::Error::Limit),
            Error::Io(io::Error::new(io::ErrorKind::NotFound, "acme.yml missing")),
            Error::UnsupportedReleases("0123456789abcdef/acme/git".into()),
            Error::Dependency(canonic_registry_kit::resolution::Error::Limit),
            Error::Policy(crate::policy::Error::Interrupted),
            Error::Policy(crate::policy::Error::Contract("invalid requirement")),
            Error::Policy(crate::policy::Error::Contract(
                crate::review::integrations::project_sources::UNSAVED_PACK,
            )),
            Error::Policy(crate::policy::Error::binding(
                "acme_paths",
                "value is not a list",
            )),
            Error::Policy(crate::policy::Error::DirectoryOptionConflict(
                "acme_root is declared by acme/git and acme/workflow".into(),
            )),
            Error::ApprovalRequired,
            Error::CandidateUnavailable,
            Error::InvalidCursor,
            Error::Overloaded,
            Error::Capacity {
                kind: crate::review::CapacityKind::RunRequests,
                pending: 64,
                retained: 64,
                limit: 64,
            },
            Error::ambiguous(
                "installed reference is ambiguous",
                (0..12).map(|i| format!("acme-{i}/acme/test")).collect(),
            ),
            Error::Invalid(
                "interactive TUI requires terminal stdin/stdout and a cursor-capable TERM",
            ),
            Error::Io(io::Error::other("The cursor position could not be read")),
            Error::Io(io::Error::other("no cursor report from the terminal")),
            Error::Io(io::Error::other("terminal window too small")),
            Error::Io(io::Error::new(io::ErrorKind::PermissionDenied, "acme.yml")),
        ]);
        errors.insert(
            0,
            Error::Capacity {
                kind: crate::review::CapacityKind::Proposals,
                pending: 128,
                retained: 300,
                limit: 128,
            },
        );
        errors
    }
}
