//! One approved operation across a host boundary. The only input after mutual TLS
//! is a protocol marker. There is no discovery, value, debug or session channel.
//!
//! Run the controller and browser on a machine or VM outside the agent's
//! administrative, process, network-debug and screen-capture authority. Keep
//! private keys, provider profiles and driver sockets there. TLS cannot isolate
//! two programs when one can inspect the other.
use super::{Broker, Error, Grant, Use};
pub use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    crypto::aws_lc_rs, server::WebPkiClientVerifier, version::TLS13,
};
use std::{
    io::{self, Read, Write},
    net::TcpStream,
    sync::Arc,
    time::Instant,
};

#[cfg(test)]
mod tests;

const REQUEST: &[u8; 4] = b"CK01";

/// A controller owns its own identity. Provision a separate client identity
/// for each principal. Neither key comes from an agent request.
pub struct Identity {
    /// Leaf first, then any intermediate certificates.
    pub chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

/// Client certificates must chain to the controller's trust root **and**
/// match the exact leaf selected when authorizing this operation.
pub struct Client {
    pub root: CertificateDer<'static>,
    pub leaf: CertificateDer<'static>,
}

/// No arbitrary error text, token or browser handle can be returned over this protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    Denied,
    AwaitingUser,
    SignedIn,
}

/// Move-only approval. The controller decides which peer, account and origin
/// go together before accepting any bytes. The agent cannot request a new grant.
pub struct Approval {
    grant: Grant,
    client: Client,
}

impl Broker {
    /// Approve one use from a specific client. Only for the trusted controller.
    /// # Errors
    /// Refuses injection, unknown aliases, expired grants and mismatched origins.
    pub fn approve_sign_in(
        &self,
        alias: &str,
        principal: &str,
        origin: &str,
        expires: Instant,
        client: Client,
    ) -> Result<Approval, Error> {
        let grant = self.delegate(alias, principal, expires)?;
        grant.check(
            principal,
            &Use::SignIn {
                origin: origin.into(),
            },
        )?;
        Ok(Approval { grant, client })
    }
}

/// A fixed local diagnostic. Never forward TLS, driver or provider errors.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("private sign-in channel unavailable")]
pub struct Unavailable;

fn trust(root: CertificateDer<'static>) -> Result<RootCertStore, Unavailable> {
    let mut store = RootCertStore::empty();
    store.add(root).map_err(|_| Unavailable)?;
    Ok(store)
}

// Recompute the remaining budget at each syscall to bound slow handshakes.
struct Transport {
    socket: TcpStream,
    deadline: Instant,
}

impl Transport {
    fn remaining(&self) -> io::Result<std::time::Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}
impl Read for Transport {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(data)
    }
}
impl Write for Transport {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

struct Active(Grant);

impl Drop for Active {
    fn drop(&mut self) {
        self.0.revoke();
    }
}

impl Approval {
    /// Accept one request on a blocking worker. The fixed, trusted driver owns
    /// login, capture policy, browser disposal and confirmation of identity.
    /// Its grant is revoked on return, including any clones.
    /// # Errors
    /// Refuses invalid configuration, untrusted peers, invalid frames or transport failure.
    /// A lost response must not be retried automatically.
    pub fn serve(
        self,
        socket: TcpStream,
        identity: Identity,
        deadline: Instant,
        driver: impl FnOnce(Grant, &str, Instant) -> Outcome,
    ) -> Result<Outcome, Unavailable> {
        let deadline = deadline.min(self.grant.expires);
        let provider = Arc::new(aws_lc_rs::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(trust(self.client.root)?),
            provider.clone(),
        )
        .build()
        .map_err(|_| Unavailable)?;
        let mut config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&TLS13])
            .map_err(|_| Unavailable)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(identity.chain, identity.key)
            .map_err(|_| Unavailable)?;
        config.send_tls13_tickets = 0;
        let server = ServerConnection::new(Arc::new(config)).map_err(|_| Unavailable)?;
        let mut channel = StreamOwned::new(server, Transport { socket, deadline });
        let mut request = [0; 4];
        channel.read_exact(&mut request).map_err(|_| Unavailable)?;
        if &request != REQUEST
            || channel
                .conn
                .peer_certificates()
                .and_then(|certs| certs.first())
                != Some(&self.client.leaf)
        {
            return Err(Unavailable);
        }
        let active = Active(self.grant);
        let grant = &active.0;
        let valid = || Instant::now() < deadline && grant.live().is_ok();
        let mut outcome = Outcome::Denied;
        if valid() {
            let result = driver(grant.clone(), &grant.principal, deadline);
            if valid() {
                outcome = result;
            }
        }
        drop(active);
        let reply = match outcome {
            Outcome::Denied => 0,
            Outcome::AwaitingUser => 1,
            Outcome::SignedIn => 2,
        };
        channel.write_all(&[reply]).map_err(|_| Unavailable)?;
        channel.conn.send_close_notify();
        channel.flush().map_err(|_| Unavailable)?;
        Ok(outcome)
    }
}

/// Ask an isolated controller to perform its one preapproved operation.
/// The connection carries no alias, URL, provider settings, credentials or session.
/// # Errors
/// Refuses unverified servers, invalid replies and transport errors.
pub fn request(
    socket: TcpStream,
    name: ServerName<'static>,
    server_root: CertificateDer<'static>,
    identity: Identity,
    deadline: Instant,
) -> Result<Outcome, Unavailable> {
    let config = ClientConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
        .with_protocol_versions(&[&TLS13])
        .map_err(|_| Unavailable)?
        .with_root_certificates(trust(server_root)?)
        .with_client_auth_cert(identity.chain, identity.key)
        .map_err(|_| Unavailable)?;
    let client = ClientConnection::new(Arc::new(config), name).map_err(|_| Unavailable)?;
    let mut channel = StreamOwned::new(client, Transport { socket, deadline });
    channel
        .write_all(REQUEST)
        .and_then(|()| channel.flush())
        .map_err(|_| Unavailable)?;
    read_outcome(&mut channel)
}

// Require a clean TLS shutdown immediately after the outcome. The
// transport deadline bounds both the reply and this final EOF check.
fn read_outcome(channel: &mut impl Read) -> Result<Outcome, Unavailable> {
    let mut reply = [0];
    channel.read_exact(&mut reply).map_err(|_| Unavailable)?;
    if channel.read(&mut [0]).map_err(|_| Unavailable)? != 0 {
        return Err(Unavailable);
    }
    match reply {
        [0] => Ok(Outcome::Denied),
        [1] => Ok(Outcome::AwaitingUser),
        [2] => Ok(Outcome::SignedIn),
        _ => Err(Unavailable),
    }
}
