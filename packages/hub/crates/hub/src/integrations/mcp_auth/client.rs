//! Reaching the manager from a command: inspection that never starts it, and
//! calls that start or replace it when allowed.

use super::{
    home::{Home, Overrides},
    launch, manager,
    protocol::{CAPABILITY, Call, PROTOCOL},
};
use anyhow::{Context, Result, bail};
use canonic_supervisor_kit::{
    Error as RuntimeError, client,
    endpoint::Root,
    protocol::{Code, Control, Identity, Reply, Request},
};
use serde_json::Value;
use std::{
    fmt::Write,
    time::{Duration, Instant},
};

fn options() -> client::Options {
    client::Options::default()
}

fn request_id() -> String {
    let mut bytes = [0u8; 12];
    let _ = getrandom::fill(&mut bytes);
    let mut id = String::from("hub-");
    for byte in bytes {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

fn request(payload: Value) -> Request {
    Request {
        protocol: PROTOCOL,
        request_id: request_id(),
        requires: vec![CAPABILITY.to_owned()],
        payload,
    }
}

/// Refuse on a platform where the manager cannot run, before a command writes
/// agent configuration that only the manager could serve.
pub(crate) fn available() -> Result<()> {
    canonic_supervisor_kit::supported().context("Hub's manager is unavailable on this platform")
}

/// Connect, starting the manager or replacing an idle older one.
fn start(home: &Home, overrides: &Overrides, until: Instant) -> Result<(Root, Identity)> {
    available()?;
    let root = manager::root(home, true)?;
    let launcher = launch::spawn(home, overrides)?;
    let mut options = options();
    options.io = Duration::from_secs(1).min(until.saturating_duration_since(Instant::now()) / 4);
    // Cold startup reloads stored sessions before serving. Let it use the
    // caller's remaining budget, without introducing an earlier cutoff or
    // renewing the original deadline.
    options.readiness = until.saturating_duration_since(Instant::now());
    // Old readers retire naturally. Version retirement cannot account for old
    // product obligations such as stored sessions and authorization codes.
    let identity = {
        let _phase = crate::interface::trace::span("auth.client.readiness");
        client::connect(&root, Some(&launcher), &options).map_err(|error| explain(error, home))?
    };
    require(&identity)?;
    Ok((root, identity))
}

fn require(identity: &Identity) -> Result<()> {
    identity
        .require(PROTOCOL, &[CAPABILITY.to_owned()])
        .map_err(|_| {
            anyhow::anyhow!(
                "The running Hub manager ({}) speaks another protocol; run `hub mcp auth manager stop` or `hub mcp auth manager drain`, then retry",
                identity.build
            )
        })
}

fn explain(error: RuntimeError, home: &Home) -> anyhow::Error {
    match error {
        RuntimeError::Starting => anyhow::anyhow!(
            "Hub's manager did not become ready; see {}",
            home.log().display()
        ),
        RuntimeError::Exited(status) => anyhow::anyhow!(
            "Hub's manager exited before it was ready ({status}); see {}",
            home.log().display()
        ),
        other => anyhow::Error::new(other).context("Connect to Hub's manager"),
    }
}

fn product_error(reply: &Reply) -> anyhow::Error {
    let message = reply.data["error"]
        .as_str()
        .unwrap_or("the manager refused the request");
    anyhow::anyhow!("{message}")
}

/// Start the manager, or replace an idle older one, if none of this build runs.
pub(crate) fn ensure(
    home: &Home,
    overrides: &Overrides,
    until: Instant,
) -> Result<(Root, Identity)> {
    start(home, overrides, until)
}

pub(super) fn trigger_update(root: &Root, identity: &Identity, until: Instant) {
    use canonic_supervisor_kit::version::Version;
    if !identity
        .capabilities
        .iter()
        .any(|capability| capability == super::handover::CAP)
        || !Version::parse(env!("CARGO_PKG_VERSION"))
            .ok()
            .zip(Version::parse(&identity.build).ok())
            .is_some_and(|(candidate, current)| candidate.is_newer_than(&current))
    {
        return;
    }
    let inspect = Control {
        control_version: 1,
        request_id: request_id(),
        requires: vec![super::handover::CAP.into()],
        manager_id: Some(identity.manager_id.clone()),
        action: "auth_handover_status".into(),
        arguments: Value::Null,
    };
    let mut options = options();
    options.io =
        Duration::from_millis(200).min(until.saturating_duration_since(Instant::now()) / 8);
    if options.io.is_zero() {
        return;
    }
    let Ok(status) = client::control(root, &inspect, &options) else {
        return;
    };
    if status.code.is_some()
        || status.manager_id != identity.manager_id
        || status.data["fingerprint"] != super::transport::fingerprint()
    {
        return;
    }
    let Ok(candidate) = std::env::current_exe().and_then(|path| path.canonicalize()) else {
        return;
    };
    let request = Control {
        request_id: request_id(),
        action: "auth_handover_prepare".into(),
        arguments: serde_json::json!({"id":request_id(),"revision":status.data["revision"],"candidate":candidate,"build":env!("CARGO_PKG_VERSION"),"fingerprint":super::transport::fingerprint()}),
        ..inspect
    };
    options.io =
        Duration::from_millis(200).min(until.saturating_duration_since(Instant::now()) / 4);
    if !options.io.is_zero() {
        let _ = client::control(root, &request, &options);
    }
}

/// Send a one-shot request. With `start`, the manager starts if needed;
/// without it, `None` means no manager is running.
pub(crate) fn call(
    home: &Home,
    overrides: &Overrides,
    call: &Call,
    start_manager: bool,
) -> Result<Option<Value>> {
    let until = Instant::now() + Duration::from_secs(10);
    let root = if start_manager {
        start(home, overrides, until)?.0
    } else {
        match inspect(home)? {
            Some((root, _)) => root,
            None => return Ok(None),
        }
    };
    let request = request(serde_json::to_value(call)?);
    let reply = loop {
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining < Duration::from_millis(4) {
            bail!("Auth manager handover wait expired; retry the command");
        }
        let options = client::Options {
            io: Duration::from_secs(2).min(remaining / 4),
            ..options()
        };
        match client::call(&root, &request, &options) {
            Ok(reply) => break reply,
            Err(
                RuntimeError::Absent
                | RuntimeError::Starting
                | RuntimeError::Draining
                | RuntimeError::Capacity,
            ) => std::thread::sleep(Duration::from_millis(10).min(remaining)),
            Err(error) => return Err(explain(error, home)),
        }
    };
    if reply.code == Some(Code::Product) {
        return Err(product_error(&reply));
    }
    Ok(Some(reply.data))
}

/// The running manager's identity, without starting one.
pub(crate) fn inspect(home: &Home) -> Result<Option<(Root, Identity)>> {
    if !home.run().exists() {
        return Ok(None);
    }
    let root = manager::root(home, false)?;
    match client::connect(&root, None, &options()) {
        Ok(identity) => Ok(Some((root, identity))),
        Err(RuntimeError::Absent) => Ok(None),
        Err(RuntimeError::Draining) => bail!("Hub's manager is stopping; retry in a moment"),
        Err(error) => Err(explain(error, home)),
    }
}

/// Send a control action to the running manager.
pub(crate) fn control(root: &Root, identity: &Identity, action: &str) -> Result<Reply> {
    let control = Control {
        control_version: 1,
        request_id: request_id(),
        action: action.to_owned(),
        requires: Vec::new(),
        manager_id: Some(identity.manager_id.clone()),
        arguments: Value::Null,
    };
    let reply = client::control(root, &control, &options()).context("Contact Hub's manager")?;
    if reply.code == Some(Code::StaleManager) {
        bail!("Hub's manager was replaced while the command ran; retry it");
    }
    Ok(reply)
}

/// Wait until no manager answers, up to `timeout`.
pub(crate) fn wait_absent(root: &Root, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    loop {
        match client::connect(root, None, &options()) {
            Err(RuntimeError::Absent) => return true,
            _ if Instant::now() >= until => return false,
            _ => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_rollout_retains_a_compatible_old_reader_with_unmodelled_obligations() {
        use canonic_supervisor_kit::{
            core::{Admission, Explicit},
            endpoint::Lease,
            protocol::ProductError,
            server::{self, Handler},
        };
        struct Old;
        impl Handler for Old {
            fn call(&self, _: &Request, _: &server::Context<'_>) -> Result<Value, ProductError> {
                Ok(Value::Null)
            }
            fn blockers(&self) -> Value {
                serde_json::json!({"sessions":1})
            }
        }
        #[cfg(unix)]
        let temp = tempfile::Builder::new()
            .prefix("hub-old-")
            .tempdir_in("/tmp")
            .unwrap();
        #[cfg(windows)]
        let temp = tempfile::Builder::new()
            .prefix("hub-old-")
            .tempdir()
            .unwrap();
        let overrides = Overrides {
            user_dir: Some(temp.path().join(".hub")),
            credential_store: Some("memory".into()),
        };
        let home = Home::locate(&overrides).unwrap();
        let root = manager::root(&home, true).unwrap();
        let gate = Admission::new();
        let serving = gate.clone();
        let lease = Lease::acquire(&root, Duration::ZERO).unwrap();
        let old = Identity::new("0.0.1".into(), PROTOCOL, vec![CAPABILITY.into()]).unwrap();
        let expected = old.manager_id.clone();
        let task = std::thread::spawn(move || {
            server::serve(
                lease,
                old,
                serving,
                std::sync::Arc::new(Old),
                &Explicit,
                server::Options::default(),
            )
            .unwrap();
        });
        let until = Instant::now() + Duration::from_secs(30);
        while client::connect(&root, None, &options()).is_err() {
            assert!(Instant::now() < until);
            std::thread::sleep(Duration::from_millis(10));
        }
        let (_, identity) = start(&home, &overrides, until).unwrap();
        assert_eq!(identity.manager_id, expected);
        assert!(!matches!(
            gate.snapshot().state,
            canonic_supervisor_kit::core::State::Draining
                | canonic_supervisor_kit::core::State::Exiting
        ));
        let _ = gate.drain();
        task.join().unwrap();
    }

    #[test]
    fn a_manager_without_the_passthrough_is_refused() {
        let old = Identity::new(
            env!("CARGO_PKG_VERSION").to_owned(),
            PROTOCOL,
            vec!["mcp-auth-explicit-login-v1".into()],
        )
        .unwrap();
        let error = require(&old).unwrap_err().to_string();
        assert!(error.contains("hub mcp auth manager drain"), "{error}");
        assert!(require(&manager::identity().unwrap()).is_ok());
    }

    #[test]
    fn a_manager_without_shared_sessions_is_refused() {
        let old = Identity::new(
            env!("CARGO_PKG_VERSION").to_owned(),
            PROTOCOL,
            vec!["mcp-auth-passthrough-v1".into()],
        )
        .unwrap();
        assert!(
            require(&old)
                .unwrap_err()
                .to_string()
                .contains("hub mcp auth manager drain")
        );
    }
}
