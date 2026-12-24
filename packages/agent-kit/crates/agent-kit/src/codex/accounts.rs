//! Account operations on one trusted Codex app-server connection.
//! Pass frames to the host's private transport. Account data, challenges
//! and outbound frames are private. Neither a URL nor a login result
//! establishes authorization to use an account.
use super::models;
use super::threads::{Action, Progress};
use crate::relay::{self, FRAME_BYTES, Result, error};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod discovery;
mod history;
mod login;
#[cfg(feature = "codex-mcp")]
pub mod mcp;
#[cfg(feature = "sessions")]
mod process;
mod status;
mod threads;
mod workspace;
use super::workspace::{Plugins, Requirements, Settings, Skills};

pub use history::{Compacted, Feedback, Receipt, Retention};
pub use login::{Brand, Challenge, Login, Method};
#[cfg(feature = "sessions")]
pub use process::Process;
pub use status::{Account, Bucket, Limits, Window};

const MAX_PENDING: usize = 32;

fn invalid() -> relay::Error {
    error(
        "codex_account",
        "Invalid or unexpected Codex account record",
    )
}

fn bounded(value: &Value) -> Result<()> {
    if value.is_object() && serde_json::to_vec(value).is_ok_and(|v| v.len() < FRAME_BYTES) {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn text(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(invalid)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Initialize,
    Read,
    Limits,
    Usage,
    Providers,
    Models,
    Config,
    Requirements,
    Plugins,
    Skills,
    Inject,
    Compact,
    Feedback,
    Thread(Action),
    #[cfg(feature = "codex-mcp")]
    Mcp(mcp::Action),
    Start(Method),
    Cancel,
    Logout,
}

impl Operation {
    fn method(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Read => "account/read",
            Self::Limits => "account/rateLimits/read",
            Self::Usage => "account/usage/read",
            Self::Providers => "modelProvider/list",
            Self::Models => "model/list",
            Self::Config => "config/read",
            Self::Requirements => "configRequirements/read",
            Self::Plugins => "plugin/installed",
            Self::Skills => "skills/list",
            Self::Inject => "thread/inject_items",
            Self::Compact => "thread/compact/start",
            Self::Feedback => "feedback/upload",
            Self::Thread(action) => action.method(),
            #[cfg(feature = "codex-mcp")]
            Self::Mcp(action) => action.method(),
            Self::Start(_) => "account/login/start",
            Self::Cancel => "account/login/cancel",
            Self::Logout => "account/logout",
        }
    }

    fn snapshot(self) -> bool {
        matches!(
            self,
            Self::Read
                | Self::Limits
                | Self::Usage
                | Self::Providers
                | Self::Models
                | Self::Config
                | Self::Requirements
                | Self::Plugins
                | Self::Skills
        )
    }
}

struct Pending {
    operation: Operation,
    cwd: Option<String>,
    stale: bool,
}

/// A correlated response. No provider error text is included in failures.
pub enum Reply {
    /// Send the initialized notification before issuing more requests.
    Server(Value),
    Account(Account),
    Limits(Limits),
    Usage(Value),
    /// Private native provider settings and the default provider ID.
    Providers(Value),
    /// Continue with `Client::more_models` while this receipt has more pages.
    Models(models::Progress),
    Config(Settings),
    Requirements(Requirements),
    Plugins(Plugins),
    Skills(Skills),
    Injected,
    /// Codex accepted the command. Continue until the compact turn finishes.
    CompactStarted,
    Feedback(Receipt),
    Thread(Progress),
    #[cfg(feature = "codex-mcp")]
    Mcp(mcp::Response),
    Challenge(Challenge),
    /// An immediate credential submission was acknowledged. Read account
    /// state separately before enabling any operation.
    Submitted,
    /// Completion preceded the browser or device challenge response.
    Completed {
        success: bool,
    },
    Canceled,
    NotFound,
    LoggedOut,
    /// A newer request or account event superseded this snapshot.
    Stale,
    Failed {
        code: Option<i64>,
    },
}

/// Unrelated calls and notifications are left for the owning multiplexer.
pub enum Event {
    Reply {
        id: String,
        operation: Operation,
        result: Reply,
    },
    /// Authentication mode and plan names are open strings. Preserve new fields.
    Updated(Value),
    /// Drop any externally retained choices and start a fresh listing.
    ModelsChanged(Value),
    /// Discard skill selections from earlier listings and refresh as needed.
    SkillsChanged,
    /// The active MCP server login completed. Refresh status before use.
    #[cfg(feature = "codex-mcp")]
    McpLogin {
        success: bool,
    },
    /// This notification may update only one bucket.
    Limits(Limits),
    /// A matching interactive login finished. A null ID reports a
    /// connection-wide credential change, never an interactive completion.
    Completed {
        login_id: Option<String>,
        success: bool,
    },
    /// A completion arrived while the start request was pending. It takes
    /// effect only when that request confirms the same provider login ID.
    Deferred,
    /// A different or retired login. It cannot complete this client's login.
    Unmatched,
    Other(Value),
}

#[derive(PartialEq, Eq)]
enum Phase {
    Fresh,
    Initializing,
    Accepted,
    Ready,
}

/// Use one client per connection. Drop it on disconnect, ambiguous delivery
/// or malformed input. A new connection must never inherit pending requests.
pub struct Client {
    prefix: String,
    next: u64,
    phase: Phase,
    pending: BTreeMap<String, Pending>,
    login: login::Flow,
    discovery: Option<models::Traversal>,
    configured_effort: Option<String>,
    skills_announced: bool,
    account_stamp: Option<[u8; 32]>,
    compaction: Option<history::Compaction>,
    threads: threads::State,
    #[cfg(feature = "codex-mcp")]
    mcp: mcp::State,
}

impl Client {
    /// Prepare a new connection with its own request namespace.
    ///
    /// # Errors
    /// Returns an error if a fresh namespace cannot be allocated.
    pub fn new() -> Result<Self> {
        let mut nonce = [0; 16];
        getrandom::fill(&mut nonce).map_err(|_| invalid())?;
        Ok(Self {
            prefix: format!("account-{:032x}-", u128::from_be_bytes(nonce)),
            next: 0,
            phase: Phase::Fresh,
            pending: BTreeMap::new(),
            login: login::Flow::default(),
            discovery: None,
            configured_effort: None,
            skills_announced: false,
            account_stamp: None,
            compaction: None,
            threads: threads::State::default(),
            #[cfg(feature = "codex-mcp")]
            mcp: mcp::State::default(),
        })
    }

    /// Attach to an already initialized connection owned by this host.
    ///
    /// # Errors
    /// Returns an error if a fresh namespace cannot be allocated.
    pub fn attached() -> Result<Self> {
        Ok(Self {
            phase: Phase::Ready,
            ..Self::new()?
        })
    }

    /// Start the handshake with host-selected identity and capabilities.
    ///
    /// # Errors
    /// Rejects a second handshake, an invalid identity or oversized frame.
    pub fn initialize(
        &mut self,
        client: &relay::Client<'_>,
        title: Option<&str>,
        capabilities: Option<Value>,
    ) -> Result<Value> {
        if self.phase != Phase::Fresh
            || client.name.trim().is_empty()
            || client.version.trim().is_empty()
            || capabilities.as_ref().is_some_and(|v| !v.is_object())
        {
            return Err(invalid());
        }
        let params = super::initialize(client.name, client.version, title, capabilities);
        let request = self.request(Operation::Initialize, Some(params))?;
        self.phase = Phase::Initializing;
        Ok(request)
    }

    /// Complete a handshake after inspecting and accepting the server identity.
    ///
    /// # Errors
    /// Requires a successful initialization reply.
    pub fn initialized(&mut self) -> Result<Value> {
        if self.phase != Phase::Accepted {
            return Err(invalid());
        }
        self.phase = Phase::Ready;
        Ok(json!({"method":"initialized"}))
    }

    /// Read current status. Refresh only on explicit host request.
    ///
    /// # Errors
    /// Requires a ready connection and a free request slot.
    pub fn read(&mut self, refresh: bool) -> Result<Value> {
        self.request(Operation::Read, Some(json!({"refreshToken":refresh})))
    }

    /// Fetch current rate-limit windows and provider-specific buckets.
    ///
    /// # Errors
    /// Requires a ready connection and a free request slot.
    pub fn limits(&mut self) -> Result<Value> {
        self.request(Operation::Limits, None)
    }

    /// Fetch account activity, preserving the provider's daily breakdown.
    ///
    /// # Errors
    /// Requires a ready connection and a free request slot.
    pub fn usage(&mut self) -> Result<Value> {
        self.request(Operation::Usage, None)
    }

    fn outstanding(&self, operation: Operation) -> bool {
        self.pending
            .values()
            .any(|item| item.operation == operation && !item.stale)
    }

    fn request(&mut self, operation: Operation, params: Option<Value>) -> Result<Value> {
        self.request_at(operation, params, None)
    }

    fn request_at(
        &mut self,
        operation: Operation,
        params: Option<Value>,
        cwd: Option<String>,
    ) -> Result<Value> {
        if (operation != Operation::Initialize && self.phase != Phase::Ready)
            || (self.threads.busy() && !matches!(operation, Operation::Thread(_)))
            || self.pending.len() >= MAX_PENDING
        {
            return Err(invalid());
        }
        self.next = self.next.checked_add(1).ok_or_else(invalid)?;
        let id = format!("{}{}", self.prefix, self.next);
        let mut frame = json!({"id":id,"method":operation.method()});
        if let Some(params) = params {
            frame["params"] = params;
        }
        bounded(&frame)?;
        if operation.snapshot() {
            for item in self.pending.values_mut() {
                if item.operation == operation && item.cwd == cwd {
                    item.stale = true;
                }
            }
        }
        self.pending.insert(
            id,
            Pending {
                operation,
                cwd,
                stale: false,
            },
        );
        Ok(frame)
    }

    fn invalidate(&mut self, scope: Option<Operation>) {
        if scope.is_none() {
            #[cfg(feature = "codex-mcp")]
            self.mcp.invalidate();
            self.account_stamp = None;
            self.configured_effort = None;
            self.threads = threads::State::default();
            self.compaction = None;
            self.discovery = None;
            self.skills_announced = false;
        }
        for item in self.pending.values_mut() {
            if scope.is_none()
                && matches!(
                    item.operation,
                    Operation::Inject
                        | Operation::Compact
                        | Operation::Feedback
                        | Operation::Thread(_)
                )
            {
                item.stale = true;
            }
            #[cfg(feature = "codex-mcp")]
            if scope.is_none() && matches!(item.operation, Operation::Mcp(_)) {
                item.stale = true;
            }
            if item.operation.snapshot() && scope.is_none_or(|kind| kind == item.operation) {
                item.stale = true;
            }
        }
    }

    /// Dispatch one bounded record. Foreign responses and server requests
    /// retain their original payload. Duplicate local responses are errors.
    ///
    /// # Errors
    /// Rejects oversized, malformed or uncorrelated local records. Retire
    /// this client and its transport on any protocol error.
    pub fn receive(&mut self, mut frame: Value) -> Result<Event> {
        bounded(&frame)?;
        if frame.get("method").is_some() {
            if !frame["method"].is_string()
                || frame.get("result").is_some()
                || frame.get("error").is_some()
            {
                return Err(invalid());
            }
            if frame.get("id").is_some() {
                return Ok(Event::Other(frame));
            }
            return self.notice(frame);
        }
        let Some(id) = frame["id"]
            .as_str()
            .filter(|id| id.starts_with(&self.prefix))
        else {
            return Ok(Event::Other(frame));
        };
        let id = id.to_owned();
        let Pending {
            operation,
            cwd,
            stale,
        } = self.pending.remove(&id).ok_or_else(invalid)?;
        let result = match (frame.get("result"), frame.get("error")) {
            (Some(_), None) | (None, Some(_)) if stale => Reply::Stale,
            (None, Some(e)) if e.is_object() && matches!(operation, Operation::Thread(_)) => {
                Reply::Thread(self.threads.advance(Err(e))?)
            }
            (None, Some(e)) if e.is_object() => {
                if operation == Operation::Initialize {
                    self.phase = Phase::Fresh;
                }
                if matches!(operation, Operation::Start(_)) {
                    self.login = login::Flow::default();
                }
                if operation == Operation::Models {
                    self.discovery = None;
                }
                if operation == Operation::Compact {
                    self.compaction = None;
                }
                #[cfg(feature = "codex-mcp")]
                if let Operation::Mcp(action) = operation {
                    self.mcp.failed(action);
                }
                Reply::Failed {
                    code: e.get("code").and_then(Value::as_i64),
                }
            }
            (Some(value), None) if value.is_object() => {
                self.reply(operation, cwd, frame["result"].take())?
            }
            _ => return Err(invalid()),
        };
        Ok(Event::Reply {
            id,
            operation,
            result,
        })
    }

    fn reply(&mut self, operation: Operation, cwd: Option<String>, data: Value) -> Result<Reply> {
        match operation {
            Operation::Initialize => {
                self.phase = Phase::Accepted;
                Ok(Reply::Server(data))
            }
            Operation::Read => {
                let account = Account::parse(data)?;
                // Detect silent account switches without retaining identity fields.
                let stamp: [u8; 32] =
                    Sha256::digest(serde_json::to_vec(account.raw()).map_err(|_| invalid())?)
                        .into();
                if self.account_stamp.is_some_and(|old| old != stamp) {
                    self.invalidate(None);
                }
                self.account_stamp = Some(stamp);
                Ok(Reply::Account(account))
            }
            Operation::Providers => discovery::providers(data),
            Operation::Models => self.models_reply(data),
            Operation::Inject => Ok(Reply::Injected),
            Operation::Compact => {
                self.compaction.as_mut().ok_or_else(invalid)?.accepted = true;
                Ok(Reply::CompactStarted)
            }
            Operation::Feedback => Receipt::parse(&data).map(Reply::Feedback),
            Operation::Thread(_) => self.threads.advance(Ok(data)).map(Reply::Thread),
            #[cfg(feature = "codex-mcp")]
            Operation::Mcp(action) => self.mcp.reply(action, data).map(Reply::Mcp),
            Operation::Config => {
                let settings = Settings::parse(cwd, data)?;
                if settings.cwd().is_none() {
                    self.configured_effort = settings.config()["model_reasoning_effort"]
                        .as_str()
                        .filter(|value| value.len() <= 512)
                        .map(str::to_owned);
                }
                Ok(Reply::Config(settings))
            }
            Operation::Requirements => Requirements::parse(data).map(Reply::Requirements),
            Operation::Plugins => Plugins::parse(data).map(Reply::Plugins),
            Operation::Skills => Skills::parse(cwd.ok_or_else(invalid)?, data).map(Reply::Skills),
            Operation::Limits => Limits::parse(data).map(Reply::Limits),
            Operation::Usage => Ok(Reply::Usage(data)),
            Operation::Start(method) => self.started(method, &data),
            Operation::Cancel => self.canceled(&data),
            Operation::Logout => {
                self.invalidate(None);
                Ok(Reply::LoggedOut)
            }
        }
    }

    fn notice(&mut self, mut frame: Value) -> Result<Event> {
        self.threads.observe(&frame);
        if let Some(compaction) = &mut self.compaction {
            compaction.observe(&frame)?;
        }
        match frame["method"].as_str() {
            Some("account/updated") => {
                let data = frame["params"].take();
                let mode = data.get("authMode").ok_or_else(invalid)?;
                if !(mode.is_null() || mode.is_string()) {
                    return Err(invalid());
                }
                self.invalidate(None);
                Ok(Event::Updated(data))
            }
            Some("account/rateLimits/updated") => {
                let limits = Limits::parse(frame["params"].take())?;
                self.invalidate(Some(Operation::Limits));
                Ok(Event::Limits(limits))
            }
            Some("account/login/completed") => self.completed(&frame["params"]),
            #[cfg(feature = "codex-mcp")]
            Some("mcpServer/oauthLogin/completed") if self.mcp.busy() => self.mcp.completed(frame),
            Some("skills/changed") => {
                self.skills_announced = true;
                self.invalidate(Some(Operation::Skills));
                Ok(Event::SkillsChanged)
            }
            Some("model/list/changed") => {
                self.discovery = None;
                self.invalidate(Some(Operation::Models));
                Ok(Event::ModelsChanged(frame["params"].take()))
            }
            _ => Ok(Event::Other(frame)),
        }
    }
}
