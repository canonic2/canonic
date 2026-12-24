//! Ctrl-Z suspension for prompt hosts. Prompts register no signal handlers, so
//! the host's signal dispositions are unchanged before, during and after them.
use super::InlineSession;
use crate::event::{Event, KeyCode, KeyEventKind, KeyModifiers};
use std::io;

/// Raw mode delivers job-control keys as events instead of SIGTSTP.
/// Ctrl-Alt-Z always suspends, as in the gallery; plain Ctrl-Z suspends only
/// where it is not undo, which the caller states with `plain`. Without Unix job
/// control neither key suspends, and both reach the prompt as ordinary input.
pub(super) fn requested(event: &Event, plain: bool) -> bool {
    cfg!(unix)
        && matches!(event, Event::Key(key) if key.kind == KeyEventKind::Press
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && key.code == KeyCode::Char('z')
        && (plain || key.modifiers.contains(KeyModifiers::ALT)))
}

/// Release the terminal, stop the process as job control would, and resume
/// below any shell output once the process is in the foreground again.
/// [`requested`] never asks for this on platforms without job control.
#[cfg_attr(
    not(unix),
    expect(
        clippy::unnecessary_wraps,
        reason = "Unix suspension and terminal reacquisition can fail; prompt hosts share the fallible interface"
    )
)]
pub(super) fn suspend(session: &mut Option<InlineSession>) -> io::Result<()> {
    #[cfg(unix)]
    {
        let paused = session
            .take()
            .ok_or_else(|| io::Error::other("Terminal is closed"))?
            .pause()?;
        crate::job_control::stop_until_foreground()?;
        *session = Some(paused.resume()?);
    }
    #[cfg(not(unix))]
    let _ = session;
    Ok(())
}
