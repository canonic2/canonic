//! Explicit project lifecycle hooks and their static contracts.

use super::{Recipe, secrets};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Debug, Clone, Default, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Hooks {
    /// Opt in to command actions in the local project configuration.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_commands: bool,
    /// Ordered actions for a newly prepared managed checkout.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_checkout: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before_launch: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_ready: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_completion: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_stop: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before_remove: Vec<Hook>,
}

impl Hooks {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.allow_commands
            && self
                .events()
                .into_iter()
                .all(|(_, actions)| actions.is_empty())
    }

    #[must_use]
    pub fn events(&self) -> [(Event, &[Hook]); 6] {
        [
            (Event::AfterCheckout, &self.after_checkout),
            (Event::BeforeLaunch, &self.before_launch),
            (Event::AfterReady, &self.after_ready),
            (Event::AfterCompletion, &self.after_completion),
            (Event::AfterStop, &self.after_stop),
            (Event::BeforeRemove, &self.before_remove),
        ]
    }

    pub fn target_events(&self) -> impl Iterator<Item = (Event, &[Hook])> {
        self.events()
            .into_iter()
            .filter(|(event, _)| !matches!(event, Event::AfterCheckout | Event::BeforeRemove))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    AfterCheckout,
    BeforeLaunch,
    AfterReady,
    AfterCompletion,
    AfterStop,
    BeforeRemove,
}

impl Event {
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::AfterCheckout => "after_checkout",
            Self::BeforeLaunch => "before_launch",
            Self::AfterReady => "after_ready",
            Self::AfterCompletion => "after_completion",
            Self::AfterStop => "after_stop",
            Self::BeforeRemove => "before_remove",
        }
    }

    #[must_use]
    pub const fn max_timeout_ms(self) -> u32 {
        match self {
            Self::AfterCheckout | Self::BeforeLaunch | Self::AfterStop | Self::BeforeRemove => {
                900_000
            }
            Self::AfterReady | Self::AfterCompletion => 60_000,
        }
    }

    /// The deadline of a command that declares none. Checkout setup, such as
    /// installing dependencies, takes minutes on a busy machine.
    #[must_use]
    pub const fn default_timeout_ms(self) -> u32 {
        match self {
            Self::AfterCheckout => 300_000,
            _ => 10_000,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Hook {
    SecretsSync {
        id: String,
        target: String,
        file: String,
    },
    Command {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "String")]
        target: Option<String>,
        command: CommandSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(with = "u32", range(min = 1, max = 900_000))]
        timeout_ms: Option<u32>,
    },
}

#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema, PartialEq, Eq)]
#[serde(untagged)]
pub enum CommandSource {
    Argv(Vec<String>),
    Named(String),
}

impl CommandSource {
    #[must_use]
    pub fn resolve<'a>(&'a self, recipe: &'a Recipe) -> Option<(&'a [String], Option<&'a str>)> {
        match self {
            Self::Argv(argv) => Some((argv, None)),
            Self::Named(name) => recipe
                .commands
                .get(name)
                .filter(|command| {
                    command.compose.is_none()
                        && command.env.is_empty()
                        && command.inherit_env.is_empty()
                        && command.sandbox.is_none()
                        && command.depends_on.is_empty()
                        && command.requires.is_empty()
                        && !recipe.secrets.contains_key(name)
                        && command.command.iter().all(|arg| !arg.contains("${hub."))
                })
                .map(|command| {
                    (
                        command.command.as_slice(),
                        (command.cwd != ".").then_some(command.cwd.as_str()),
                    )
                }),
        }
    }
}

impl Hook {
    #[must_use]
    pub fn id(&self) -> &str {
        match self {
            Self::SecretsSync { id, .. } | Self::Command { id, .. } => id,
        }
    }
}

pub(super) fn validate(recipe: &Recipe) -> Result<(), (String, String)> {
    for (event, hooks) in recipe.hooks.events() {
        validate_event(recipe, event, hooks)?;
    }
    Ok(())
}

fn validate_event(recipe: &Recipe, event: Event, hooks: &[Hook]) -> Result<(), (String, String)> {
    let field = format!("/hooks/{}", event.name());
    if hooks.len() > 8 {
        return Err((field, "at most eight hooks per event are allowed".into()));
    }
    let mut names = BTreeSet::new();
    let mut paths = BTreeSet::new();
    for (index, hook) in hooks.iter().enumerate() {
        if !secrets::identifier(hook.id()) || !names.insert(hook.id()) {
            return Err((
                format!("{field}/{index}/id"),
                "hook IDs must be valid and unique within the event".into(),
            ));
        }
        match hook {
            Hook::SecretsSync { target, file, .. } => {
                let path =
                    secrets::sync_file(recipe, target, file).and_then(|file| file.path.as_deref());
                if event != Event::AfterCheckout || !path.is_some_and(|path| paths.insert(path)) {
                    return Err((
                        format!("{field}/{index}/file"),
                        "secret sync hooks require distinct declared development checkout files"
                            .into(),
                    ));
                }
            }
            Hook::Command {
                target,
                command,
                timeout_ms,
                ..
            } => {
                if let CommandSource::Named(name) = command
                    && !recipe.commands.contains_key(name)
                {
                    return Err((
                        format!("{field}/{index}/command"),
                        format!("no configured command named {name:?}"),
                    ));
                }
                let (command, _) = command.resolve(recipe).ok_or_else(|| (
                    format!("{field}/{index}/command"),
                    "select a standalone host command without target environment, secrets, sandbox, dependencies or Hub tokens".into(),
                ))?;
                if command.is_empty()
                    || command[0].is_empty()
                    || command.len() > 128
                    || command
                        .iter()
                        .any(|arg| arg.len() > 4096 || arg.contains('\0'))
                {
                    return Err((
                        format!("{field}/{index}/command"),
                        "expected exact argv".into(),
                    ));
                }
                if timeout_ms
                    .is_some_and(|timeout| !(1..=event.max_timeout_ms()).contains(&timeout))
                {
                    return Err((
                        format!("{field}/{index}/timeout_ms"),
                        format!("expected a timeout of 1–{} ms", event.max_timeout_ms()),
                    ));
                }
                let service = target.as_deref().and_then(|name| recipe.services.get(name));
                let job = target
                    .as_deref()
                    .is_some_and(|name| recipe.commands.contains_key(name));
                let valid = match event {
                    Event::AfterCheckout | Event::BeforeRemove => target.is_none(),
                    Event::BeforeLaunch => service.is_some() || job,
                    Event::AfterReady => service.is_some_and(|service| {
                        service.ready.is_some() || service.kind == super::model::Kind::Compose
                    }),
                    Event::AfterCompletion => job,
                    Event::AfterStop => service.is_some(),
                };
                if !valid {
                    return Err((format!("{field}/{index}/target"), "select a target compatible with this event, or omit target for a workspace event".into()));
                }
            }
        }
    }
    Ok(())
}
