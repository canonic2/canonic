//! What the user decided about the commands a project's checkout hooks run.
//!
//! Each decision is kept under `~/.hub/`, named by a digest of exactly what the
//! user reviewed. Nothing in a project folder can grant it, the same command
//! carries it in every folder, and a changed command needs a new review.
//! `hooks.allow_commands` in the ignored `hub.local.yml` approves every command
//! instead.

use crate::{
    execution::hooks::Command,
    features::configuration::{
        self, Configuration,
        hooks::{Event, Hook},
        model::Sandbox,
    },
    integrations::{
        mcp_auth::{Home, Overrides},
        mcp_project,
    },
    interface::output::shell_quote,
    workspaces::{
        model::{Error, Result},
        project,
    },
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::{Path, PathBuf},
};

/// Where decisions are kept, relative to `~/.hub/`.
const RECORDS: &str = "state/hook-approvals";
/// Changes when a record would mean something else, so older ones aren't found.
const VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Decision {
    Approved,
    Declined,
}

fn store_error(error: &anyhow::Error) -> Error {
    Error::new(
        "hook_approval_store",
        format!("hook approvals under ~/.hub/ are unavailable: {error:#}"),
    )
}

fn home() -> Result<Home> {
    Home::locate(&Overrides::from_environment()).map_err(|error| store_error(&error))
}

/// The record of the decision on `command`: the program and its arguments, the
/// folder they start in and the sandbox that confines them. The hook's ID and
/// timeout change nothing about what runs, so they need no new review.
fn record(command: &Command, sandbox: Option<&Sandbox>) -> Result<PathBuf> {
    let digest = crate::execution::process::digest(&json!({
        "version": VERSION,
        "event": Event::AfterCheckout.name(),
        "command": command.argv,
        "cwd": command.cwd,
        "sandbox": sandbox,
    }))?;
    Ok(Path::new(RECORDS).join(format!("{digest}.json")))
}

/// The user's saved answer for `command`. One that doesn't parse counts as
/// none, so Hub asks again.
fn saved(command: &Command, sandbox: Option<&Sandbox>) -> Result<Option<Decision>> {
    let bytes = mcp_project::read_private(home()?.dir(), &record(command, sandbox)?)
        .map_err(|error| store_error(&error))?;
    Ok(bytes.and_then(|bytes| serde_json::from_slice(&bytes).ok()))
}

/// Whether `command` may run, or `None` before the user decided.
fn decision(config: &Configuration, command: &Command) -> Result<Option<Decision>> {
    if config.recipe.hooks.allow_commands {
        return Ok(Some(Decision::Approved));
    }
    saved(command, config.recipe.sandbox.as_ref())
}

/// The decision on a command that is about to run.
pub(super) fn decided(config: &Configuration, command: &Command) -> Result<Decision> {
    decision(config, command)?.ok_or_else(|| required(std::slice::from_ref(command)))
}

/// Whether saved answers decide what `project`'s checkout hooks run. A
/// configuration that cannot be read runs nothing.
#[cfg_attr(
    not(unix),
    expect(dead_code, reason = "only the Unix manager client checks this")
)]
pub(crate) fn applies(project: &Path) -> bool {
    configuration::load(project, &BTreeMap::new())
        .is_ok_and(|config| !config.recipe.hooks.allow_commands && !declared(&config).is_empty())
}

/// The commands `config`'s checkout hooks run.
pub(crate) fn declared(config: &Configuration) -> Vec<Command> {
    config
        .recipe
        .hooks
        .after_checkout
        .iter()
        .filter_map(|hook| Command::from_hook(&config.recipe, Event::AfterCheckout, hook, None))
        .collect()
}

/// How many of `config`'s command hooks aren't approved. Only checkout hooks
/// have a review; the others need `hooks.allow_commands`.
pub(crate) fn unapproved(config: &Configuration) -> usize {
    let hooks = &config.recipe.hooks;
    if hooks.allow_commands {
        return 0;
    }
    let others = hooks
        .events()
        .into_iter()
        .filter(|(event, _)| *event != Event::AfterCheckout)
        .flat_map(|(_, hooks)| hooks)
        .filter(|hook| matches!(hook, Hook::Command { .. }))
        .count();
    let checkout = declared(config)
        .iter()
        .filter(|command| !matches!(decision(config, command), Ok(Some(Decision::Approved))))
        .count();
    others + checkout
}

/// The arguments of the command that reviews every declared checkout hook
/// command.
pub(crate) const REVIEW: &str = "hook approve";

/// The step that reviews the checkout hook commands of the project holding
/// `state`, for the user only.
pub(crate) fn review_action(state: &Path) -> Value {
    asking(state, REVIEW)
}

/// The user's step that asks through the Hub command `arguments`.
fn asking(state: &Path, arguments: &str) -> Value {
    json!({"actor":"user","command":project::command(state, arguments)})
}

/// The refusal while the user hasn't decided on `commands`.
fn required(commands: &[Command]) -> Error {
    let ids: Vec<_> = commands.iter().map(|command| command.id.as_str()).collect();
    let mut error = Error::new(
        "hook_approval_required",
        format!(
            "The user hasn't approved or declined the commands these checkout hooks run: {}. Only the user can answer.",
            ids.join(", ")
        ),
    );
    let hooks: Vec<_> = commands
        .iter()
        .map(|command| {
            let mut hook = json!({"id":command.id,"command":command.argv});
            if let Some(cwd) = &command.cwd {
                hook["cwd"] = json!(cwd);
            }
            hook
        })
        .collect();
    error.context.insert("hooks".into(), json!(hooks));
    error
}

/// Checkout hook commands the user decides on together.
#[derive(Debug)]
pub(crate) struct Review {
    project: PathBuf,
    commands: Vec<Command>,
    sandbox: Option<Sandbox>,
    /// The arguments of the Hub command that asks about them in a terminal.
    asks: String,
}

impl Review {
    /// Everything `project`'s checkout hooks run, or `None` when they run
    /// nothing.
    pub(crate) fn declared(project: &Path, config: &Configuration) -> Option<Self> {
        Self::new(project, config, declared(config), REVIEW.into())
    }

    /// Those of `commands` the user hasn't decided on, or `None` when that
    /// leaves nothing to ask. `asks` is the command that asks in a terminal.
    pub(crate) fn undecided(
        project: &Path,
        config: &Configuration,
        commands: Vec<Command>,
        asks: String,
    ) -> Result<Option<Self>> {
        let mut undecided = Vec::new();
        for command in commands {
            // Workspaces of one project mostly share their commands.
            if !undecided.contains(&command) && decision(config, &command)?.is_none() {
                undecided.push(command);
            }
        }
        Ok(Self::new(project, config, undecided, asks))
    }

    fn new(
        project: &Path,
        config: &Configuration,
        commands: Vec<Command>,
        asks: String,
    ) -> Option<Self> {
        (!commands.is_empty()).then(|| Self {
            project: project.to_owned(),
            commands,
            sandbox: config.recipe.sandbox.clone(),
            asks,
        })
    }

    /// The saved answer: declined when any command is, and `None` while one has
    /// no answer.
    pub(crate) fn decided(&self) -> Result<Option<Decision>> {
        let mut decided = Decision::Approved;
        for command in &self.commands {
            match saved(command, self.sandbox.as_ref())? {
                Some(Decision::Approved) => {}
                Some(Decision::Declined) => decided = Decision::Declined,
                None => return Ok(None),
            }
        }
        Ok(Some(decided))
    }

    /// The error for a caller that cannot ask the user.
    pub(crate) fn refusal(&self) -> Error {
        let mut error = required(&self.commands);
        error
            .message
            .push_str(" Repeat the request once they have.");
        error
            .context
            .insert("next".into(), asking(&self.project, &self.asks));
        error
    }

    /// Everything the decision covers, for the person who makes it.
    pub(crate) fn text(&self) -> String {
        let words = |words: &[String]| {
            let words: Vec<_> = words.iter().map(|word| visible(word)).collect();
            words.join(" ")
        };
        let mut text = format!(
            "This project runs commands on your computer to set up a new checkout.\n\nProject  {}\n",
            visible(&self.project.to_string_lossy())
        );
        for command in &self.commands {
            let _ = write!(text, "\n  {}: {}", command.id, words(&command.argv));
            if let Some(cwd) = &command.cwd {
                let _ = write!(text, "  (in {})", visible(cwd));
            }
        }
        match &self.sandbox {
            None => text.push_str("\n\nNo sandbox limits where they can write."),
            Some(sandbox) => {
                text.push_str("\n\nThe project's sandbox limits where they can write.");
                if !sandbox.writable.is_empty() {
                    let _ = write!(text, " It adds: {}", words(&sandbox.writable));
                }
            }
        }
        text.push_str(
            "\n\nHub remembers your answer for these exact commands, in every project that uses them, and asks again when one changes.",
        );
        text
    }

    /// Saves the user's answer for every command in this review.
    pub(crate) fn save(&self, decision: Decision) -> Result<()> {
        let home = home()?;
        let bytes = serde_json::to_vec(&decision)?;
        home.private_dir(&home.dir().join(RECORDS))
            .map_err(|error| store_error(&error))?;
        for command in &self.commands {
            let record = record(command, self.sandbox.as_ref())?;
            mcp_project::publish(home.dir(), &record, &bytes, true)
                .map_err(|error| store_error(&error))?;
        }
        Ok(())
    }
}

/// `word` as the user can check it. One with characters that would hide or
/// reorder what they read is escaped in `$'…'`, where a backslash is escaped
/// too. Different words never look the same.
fn visible(word: &str) -> String {
    let hides = |character: char| {
        !matches!(character, '\'' | '"' | '\\') && character.escape_debug().len() > 1
    };
    if word.chars().any(hides) {
        format!(
            "$'{}'",
            word.chars()
                .flat_map(char::escape_debug)
                .collect::<String>()
        )
    } else {
        shell_quote(word)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::configuration::model::SandboxMode;

    #[test]
    fn a_review_shows_what_would_hide_or_look_the_same() {
        assert_eq!(visible(r"echo \$1"), r"'echo \$1'");
        assert_eq!(
            visible("rm\u{1b}[8m \u{202e}gnp.txt\r"),
            r"$'rm\u{1b}[8m \u{202e}gnp.txt\r'"
        );
        // A line break ends a shell comment, and these two characters don't.
        assert_eq!(visible("# check\nrm data"), r"$'# check\nrm data'");
        assert_eq!(visible(r"# check\nrm data"), r"'# check\nrm data'");
    }

    #[test]
    fn a_review_names_the_paths_a_sandbox_adds() {
        let review = |sandbox| Review {
            project: "/acme".into(),
            commands: vec![
                serde_json::from_value(
                    json!({"id":"install","command":["yarn","install"],"timeout_ms":1000}),
                )
                .unwrap(),
            ],
            sandbox,
            asks: REVIEW.into(),
        };
        let guarded = |writable: &[&str]| {
            Some(Sandbox {
                mode: SandboxMode::WriteGuard,
                writable: writable.iter().map(|path| (*path).to_owned()).collect(),
            })
        };
        let open = review(None).text();
        assert!(
            open.contains("No sandbox limits where they can write."),
            "{open}"
        );
        let default = review(guarded(&[])).text();
        assert!(!default.contains("It adds"), "{default}");
        let wider = review(guarded(&["/opt/acme", "/srv/acme cache"])).text();
        assert!(
            wider.contains("It adds: /opt/acme '/srv/acme cache'"),
            "{wider}"
        );
    }
}
