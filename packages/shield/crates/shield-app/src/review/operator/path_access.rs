//! Terminal review and confirmed mutation of protected file access settings.
use super::terminal::{Step, Terminal};
use crate::review::{
    Context, Error,
    admin::protection::Prepared,
    path_access::{Change, PathAccess, Read},
};
use serde::Serialize;
use serde_json::{Value, json};

fn word<T: Serialize>(value: T) -> String {
    json!(value).as_str().unwrap_or_default().to_owned()
}

/// Guided change, confirmed in the operator terminal and refused in JSON mode.
pub(super) fn configure(context: &Context, json_mode: bool) -> Result<Value, Error> {
    let mut tty = Terminal::required(json_mode)?;
    let state = crate::review::project::checkpoint(context)?;
    let before = crate::review::settings::path_access(&state.settings);
    tty.note(
        "Protected files",
        "Shield's policy files, .shield/state, compiled caches, the .shield folder and .shield/.gitignore stay protected whatever you choose here.",
    )?;
    let after = chosen(before, ask(&mut tty, before)?)?;
    let prepared = Prepared::from_current(context, before, after);
    if after != before {
        tty.confirm_admin(&prepared.review(), &context.project_root)?;
    }
    prepared.commit(context, &|| Ok(()))
}

/// The two access questions, starting from the current answers. Escape goes
/// back one question with answers kept; on the first it cancels.
fn ask(tty: &mut Terminal, before: PathAccess) -> Result<[String; 2], Error> {
    let reading = format!(
        ".mcp.json and agent settings ({}) may hold credentials.",
        agent_settings().join(", ")
    );
    let mut answers = [
        word(before.agent_settings_read),
        word(before.agent_settings_change),
    ];
    let mut step = 0;
    while step < answers.len() {
        let (title, context, choices): (&str, &str, &[(&str, &str, &str)]) = match step {
            0 => (
                "Reading agent settings",
                &reading,
                &[
                    (
                        "ask",
                        "Ask first",
                        "Ask where the agent can prompt, otherwise block",
                    ),
                    ("allow", "Allow", "Agents read them without asking"),
                ],
            ),
            _ => (
                "Changing agent settings",
                "An agent that can change these files can remove Shield's hooks and turn protection off, or remove the host confirmation policy changes through Shield's MCP tools rely on, so a proposal could be written without you.",
                &[
                    (
                        "block",
                        "Block",
                        "Only you change them, with shield mcp setup",
                    ),
                    ("allow", "Allow", "Agents may edit or remove them"),
                ],
            ),
        };
        match tty.choose_step(title, context, choices, &answers[step], step > 0)? {
            Step::Done(answer) => {
                answers[step] = answer;
                step += 1;
            }
            Step::Back if step > 0 => step -= 1,
            Step::Back => return Err(Error::Cancelled),
        }
    }
    Ok(answers)
}

/// The access the answers select; an empty answer keeps the current choice.
fn chosen(before: PathAccess, [read, settings]: [String; 2]) -> Result<PathAccess, Error> {
    let change = |answer: &str, current: Change| match answer {
        "" => Ok(current),
        "block" => Ok(Change::Block),
        "allow" => Ok(Change::Allow),
        _ => Err(Error::Invalid("choose block or allow")),
    };
    Ok(PathAccess {
        agent_settings_read: match read.as_str() {
            "" => before.agent_settings_read,
            "ask" => Read::Ask,
            "allow" => Read::Allow,
            _ => return Err(Error::Invalid("choose ask or allow")),
        },
        agent_settings_change: change(&settings, before.agent_settings_change)?,
        ..PathAccess::default()
    })
}

/// Every registered adapter's settings files, in adapter order: the protected
/// administration paths other than the `.shield` folder and `.mcp.json`.
fn agent_settings() -> Vec<&'static str> {
    let mut paths: Vec<&'static str> = Vec::new();
    for path in crate::review::integrations::protected_files() {
        if !matches!(*path, ".shield" | ".mcp.json") && !paths.contains(path) {
            paths.push(path);
        }
    }
    paths
}

#[cfg(test)]
mod tests {
    #[test]
    fn agent_settings_name_every_protected_adapter_file_once() {
        let paths = super::agent_settings();
        for adapter in crate::agents::ADAPTERS {
            let spec = adapter.spec();
            for path in std::iter::once(spec.hooks_path)
                .chain(spec.mcp_path)
                .chain(spec.prefix_rules_path)
                .chain(spec.settings_paths.iter().copied())
                .filter(|path| !matches!(*path, ".mcp.json" | ".codex/config.toml"))
            {
                assert_eq!(paths.iter().filter(|p| **p == path).count(), 1, "{path}");
            }
        }
        assert!(paths.contains(&".codex/rules/shield.rules"), "{paths:?}");
        assert!(!paths.contains(&".mcp.json") && !paths.contains(&".shield"));
        assert!(!paths.contains(&".codex/config.toml"));
    }
}
