//! Stop the terminal-owning thread until its process returns to the foreground.

use std::io;

pub(crate) fn stop_until_foreground() -> io::Result<()> {
    loop {
        // A process-directed signal can stop another thread first. Raise
        // SIGSTOP on this thread so it cannot resume the lease before stopping.
        signal_hook::low_level::raise(signal_hook::consts::SIGSTOP)?;
        if rustix::termios::tcgetpgrp(io::stdin())? == rustix::process::getpgrp() {
            return Ok(());
        }
    }
}
