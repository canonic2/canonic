//! Explicit operations against a T3 Code workflow host. JSON and reasons
//! travel as command arguments. Use an authenticated private transport
//! instead for sensitive data.
use super::{Invocation, Result, argument};
use serde_json::Value;

pub enum Workflow<'a> {
    Start {
        name: &'a str,
        input: &'a Value,
        key: &'a str,
    },
    List {
        status: Option<&'a str>,
        tag: Option<&'a str>,
        subject: Option<&'a str>,
    },
    Show(&'a str),
    Resume(&'a str),
    Cancel {
        run: &'a str,
        reason: Option<&'a str>,
    },
    Questions {
        kind: Option<&'a str>,
    },
    Signal {
        run: &'a str,
        wait: &'a str,
        answer: &'a Value,
    },
    Broadcast {
        name: &'a str,
        channel: &'a str,
        message: &'a Value,
    },
    Withdraw {
        run: &'a str,
        wait: &'a str,
        reason: Option<&'a str>,
    },
    Hooks,
    StoreList,
    StoreSet {
        key: &'a str,
        value: &'a Value,
    },
}

impl Workflow<'_> {
    /// Prepare an operation for the configured T3 host. Persist a unique
    /// launch key before sending. Reconcile uncertain writes on that host.
    ///
    /// # Errors
    /// Rejects empty identifiers and values that could become CLI options.
    pub fn prepare(&self) -> Result<Invocation<'static>> {
        let mut argv = vec!["workflow".into()];
        match self {
            Self::Start { name, input, key } => argv.extend([
                "start".into(),
                argument(name)?,
                "--input".into(),
                argument(&input.to_string())?,
                "--key".into(),
                argument(key)?,
            ]),
            Self::List {
                status,
                tag,
                subject,
            } => {
                argv.push("list".into());
                for (flag, value) in [("--status", status), ("--tag", tag), ("--subject", subject)]
                {
                    if let Some(text) = value {
                        argv.extend([flag.into(), argument(text)?]);
                    }
                }
            }
            Self::Show(run) => argv.extend(["show".into(), argument(run)?]),
            Self::Resume(run) => argv.extend(["resume".into(), argument(run)?]),
            Self::Cancel { run, reason } => {
                argv.extend(["cancel".into(), argument(run)?]);
                if let Some(text) = reason {
                    argv.extend(["--reason".into(), argument(text)?]);
                }
            }
            Self::Questions { kind } => {
                argv.push("questions".into());
                if let Some(name) = kind {
                    argv.extend(["--kind".into(), argument(name)?]);
                }
            }
            Self::Signal { run, wait, answer } => argv.extend([
                "signal".into(),
                argument(&answer.to_string())?,
                "--run".into(),
                argument(run)?,
                "--wait".into(),
                argument(wait)?,
            ]),
            Self::Broadcast {
                name,
                channel,
                message,
            } => argv.extend([
                "signal".into(),
                argument(&message.to_string())?,
                "--workflow".into(),
                argument(name)?,
                "--channel".into(),
                argument(channel)?,
            ]),
            Self::Withdraw { run, wait, reason } => {
                argv.extend([
                    "withdraw".into(),
                    "--run".into(),
                    argument(run)?,
                    "--wait".into(),
                    argument(wait)?,
                ]);
                if let Some(text) = reason {
                    argv.extend(["--reason".into(), argument(text)?]);
                }
            }
            Self::Hooks => argv.push("hooks".into()),
            Self::StoreList => argv.extend(["store".into(), "list".into()]),
            Self::StoreSet { key, value } => argv.extend([
                "store".into(),
                "set".into(),
                argument(key)?,
                argument(&value.to_string())?,
            ]),
        }
        Ok(Invocation { argv, stdin: None })
    }
}
