//! Blocking exchanges with the user's manager through
//! `canonic-supervisor-kit`: finding or starting a compatible manager,
//! release retirement and protocol replacement, one-shot and control requests
//! and MCP attachments. Callers run these on Tokio's blocking pool.
use super::super::{
    PROTOCOL, RELEASE,
    host::{self, absent, draining, outcome_unknown, overloaded, unavailable},
    storage, wire,
};
use crate::error::{Error, Result};
use canonic_supervisor_kit::{
    self as runtime, Error as Failure,
    client::{self, Options, Upgrade},
    endpoint::Root,
    launch::Spawn,
    net::Stream,
    protocol::{Code, Control, Identity, Reply, Request, VERSION_RETIREMENT},
    version::Version,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// The data root and whether this request may start an absent manager.
pub(super) struct Target {
    data: PathBuf,
    root: Root,
    start: bool,
}

#[cfg(target_os = "macos")]
enum HandoverOffer {
    Unsupported,
    Deferred,
    Pending,
    Stale,
    Committed(String),
}

fn upgrade_pending(holders: Value) -> Error {
    let mut error = Error::new(
        "OWNER_UPGRADE_PENDING",
        "The running manager is incompatible and still busy. Let its work finish or run testrun manager drain, then retry",
    )
    .details(json!({"admitted":false,"holders":holders}));
    error.retryable = true;
    error
}

/// A library request ID for Testrun's request ID: the same text when the
/// library accepts it, otherwise a stable digest. Deduplication keys on
/// Testrun's own ID inside the payload.
fn request_id(id: &Value) -> String {
    match id.as_str() {
        Some(id)
            if !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_".contains(&c)) =>
        {
            id.to_owned()
        }
        Some(id) => {
            format!("t{}", crate::hex::encode(&Sha256::digest(id.as_bytes())))[..41].to_owned()
        }
        None => uuid::Uuid::new_v4().to_string(),
    }
}

/// The reply wait can outlive a device queue. Keep a limit when the caller
/// supplied one or when this is a CLI request.
pub(super) fn result_timeout(message: &Value) -> Option<Duration> {
    message["deadlineMs"]
        .as_u64()
        .map(|remaining| Duration::from_millis(remaining) + Duration::from_secs(15))
        .or_else(|| (message["client"]["kind"] != "mcp").then_some(Duration::from_secs(900)))
}

#[cfg(test)]
#[test]
fn result_wait_keeps_cli_and_explicit_budgets() {
    assert_eq!(result_timeout(&json!({"client":{"kind":"mcp"}})), None);
    assert_eq!(
        result_timeout(&json!({"client":{"kind":"cli"}})),
        Some(Duration::from_secs(900))
    );
    assert_eq!(
        result_timeout(&json!({"client":{"kind":"mcp"},"deadlineMs":2000})),
        Some(Duration::from_secs(17))
    );
}

#[cfg(all(test, unix))]
#[test]
fn a_reply_lost_with_its_manager_names_the_exit_and_its_log() {
    let state = crate::managed::tests::root();
    let target = Target::new(state.path(), false).unwrap();
    let error = target.lost_reply(&json!("acme-request"));
    assert_eq!(error.code, "OUTCOME_UNKNOWN");
    let details = error.details.unwrap();
    assert_eq!(details["requestId"], "acme-request");
    assert_eq!(details["cause"], "process_exited");
    assert_eq!(details["log"], json!(state.path().join("owner.log")));
}

fn options(io: Duration) -> Options {
    Options {
        io,
        frame_limit: wire::MAX_REQUEST_FRAME,
        ..Options::default()
    }
}

fn control(action: &str, manager: Option<&Identity>, arguments: Value) -> Control {
    Control {
        control_version: runtime::protocol::CONTROL_VERSION,
        request_id: uuid::Uuid::new_v4().to_string(),
        action: action.into(),
        requires: vec![],
        manager_id: manager.map(|identity| identity.manager_id.clone()),
        arguments,
    }
}

fn retirement_request(identity: &Identity) -> Option<Control> {
    if identity.build == RELEASE {
        return None;
    }
    let newer = Version::parse(RELEASE)
        .ok()?
        .is_newer_than(&Version::parse(&identity.build).ok()?);
    let requires = vec![VERSION_RETIREMENT.to_owned()];
    (newer && identity.require(PROTOCOL, &requires).is_ok()).then(|| Control {
        requires,
        ..control(
            "retire_if_older",
            Some(identity),
            json!({"version":RELEASE}),
        )
    })
}

fn has_product_work(status: &Value, identity: &Identity) -> bool {
    let lifetime = &status["lifetime"];
    let (Some(work), Some(held), Some(attachments)) = (
        lifetime["work"].as_u64(),
        lifetime["held"].as_u64(),
        status["connections"]["transferred"].as_u64(),
    ) else {
        return false;
    };
    // Testrun only hands off MCP presence streams. They close once retirement
    // is pending, so they do not justify admitting new work on the predecessor.
    status["identity"]["manager_id"] == identity.manager_id
        && matches!(lifetime["state"].as_str(), Some("serving" | "idle"))
        && (work > 0 || held > attachments)
}

fn pause_release(deadline: Instant) {
    std::thread::sleep(
        Duration::from_millis(25).min(deadline.saturating_duration_since(Instant::now())),
    );
}

impl Target {
    pub(super) fn new(data: &Path, start: bool) -> Result<Self> {
        Ok(Self {
            data: data.to_owned(),
            root: host::root(data)?,
            start,
        })
    }

    /// Start `testrun managed-owner` detached, with this client's environment:
    /// native tool paths come from the client that started the manager. The
    /// device set travels with each request instead.
    fn launcher(&self) -> Result<Spawn> {
        storage::directory(&self.data)?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.data.join("owner.log"))
            .map_err(|_| Error::new("HOST_IO", "Cannot open the manager log"))?;
        let mut args: Vec<OsString> = vec!["managed-owner".into(), "--root".into()];
        args.push(self.data.clone().into_os_string());
        Ok(Spawn {
            args,
            environment: std::env::vars_os()
                .filter(|(name, _)| name != "TESTRUN_SIMULATOR_DEVICE_SET")
                .collect(),
            log,
            directory: self.data.clone(),
        })
    }

    /// The running manager's identity and whether it is draining, starting
    /// one when allowed and waiting out one that is exiting. Any protocol is
    /// accepted, and a draining manager too: its control subset still
    /// answers whatever the protocol.
    fn reach_any(&self) -> Result<(Identity, bool)> {
        let status = match self.status()? {
            Some(status) => status,
            None => return self.start_or_absent().map(|identity| (identity, false)),
        };
        let lifetime = &status["lifetime"];
        let exiting = lifetime["state"] == "exiting"
            || (lifetime["state"] == "draining" && lifetime["work"] == 0 && lifetime["held"] == 0);
        if exiting {
            return self.start_or_absent().map(|identity| (identity, false));
        }
        let identity =
            serde_json::from_value(status["identity"].clone()).map_err(|_| unavailable())?;
        Ok((identity, lifetime["state"] == "draining"))
    }

    /// The running manager's status, or `None` when none serves the root.
    /// A held lease without a socket is a manager still starting: wait for
    /// it, within the readiness budget, instead of reporting it absent.
    fn status(&self) -> Result<Option<Value>> {
        let probe = options(Duration::from_secs(3));
        let deadline = std::time::Instant::now() + Options::default().readiness;
        let mut delay = Duration::from_millis(2);
        loop {
            match client::control(&self.root, &control("status", None, Value::Null), &probe) {
                Ok(reply) if reply.code.is_none() => return Ok(Some(reply.data)),
                Ok(_) => return Err(unavailable()),
                Err(Failure::Starting) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(delay);
                    delay = (delay * 2).min(Duration::from_millis(100));
                }
                Err(Failure::Starting) => return Err(unavailable()),
                Err(Failure::Absent | Failure::Draining) => return Ok(None),
                Err(error) => return Err(host::failure(&error)),
            }
        }
    }

    /// Describe a reply that never came, naming the manager's exit and its log
    /// when no manager holds the data root any more.
    pub(super) fn lost_reply(&self, request_id: &Value) -> Error {
        // The connection closes moments before an exiting manager is gone.
        let deadline = Instant::now() + Duration::from_millis(200);
        while self.root.leased().unwrap_or(true) {
            if Instant::now() >= deadline {
                return outcome_unknown(request_id);
            }
            pause_release(deadline);
        }
        host::outcome_lost_to_exit(request_id, &self.data.join("owner.log"))
    }

    /// Start the manager and wait for its readiness, or report it absent.
    fn start_or_absent(&self) -> Result<Identity> {
        if !self.start {
            return Err(absent());
        }
        self.start_manager(&Options::default())
    }

    fn start_manager(&self, options: &Options) -> Result<Identity> {
        let launcher = self.launcher()?;
        client::connect(&self.root, Some(&launcher), options).map_err(|error| match error {
            Failure::Draining => draining(),
            Failure::Starting => unavailable(),
            Failure::Exited(status) => host::exited(status, &self.data.join("owner.log")),
            error => host::failure(&error),
        })
    }

    /// Follow natural retirement within one readiness budget. Control loss
    /// can only obscure the retirement, never admission of the user's call.
    fn select_release(&self) -> Result<()> {
        let deadline = Instant::now() + Options::default().readiness;
        let mut retirement = None;
        #[cfg(target_os = "macos")]
        let mut committed = None;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(unavailable());
            }
            let probe = Options {
                readiness: remaining,
                ..Options::default()
            };
            let identity = match client::connect(&self.root, None, &probe) {
                Ok(identity) => identity,
                #[cfg(target_os = "macos")]
                Err(Failure::Absent | Failure::Starting | Failure::Draining)
                    if committed.is_some() =>
                {
                    pause_release(deadline);
                    continue;
                }
                Err(Failure::Draining) if retirement.is_none() => return Ok(()),
                Err(Failure::Absent | Failure::Starting | Failure::Draining) => self
                    .start_manager(&Options {
                        readiness: deadline.saturating_duration_since(Instant::now()),
                        ..Options::default()
                    })?,
                Err(Failure::Capacity | Failure::OutcomeUnknown(_)) => {
                    pause_release(deadline);
                    continue;
                }
                Err(error) => return Err(host::failure(&error)),
            };
            #[cfg(target_os = "macos")]
            if let Some((predecessor, successor)) = &committed {
                if &identity.manager_id == successor {
                    return Ok(());
                }
                if &identity.manager_id != predecessor {
                    return Err(Error::new("HANDOVER_RECONCILIATION", "A different manager acquired the lease after the transfer; inspect manager status before retrying")
                        .details(json!({"admitted":false,"dispatched":false})));
                }
                pause_release(deadline);
                continue;
            }
            if retirement.as_ref() != Some(&identity.manager_id) {
                let Some(retire) = retirement_request(&identity) else {
                    return Ok(());
                };
                #[cfg(target_os = "macos")]
                match self.offer_handover(&identity, deadline, remaining)? {
                    HandoverOffer::Unsupported => {}
                    HandoverOffer::Deferred => return Ok(()),
                    HandoverOffer::Stale => continue,
                    HandoverOffer::Pending => {
                        pause_release(deadline);
                        continue;
                    }
                    HandoverOffer::Committed(successor) => {
                        committed = Some((identity.manager_id.clone(), successor));
                        pause_release(deadline);
                        continue;
                    }
                }
                match client::control_before(&self.root, &retire, &probe, deadline) {
                    Ok(reply)
                        if reply.code.is_none() && reply.data["retirement_pending"] == true =>
                    {
                        retirement = Some(identity.manager_id.clone());
                    }
                    Ok(reply) if reply.code == Some(Code::StaleManager) => continue,
                    Err(
                        Failure::Incompatible
                        | Failure::Absent
                        | Failure::Starting
                        | Failure::Draining
                        | Failure::OutcomeUnknown(_)
                        | Failure::Capacity,
                    ) => {
                        pause_release(deadline);
                        continue;
                    }
                    Ok(reply) => return result(&reply).map(|_| ()),
                    Err(error) => return Err(host::failure(&error)),
                }
            }
            let status = control("status", Some(&identity), Value::Null);
            if let Ok(reply) = client::control_before(&self.root, &status, &probe, deadline)
                && has_product_work(&reply.data, &identity)
            {
                return Ok(());
            }
            pause_release(deadline);
        }
    }

    #[cfg(target_os = "macos")]
    fn offer_handover(
        &self,
        identity: &Identity,
        deadline: Instant,
        remaining: Duration,
    ) -> Result<HandoverOffer> {
        if !identity
            .capabilities
            .iter()
            .any(|capability| capability == super::super::handover::CAPABILITY)
        {
            return Ok(HandoverOffer::Unsupported);
        }
        let offer = control("handover_offer", Some(identity), json!({"build":RELEASE}));
        match client::control_before(&self.root, &offer, &options(remaining), deadline) {
            Ok(reply) if reply.code.is_none() => match reply.data["phase"].as_str() {
                Some("unsupported") => Ok(HandoverOffer::Unsupported),
                Some("deferred") => Ok(HandoverOffer::Deferred),
                Some("committed") => reply.data["successor"]
                    .as_str()
                    .map(|id| HandoverOffer::Committed(id.to_owned()))
                    .ok_or_else(unavailable),
                Some("reconciling") => Err(wire::error(&reply.data["error"])),
                _ => Ok(HandoverOffer::Pending),
            },
            Ok(reply) if reply.code == Some(Code::StaleManager) => Ok(HandoverOffer::Stale),
            Ok(reply) => result(&reply).map(|_| HandoverOffer::Deferred),
            Err(
                Failure::OutcomeUnknown(_)
                | Failure::Absent
                | Failure::Starting
                | Failure::Draining
                | Failure::Capacity,
            ) => Ok(HandoverOffer::Pending),
            Err(error) => Err(host::failure(&error)),
        }
    }

    /// A manager of this protocol with `requires`, replacing one of another
    /// protocol when this request may start one and the predecessor is empty.
    fn reach(&self, requires: &[String]) -> Result<Identity> {
        for _ in 0..3 {
            let (identity, draining_now) = self.reach_any()?;
            if identity.protocol != PROTOCOL {
                if !self.start {
                    return Err(Error::new(
                        "OWNER_INCOMPATIBLE",
                        "The running manager uses another protocol; retire it when empty or drain it",
                    )
                    .details(json!({"admitted":false,"identity":identity})));
                }
                // Already draining for an earlier replacement: wait for it.
                if draining_now {
                    return Err(upgrade_pending(Value::Null));
                }
                self.replace(requires)?;
                continue;
            }
            // A draining manager admits no new request; its successor will.
            if draining_now {
                return Err(draining());
            }
            if identity.require(PROTOCOL, requires).is_err() {
                if self.start
                    && requires.iter().any(|name| {
                        wire::is_browser_host_capability(name)
                            && !identity.capabilities.contains(name)
                    })
                {
                    // A same-version manager can lack the browser support needed by this host.
                    match self.built_in(
                        "retire_if_empty",
                        &identity,
                        &options(Duration::from_secs(3)),
                    ) {
                        Ok(status) if status["retired"] == true => {}
                        Ok(status) => return Err(upgrade_pending(status["blockers"].clone())),
                        Err(error) if error.code == "OWNER_ABSENT" => {}
                        Err(error) => return Err(error),
                    }
                    continue;
                }
                let missing = requires
                    .iter()
                    .find(|capability| !identity.capabilities.contains(capability))
                    .cloned()
                    .unwrap_or_default();
                return Err(Error::new(
                    "CAPABILITY_MISSING",
                    format!("The manager does not provide {missing}"),
                )
                .details(json!({"admitted":false,"identity":identity})));
            }
            return Ok(identity);
        }
        Err(unavailable())
    }

    fn replace(&self, requires: &[String]) -> Result<()> {
        let probe = options(Duration::from_secs(3));
        match client::upgrade(&self.root, PROTOCOL, requires, &probe) {
            Ok(Upgrade::Retired) | Err(Failure::StaleManager) => Ok(()),
            Ok(Upgrade::Busy {
                compatible: true, ..
            }) => Ok(()),
            Ok(Upgrade::Busy { blockers, .. }) => Err(upgrade_pending(blockers)),
            Err(Failure::Absent | Failure::Starting | Failure::Draining) => Ok(()),
            Err(error) => Err(host::failure(&error)),
        }
    }

    /// Deliver one product request once. Absence, a manager that is exiting
    /// and a refusal before admission are definite non-admission and allow
    /// another attempt with the same request ID; a lost acknowledgement or
    /// result never does.
    pub(super) fn submit(&self, message: &Value) -> Result<client::Admitted> {
        let requires: Vec<String> = message["requires"]
            .as_array()
            .map(|requires| {
                requires
                    .iter()
                    .filter_map(|capability| capability.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut request = Request {
            protocol: PROTOCOL,
            request_id: request_id(&message["requestId"]),
            requires,
            payload: message.clone(),
        };
        // An older manager reads the frame length before its capabilities
        // can be checked. Preflight only requests that need a larger frame.
        if matches!(
            canonic_mcp_kit::json::measure(&request, wire::LEGACY_MAX_FRAME, &|| Ok(())),
            Err(canonic_mcp_kit::json::EncodeError::TooLarge { .. })
        ) {
            if !request
                .requires
                .iter()
                .any(|capability| capability == wire::LARGE_FIXTURES)
            {
                request.requires.push(wire::LARGE_FIXTURES.into());
            }
            self.reach(&request.requires)?;
        }
        // After preflight, retry only after definite non-admission.
        let admission_timeout = result_timeout(message).unwrap_or_else(|| Options::default().io);
        for _ in 0..3 {
            if self.start {
                self.select_release()?;
            }
            if request
                .requires
                .iter()
                .any(|name| wire::is_browser_host_capability(name))
            {
                self.reach(&request.requires)?;
            }
            match client::submit(&self.root, &request, &options(admission_timeout)) {
                Ok(admitted) => return Ok(admitted),
                Err(
                    Failure::Draining | Failure::Absent | Failure::Starting | Failure::Incompatible,
                ) => {
                    self.reach(&request.requires)?;
                }
                Err(Failure::Refused(reply)) if reply.code == Some(Code::FrameTooLarge) => {
                    // The manager may have been replaced after preflight.
                    return Err(Error::new(
                        "INPUT_LIMIT",
                        "The manager refused the request frame size",
                    )
                    .details(json!({"admitted":false,"dispatched":false})));
                }
                Err(Failure::Refused(reply)) => {
                    return Err(result(&reply).err().unwrap_or_else(unavailable));
                }
                Err(failure) => {
                    return Err(outcome(Err(failure), &message["requestId"])
                        .err()
                        .unwrap_or_else(unavailable));
                }
            }
        }
        Err(unavailable())
    }

    /// One control, served by managers of any protocol; inspection carries
    /// a product request, whose protocol the manager checks. Extensions go
    /// straight to the manager; retire and drain name its incarnation.
    pub(super) fn control(&self, action: &str, arguments: Value) -> Result<Value> {
        let probe = options(Duration::from_secs(60));
        if !matches!(action, "retire" | "drain") {
            let request = control(action, None, arguments);
            let first = client::control(&self.root, &request, &probe);
            let reply = match first {
                Err(Failure::Absent | Failure::Starting | Failure::Draining) => {
                    // Start or wait for a manager when this request may,
                    // otherwise report it absent.
                    self.reach_any()?;
                    client::control(&self.root, &request, &probe)
                }
                reply => reply,
            };
            return match reply {
                Ok(reply) => result(&reply),
                Err(failure) => Err(host::failure(&failure)),
            };
        }
        let (identity, _) = self.reach_any()?;
        let (outcome, holders) = if action == "retire" {
            let reply = self.built_in("retire_if_empty", &identity, &probe)?;
            if reply["retired"] == true {
                return Ok(json!({"retired":true}));
            }
            (("retired", false), reply["blockers"].clone())
        } else {
            self.built_in("drain", &identity, &probe)?;
            let status = self.built_in("status", &identity, &probe)?;
            (("draining", true), status["blockers"].clone())
        };
        let mut holders = if holders.is_object() {
            holders
        } else {
            json!({})
        };
        holders[outcome.0] = json!(outcome.1);
        Ok(holders)
    }

    fn built_in(&self, action: &str, identity: &Identity, probe: &Options) -> Result<Value> {
        match client::control(
            &self.root,
            &control(action, Some(identity), Value::Null),
            probe,
        ) {
            Ok(reply) if reply.code.is_none() => Ok(reply.data),
            Ok(reply) if reply.code == Some(Code::StaleManager) => Err(absent()),
            Ok(reply) => result(&reply),
            // The manager exited meanwhile: nothing to retire or drain.
            Err(Failure::Absent | Failure::Draining) => Err(absent()),
            Err(error) => Err(host::failure(&error)),
        }
    }

    /// Open an MCP server's attachment: a handed-off connection the manager
    /// keeps until its EOF.
    pub(super) fn attach(&self, connection: &str, browser_host: Option<&str>) -> Result<Stream> {
        let request = Request {
            protocol: PROTOCOL,
            request_id: uuid::Uuid::new_v4().to_string(),
            requires: browser_host.into_iter().map(str::to_owned).collect(),
            payload: json!({"kind":"attach","client":{"kind":"mcp","connection":connection}}),
        };
        for attempt in 0..3 {
            if browser_host.is_some() || attempt > 0 {
                self.reach(&request.requires)?;
            }
            match client::open(&self.root, &request, &options(Duration::from_secs(10))) {
                Ok((_, stream)) => return Ok(stream),
                Err(Failure::HandoffRefused(reply)) => {
                    return Err(match reply.code {
                        Some(Code::Product) => wire::error(&reply.data),
                        Some(Code::Draining) => draining(),
                        _ => unavailable(),
                    });
                }
                Err(
                    Failure::Draining | Failure::Absent | Failure::Starting | Failure::Incompatible,
                ) => {}
                Err(Failure::Capacity) => return Err(overloaded()),
                Err(error) => return Err(host::failure(&error)),
            }
        }
        Err(unavailable())
    }
}

/// The product outcome of an admitted request's result.
pub(super) fn outcome(
    reply: std::result::Result<Reply, Failure>,
    request_id: &Value,
) -> Result<Value> {
    match reply {
        Ok(reply) => result(&reply),
        Err(Failure::Capacity) => Err(overloaded()),
        Err(Failure::OutcomeUnknown(_)) => Err(outcome_unknown(request_id)),
        Err(error) => Err(host::failure(&error)),
    }
}

/// A result frame's product outcome.
fn result(reply: &Reply) -> Result<Value> {
    match reply.code {
        None => Ok(reply.data.clone()),
        Some(Code::Product) => Err(wire::error(&reply.data)),
        Some(Code::UnknownAction) => Err(Error::new(
            "OWNER_PROTOCOL",
            "The running manager does not provide this control",
        )
        .details(json!({"reason":"unknown_action"}))),
        Some(Code::FrameTooLarge) => Err(Error::new(
            "OUTPUT_LIMIT",
            "The manager's reply exceeded the frame limit",
        )),
        Some(code) => Err(Error::new(
            "OWNER_PROTOCOL",
            format!("The manager refused the request: {code:?}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_supervisor_kit::{
        core::{Admission, IdleGrace},
        endpoint::Lease,
        protocol::ProductError,
        server::{self, Context, Handler},
    };
    use std::sync::Arc;

    struct MixedVersionBrowser;
    impl Handler for MixedVersionBrowser {
        fn call(
            &self,
            request: &Request,
            _: &Context<'_>,
        ) -> std::result::Result<Value, ProductError> {
            if request.payload["name"] == "browser_status" {
                return Ok(
                    json!({"operation":{"result":{"body":"x".repeat(wire::MAX_REPLY_FRAME)}}}),
                );
            }
            let args = &request.payload["args"]["request"];
            let argument = args["fixture"]["dataBase64"]
                .as_str()
                .or_else(|| args["argument"]["value"].as_str())
                .unwrap_or_default();
            Ok(json!({"bytes":argument.len()}))
        }
    }

    #[tokio::test]
    async fn arm_browser_connect_does_not_replace_a_busy_same_version_manager() {
        assert_busy_manager_refuses_browser_upgrade(wire::BROWSER_MACOS_ARM64).await;
    }

    #[tokio::test]
    async fn windows_arm64_browser_connect_does_not_replace_a_busy_same_version_manager() {
        assert_busy_manager_refuses_browser_upgrade(wire::BROWSER_WINDOWS_ARM64).await;
    }

    async fn assert_busy_manager_refuses_browser_upgrade(host_capability: &'static str) {
        let temporary = crate::managed::tests::root();
        let state = temporary.path().join("state");
        let lease = Lease::acquire(&host::root(&state).unwrap(), Duration::ZERO).unwrap();
        let identity =
            Identity::new(RELEASE.into(), PROTOCOL, vec!["browser_lifecycle".into()]).unwrap();
        let gate = Admission::new();
        let hold = gate.hold().unwrap();
        let serving = gate.clone();
        let running = tokio::task::spawn_blocking(move || {
            server::serve(
                lease,
                identity,
                serving,
                Arc::new(MixedVersionBrowser),
                &IdleGrace(Duration::from_secs(1)),
                server::Options::default(),
            )
        });
        host::wait_for_fixture_socket(&state, &running).await;
        let target = Target::new(&state, true).unwrap();
        let outcome = target.submit(&json!({
            "requestId":"acme-arm-browser",
            "requires":["browser_lifecycle",host_capability],
            "name":"browser_connect",
            "args":{"engine":"chrome"}
        }));
        let attachment = target.attach("acme-arm-browser", Some(host_capability));
        let was_serving = target
            .status()
            .unwrap()
            .is_some_and(|status| status["lifetime"]["state"] == "serving");
        let _ = gate.drain();
        drop(hold);
        running.await.unwrap().unwrap();

        let error = outcome
            .err()
            .expect("An incompatible manager admitted an ARM browser");
        assert_eq!(error.code, "OWNER_UPGRADE_PENDING");
        assert!(error.retryable);
        let error = attachment.expect_err("An incompatible manager accepted ARM presence");
        assert_eq!(error.code, "OWNER_UPGRADE_PENDING");
        assert!(was_serving);
    }

    fn register_large_fixture(target: &Target) -> Result<Value> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let message = json!({
            "requestId":uuid::Uuid::new_v4(),
            "requires":["device_queues",wire::LARGE_FIXTURES],
            "name":"browser_send",
            "args":{"request":{"operation":"fixture_register","fixture":{
                "name":"acme.bin","mimeType":"application/octet-stream",
                "dataBase64":STANDARD.encode(vec![42; crate::browser::transfer::FIXTURE_BYTES]),
                "provenance":"synthetic_generated","cleared":{"by":"Acme","method":"Generated"}
            }}}
        });
        let admitted = target.submit(&message)?;
        outcome(admitted.result(), &message["requestId"])
    }

    fn legacy_browser_poll(target: &Target) -> runtime::Result<Reply> {
        client::call(
            &target.root,
            &Request {
                protocol: PROTOCOL,
                request_id: "acme-legacy-poll".into(),
                requires: vec!["device_queues".into()],
                payload: json!({"name":"browser_status","args":{"operationId":uuid::Uuid::new_v4()}}),
            },
            &Options {
                frame_limit: wire::LEGACY_MAX_FRAME,
                ..Options::default()
            },
        )
    }

    #[tokio::test]
    async fn oversized_manager_requests_negotiate_before_frame_dispatch() {
        for (request_frame_limit, extended) in [
            (wire::LEGACY_MAX_FRAME, false),
            (wire::MAX_REQUEST_FRAME, true),
        ] {
            let root = tempfile::tempdir().unwrap();
            let path = root.path().join("state");
            let lease = Lease::acquire(&host::root(&path).unwrap(), Duration::ZERO).unwrap();
            let mut capabilities = vec!["device_queues".into()];
            if extended {
                capabilities.push(wire::LARGE_FIXTURES.into());
            }
            let identity = Identity::new("acme".into(), PROTOCOL, capabilities).unwrap();
            let gate = Admission::new();
            let hold = gate.hold().unwrap();
            let serving = gate.clone();
            let running = tokio::task::spawn_blocking(move || {
                server::serve_with_request_limit(
                    lease,
                    identity,
                    serving,
                    Arc::new(MixedVersionBrowser),
                    &IdleGrace(Duration::from_secs(1)),
                    server::Options {
                        frame_limit: wire::MAX_REPLY_FRAME,
                        ..server::Options::default()
                    },
                    request_frame_limit,
                )
            });
            host::wait_for_fixture_socket(&path, &running).await;
            let (small, large, fixture, legacy_poll) = tokio::task::spawn_blocking(move || {
                let target = Target::new(&path, false).unwrap();
                let send = |argument: String| {
                    let connection = uuid::Uuid::new_v4();
                    let message = json!({
                        "requestId":uuid::Uuid::new_v4(),
                        "requires":["device_queues"],
                        "name":"browser_send",
                        "args":{
                            "targetId":format!("browser:{connection}"),
                            "request":{
                                "operation":"evaluate","expression":"value => value.length",
                                "scope":{"connectionId":connection,"id":uuid::Uuid::new_v4(),
                                    "generation":uuid::Uuid::new_v4()},
                                "argument":{"kind":"json","value":argument}
                            }
                        },
                    });
                    let admitted = target.submit(&message)?;
                    outcome(admitted.result(), &message["requestId"])
                };
                (
                    send("acme".into()),
                    send("x".repeat(wire::LEGACY_MAX_FRAME)),
                    register_large_fixture(&target),
                    legacy_browser_poll(&target),
                )
            })
            .await
            .unwrap();
            let _ = gate.drain();
            drop(hold);
            running.await.unwrap().unwrap();

            assert_eq!(small.unwrap()["bytes"], 4);
            let reply = legacy_poll.unwrap();
            assert_eq!(reply.accepted, None);
            assert_eq!(reply.code, Some(Code::FrameTooLarge));
            assert_eq!(result(&reply).unwrap_err().code, "OUTPUT_LIMIT");
            if extended {
                assert_eq!(large.unwrap()["bytes"], wire::LEGACY_MAX_FRAME);
                assert_eq!(
                    fixture.unwrap()["bytes"],
                    crate::browser::transfer::FIXTURE_BYTES.div_ceil(3) * 4
                );
            } else {
                for refused in [large, fixture] {
                    let error = refused.unwrap_err();
                    assert_eq!(error.code, "CAPABILITY_MISSING");
                    assert_eq!(error.details.unwrap()["admitted"], false);
                }
            }
        }
    }

    #[test]
    fn library_request_ids_keep_valid_ids_and_digest_others() {
        let valid = json!("mcp-0123abcd");
        assert_eq!(request_id(&valid), "mcp-0123abcd");
        let other = request_id(&json!("acme build 1/2"));
        assert_eq!(other.len(), 41);
        assert_eq!(other, request_id(&json!("acme build 1/2")));
        assert!(other.bytes().all(|c| c.is_ascii_alphanumeric()));
    }
}
