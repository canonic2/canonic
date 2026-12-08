//! Operator session modes and launch tokens. Loosening needs a terminal
//! confirmation, with no `--yes`: the person's answer is the authorization.
use super::{Context, Error, Value, json, terminal};
use crate::cli::public::{SessionModeCommand, SessionTokenCommand};
use crate::review::session_modes::{self, Mode};

fn parse(mode: &str) -> Result<Mode, Error> {
    Mode::parse(mode).ok_or(Error::Invalid(
        "mode must be default, deny-asks, allow-asks or allow-all",
    ))
}

pub(super) fn mode(
    context: &Context,
    command: &SessionModeCommand,
    json_mode: bool,
) -> Result<Value, Error> {
    match command {
        SessionModeCommand::Show { session_ref } => {
            session_modes::show(context, &json!({"session_ref":session_ref}))
        }
        SessionModeCommand::Set { mode, session_ref } => {
            let args = json!({"session_ref":session_ref,"mode":parse(mode)?.as_str()});
            let review = session_modes::confirmation(context, &args)?;
            if let Some(review) = &review {
                terminal::Terminal::required(json_mode)?
                    .confirm(&json!({"session_grant_review":review.message}))?;
            }
            let approved = review.as_ref().and_then(|review| review.arguments.as_ref());
            session_modes::set(context, approved.unwrap_or(&args), review.is_some())
        }
    }
}

/// A launch token is issued in an enrolled project whose enforcement is
/// enabled, since modes have no effect otherwise; that is checked before any
/// confirmation. A loosening token confirms the way `shield enable` and
/// `shield disable` do: refused under `--json` (`approval-required`) and
/// without a terminal. Human output prints only the token line on standard
/// output, so a launcher can pipe it while the person answers on the terminal.
pub(super) fn token(
    context: &Context,
    command: &SessionTokenCommand,
    json_mode: bool,
) -> Result<Value, Error> {
    let SessionTokenCommand::Create { agent, mode } = command;
    super::super::session_modes::require_legacy(context)?;
    let mode = parse(mode)?;
    if !crate::review::mode::current(std::path::Path::new(&context.project_root))? {
        return Err(Error::EnforcementDisabled);
    }
    if mode.loosens() {
        if json_mode {
            return Err(Error::ApprovalRequired);
        }
        terminal::Terminal::required(false)?.confirm(&json!({"session_grant_review":format!(
            "Start the next {} session in Shield's {} mode?\n\n{}\n\nThe token works once, for one new session, within 24 hours. Agents cannot approve this.",
            crate::agents::label(agent),
            mode.as_str(),
            mode.effect(),
        )}))?;
    }
    let issued = session_modes::issue(agent, mode)?;
    if !json_mode {
        eprintln!(
            "Set this in the new agent's environment. It starts one {} session in {} mode, once, until {}.",
            crate::agents::label(agent),
            mode.as_str(),
            issued["expires_at"].as_str().unwrap_or_default()
        );
    }
    Ok(issued)
}
