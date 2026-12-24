//! Optional classification for failures before the first Claude message.
//! Only use diagnostics from the same trusted launcher. No raw diagnostic
//! text or account details are included in the result.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The requested access mode is unavailable to this user.
    Root,
    /// A wrapper explicitly declined a new launch because of a limit.
    /// Without a reset there is no evidence for a retry time.
    Usage { reset_ms: Option<i64> },
}

fn quota(words: &[&str]) -> bool {
    let declined = words.windows(3).any(|w| {
        matches!(
            w,
            [
                "refused" | "refuses" | "refusing",
                "to",
                "launch" | "run" | "start"
            ]
        )
    });
    if !declined {
        return false;
    }
    let mut limit = false;
    let mut room = false;
    for (i, &word) in words.iter().enumerate() {
        match word {
            "quota" => limit = true,
            "usage" | "rate" if matches!(words.get(i + 1).copied(), Some("limit" | "limits")) => {
                limit = true;
            }
            "exhausted" | "exceeded" | "reached" if limit => return true,
            "no" => {
                let following = &words[i + 1..];
                let rest = following.strip_prefix(&["other"]).unwrap_or(following);
                room |= matches!(
                    rest,
                    ["account" | "accounts", "has" | "have", "room", "under", ..]
                );
            }
            "threshold" if room => return true,
            _ => {}
        }
    }
    false
}

fn login(words: &[&str]) -> bool {
    words
        .iter()
        .any(|&w| matches!(w, "relogin" | "unauthorized" | "unauthorised"))
        || words.windows(2).any(|w| {
            matches!(
                w,
                ["re", "login"] | ["no", "credentials"] | ["login" | "token", "expired"]
            )
        })
        || words
            .windows(3)
            .any(|w| matches!(w, ["not", "signed" | "logged", "in"]))
}

// Pass only zoned timestamp candidates to the application's ISO parser.
fn zoned(token: &str) -> bool {
    let bytes = token.as_bytes();
    bytes.len() >= 17
        && bytes.len() <= 64
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && matches!(bytes[10], b'T' | b't')
        && bytes[13] == b':'
        && (matches!(bytes.last(), Some(b'Z' | b'z'))
            || matches!(&bytes[16..], [.., b'+' | b'-', _, _, b':', _, _]))
        && bytes
            .iter()
            .all(|b| b.is_ascii_digit() || b"-+:Tt.Zz".contains(b))
}

/// Examine an application-bounded stderr tail after a nonzero exit.
/// Supply the actual exit code, whether a native message was observed,
/// and the current Unix time in milliseconds. Parse ISO timestamps with
/// an explicit zone into Unix milliseconds, returning `None` for invalid
/// dates. Keep the prior failure on unrecognized or ambiguous output.
/// Never use a refusal as authorization to switch accounts or retry.
#[must_use]
pub fn refusal(
    exit_code: Option<i32>,
    received_message: bool,
    stderr: &[u8],
    now_ms: i64,
    mut parse: impl FnMut(&str) -> Option<i64>,
) -> Option<Refusal> {
    if received_message || exit_code? == 0 {
        return None;
    }
    let diagnostic = String::from_utf8_lossy(stderr);
    let mut limited = false;
    let mut auth = false;
    for line in diagnostic.lines() {
        if line.contains("--dangerously-skip-permissions cannot be used with root/sudo privileges")
        {
            return Some(Refusal::Root);
        }
        let lower = line.to_ascii_lowercase();
        let words = lower
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>();
        limited |= quota(&words);
        auth |= login(&words);
    }
    if !limited {
        return None;
    }
    let mut reset_ms = None;
    for line in diagnostic.lines() {
        let mut words = line.split_ascii_whitespace().peekable();
        while let Some(word) = words.next() {
            if !word.eq_ignore_ascii_case("resets") {
                continue;
            }
            words.next_if(|w| w.eq_ignore_ascii_case("at"));
            if let Some(value) = words.peek() {
                let token = value.trim_end_matches([',', ';', ')', ']', '.']);
                if zoned(token)
                    && let Some(time) = parse(token)
                    && time > now_ms
                {
                    reset_ms = Some(reset_ms.map_or(time, |prior: i64| prior.min(time)));
                }
            }
        }
    }
    if auth && reset_ms.is_none() {
        return None;
    }
    Some(Refusal::Usage { reset_ms })
}
