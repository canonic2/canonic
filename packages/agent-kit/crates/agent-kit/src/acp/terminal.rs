//! Hosted ACP v1 commands. The app decides which sessions can issue
//! requests and how to authorize each command. No command is constructed
//! from peer data by the client.
mod host;
use super::{Client, protocol};
pub use host::{Exit, Host, Job, Limits, Snapshot};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf, sync::atomic::AtomicBool};

/// Treat every field, including variable names and values, as private
/// untrusted input. No shell interpretation or environment merging.
#[derive(Deserialize)]
pub struct Variable {
    pub name: String,
    pub value: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Launch {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<Variable>,
    pub cwd: Option<PathBuf>,
    pub output_byte_limit: Option<u64>,
}

impl Launch {
    fn valid(&self) -> bool {
        let mut names = BTreeSet::new();
        !self.command.trim().is_empty()
            && !self.command.contains('\0')
            && self.args.iter().all(|arg| !arg.contains('\0'))
            && self.env.iter().all(|v| {
                !v.name.is_empty()
                    && !v.name.contains(['=', '\0'])
                    && !v.value.contains('\0')
                    && names.insert(&v.name)
            })
            && self
                .cwd
                .as_deref()
                .is_none_or(|path| protocol::directory(path).is_ok())
    }
}

/// Review the exact proposal retained by the client, even if other
/// requests arrive while the host asks for permission.
pub enum Request {
    Create(Launch),
    Output(String),
    Wait(String),
    Kill(String),
    Release(String),
}

pub(super) struct Ticket {
    request: Request,
    spent: AtomicBool,
}

impl Ticket {
    pub(super) fn parse(method: &str, params: &Value) -> Option<Self> {
        let id = || {
            Some(
                protocol::id(params["terminalId"].as_str()?)
                    .ok()?
                    .to_owned(),
            )
        };
        let request = match method {
            "terminal/create" => {
                let launch = Launch::deserialize(params).ok()?;
                if !launch.valid() {
                    return None;
                }
                Request::Create(launch)
            }
            "terminal/output" => Request::Output(id()?),
            "terminal/wait_for_exit" => Request::Wait(id()?),
            "terminal/kill" => Request::Kill(id()?),
            "terminal/release" => Request::Release(id()?),
            _ => return None,
        };
        Some(Self {
            request,
            spent: AtomicBool::new(false),
        })
    }
}

impl Client {
    /// Inspect a pending v1 request after offering `terminal: true`.
    /// The host must own and authorize this exact session. A malformed
    /// request can still be answered with a JSON-RPC error through `reply`.
    #[must_use]
    pub fn terminal_request(&self, key: u128) -> Option<(&str, &Request)> {
        let incoming = self.incoming.get(&key)?;
        let ticket = incoming.terminal.as_ref()?;
        if ticket.spent.load(std::sync::atomic::Ordering::Relaxed) {
            return None;
        }
        Some((
            protocol::id(incoming.session.as_deref()?).ok()?,
            &ticket.request,
        ))
    }
}
