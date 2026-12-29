//! Socket-driven activation and reattachment to a per-user manager.
use super::{Application, Context, Controller, Failure, Launch, Observation, Result, Session};
use crate::{
    client,
    endpoint::{self, Endpoint, Root},
    launch::Launcher,
    net::Stream,
    protocol::Identity,
};
use std::{io, sync::Arc, time::Instant};

/// An authenticated, accepted stream and the application it activated.
pub struct Activated<T> {
    pub stream: Stream,
    pub session: Arc<Session<T>>,
}

impl<C: Controller> Application<C> {
    /// Accept one waiting client at a leased private endpoint. No connection
    /// means no launch. The host owns protocol routing and the accepted stream.
    /// # Errors
    /// Refuses a replaced socket or foreign peer. Startup errors close the stream.
    pub fn accept(
        &self,
        endpoint: &Endpoint<'_>,
        deadline: Instant,
    ) -> Result<Option<Activated<C::Connection>>> {
        endpoint.verify().map_err(|_| Failure::Invalid)?;
        let stream = match endpoint.listener().accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        endpoint::check_peer(&stream).map_err(|_| Failure::Invalid)?;
        let session = self.ensure_running(deadline)?;
        Ok(Some(Activated { stream, session }))
    }
}

/// Connect to an independent manager, optionally starting it on first use.
/// Retain this root and protocol selection across host updates. A new host
/// always checks the manager's identity; stopping this adapter only disconnects.
pub struct Manager {
    pub root: Root,
    pub protocol: u32,
    pub requires: Vec<String>,
    pub launcher: Option<Box<dyn Launcher + Send + Sync>>,
}

impl Manager {
    fn connect(&self, context: &Context<'_>, launcher: Option<&dyn Launcher>) -> Result<Identity> {
        let remaining =
            crate::transfer::remaining(context.deadline).map_err(|_| Failure::Timeout)?;
        let options = client::Options {
            readiness: remaining,
            io: remaining.min(std::time::Duration::from_millis(250)),
            ..client::Options::default()
        };
        let identity = client::observe_cancellable(
            &self.root,
            launcher,
            &options,
            context.deadline,
            context.cancelled,
        )
        .map_err(|_| {
            if (context.cancelled)() {
                Failure::Stopped
            } else {
                Failure::Unhealthy
            }
        })?
        .identity;
        identity
            .require(self.protocol, &self.requires)
            .map_err(|_| Failure::Invalid)?;
        Ok(identity)
    }
}

impl Controller for Manager {
    type Connection = Identity;

    fn launch(&self, context: &Context<'_>) -> Result<Launch> {
        if context.profile.is_some() {
            return Err(Failure::Invalid);
        }
        let launcher = self
            .launcher
            .as_deref()
            .map(|launcher| launcher as &dyn Launcher);
        self.connect(context, launcher)?;
        Ok(Launch::Attached)
    }

    fn observe(&self, context: &Context<'_>) -> Result<Observation<Identity>> {
        self.connect(context, None).map(Observation::Ready)
    }

    fn healthy(&self, context: &Context<'_>, identity: &Identity) -> Result<bool> {
        Ok(self.connect(context, None)?.manager_id == identity.manager_id)
    }
}
