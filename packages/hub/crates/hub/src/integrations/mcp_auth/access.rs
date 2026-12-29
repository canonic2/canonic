//! The retained transport delegates credential decisions to the current manager.
//! Requests may contain secrets: no Debug implementation or payload logging.
use super::{
    key::SessionKey,
    oauth::Challenge,
    protocol::{CAPABILITY, PROTOCOL},
    sessions::{Bearer, GrantError, Issued, Need, Remote, RemoteData, Sessions},
};
use canonic_supervisor_kit::{
    client,
    core::{Admission, Quiescence},
    endpoint::Root,
    protocol::{Code, Request},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Condvar, Mutex},
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

pub(super) const CAP: &str = "hub-auth-authority-v1";
pub(super) const FRAME: usize = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
pub(super) enum DispatchError {
    NotAdmitted,
    OutcomeUnknown,
}
enum AttemptError {
    NotAdmitted,
    Unknown(&'static str),
}

#[derive(Clone)]
struct Routed(Arc<Route>);
struct Route {
    peer: Mutex<Peer>,
    changed: Condvar,
    admission: Admission,
}
impl Routed {
    fn new(peer: Peer) -> Self {
        let admission = Admission::new();
        admission.ready();
        Self(Arc::new(Route {
            peer: Mutex::new(peer),
            changed: Condvar::new(),
            admission,
        }))
    }
    fn prepare(&self) -> Result<Quiescence, String> {
        self.0
            .admission
            .quiesce()
            .map_err(|_| "Credential route cannot pause".into())
    }
    fn update(&self, peer: Peer) -> Result<(), String> {
        *self
            .0
            .peer
            .lock()
            .map_err(|_| "Credential route lock failed")? = peer;
        self.0.changed.notify_all();
        Ok(())
    }
    #[expect(
        clippy::needless_pass_by_value,
        reason = "Own the secret-bearing operation through its full retry budget and zeroize it on return"
    )]
    fn call<T: DeserializeOwned>(&self, operation: Operation) -> Result<T, String> {
        let until = Instant::now() + Duration::from_secs(95);
        let id = super::sessions::grants_token()
            .map_err(|_| "No private request identity")?
            .to_string();
        let mut delay = Duration::from_millis(10);
        loop {
            if Instant::now() >= until {
                return Err("Credential handover wait expired".into());
            }
            let permit = self.0.admission.enter(false);
            let peer = self
                .0
                .peer
                .lock()
                .map_err(|_| "Credential route lock failed")?
                .clone();
            let result = match permit {
                Ok(_permit) => peer.call(&operation, &id, until),
                Err(_) => Err(AttemptError::NotAdmitted),
            };
            match result {
                Ok(value) => return Ok(value),
                Err(AttemptError::Unknown(stage)) => {
                    return Err(format!(
                        "Credential operation outcome is unknown; it was not replayed ({stage})"
                    ));
                }
                Err(AttemptError::NotAdmitted) => {}
            }
            let current = self
                .0
                .peer
                .lock()
                .map_err(|_| "Credential route lock failed")?;
            if current.owner == peer.owner && current.nonce == peer.nonce {
                let wait = delay.min(until.saturating_duration_since(Instant::now()));
                drop(
                    self.0
                        .changed
                        .wait_timeout(current, wait)
                        .map_err(|_| "Credential route wait failed")?,
                );
            }
            delay = (delay * 2).min(Duration::from_millis(200));
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Operation {
    SharedReady {
        key: SessionKey,
    },
    Credential {
        key: SessionKey,
        #[serde(with = "super::private_wire::optional_secret")]
        token: Option<Zeroizing<String>>,
        has_authorization: bool,
        same_user: bool,
    },
    Rejected {
        bearer: Bearer,
    },
    Used {
        id: String,
    },
    LoginNeeded {
        key: SessionKey,
        challenge: Option<Challenge>,
        ended: bool,
    },
    Reusable {
        key: SessionKey,
    },
    Begin {
        key: SessionKey,
        callback: String,
    },
    Finish {
        remote: Box<RemoteData>,
        #[serde(with = "super::private_wire::secret")]
        code: Zeroizing<String>,
    },
    Issue {
        key: SessionKey,
        client: String,
    },
    Refresh {
        #[serde(with = "super::private_wire::secret")]
        token: Zeroizing<String>,
        client: String,
    },
    Revoke {
        #[serde(with = "super::private_wire::secret")]
        token: Zeroizing<String>,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Envelope {
    pub(super) owner: String,
    pub(super) nonce: String,
    pub(super) operation: Operation,
}

#[derive(Clone)]
pub(super) struct Peer {
    pub(super) root: Root,
    pub(super) owner: String,
    pub(super) nonce: String,
}
impl Peer {
    fn call<T: DeserializeOwned>(
        &self,
        operation: &Operation,
        id: &str,
        until: Instant,
    ) -> Result<T, AttemptError> {
        let request = Request {
            protocol: PROTOCOL,
            request_id: id.into(),
            requires: vec![CAPABILITY.into(), CAP.into()],
            payload: json!({"auth_authority": {"owner":self.owner,"nonce":self.nonce,"operation":operation}}),
        };
        let options = client::Options {
            io: until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_secs(5)),
            frame_limit: FRAME,
            ..client::Options::default()
        };
        // An accepted credential operation is sent once. Unknown delivery is
        // returned as temporary unavailability, never replayed at a new owner.
        let (reply, stream) = client::open(&self.root, &request, &options).map_err(|error| {
            use canonic_supervisor_kit::Error;
            match error {
                Error::Absent
                | Error::Starting
                | Error::Draining
                | Error::Capacity
                | Error::StaleManager => AttemptError::NotAdmitted,
                Error::HandoffRefused(reply)
                    if reply.code == Some(Code::Product)
                        && reply.data["code"] == "auth_authority_changed" =>
                {
                    AttemptError::NotAdmitted
                }
                Error::OutcomeUnknown(_) => AttemptError::Unknown("private handshake reply"),
                Error::Io(_) => AttemptError::Unknown("private handshake transport"),
                Error::HandoffRefused(_) => AttemptError::Unknown("private handshake refusal"),
                _ => AttemptError::Unknown("private handshake protocol"),
            }
        })?;
        if reply.manager_id != self.owner {
            return Err(AttemptError::Unknown("credential owner"));
        }
        let mut wire = canonic_supervisor_kit::frame::Deadline::new(&stream, until);
        let bytes = zeroize::Zeroizing::new(
            canonic_supervisor_kit::frame::read(&mut wire, FRAME)
                .map_err(|_| AttemptError::Unknown("credential reply transport"))?,
        );
        let result: Result<T, DispatchError> = serde_json::from_slice(&bytes)
            .map_err(|_| AttemptError::Unknown("credential reply schema"))?;
        match result {
            Ok(value) => Ok(value),
            Err(DispatchError::NotAdmitted) => Err(AttemptError::NotAdmitted),
            Err(DispatchError::OutcomeUnknown) => {
                Err(AttemptError::Unknown("credential operation"))
            }
        }
    }
}

#[derive(Clone)]
enum Backend {
    #[cfg(test)]
    Local(Arc<Sessions>),
    Remote(Routed),
}
pub(super) struct Access {
    backend: Mutex<Backend>,
    admission: Admission,
}
impl Access {
    pub(super) fn prepare(&self) -> Result<Quiescence, String> {
        match self.backend()? {
            Backend::Remote(route) => route.prepare(),
            #[cfg(test)]
            Backend::Local(_) => Err("Local test credentials have no retained route".into()),
        }
    }
    pub(super) fn shared_ready(&self, key: &SessionKey) -> Result<(), Need> {
        match self.backend().map_err(Need::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => {
                if !sessions.shared(key) {
                    return Err(Need::Login);
                }
                sessions.readiness(key)
            }
            Backend::Remote(peer) => peer
                .call(Operation::SharedReady { key: key.clone() })
                .map_err(Need::Unavailable)?,
        }
    }
    #[cfg(test)]
    pub(super) fn local(sessions: Arc<Sessions>, admission: Admission) -> Arc<Self> {
        Arc::new(Self {
            backend: Mutex::new(Backend::Local(sessions)),
            admission,
        })
    }
    pub(super) fn remote(peer: Peer, admission: Admission) -> Arc<Self> {
        Arc::new(Self {
            backend: Mutex::new(Backend::Remote(Routed::new(peer))),
            admission,
        })
    }
    pub(super) fn switch(&self, peer: Peer) -> Result<(), String> {
        let backend = self
            .backend
            .lock()
            .map_err(|_| "Credential route lock failed")?;
        match &*backend {
            Backend::Remote(route) => route.update(peer)?,
            #[cfg(test)]
            Backend::Local(_) => {
                drop(backend);
                *self
                    .backend
                    .lock()
                    .map_err(|_| "Credential route lock failed")? =
                    Backend::Remote(Routed::new(peer));
            }
        }
        Ok(())
    }
    fn backend(&self) -> Result<Backend, String> {
        self.backend
            .lock()
            .map(|backend| backend.clone())
            .map_err(|_| "Credential route lock failed".into())
    }
    pub(super) fn credential(
        &self,
        key: &SessionKey,
        token: Option<&str>,
        has_authorization: bool,
        same_user: bool,
    ) -> Result<Bearer, Need> {
        match self.backend().map_err(Need::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => {
                credential(&sessions, key, token, has_authorization, same_user)
            }
            Backend::Remote(peer) => peer
                .call(Operation::Credential {
                    key: key.clone(),
                    token: token.map(|t| Zeroizing::new(t.into())),
                    has_authorization,
                    same_user,
                })
                .map_err(Need::Unavailable)?,
        }
    }
    pub(super) fn rejected(&self, bearer: &Bearer) -> Result<Bearer, Need> {
        match self.backend().map_err(Need::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.rejected(bearer),
            Backend::Remote(peer) => peer
                .call(Operation::Rejected {
                    bearer: Bearer {
                        id: bearer.id.clone(),
                        token: bearer.token.clone(),
                    },
                })
                .map_err(Need::Unavailable)?,
        }
    }
    pub(super) fn used(&self, id: &str) {
        match self.backend() {
            #[cfg(test)]
            Ok(Backend::Local(sessions)) => sessions.used(id),
            Ok(Backend::Remote(peer)) => {
                let _: Result<(), _> = peer.call(Operation::Used { id: id.into() });
            }
            Err(_) => {}
        }
    }
    pub(super) fn login_needed(
        &self,
        key: &SessionKey,
        challenge: Option<Challenge>,
        ended: bool,
    ) -> Result<(), String> {
        match self.backend()? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.login_needed(key, challenge, ended),
            Backend::Remote(peer) => peer.call(Operation::LoginNeeded {
                key: key.clone(),
                challenge,
                ended,
            })?,
        }
    }
    pub(super) fn reusable(&self, key: &SessionKey) -> Result<bool, String> {
        match self.backend()? {
            #[cfg(test)]
            Backend::Local(sessions) => Ok(sessions.reusable(key)),
            Backend::Remote(peer) => peer.call(Operation::Reusable { key: key.clone() }),
        }
    }
    pub(super) fn begin_remote(&self, key: &SessionKey, callback: &str) -> Result<Remote, String> {
        match self.backend()? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.begin_remote(key, callback),
            Backend::Remote(peer) => {
                let result: Result<RemoteData, String> = peer.call(Operation::Begin {
                    key: key.clone(),
                    callback: callback.into(),
                })?;
                Remote::from_data(result?, &self.admission)
            }
        }
    }
    pub(super) fn finish_remote(&self, remote: &Remote, code: &str) -> Result<(), String> {
        match self.backend()? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.finish_remote(remote, code),
            Backend::Remote(peer) => peer.call(Operation::Finish {
                remote: Box::new(remote.data()),
                code: Zeroizing::new(code.into()),
            })?,
        }
    }
    pub(super) fn issue(&self, key: &SessionKey, client: &str) -> Result<Issued, GrantError> {
        match self.backend().map_err(GrantError::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.issue(key, client),
            Backend::Remote(peer) => peer
                .call(Operation::Issue {
                    key: key.clone(),
                    client: client.into(),
                })
                .map_err(GrantError::Unavailable)?,
        }
    }
    pub(super) fn refresh_grant(&self, token: &str, client: &str) -> Result<Issued, GrantError> {
        match self.backend().map_err(GrantError::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.refresh_grant(token, client),
            Backend::Remote(peer) => peer
                .call(Operation::Refresh {
                    token: Zeroizing::new(token.into()),
                    client: client.into(),
                })
                .map_err(GrantError::Unavailable)?,
        }
    }
    pub(super) fn revoke_grant(&self, token: &str) -> Result<(), GrantError> {
        match self.backend().map_err(GrantError::Unavailable)? {
            #[cfg(test)]
            Backend::Local(sessions) => sessions.revoke_grant(token),
            Backend::Remote(peer) => peer
                .call(Operation::Revoke {
                    token: Zeroizing::new(token.into()),
                })
                .map_err(GrantError::Unavailable)?,
        }
    }
}

fn credential(
    sessions: &Sessions,
    key: &SessionKey,
    token: Option<&str>,
    has_authorization: bool,
    same_user: bool,
) -> Result<Bearer, Need> {
    let _writer = sessions
        .authority
        .enter()
        .map_err(|_| Need::Unavailable("Credential authority is changing".into()))?;
    sessions.authorized_bearer(key, token, has_authorization, same_user)
}

pub(super) fn dispatch(
    sessions: &Arc<Sessions>,
    operation: Operation,
    admission: &Admission,
) -> Result<Value, DispatchError> {
    let _writer = sessions
        .authority
        .enter()
        .map_err(|_| DispatchError::NotAdmitted)?;
    let value = match operation {
        Operation::SharedReady { key } => serde_json::to_value(if sessions.shared(&key) {
            sessions.readiness(&key)
        } else {
            Err(Need::Login)
        }),
        Operation::Credential {
            key,
            token,
            has_authorization,
            same_user,
        } => serde_json::to_value(credential(
            sessions,
            &key,
            token.as_deref().map(String::as_str),
            has_authorization,
            same_user,
        )),
        Operation::Rejected { bearer } => serde_json::to_value(sessions.rejected(&bearer)),
        Operation::Used { id } => {
            sessions.used(&id);
            Ok(Value::Null)
        }
        Operation::LoginNeeded {
            key,
            challenge,
            ended,
        } => serde_json::to_value(sessions.login_needed(&key, challenge, ended)),
        Operation::Reusable { key } => Ok(json!(sessions.reusable(&key))),
        Operation::Begin { key, callback } => serde_json::to_value(
            sessions
                .begin_remote(&key, &callback)
                .map(|remote| remote.data()),
        ),
        Operation::Finish { remote, code } => serde_json::to_value(
            Remote::from_data(*remote, admission)
                .and_then(|remote| sessions.finish_remote(&remote, &code)),
        ),
        Operation::Issue { key, client } => serde_json::to_value(sessions.issue(&key, &client)),
        Operation::Refresh { token, client } => {
            serde_json::to_value(sessions.refresh_grant(&token, &client))
        }
        Operation::Revoke { token } => serde_json::to_value(sessions.revoke_grant(&token)),
    };
    value.map_err(|_| DispatchError::OutcomeUnknown)
}
