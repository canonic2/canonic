//! Optional JavaScript Code Mode. Each invocation gets a fresh `QuickJS`
//! runtime. No module loader, timer, native file or network API is installed.
//! Run untrusted code in a separate sandboxed process. An interpreter and
//! cooperative deadlines alone cannot protect against engine defects.
use super::Error;
use crate::opencode::{approval::Check, definitions::Resource};
use canonic_mcp_kit::schema::PreparedSchema;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

pub mod agents;
mod engine;
pub mod files;
pub mod job;
pub mod local;
mod program;
mod scheduling;
use program::Source;
pub use program::{Program, Report};
pub use scheduling::Scheduling;

/// Optional copy for an application that offers Code Mode. Use each
/// section independently, or replace it. Catalogs never inject text.
pub struct Guidance {
    pub system: String,
    pub execute: String,
    /// Only applicable to shells that spawn a separate process per call.
    pub separate_shell: &'static str,
}

impl Guidance {
    /// Size the suggested batch to the host's current limits. Choose full
    /// mode for nested catalogs where every script costs a model turn.
    /// The host still controls scheduling and admission of individual calls.
    #[must_use]
    pub fn for_limits(limits: &Limits, full: bool) -> Option<Self> {
        let width = limits.parallel.min(limits.calls);
        if width == 0 {
            return None;
        }
        let batch = if width == 1 {
            "Await each tool before starting the next one.".to_owned()
        } else {
            format!(
                "Group up to {width} independent calls in Promise.allSettled and handle each outcome."
            )
        };
        let turn = if full {
            "Use one execute script per turn. Include all known work that fits. Run checks after their edits succeed in the same script. Wait for results before deciding on further work."
        } else {
            "Keep dependent operations in order within a script."
        };
        Some(Self {
            system: format!("{turn} {batch} Only make calls needed for the task."),
            execute: format!(
                "Use the exact nested tool paths from this catalog. {batch} {turn} Await pending calls and return the result explicitly."
            ),
            separate_shell: if width == 1 {
                "Each shell call starts a separate process."
            } else {
                "Each shell call starts a separate process. Independent calls in the same batch can run concurrently."
            },
        })
    }
}

/// A reviewed direct definition and optional path in the code catalog.
/// Use `None` for tools that must remain direct, including MCP servers that
/// disable Code Mode. Never register a tool the model cannot discover.
pub struct Tool {
    pub direct: String,
    pub path: Option<String>,
    pub description: String,
    pub input_schema: Value,
}

pub struct Catalog {
    entries: Vec<Tool>,
    paths: BTreeMap<String, (usize, PreparedSchema)>,
    fetch: bool,
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub memory_bytes: usize,
    pub wire_bytes: usize,
    pub calls: usize,
    pub parallel: usize,
    pub timeout: Duration,
}

/// Shared interruption signal. An invocation takes its own handle.
#[derive(Default, Clone)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn stop(&self) {
        self.0.store(true, Ordering::Release);
    }
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

pub enum Review<'a> {
    /// Review source as well as the execute permission on resource `*`.
    Execute { check: Check<'a>, body: &'a str },
    /// Recheck every nested tool with the same resource rules, schemas and
    /// application policy as a direct call. Review URL and options for fetch.
    Nested(&'a Call<'a>),
}

/// Validated arguments. The host decides which independent calls may run
/// concurrently and supplies replies in request order.
pub enum Call<'a> {
    Tool { definition: &'a Tool, input: Value },
    Fetch { url: String, init: Value },
}

pub enum Reply {
    Value(Value),
    /// A single-use, bounded body for an approved HTTP fetch. The host
    /// owns redirection, peer checks and cancellation as in [`Host::dispatch`].
    Download(files::Download),
    Failed,
}

pub trait Host {
    /// Enable lazy `file(path)` handles only for an authorized invocation.
    /// Keep the backing environment stable through all nested operations.
    fn files(&mut self) -> Option<&mut dyn files::Backend> {
        None
    }

    /// Bind a single-hop transport for file-backed HTTP requests. Also
    /// requires a file backend and a catalog with HTTP fetch enabled.
    fn uploads(&mut self) -> Option<&mut dyn files::Transport> {
        None
    }

    /// Bind a local API separately from HTTP. Keep the same binding for
    /// the entire invocation, including calls through a structured program.
    fn local_api(&mut self) -> Option<&mut dyn local::Api> {
        None
    }

    fn approve(&mut self, review: Review<'_>) -> bool;

    /// Honor the original deadline, cancellation and per-tool policies.
    /// Keep results bounded. A fetch reply supplies `url`, `status`, a text
    /// `body` and optionally a lowercase map of exposed response headers.
    /// Reauthorize redirects and resolved peer addresses separately.
    ///
    /// # Errors
    /// Stop on uncertain outcomes. Never automatically replay a batch.
    fn dispatch(
        &mut self,
        calls: &[Call<'_>],
        deadline: Instant,
        cancel: &Cancel,
    ) -> Result<Vec<Reply>, Error>;
}

fn identifier(part: &str, root: bool) -> bool {
    !matches!(
        part,
        "__proto__" | "constructor" | "prototype" | "then" | "arguments" | "eval"
    ) && identifier_chars(part, root)
}

fn identifier_chars(part: &str, root: bool) -> bool {
    part.as_bytes()
        .first()
        .is_some_and(|c| !root || c.is_ascii_alphabetic() || *c == b'_' || *c == b'$')
        && part
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || (!root && c == b'-'))
}

impl Catalog {
    /// Compile argument schemas before exposing a code catalog.
    ///
    /// # Errors
    /// Rejects duplicate names, ambiguous namespaces and invalid schemas.
    pub fn new(entries: Vec<Tool>, fetch: bool) -> Result<Self, Error> {
        let mut paths = BTreeMap::<String, _>::new();
        let mut names = BTreeSet::new();
        let mut branches = BTreeSet::<&str>::new();
        for (index, item) in entries.iter().enumerate() {
            if item.direct.trim().is_empty()
                || item.direct == "execute"
                || !names.insert(&item.direct)
            {
                return Err(Error::Input);
            }
            let Some(path) = &item.path else {
                continue;
            };
            if !path
                .split('.')
                .enumerate()
                .all(|(i, part)| identifier(part, i == 0))
                || branches.contains(path.as_str())
                || matches!(
                    path.split('.').next(),
                    Some("fetch" | "execute" | "globalThis")
                )
            {
                return Err(Error::Input);
            }
            for (end, _) in path.match_indices('.') {
                let branch = &path[..end];
                if paths.contains_key(branch) {
                    return Err(Error::Input);
                }
                branches.insert(branch);
            }
            let schema = PreparedSchema::new(&item.input_schema).map_err(|_| Error::Input)?;
            if paths.insert(path.clone(), (index, schema)).is_some() {
                return Err(Error::Input);
            }
        }
        Ok(Self {
            entries,
            paths,
            fetch,
        })
    }

    /// List all direct tools when execution is denied. Each tool retains
    /// its own permission checks and can also be independently hidden.
    pub fn direct(&self, execute: bool) -> impl Iterator<Item = &Tool> {
        self.entries
            .iter()
            .filter(move |item| !execute || item.path.is_none())
    }

    /// Whether this catalog offers HTTP fetch. A separately bound local
    /// API can still handle its own URLs. Review each call at dispatch.
    #[must_use]
    pub fn offers_http(&self) -> bool {
        self.fetch
    }

    /// Inspect the full nested paths and schemas before constructing a model
    /// request. The application writes any descriptions or instructions.
    pub fn nested(&self) -> impl Iterator<Item = &Tool> {
        self.entries.iter().filter(|item| item.path.is_some())
    }

    #[must_use]
    pub fn schema() -> Value {
        json!({"type":"object","properties":{"code":{"type":"string"}},
            "required":["code"],"additionalProperties":false})
    }

    /// Evaluate a function body with top-level await and an explicit return.
    /// Intermediate tool results stay in this invocation. Runtime errors and
    /// tool failures never carry source, private results or host diagnostics.
    ///
    /// # Errors
    /// Rejects unapproved execution, unrecognized calls, invalid inputs,
    /// failed scripts, stalled promises and exhausted budgets.
    pub fn run(
        &self,
        body: &str,
        limits: &Limits,
        cancel: &Cancel,
        host: &mut impl Host,
    ) -> Result<Value, Error> {
        self.invoke(Source::Plain(body), limits, cancel, host, None)
            .map(|report| report.value)
    }

    /// Add `agent`, `agent.start` and `llm` only for this execution.
    /// These names must be free. Other tools still use the ordinary host.
    /// Every extra generation consumes a call from the script's budget.
    ///
    /// # Errors
    /// Returns script errors as in [`Self::run`], conflicting namespaces,
    /// backend failures or a failure to close the invocation.
    pub fn run_with_agents(
        &self,
        body: &str,
        limits: &Limits,
        cancel: &Cancel,
        host: &mut impl Host,
        backend: &mut impl agents::Backend,
    ) -> Result<Value, Error> {
        let result = self.invoke(
            Source::Plain(body),
            limits,
            cancel,
            host,
            Some(agents::Session::new(backend)),
        );
        backend.finish()?;
        result.map(|report| report.value)
    }

    fn invoke(
        &self,
        source: Source<'_>,
        limits: &Limits,
        cancel: &Cancel,
        host: &mut impl Host,
        agents: Option<agents::Session<'_>>,
    ) -> Result<Report, Error> {
        let body = source.original();
        if matches!(source, Source::Plain(_))
            && agents.is_some()
            && self
                .paths
                .keys()
                .any(|path| matches!(path.split('.').next(), Some("agent" | "llm")))
        {
            return Err(Error::Input);
        }
        let deadline = Instant::now()
            .checked_add(limits.timeout)
            .ok_or(Error::Limit)?;
        if limits.memory_bytes < 4 * 1024 * 1024
            || body.len() > limits.wire_bytes
            || limits.timeout.is_zero()
            || cancel.stopped()
        {
            return Err(Error::Limit);
        }
        let check = Check {
            action: "execute",
            resource: Resource::Literal("*"),
            remember: None,
        };
        if !host.approve(Review::Execute { check, body }) {
            return Err(Error::Target);
        }
        self.evaluate(source, limits, cancel, host, deadline, agents)
    }
}
