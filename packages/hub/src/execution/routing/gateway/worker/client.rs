//! Manager facade for one exact gateway worker, never a forwarding proxy.
use super::{Command, Inventory, Snapshot};
use crate::execution::process::{
    controller::{self, Action, Owner, Receipt},
    model::Native,
    native,
};
use crate::workspaces::{
    engine::lock,
    manager::handover::Gate,
    model::{Error, Result, id},
    storage,
};
use serde_json::{Value, json};
use std::{
    io::Write,
    os::unix::process::CommandExt,
    path::PathBuf,
    process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

struct Worker {
    birth: Native,
    receipt: Receipt,
    child: Option<Child>,
    input: Option<ChildStdin>,
}

pub(crate) struct Gateway {
    root: PathBuf,
    manager: String,
    succession: Arc<Gate>,
    worker: Mutex<Option<Worker>>,
    port: Mutex<Option<u16>>,
}

impl Gateway {
    pub(crate) fn new(root: PathBuf, manager: String, succession: Arc<Gate>) -> Self {
        Self {
            root,
            manager,
            succession,
            worker: Mutex::new(None),
            port: Mutex::new(None),
        }
    }

    fn launch(&self) -> Result<Worker> {
        native::supported()?;
        let endpoint = crate::workspaces::manager::admission::endpoint_root(&self.root)?;
        endpoint
            .prepare()
            .map_err(|_| Error::new("gateway_protocol", "gateway endpoint unavailable"))?;
        let receipt = Receipt {
            version: 1,
            socket: endpoint.path().join(format!("g{}.sock", &id()?[..6])),
            generation: id()?,
            target: "gateway".into(),
            owner: Owner::new(self.manager.clone())?,
        };
        storage::atomic(
            &controller::gateway_path(&self.root)?,
            &storage::encode(&receipt)?,
        )?;
        let mut child = std::process::Command::new(std::env::current_exe()?)
            .args(["process-gateway"])
            .arg(&self.root)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let result = (|| {
            let birth = native::identity(child.id())?
                .ok_or_else(|| Error::new("gateway_identity", "gateway child birth unavailable"))?;
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                if let Ok(reply) = controller::call_until(
                    &self.root,
                    &receipt,
                    &receipt.owner,
                    Action::Status,
                    deadline,
                ) && reply.accepted
                    && reply.guard == birth
                    && reply.resource.is_some()
                {
                    return Ok(birth);
                }
                if child.try_wait()?.is_some() || Instant::now() >= deadline {
                    return Err(Error::new(
                        "gateway_startup",
                        "gateway worker did not acknowledge its controller",
                    ));
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        })();
        match result {
            Ok(birth) => Ok(Worker {
                birth,
                receipt,
                input: child.stdin.take(),
                child: Some(child),
            }),
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                Err(error)
            }
        }
    }

    fn command(&self, command: &Command, launch: bool) -> Result<Value> {
        let mut worker = lock(&self.worker)?;
        let gone = match worker.as_mut() {
            Some(worker) => match worker.child.as_mut() {
                Some(child) => child.try_wait()?.is_some(),
                None => native::observe(&worker.birth)? == native::Observation::Gone,
            },
            None => false,
        };
        if gone {
            worker.take();
        }
        if worker.is_none() && launch {
            *worker = Some(self.launch()?);
            if !matches!(command, Command::Listen { .. })
                && let Some(port) = *lock(&self.port)?
                && let Err(error) = self.exchange(
                    worker.as_ref().expect("launched"),
                    &Command::Listen { port },
                )
            {
                if let Some(mut failed) = worker.take() {
                    failed.input.take();
                    if let Some(mut child) = failed.child.take() {
                        let _ = child.kill();
                        let _ = child.wait();
                    }
                }
                return Err(error);
            }
        }
        let Some(worker) = worker.as_ref() else {
            return match command {
                Command::Status { configured } => Ok(
                    json!({"configured_port":configured,"listening":null,"error":null,"routes":0,"published":0,"connections":0}),
                ),
                Command::Live { .. } => Ok(json!(false)),
                _ => Ok(Value::Null),
            };
        };
        let result = compatible_exchange(command, |command| self.exchange(worker, command));
        if result.is_ok() {
            match command {
                Command::Listen { port } => *lock(&self.port)? = Some(*port),
                Command::Close => *lock(&self.port)? = None,
                _ => {}
            }
        }
        result
    }

    fn exchange(&self, worker: &Worker, command: &Command) -> Result<Value> {
        let reply = controller::call(
            &self.root,
            &worker.receipt,
            &worker.receipt.owner,
            Action::Gateway {
                command: serde_json::to_value(command)?,
            },
        )?;
        if !reply.accepted || reply.guard != worker.birth || reply.manager != self.manager {
            return Err(Error::new(
                "gateway_authority",
                "gateway refused this controller",
            ));
        }
        reply
            .resource
            .ok_or_else(|| Error::new("gateway_protocol", "gateway result missing"))?
    }

    pub(crate) fn listen(&self, port: u16) -> Result<()> {
        self.command(&Command::Listen { port }, true).map(|_| ())
    }
    pub(crate) fn close(&self) -> Result<()> {
        // The predecessor's final server cleanup must leave the transferred
        // listener and streams in the retained resource owner.
        if self.succession.retired() {
            return Ok(());
        }
        self.command(&Command::Close, false).map(|_| ())
    }
    pub(crate) fn listening_port(&self) -> Option<u16> {
        self.status(None).ok()?["listening"]
            .as_str()?
            .strip_prefix("127.0.0.1:")?
            .parse()
            .ok()
    }
    pub(crate) fn routing_capabilities(&self) -> (bool, bool) {
        let reply = self
            .command(&Command::Capabilities, false)
            .unwrap_or(Value::Null);
        routing_capabilities(&reply)
    }
    pub(crate) fn status(&self, configured: Option<u16>) -> Result<Value> {
        self.command(&Command::Status { configured }, false)
    }
    pub(crate) fn check_endpoints(
        &self,
        guards: std::collections::BTreeMap<String, Native>,
    ) -> Result<()> {
        self.command(&Command::CheckEndpoints { guards }, false)
            .map(|_| ())
    }
    pub(crate) fn reserve(&self, host: &str, workspace: &str, generation: &str) -> Result<()> {
        self.set(host, workspace, generation, None)
    }
    pub(crate) fn publish(
        &self,
        host: &str,
        workspace: &str,
        generation: &str,
        upstream: super::Upstream,
    ) -> Result<()> {
        self.set(host, workspace, generation, Some(upstream))
    }
    fn set(
        &self,
        host: &str,
        workspace: &str,
        generation: &str,
        upstream: Option<super::Upstream>,
    ) -> Result<()> {
        self.command(
            &Command::Set {
                host: host.into(),
                workspace: workspace.into(),
                generation: generation.into(),
                upstream,
            },
            true,
        )
        .map(|_| ())
    }
    pub(crate) fn suspend(&self, host: &str, generation: &str) -> Result<()> {
        self.command(
            &Command::Suspend {
                host: host.into(),
                generation: generation.into(),
            },
            false,
        )
        .map(|_| ())
    }
    pub(crate) fn withdraw(&self, generation: &str) -> Result<()> {
        self.command(
            &Command::Withdraw {
                generation: generation.into(),
            },
            false,
        )
        .map(|_| ())
    }
    pub(crate) fn live(&self, host: &str, generation: &str) -> bool {
        self.command(
            &Command::Live {
                host: host.into(),
                generation: generation.into(),
            },
            false,
        )
        .is_ok_and(|v| v == true)
    }
    pub(crate) fn inventory_until(
        &self,
        deadline: Instant,
    ) -> Result<Option<(Receipt, Inventory)>> {
        let worker = lock(&self.worker)?;
        let Some(worker) = worker.as_ref() else {
            return Ok(None);
        };
        let reply = controller::call_until(
            &self.root,
            &worker.receipt,
            &worker.receipt.owner,
            Action::Status,
            deadline,
        )?;
        if !reply.accepted || reply.guard != worker.birth || reply.manager != self.manager {
            return Err(Error::new("gateway_authority", "gateway inventory refused"));
        }
        let snapshot: Snapshot = serde_json::from_value(
            reply
                .resource
                .ok_or_else(|| Error::new("gateway_protocol", "gateway inventory missing"))??,
        )?;
        Ok(Some((
            worker.receipt.clone(),
            Inventory {
                id: worker.receipt.generation.clone(),
                process: worker.birth.clone(),
                snapshot,
            },
        )))
    }

    pub(crate) fn restore(&self, inventory: &Inventory, deadline: Instant) -> Result<()> {
        let receipt = controller::gateway(&self.root)?;
        if receipt.owner.manager != self.manager
            || receipt.generation != inventory.id
            || !native::running(&inventory.process)?
        {
            return Err(Error::new(
                "gateway_authority",
                "gateway adoption differs from committed worker",
            ));
        }
        *lock(&self.worker)? = Some(Worker {
            birth: inventory.process.clone(),
            receipt,
            child: None,
            input: None,
        });
        *lock(&self.port)? = inventory.snapshot.port;
        if self.inventory_until(deadline)?.map(|(_, actual)| actual) != Some(inventory.clone()) {
            return Err(Error::new(
                "gateway_authority",
                "gateway routes changed during adoption",
            ));
        }
        Ok(())
    }
}

fn compatible_exchange(
    command: &Command,
    mut exchange: impl FnMut(&Command) -> Result<Value>,
) -> Result<Value> {
    if matches!(
        command,
        Command::Set {
            upstream: Some(super::Upstream::Ipv6 { .. }),
            ..
        }
    ) && !capability("ipv6_upstream", &mut exchange)?
    {
        return Err(Error::new(
            "gateway_upgrade_required",
            "The retained gateway worker needs an upgrade for IPv6 routes. Run hub manager drain when project work can be interrupted, then start the target again.",
        ));
    }
    exchange(command)
}

fn routing_capabilities(reply: &Value) -> (bool, bool) {
    (
        reply["generation_fence"] == true,
        reply["dispatch_refusal"] == true,
    )
}

fn capability(name: &str, exchange: impl FnOnce(&Command) -> Result<Value>) -> Result<bool> {
    match exchange(&Command::Capabilities) {
        Ok(capabilities) => Ok(capabilities[name] == true),
        Err(error)
            if error.code == "gateway_protocol" && error.message == "invalid gateway command" =>
        {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        if self.succession.retired() {
            return;
        }
        let Ok(worker) = self.worker.get_mut() else {
            return;
        };
        let Some(worker) = worker.as_mut() else {
            return;
        };
        let _ = controller::call(
            &self.root,
            &worker.receipt,
            &worker.receipt.owner,
            Action::Stop,
        );
        if let Some(mut input) = worker.input.take() {
            let _ = input.write_all(b"STOP\n");
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let gone = match worker.child.as_mut() {
                Some(child) => child.try_wait().is_ok_and(|status| status.is_some()),
                None => {
                    native::observe(&worker.birth).is_ok_and(|s| s == native::Observation::Gone)
                }
            };
            if gone {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retained_gateway_must_advertise_the_generation_fence() {
        for (reply, supported) in [
            (json!({"ipv6_upstream":true}), (false, false)),
            (json!({"generation_fence":true}), (true, false)),
            (
                json!({"generation_fence":true,"dispatch_refusal":true}),
                (true, true),
            ),
        ] {
            assert_eq!(routing_capabilities(&reply), supported);
        }
    }

    #[test]
    fn an_adopted_legacy_decoder_keeps_ipv4_and_refuses_ipv6_before_setting_a_route() {
        #[derive(serde::Deserialize)]
        #[serde(tag = "action", rename_all = "snake_case")]
        enum Legacy {
            Set { upstream: Option<u16> },
        }
        let mut sent = Vec::new();
        let mut exchange = |command: &Command| {
            let wire = serde_json::to_value(command)?;
            sent.push(wire["action"].clone());
            match serde_json::from_value(wire) {
                Ok(Legacy::Set { upstream }) => Ok(json!(upstream)),
                Err(_) => Err(Error::new("gateway_protocol", "invalid gateway command")),
            }
        };
        let route_command = |ipv6| Command::Set {
            host: "web.localhost".into(),
            workspace: "workspace".into(),
            generation: "generation".into(),
            upstream: Some(super::super::Upstream::new(41000, ipv6)),
        };
        assert_eq!(
            compatible_exchange(&route_command(false), &mut exchange).unwrap(),
            41000
        );
        assert_eq!(
            compatible_exchange(&route_command(true), &mut exchange)
                .unwrap_err()
                .code,
            "gateway_upgrade_required"
        );
        assert_eq!(sent, [json!("set"), json!("capabilities")]);
    }
}
