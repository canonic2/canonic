//! Best-effort diagnostics never block cutover, controls or frontend shutdown.
use std::{
    fs::File,
    io::{self, Write},
    sync::mpsc,
};

#[derive(Clone)]
pub struct Diagnostics(mpsc::SyncSender<String>);
impl Diagnostics {
    /// Send best-effort messages to stderr with a fixed product label.
    /// The writer holds only its diagnostic descriptor and queued text.
    /// # Errors
    /// Returns an error if stderr cannot be duplicated or the writer cannot start.
    pub fn stderr(product: &'static str) -> io::Result<Self> {
        #[cfg(unix)]
        let mut output = {
            use std::os::fd::AsFd;
            File::from(io::stderr().as_fd().try_clone_to_owned()?)
        };
        #[cfg(windows)]
        let mut output = {
            use std::os::windows::io::AsHandle;
            File::from(io::stderr().as_handle().try_clone_to_owned()?)
        };
        let (sender, receiver) = mpsc::sync_channel::<String>(1);
        // This thread owns only a private diagnostic descriptor and bounded
        // text. A host that never drains stderr cannot retain process authority
        // or prevent the main thread from returning after exact child cleanup.
        std::thread::Builder::new()
            .name(format!("{product}-mcp-diagnostic"))
            .spawn(move || {
                for message in receiver {
                    let _ = writeln!(output, "{product}: {message}");
                }
            })?;
        Ok(Self(sender))
    }
    /// Queue at most 4 KiB of text, dropping the message if the queue is full.
    pub fn report(&self, mut message: String) {
        if message.len() > 4096 {
            let mut end = 4096;
            while !message.is_char_boundary(end) {
                end -= 1;
            }
            message.truncate(end);
        }
        let _ = self.0.try_send(message);
    }
}
