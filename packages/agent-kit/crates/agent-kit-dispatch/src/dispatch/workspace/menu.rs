//! Project an approved native command and skill listing into a menu.
//! Offer items only while that listing is current. A menu never grants
//! authority to read a file, run a command or expand a skill.
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;

/// Native names and order stay intact. Only comparison uses this key.
#[must_use]
pub fn search_key(text: &str) -> String {
    text.to_lowercase().nfc().collect()
}

fn key(name: &str) -> String {
    search_key(name.trim())
}

#[derive(Clone, Copy)]
pub struct Skill<'a> {
    pub name: &'a str,
    pub enabled: bool,
    /// Independent of whether the provider may start the skill itself.
    pub user_invocable: bool,
}

impl<'a> From<&'a crate::codex::workspace::Skill> for Skill<'a> {
    fn from(skill: &'a crate::codex::workspace::Skill) -> Self {
        Self {
            name: skill.name(),
            enabled: skill.enabled(),
            user_invocable: skill
                .raw()
                .get("userInvocable")
                .is_none_or(|v| v.as_bool() == Some(true)),
        }
    }
}

/// How the provider handles a command named after a skill.
#[derive(Clone, Copy)]
pub enum Collision {
    /// The command is another spelling of the skill, as in Claude Code.
    Mirror,
    /// A native command takes precedence over the skill.
    Native,
}

/// Index into the original command or skill sequence, including hidden rows.
/// Resolve it against the same listing and check authority again on submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Command(usize),
    Skill(usize),
}

/// T3 menu ordering and visibility. Keep the first exact command and
/// the first user-invocable skill for each normalized name. Turning off
/// skills also hides matching commands. No command text is rewritten.
#[must_use]
pub fn items<'a>(
    commands: impl IntoIterator<Item = &'a str>,
    skills: impl IntoIterator<Item = Skill<'a>>,
    show_skills: bool,
    collision: Collision,
) -> Vec<Item> {
    let mut seen = HashSet::new();
    let mut choices = Vec::new();
    for (index, skill) in skills.into_iter().enumerate() {
        if skill.enabled && skill.user_invocable {
            let name = key(skill.name);
            if !name.is_empty() && seen.insert(name.clone()) {
                choices.push((index, name));
            }
        }
    }
    let mut output = Vec::new();
    let mut exact = HashSet::new();
    let mut native = HashSet::new();
    for (index, command) in commands.into_iter().enumerate() {
        if command.trim().is_empty() || !exact.insert(command) {
            continue;
        }
        let name = key(command);
        if show_skills && matches!(collision, Collision::Native) {
            native.insert(name);
        } else if seen.contains(&name) {
            continue;
        }
        output.push(Item::Command(index));
    }
    if show_skills {
        for (index, name) in choices {
            if !native.contains(&name) {
                output.push(Item::Skill(index));
            }
        }
    }
    output
}

/// Display provenance only. Host paths and provider labels are untrusted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    App,
    Repository,
    Project,
    Personal,
    System,
    Other,
}

#[must_use]
pub fn source(path: &str, scope: Option<&str>) -> Source {
    let path = path.replace('\\', "/");
    if path.contains("/.codex/plugins/") || path.contains("/.agents/plugins/") {
        return Source::App;
    }
    match scope
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "repo" | "repository" => Source::Repository,
        "workspace" | "local" | "project" => Source::Project,
        "personal" | "user" => Source::Personal,
        "system" => Source::System,
        _ => Source::Other,
    }
}

/// Identify provider references such as `acp://` and `skill://`. A false
/// result does not establish that a local path is valid or safe to open.
#[must_use]
pub fn is_uri(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once("://") else {
        return false;
    };
    let mut bytes = scheme.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

/// Preview a complete, host-approved Markdown read. Exclude leading
/// metadata, reject unfinished headers and preserve the body verbatim
/// except for outer whitespace. No filesystem access or prompt expansion.
#[must_use]
pub fn instructions(contents: Option<&str>, truncated: bool) -> Option<&str> {
    if truncated {
        return None;
    }
    let text = contents?.trim_start_matches('\u{feff}');
    let body = if text.lines().next()?.trim_end() == "---" {
        let (_, mut rest) = text.split_once('\n')?;
        loop {
            let (line, tail) = rest.split_once('\n')?;
            if line.trim_end() == "---" {
                break tail;
            }
            rest = tail;
        }
    } else {
        text
    }
    .trim();
    (!body.is_empty()).then_some(body)
}
