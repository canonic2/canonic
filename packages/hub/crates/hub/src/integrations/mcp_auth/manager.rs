//! The per-user MCP manager process: serves the loopback passthrough, answers
//! session commands, and stays running while any session is stored or any
//! passthrough request or remote login is under way.

use super::{
    home::{Home, Overrides},
    protocol::{CAPABILITY, Call, PROTOCOL},
    record::Records,
    sessions::Sessions,
    settings::Settings,
    store,
};
use anyhow::{Context, Result};
use canonic_supervisor_kit::{
    Error as RuntimeError,
    core::{Admission, ExitPolicy},
    endpoint::{Lease, Root},
    protocol::{Control, Identity, ProductError, Request},
    server::{self, Context as Dispatch, Handler},
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

/// A manager that cannot take the lease at once exits: another one won the
/// start, and a late winner would otherwise outlive a stopped manager.
/// Clients activate a replacement only after the old manager releases the lease.
const LEASE_WAIT: Duration = Duration::ZERO;

#[derive(Clone)]
pub(super) struct Manager {
    pub(super) identity: Identity,
    pub(super) rpc_nonce: String,
    pub(super) admission: Admission,
    pub(super) sessions: Arc<Sessions>,
    pub(super) passthrough: Option<super::transport::Client>,
    handover: Arc<super::handover::Coordinator>,
    presence: Arc<super::presence::Presence>,
}

fn refusal(message: impl Into<String>) -> ProductError {
    ProductError(json!({"error": message.into()}))
}

impl Handler for Manager {
    fn open(
        &self,
        request: &Request,
        context: &Dispatch<'_>,
    ) -> Result<canonic_supervisor_kit::connection::Handoff, ProductError> {
        if !request
            .requires
            .iter()
            .any(|capability| capability == super::access::CAP)
        {
            return Err(refusal("Unknown auth connection"));
        }
        let envelope: super::access::Envelope = serde_json::from_value(
            request
                .payload
                .get("auth_authority")
                .cloned()
                .unwrap_or(Value::Null),
        )
        .map_err(|_| refusal("Invalid private credential operation"))?;
        if envelope.owner != self.identity.manager_id {
            return Err(ProductError(
                json!({"code":"auth_authority_changed","error":"Credential authority changed"}),
            ));
        }
        if envelope.nonce != self.rpc_nonce {
            return Err(refusal("Invalid private credential authority"));
        }
        self.presence.admitted(
            context
                .permit
                .hold()
                .map_err(|_| refusal("Auth manager is stopping"))?,
        );
        let scope = self.sessions.begin_rpc(
            context
                .permit
                .hold()
                .map_err(|_| refusal("Auth manager is stopping"))?,
        );
        let manager = self.clone();
        Ok(canonic_supervisor_kit::connection::Handoff::new(
            json!({"accepted":true}),
            move |connection| {
                let _ = std::thread::Builder::new()
                    .name("hub-auth-operation".into())
                    .spawn(move || {
                        let _scope = scope;
                        let until = std::time::Instant::now() + Duration::from_secs(95);
                        let reply_stage = match &envelope.operation {
                            super::access::Operation::Refresh { .. } => Some("local_refresh_reply"),
                            super::access::Operation::Rejected { .. } => {
                                Some("remote_refresh_reply")
                            }
                            _ => None,
                        };
                        let result = super::access::dispatch(
                            &manager.sessions,
                            envelope.operation,
                            &manager.admission,
                        )
                        .map(super::private_wire::Payload);
                        if let Some(stage) = reply_stage
                            && manager
                                .handover
                                .checkpoint(&manager.identity.manager_id, stage, until)
                                .is_err()
                        {
                            return;
                        }
                        if let Ok(bytes) = canonic_supervisor_kit::frame::encode_json(
                            &result,
                            super::access::FRAME,
                        ) {
                            let bytes = zeroize::Zeroizing::new(bytes);
                            let mut wire = canonic_supervisor_kit::frame::Deadline::new(
                                connection.stream(),
                                until,
                            );
                            let _ = canonic_supervisor_kit::frame::write(
                                &mut wire,
                                &bytes,
                                super::access::FRAME,
                            );
                        }
                    });
            },
        ))
    }
    fn extensions(&self) -> &[&str] {
        &[
            "auth_retire_if_empty",
            "auth_handover_status",
            "auth_handover_prepare",
        ]
    }

    fn control_role(&self, _: &Control) -> canonic_supervisor_kit::core::ControlRole {
        canonic_supervisor_kit::core::ControlRole::Inspection
    }

    fn control(&self, request: &Control, _: &Dispatch<'_>) -> Result<Value, ProductError> {
        if request.manager_id.as_deref() != Some(self.identity.manager_id.as_str()) {
            return Err(ProductError(
                json!({"code":"stale_manager","error":"Stale auth manager incarnation"}),
            ));
        }
        if request.action == "auth_handover_status" && request.arguments.is_null() {
            return self
                .handover
                .status()
                .map_err(|error| refusal(error.to_string()));
        }
        if request.action == "auth_handover_prepare" {
            return self
                .handover
                .prepare(self, request.arguments.clone())
                .map_err(|error| refusal(error.to_string()));
        }
        if request.action != "auth_retire_if_empty" || !request.arguments.is_null() {
            return Err(refusal("Invalid auth manager control"));
        }
        if let Some(transport) = &self.passthrough
            && !transport.pause_idle().unwrap_or(false)
        {
            return Ok(json!({"retired":false}));
        }
        let mut preparation = self.sessions.authority.prepare();
        self.presence.pause();
        let settled = preparation
            .as_ref()
            .is_ok_and(canonic_supervisor_kit::core::Quiescence::ready);
        let retired = settled && self.sessions.retire_stored_if_empty();
        if retired {
            preparation
                .as_mut()
                .map_err(|error| refusal(error.to_string()))?
                .fence()
                .map_err(|error| refusal(error.to_string()))?;
            self.sessions.stop();
            self.sessions
                .authority
                .release()
                .map_err(|error| refusal(error.to_string()))?;
        }
        if let Some(transport) = &self.passthrough {
            if retired {
                let _ = transport.stop();
                transport.detach();
            } else {
                self.presence.resume();
                let _ = transport.resume();
            }
        }
        Ok(json!({"retired":retired}))
    }
    fn call(&self, request: &Request, _: &Dispatch<'_>) -> Result<Value, ProductError> {
        if request
            .requires
            .iter()
            .any(|capability| capability == super::access::CAP)
        {
            return Err(refusal("Private credentials require an owned connection"));
        }
        let call: Call = serde_json::from_value(request.payload.clone())
            .map_err(|_| refusal("Unknown request"))?;
        match call {
            Call::List {
                page,
                projects,
                user_only,
            } => self
                .sessions
                .page(&page, projects.as_deref(), user_only)
                .map_err(|error| refusal(error.to_string())),
            // Beside the view, which earlier commands read with no unknown fields.
            Call::Show { key } => Ok(json!({
                "session": self.sessions.find(&key),
                "store_failure": self.sessions.store_failure(&key),
            })),
            Call::Logout { key } => self
                .sessions
                .logout(&key)
                .map(|existed| json!({"logged_out": existed}))
                .map_err(|error| refusal(format!("{error:#}"))),
        }
    }

    fn observer(&self, request: &Request) -> bool {
        matches!(
            serde_json::from_value::<Call>(request.payload.clone()),
            Ok(Call::List { .. } | Call::Show { .. })
        )
    }

    fn blockers(&self) -> Value {
        let handover=self.handover.status().ok().map(|status|json!({"latest":status["attempts"].as_array().and_then(|attempts|attempts.last()),"fingerprint":status["fingerprint"]}));
        let transport = self
            .passthrough
            .as_ref()
            .and_then(|transport| transport.status().ok());
        json!({
            "sessions": self.sessions.count().load(Ordering::SeqCst),
            "passthrough": transport.as_ref().and_then(|status|status["port"].as_u64()),
            "workspace_mcp": transport.as_ref().is_some_and(|status| status["workspace_mcp"] == true),
            "workspace_mcp_catalog": transport.is_some_and(|status| status["workspace_mcp_catalog"] == true),
            "pid": std::process::id(),
            "handover":handover,
        })
    }

    fn drain(&self) {
        self.handover.cancel(&self.identity, &self.admission);
        self.sessions.stop();
        if !self.admission.snapshot().handover_fenced
            && let Some(passthrough) = &self.passthrough
        {
            let _ = passthrough.stop();
            passthrough.detach();
        }
    }
}

/// How long a manager with nothing stored and nothing in flight waits before
/// exiting, so the agent whose headers helper started it can log in.
const EMPTY_GRACE: Duration = Duration::from_secs(10);
pub(super) const TEST_EMPTY_GRACE: &str = "HUB_TEST_AUTH_EMPTY_GRACE_MS";

fn empty_grace() -> Duration {
    if cfg!(debug_assertions)
        && let Ok(value) = std::env::var(TEST_EMPTY_GRACE)
        && let Ok(milliseconds) = value.parse::<u64>()
        && (1..=10_000).contains(&milliseconds)
    {
        return Duration::from_millis(milliseconds);
    }
    EMPTY_GRACE
}

/// Stay running while any session is stored; passthrough requests and remote
/// logins hold the manager through admission.
struct Stored {
    count: Arc<AtomicUsize>,
    grace: Duration,
}

impl ExitPolicy for Stored {
    fn exit(&self, idle: Duration) -> bool {
        self.count.load(Ordering::SeqCst) == 0 && idle >= self.grace
    }

    fn next_check(&self, idle: Duration) -> Option<Duration> {
        (self.count.load(Ordering::SeqCst) == 0).then(|| self.grace.saturating_sub(idle))
    }
}

/// The identity a manager of this build advertises.
pub(crate) fn identity() -> canonic_supervisor_kit::Result<Identity> {
    Identity::new(
        env!("CARGO_PKG_VERSION").to_owned(),
        PROTOCOL,
        vec![
            CAPABILITY.to_owned(),
            super::access::CAP.into(),
            "hub-auth-stored-retirement-v1".into(),
            super::handover::CAP.into(),
        ],
    )
}

/// The manager's private root, `~/.hub/run/`, created if missing.
pub(crate) fn root(home: &Home, create: bool) -> Result<Root> {
    if create {
        home.private_dir(&home.run())?;
    }
    let root = Root::explicit(home.run()).context("Locate the manager's directory")?;
    if create {
        root.prepare().context("Prepare the manager's directory")?;
    }
    Ok(root)
}

/// Run the manager in this process until it exits.
pub(crate) fn serve() -> Result<()> {
    let overrides = Overrides::from_environment();
    let home = Home::locate(&overrides)?;
    let root = root(&home, true)?;
    let lease = match Lease::acquire(&root, LEASE_WAIT) {
        Ok(lease) => lease,
        // Another manager won the start; every agent reaches it.
        Err(RuntimeError::AlreadyRunning) => return Ok(()),
        Err(error) => return Err(error).context("Acquire the manager lease"),
    };
    run(home, overrides, lease, identity()?, None, None, None)
}

#[expect(
    clippy::too_many_lines,
    reason = "Keep credential exclusion, restored obligations, resource adoption and readiness in one initialization sequence"
)]
pub(super) fn run(
    home: Home,
    overrides: Overrides,
    lease: Lease,
    identity: Identity,
    transfer: Option<super::handover::Transfer>,
    inventory: Option<super::sessions::Inventory>,
    activation: Option<super::handover::Activation>,
) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _phase = crate::interface::trace::span("auth.startup.session_transfer");
        crate::execution::process::ownership::acquired(
            &lease,
            &root(&home, false)?,
            "user_manager",
        )?;
    }
    let settings = Settings::load(&home.settings())?;
    let port = settings.port();
    let admission = Admission::new();
    let rpc_nonce = transfer.as_ref().map_or_else(
        || {
            super::sessions::grants_token()
                .map(|token| token.to_string())
                .map_err(|_| anyhow::anyhow!("No private auth authority identity"))
        },
        |transfer| Ok(transfer.authority_nonce.clone()),
    )?;
    let authority = {
        let _phase = crate::interface::trace::span("auth.startup.writer");
        super::authority::Authority::acquire(&home)
            .context("Acquire credential authority during auth manager initialization")?
    };
    if transfer.is_none() {
        super::handover::admit_start(&home)?;
    } else if let Some(transfer) = &transfer {
        super::handover::write(&home, transfer)
            .context("Reconcile committed auth ownership under writer exclusion")?;
    }
    let sessions = Sessions::new(
        Records::new(home.clone()),
        store::select(overrides.credential_store.as_deref()),
        settings,
        admission.clone(),
        authority,
    );
    let problems = {
        let _phase = crate::interface::trace::span("auth.startup.sessions");
        sessions.load().context("Load auth manager sessions")?
    };
    for problem in problems {
        eprintln!("hub mcp auth manager: {problem}");
    }
    if let Some(inventory) = inventory {
        sessions
            .restore(inventory)
            .context("Restore auth manager inventory")?;
    }
    // Commands still work when another program holds the port; the headers
    // helper reports that the passthrough does not answer.
    let destination = super::transport::Destination {
        owner: identity.manager_id.clone(),
        nonce: rpc_nonce.clone(),
    };
    let resource = {
        let _phase = crate::interface::trace::span("auth.startup.transport");
        match &transfer {
            Some(transfer) => super::transport::Client::adopt(
                &home,
                transfer.transport.clone(),
                &transfer.source,
                &transfer.id,
                &destination,
            ),
            None => super::transport::Client::launch(&home, &overrides, &destination, port),
        }
    };
    let passthrough = match resource {
        Ok(passthrough) => Some(passthrough),
        Err(error) => {
            eprintln!("hub mcp auth manager: cannot listen on 127.0.0.1:{port}: {error}");
            if transfer.is_some() {
                sessions.stop();
                return Err(error);
            }
            None
        }
    };
    let presence = super::presence::Presence::new(&admission)?;
    if let Some(transport) = &passthrough {
        transport.watch_loss(
            admission.clone(),
            Arc::clone(&presence),
            Arc::clone(&sessions),
        )?;
    } else {
        presence.pause();
    }
    if let Some(transfer) = &transfer {
        super::handover::point(
            &home,
            &transfer.id,
            "partial_adoption",
            std::time::Instant::now()
                + Duration::from_secs(transfer.expires.saturating_sub(super::record::now())),
        )?;
    }
    sessions.schedule()?;
    if let Some(mut transfer) = transfer {
        anyhow::ensure!(
            super::record::now() <= transfer.expires,
            "Auth activation expired before readiness"
        );
        transfer.phase = super::handover::Phase::Active;
        super::handover::write(&home, &transfer)?;
    }
    let handover = super::handover::Coordinator::new(home, overrides)?;
    drop(activation);
    let manager = Arc::new(Manager {
        identity: identity.clone(),
        rpc_nonce,
        admission: admission.clone(),
        sessions: Arc::clone(&sessions),
        passthrough,
        handover,
        presence,
    });
    let policy = Stored {
        count: sessions.count(),
        grace: empty_grace(),
    };
    let options = server::Options {
        connection_capacity: 256,
        frame_limit: super::access::FRAME,
        ..server::Options::default()
    };
    let result = server::serve(
        lease,
        identity,
        admission.clone(),
        manager.clone(),
        &policy,
        options,
    )
    .context("Run the manager");
    sessions.stop();
    if !admission.snapshot().handover_fenced
        && let Some(transport) = &manager.passthrough
    {
        let _ = transport.stop();
        transport.detach();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_manager_exits_after_the_grace_and_a_stored_session_keeps_it() {
        let count = Arc::new(AtomicUsize::new(0));
        let policy = Stored {
            count: Arc::clone(&count),
            grace: EMPTY_GRACE,
        };
        let early = EMPTY_GRACE.saturating_sub(Duration::from_secs(1));
        assert!(!policy.exit(early));
        assert_eq!(policy.next_check(early), Some(Duration::from_secs(1)));
        assert!(policy.exit(EMPTY_GRACE));
        count.store(1, Ordering::SeqCst);
        assert!(!policy.exit(EMPTY_GRACE * 100));
        assert_eq!(policy.next_check(EMPTY_GRACE), None);
    }
}
