//! Startup on two private pipes. A banner alone cannot establish server
//! identity. A supervisor still owns the process, its deadline and its origin.
use super::{Error, Listener, Notice, Password};
use serde_json::Value;
use url::Url;

#[derive(Clone, Copy)]
pub enum Pipe {
    Stdout,
    Stderr,
}

pub struct Startup<'a> {
    listener: &'a Listener<'a>,
    password: Option<Password>,
    url: Option<Url>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    max_line: usize,
    remaining: usize,
    failed: bool,
}

/// A private connection to one checked server generation. Discard on exit.
pub struct Running {
    pub url: Url,
    pub password: Password,
    pub info: Value,
}

impl<'a> Startup<'a> {
    /// Pass the same password used to configure the command, or leave it
    /// absent when expecting a generated one from the private pipe.
    #[must_use]
    pub fn new(
        listener: &'a Listener<'a>,
        password: Option<Password>,
        max_line: usize,
        total_bytes: usize,
    ) -> Self {
        Self {
            listener,
            password,
            url: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            max_line,
            remaining: total_bytes,
            failed: false,
        }
    }

    /// Feed raw startup output, retaining separate partial lines. Never
    /// forward this output to logs. Keep draining privately after startup.
    ///
    /// # Errors
    /// Rejects excessive, malformed or contradictory announcements. A
    /// failed parser must be discarded along with its server generation.
    pub fn push(&mut self, pipe: Pipe, bytes: &[u8]) -> Result<(), Error> {
        if self.failed {
            return Err(Error::Output);
        }
        self.failed = true;
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or(Error::Limit)?;
        let line = match pipe {
            Pipe::Stdout => &mut self.stdout,
            Pipe::Stderr => &mut self.stderr,
        };
        for byte in bytes {
            if *byte != b'\n' {
                if line.len() >= self.max_line {
                    return Err(Error::Limit);
                }
                line.push(*byte);
                continue;
            }
            let value = std::str::from_utf8(line).map_err(|_| Error::Output)?;
            match self.listener.notice(value)? {
                Notice::Listening(url) => {
                    if self.url.as_ref().is_some_and(|current| current != &url) {
                        return Err(Error::Endpoint);
                    }
                    self.url = Some(url);
                }
                Notice::Password(password) => {
                    if self
                        .password
                        .as_ref()
                        .is_some_and(|current| current.0 != password.0)
                    {
                        return Err(Error::Output);
                    }
                    self.password = Some(password);
                }
                Notice::Other => {}
            }
            line.clear();
        }
        self.failed = false;
        Ok(())
    }

    #[must_use]
    pub fn can_probe(&self) -> bool {
        !self.failed && self.url.is_some() && self.password.is_some()
    }

    /// The host approves the exact listening socket independently before
    /// sending credentials. Use the server info operation on that origin,
    /// disabling redirects and retries. Compare the direct process ID and
    /// review the server version, capabilities and paths before use.
    ///
    /// # Errors
    /// Rejects incomplete or failed startup, a denied destination, a lost
    /// probe, a different PID or a rejected server description.
    pub fn confirm(
        self,
        pid: u32,
        approve: impl FnOnce(&Url) -> bool,
        probe: impl FnOnce(&Url, &Password) -> Result<Value, Error>,
        accept: impl FnOnce(&Value) -> bool,
    ) -> Result<Running, Error> {
        if pid == 0 || !self.can_probe() {
            return Err(Error::Output);
        }
        let url = self.url.ok_or(Error::Output)?;
        if !approve(&url) {
            return Err(Error::Endpoint);
        }
        let password = self.password.ok_or(Error::Output)?;
        let info = probe(&url, &password)?;
        if info["pid"] != pid
            || info["version"].as_str().is_none_or(|v| v.trim().is_empty())
            || !accept(&info)
        {
            return Err(Error::Endpoint);
        }
        Ok(Running {
            url,
            password,
            info,
        })
    }
}
