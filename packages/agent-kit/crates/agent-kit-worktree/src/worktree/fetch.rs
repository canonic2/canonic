//! Evidence for a failed read from a Git remote. No process or scheduling
//! decisions are made while classifying a diagnostic.

/// A coarse category that can leave the process without the original URL,
/// credentials, repository path or diagnostic text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// A dropped connection or low-speed abort.
    Interrupted,
    /// The host could not be reached. Consider a later scheduled retry.
    Unavailable,
    /// A concurrent update to a tracking ref. Recheck ownership before retrying.
    RefChanged,
    /// Authentication, configuration, HTTP status, unrecognized or mixed errors.
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Attempt {
    First,
    Retry,
}

impl Attempt {
    /// Optional per-process Git config values for the T3 worktree preset.
    /// The second attempt leaves the host's normal transfer settings intact.
    #[must_use]
    pub fn t3_http(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::First => &[("http.lowSpeedLimit", "1000"), ("http.lowSpeedTime", "30")],
            Self::Retry => &[],
        }
    }
}

/// Opt into a single immediate retry for a repeatable read or fetch.
/// The host owns the deadline, credentials and any ref revalidation.
/// Classify a failure as [`Failure::Other`] to suppress the retry.
///
/// # Errors
/// Returns the last attempt's error. Never use this for a push or
/// an ambiguous external effect.
pub fn retry_once<T, E>(mut run: impl FnMut(Attempt) -> Result<T, (Failure, E)>) -> Result<T, E> {
    match run(Attempt::First) {
        Err((Failure::Interrupted | Failure::RefChanged, _)) => {
            run(Attempt::Retry).map_err(|(_, error)| error)
        }
        Err((_, error)) => Err(error),
        Ok(value) => Ok(value),
    }
}

fn access(reason: &str) -> Failure {
    if [
        "could not resolve host:",
        "could not resolve hostname ",
        "failed to connect to ",
        "operation timed out after ",
    ]
    .iter()
    .any(|prefix| reason.starts_with(prefix))
        || (reason.starts_with("connect to host ")
            && [
                "network is unreachable",
                "connection refused",
                "connection timed out",
                "no route to host",
                "host is down",
            ]
            .iter()
            .any(|suffix| reason.ends_with(suffix)))
    {
        return Failure::Unavailable;
    }
    if [
        "connection reset by ",
        "connection closed by ",
        "recv failure: connection reset by peer",
        "send failure: broken pipe",
        "operation too slow.",
        "empty reply from server",
        "transfer closed with ",
        "end of response with ",
        "failure when receiving data from the peer",
    ]
    .iter()
    .any(|prefix| reason.starts_with(prefix))
        || (reason.starts_with("http/2 stream ") && reason.contains("was not closed cleanly"))
        || reason.starts_with("openssl ssl_connect: connection reset by peer")
        || (reason.starts_with("gnutls recv error") && reason.contains("non-properly terminated"))
    {
        return Failure::Interrupted;
    }
    Failure::Other
}

fn ssh_drop(line: &str) -> bool {
    line.starts_with("connection closed by ")
        || line.starts_with("connection reset by ")
        || (line.starts_with("connection to ") && line.ends_with(" closed by remote host."))
        || (line.starts_with("read from remote host ")
            && line.ends_with(": connection reset by peer"))
        || ((line.starts_with("kex_exchange_identification: ")
            || line.starts_with("ssh_exchange_identification: "))
            && (line.contains("connection closed by ") || line.contains("connection reset by ")))
        || ((line.starts_with("client_loop: send disconnect: ")
            || line.starts_with("client_loop: ssh_packet_write_poll: "))
            && (line.ends_with("broken pipe") || line.ends_with("connection reset by peer")))
}

fn diagnostic(line: &str) -> Option<Failure> {
    if line.starts_with("remote:")
        || matches!(
            line,
            "fatal: could not read from remote repository."
                | "fatal: early eof"
                | "fatal: fetch-pack: invalid index-pack output"
                | "fatal: expected flush after ref listing"
                | "fetch-pack: unexpected disconnect while reading sideband packet"
        )
    {
        return None;
    }
    if let Some(details) = line.strip_prefix("fatal: unable to access '") {
        return Some(
            details
                .rsplit_once("': ")
                .map_or(Failure::Other, |(_, reason)| access(reason)),
        );
    }
    if let Some(rest) = line.strip_prefix("error: rpc failed; curl ") {
        return Some(match rest.split_whitespace().next() {
            Some("16" | "18" | "28" | "52" | "55" | "56" | "92") => Failure::Interrupted,
            _ => Failure::Other,
        });
    }
    if let Some(reason) = line.strip_prefix("ssh: ") {
        return Some(access(reason));
    }
    if line.contains("permission denied")
        || line.contains("host key verification failed")
        || line.contains("remote host identification has changed")
        || line.starts_with("authentication failed")
    {
        return Some(Failure::Other);
    }
    if ssh_drop(line) {
        return Some(Failure::Interrupted);
    }
    if ((line.starts_with("error: cannot lock ref '")
        || line.starts_with("fatal: cannot lock ref '"))
        && line.contains(" is at ")
        && line.contains(" but expected "))
        || (line.starts_with("error: fetching ref ")
            && (line.ends_with(": incorrect old value provided")
                || line.ends_with(": reference already exists")))
    {
        return Some(Failure::RefChanged);
    }
    if line.starts_with("fatal:") || line.starts_with("error:") {
        return Some(Failure::Other);
    }
    None
}

impl Failure {
    /// Classify bounded English stderr from an unsuccessful Git read.
    /// Do not pass combined stdout, progress from the remote or a host
    /// error message. Prefer a typed transport error when available.
    #[must_use]
    pub fn git(stderr: &str) -> Self {
        let mut signal = None;
        let mut hung_up = false;
        for line in stderr.lines() {
            let line = line.trim().to_ascii_lowercase();
            if line == "fatal: the remote end hung up unexpectedly" {
                hung_up = true;
                continue;
            }
            if let Some(kind) = diagnostic(&line) {
                if kind == Self::Other || signal.is_some_and(|earlier| earlier != kind) {
                    return Self::Other;
                }
                signal = Some(kind);
            }
        }
        // By itself this message does not establish where the transfer broke.
        signal.unwrap_or(if hung_up {
            Self::Unavailable
        } else {
            Self::Other
        })
    }
}
