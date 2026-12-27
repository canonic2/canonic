//! Shared head checks and operation admission for both HTTP transports.

use super::{Admitted, Event, Grant, Response, Shared};
use crate::{
    http::{Exchange, RequestHead},
    rpc,
};
use std::sync::Arc;

/// A head that passed validation, before reading any request data.
pub(super) enum Target {
    #[cfg(feature = "authorization-server")]
    OAuth,
    Mcp(Option<Arc<Grant>>),
}

pub(super) enum Work {
    Request(Admitted, Option<Arc<Grant>>, Result<(), Response>),
    Notification(Option<Event>),
}

impl Shared {
    pub(super) fn check(&self, head: &RequestHead<'_>) -> Result<Target, Response> {
        #[cfg(feature = "authorization-server")]
        if self.oauth.as_ref().is_some_and(|s| s.routes(head.target)) {
            self.endpoint.check_host(head)?;
            return Ok(Target::OAuth);
        }
        let grant = if let Some(verifier) = &self.verifier {
            self.endpoint
                .verify(head, verifier.as_ref(), self.policy.as_deref())?
                .map(Arc::new)
        } else {
            self.endpoint.check_head(head)?;
            None
        };
        Ok(Target::Mcp(grant))
    }
}

impl Target {
    pub(super) fn check_length(&self, shared: &Shared, length: usize) -> Result<(), Response> {
        match self {
            #[cfg(feature = "authorization-server")]
            Self::OAuth if length > crate::oauth::MAX_INTERACTION_BODY_BYTES => {
                Err(Response::empty(413))
            }
            #[cfg(feature = "authorization-server")]
            Self::OAuth => Ok(()),
            Self::Mcp(_) => shared.endpoint.check_length(length),
        }
    }

    pub(super) fn receive(
        self,
        shared: &Shared,
        head: &RequestHead<'_>,
        bytes: &[u8],
    ) -> Result<Work, Response> {
        let grant = match self {
            #[cfg(feature = "authorization-server")]
            Self::OAuth => {
                return Err(shared
                    .oauth
                    .as_ref()
                    .ok_or_else(|| Response::empty(503))?
                    .handle(head, bytes));
            }
            Self::Mcp(grant) => grant,
        };
        let protected = shared.endpoint.authorization().zip(grant.as_deref());
        // Reading a streaming body can outlast the grant checked at the head.
        if let Some((server, grant)) = protected {
            server.check_expiry(grant)?;
        }
        let protected = protected.zip(shared.policy.as_deref());
        match shared.endpoint.receive(head, bytes) {
            Exchange::Respond(response) => Err(response),
            Exchange::Notification { method, params } => {
                if let Some(((server, grant), policy)) = protected {
                    server.check_notification(&method, &params, grant, policy)?;
                }
                let event = shared
                    .notifications
                    .contains(&method)
                    .then(|| Event::Notification(rpc::notification(&method, params), grant));
                Ok(Work::Notification(event))
            }
            Exchange::Request(admitted) => {
                let scopes = protected.map_or(Ok(()), |((server, grant), policy)| {
                    server.check_scopes(&admitted, grant, policy)
                });
                Ok(Work::Request(admitted, grant, scopes))
            }
        }
    }
}
