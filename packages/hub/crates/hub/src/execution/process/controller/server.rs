//! Guard-side serialization of prepare/fence/adopt and bounded owner loss.
use super::{
    Action, Duration, Error, Identity, Instant, Native, Owner, Path, PathBuf, Receipt, Reply,
    Request, Result, SocketDirectory, Wire, native, storage,
};
use crate::workspaces::manager::handover::{Phase, Record};
use std::os::unix::{
    fs::{MetadataExt, PermissionsExt},
    net::UnixListener,
};

struct Pending {
    attempt: String,
    successor: Owner,
    until: Instant,
    fenced: bool,
}
pub(crate) struct Server {
    listener: UnixListener,
    receipt: Receipt,
    path: PathBuf,
    root: PathBuf,
    root_identity: Identity,
    guard: Native,
    pending: Option<Pending>,
    adopted: bool,
    socket_identity: (u64, u64),
    socket_directory: Option<SocketDirectory>,
    application_started: Option<Instant>,
    gateway: bool,
}
impl Server {
    pub(crate) fn open(plan: &Path, target: &str, guard: &Native) -> Result<Option<Self>> {
        let directory = plan.parent().expect("generation parent").join(target);
        let path = directory.join("controller.json");
        if !path.exists() {
            return Ok(None);
        }
        let receipt: Receipt = storage::decode(&storage::read(&path)?)?;
        let generation = super::super::plan::verify_storage(plan)?;
        if receipt.version != 1
            || receipt.generation != generation.generation_id
            || receipt.target != target
            || native::identity(std::os::unix::process::parent_id())?.as_ref()
                != Some(&receipt.owner.process)
        {
            return Err(Error::new(
                "guard_protocol",
                "initial controller differs from launching parent",
            ));
        }
        Self::bind(generation.root.path, path, receipt, guard, false).map(Some)
    }

    pub(crate) fn gateway(root: &Path, guard: &Native) -> Result<Self> {
        let receipt = super::gateway(root)?;
        if native::identity(std::os::unix::process::parent_id())?.as_ref()
            != Some(&receipt.owner.process)
        {
            return Err(Error::new(
                "guard_authority",
                "gateway controller is not its launching parent",
            ));
        }
        Self::bind(
            root.into(),
            super::gateway_path(root)?,
            receipt,
            guard,
            true,
        )
    }

    fn bind(
        root: PathBuf,
        path: PathBuf,
        receipt: Receipt,
        guard: &Native,
        gateway: bool,
    ) -> Result<Self> {
        let parent = receipt
            .socket
            .parent()
            .ok_or_else(|| Error::new("guard_protocol", "socket parent missing"))?;
        storage::private_directory(parent)?;
        let socket_directory = if gateway {
            None
        } else {
            SocketDirectory::for_guard(&root, &receipt.socket)?
        };
        let listener = UnixListener::bind(&receipt.socket)?;
        std::fs::set_permissions(&receipt.socket, std::fs::Permissions::from_mode(0o600))?;
        listener.set_nonblocking(true)?;
        let metadata = std::fs::symlink_metadata(&receipt.socket)?;
        Ok(Self {
            listener,
            root_identity: storage::identity(&root)?,
            root,
            receipt,
            path,
            guard: guard.clone(),
            pending: None,
            adopted: false,
            socket_identity: (metadata.dev(), metadata.ino()),
            socket_directory,
            application_started: None,
            gateway,
        })
    }
    pub(crate) fn legacy(&self) -> bool {
        !self.adopted && !self.pending.as_ref().is_some_and(|p| p.fenced)
    }
    pub(crate) fn started(&mut self) {
        self.application_started = Some(Instant::now());
    }
    /// Serves at most one waiting connection and reports whether the guard
    /// must stop. A connection's own failure never stops it.
    pub(crate) fn poll(&mut self, stopping: bool) -> bool {
        self.poll_inner(stopping, None)
    }
    pub(crate) fn poll_gateway(
        &mut self,
        gateway: &std::sync::Arc<crate::execution::routing::gateway::Relay>,
    ) -> bool {
        self.poll_inner(false, Some(gateway))
    }
    fn poll_inner(
        &mut self,
        stopping: bool,
        gateway: Option<&std::sync::Arc<crate::execution::routing::gateway::Relay>>,
    ) -> bool {
        let mut stop = false;
        if let Ok((stream, _)) = self.listener.accept() {
            // One connection's failure is that client's problem: a client that
            // gave up and closed can make socket setup fail, and must never end
            // the guard's supervision or its resources.
            let _ = self.serve(&stream, stopping, gateway, &mut stop);
        }
        if self
            .pending
            .as_ref()
            .is_some_and(|p| Instant::now() >= p.until)
        {
            stop |= self.pending.take().expect("pending").fenced;
        }
        if self.adopted
            && !self.pending.as_ref().is_some_and(|p| p.fenced)
            && native::observe(&self.receipt.owner.process)
                .is_ok_and(|seen| seen == native::Observation::Gone)
        {
            stop = true;
        }
        stop
    }
    /// Answers one accepted controller connection.
    fn serve(
        &mut self,
        stream: &std::os::unix::net::UnixStream,
        stopping: bool,
        gateway: Option<&std::sync::Arc<crate::execution::routing::gateway::Relay>>,
        stop: &mut bool,
    ) -> Result<()> {
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_millis(100)))?;
        stream.set_write_timeout(Some(Duration::from_millis(100)))?;
        #[cfg(target_os = "macos")]
        let peer = nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::LocalPeerPid)
            .ok()
            .and_then(|p| u32::try_from(p).ok());
        #[cfg(not(target_os = "macos"))]
        let peer = None;
        let mut wire = Wire::new(stream, Instant::now() + Duration::from_secs(3));
        let request =
            canonic_supervisor_kit::frame::read_json::<Request>(&mut wire, super::REQUEST_LIMIT)
                .map_err(|_| Error::new("guard_protocol", "unreadable controller request"))?;
        // Invalid or no-longer-observable adoption evidence refuses;
        // it cannot tear down an otherwise healthy guard's supervision.
        let command = request.command.clone();
        let accepted = (!matches!(command, Action::Gateway { .. }) || gateway.is_some())
            && (!stopping
                || matches!(
                    request.command,
                    Action::Status | Action::Stop | Action::Adopt { .. }
                ))
            && self.dispatch(request, peer, stop).unwrap_or(false);
        let resource = if accepted {
            gateway.map(|gateway| match &command {
                Action::Gateway { command } => gateway.command(command.clone()),
                _ => gateway
                    .snapshot()
                    .and_then(|snapshot| serde_json::to_value(snapshot).map_err(Into::into)),
            })
        } else {
            None
        };
        let reply = Reply {
            accepted,
            guard: self.guard.clone(),
            generation: self.receipt.generation.clone(),
            manager: self.receipt.owner.manager.clone(),
            elapsed_ms: self
                .application_started
                .map(|started| u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)),
            resource,
        };
        if accepted
            && let Action::Adopt { attempt } = &command
            && crate::workspaces::manager::handover::checkpoint::drop_adopt_reply(
                &self.root, attempt,
            )
        {
            return Ok(());
        }
        let bytes = super::encode_reply(reply)?;
        // The request may already have changed authority. A departed
        // client cannot terminate this resource owner by losing its reply.
        let _ = canonic_supervisor_kit::frame::write(&mut wire, &bytes, super::REPLY_LIMIT);
        Ok(())
    }
    fn dispatch(&mut self, request: Request, peer: Option<u32>, stop: &mut bool) -> Result<bool> {
        if request.version != 1
            || request.generation != self.receipt.generation
            || request.target != self.receipt.target
            || !request.root.matches(&self.root_identity)
            || peer != Some(request.owner.process.pid)
            || !native::running(&request.owner.process)?
        {
            return Ok(false);
        }
        if let Action::Adopt { attempt } = &request.command {
            let Some(pending) = &self.pending else {
                return Ok(false);
            };
            if !pending.fenced
                || Instant::now() >= pending.until
                || *attempt != pending.attempt
                || request.owner != pending.successor
            {
                return Ok(false);
            }
            let state = storage::Store::snapshot(&self.root)?;
            let valid = state.handover.as_ref().is_some_and(|r: &Record| {
                r.id == *attempt
                    && r.phase == Phase::Adopting
                    && r.successor == request.owner.manager
                    && r.process == request.owner.process
                    && (r.entries.iter().any(|e| {
                        e.generation == self.receipt.generation
                            && e.target == self.receipt.target
                            && e.guard == self.guard
                    }) || (self.gateway
                        && r.gateway.as_ref().is_some_and(|gateway| {
                            gateway.id == self.receipt.generation && gateway.process == self.guard
                        })))
            });
            if !valid {
                return Ok(false);
            }
            self.receipt.owner = request.owner;
            storage::atomic(&self.path, &storage::encode(&self.receipt)?)?;
            self.pending = None;
            self.adopted = true;
            return Ok(true);
        }
        if request.owner != self.receipt.owner {
            return Ok(false);
        }
        if self.pending.as_ref().is_some_and(|p| p.fenced)
            && !matches!(request.command, Action::Status)
        {
            return Ok(false);
        }
        match request.command {
            Action::Status => Ok(true),
            Action::Gateway { .. } => Ok(self.gateway),
            Action::Stop => {
                *stop = true;
                Ok(true)
            }
            Action::Prepare { attempt, successor } => {
                if !storage::identity(&self.root)
                    .is_ok_and(|identity| identity.matches(&self.root_identity))
                {
                    return Ok(false);
                }
                if self.pending.is_some()
                    || !crate::workspaces::model::valid_id(&attempt)
                    || successor.manager == self.receipt.owner.manager
                    || !native::running(&successor.process)?
                {
                    return Ok(false);
                }
                self.pending = Some(Pending {
                    attempt,
                    successor,
                    until: Instant::now() + super::handover_budget(),
                    fenced: false,
                });
                Ok(true)
            }
            Action::Abort { attempt }
                if self.pending.as_ref().is_some_and(|p| p.attempt == attempt) =>
            {
                self.pending = None;
                Ok(true)
            }
            // The ceiling is the release budget, so managers with a different
            // debug-only override can still fence this guard.
            Action::Fence {
                attempt,
                remaining_ms,
            } if remaining_ms > 0
                && Duration::from_millis(u64::from(remaining_ms)) <= super::HANDOVER_BUDGET
                && self.pending.as_ref().is_some_and(|p| p.attempt == attempt) =>
            {
                let pending = self.pending.as_mut().expect("pending");
                pending.fenced = true;
                pending.until = Instant::now() + Duration::from_millis(u64::from(remaining_ms));
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        if std::fs::symlink_metadata(&self.receipt.socket)
            .is_ok_and(|m| (m.dev(), m.ino()) == self.socket_identity)
        {
            let _ = std::fs::remove_file(&self.receipt.socket);
        }
        if let Some(directory) = &self.socket_directory {
            let _ = directory.remove_empty();
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests;
