//! Private route ingress for the outbound proxy connector. One admitted socket
//! forwards only for its selected workspace and generation.

use super::{MAX_CONNECTIONS, Relay, STACK, splice};
use crate::{
    execution::process::controller,
    workspaces::model::{Error, Result},
};
use canonic_supervisor_kit::{endpoint, frame};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    net::Shutdown,
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

const FRAME_LIMIT: usize = 1024;
const ADMISSION_WAIT: Duration = Duration::from_secs(4);

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) workspace: String,
    pub(crate) host: String,
    pub(crate) generation: String,
}

fn socket(control: &Path) -> PathBuf {
    control.with_extension("rly")
}

pub(crate) fn open(root: &Path, binding: &Binding, deadline: Instant) -> Result<UnixStream> {
    let receipt = controller::gateway(root)?;
    let stream = endpoint::connect_local(
        &socket(&receipt.socket),
        deadline.saturating_duration_since(Instant::now()),
    )
    .map_err(|_| unavailable(deadline, "private gateway ingress unavailable"))?;
    admit(stream, binding, deadline)
}

fn admit(stream: UnixStream, binding: &Binding, deadline: Instant) -> Result<UnixStream> {
    let mut wire = frame::Deadline::new(&stream, deadline);
    frame::write_json(&mut wire, binding, FRAME_LIMIT)
        .map_err(|_| unavailable(deadline, "gateway route admission failed"))?;
    match frame::read_json::<u16>(&mut wire, FRAME_LIMIT) {
        Ok(200) => Ok(stream),
        Ok(502) => Err(Error::new(
            "upstream_unreachable",
            "gateway could not connect upstream",
        )),
        _ => Err(unavailable(
            deadline,
            "selected gateway generation is unavailable",
        )),
    }
}

fn unavailable(deadline: Instant, message: &'static str) -> Error {
    if Instant::now() >= deadline {
        Error::new("upstream_timeout", "private gateway admission timed out")
    } else {
        Error::new("route_unavailable", message)
    }
}

pub(super) struct Listener {
    socket: UnixListener,
    path: PathBuf,
    identity: (u64, u64),
}

impl Listener {
    pub(super) fn bind(control: &Path) -> Result<Self> {
        let path = socket(control);
        let socket = UnixListener::bind(&path)?;
        let metadata = fs::symlink_metadata(&path)?;
        let bound = Self {
            socket,
            path,
            identity: (metadata.dev(), metadata.ino()),
        };
        fs::set_permissions(&bound.path, fs::Permissions::from_mode(0o600))?;
        bound.socket.set_nonblocking(true)?;
        Ok(bound)
    }

    pub(super) fn poll(&self, relay: &Arc<Relay>) {
        let Ok((client, _)) = self.socket.accept() else {
            return;
        };
        if relay
            .active
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |count| {
                (count < MAX_CONNECTIONS).then_some(count + 1)
            })
            .is_err()
        {
            return;
        }
        let owner = relay.clone();
        if std::thread::Builder::new()
            .name("hub-gateway-proxy".into())
            .stack_size(STACK)
            .spawn(move || {
                owner.proxy_connection(&client);
                owner.active.fetch_sub(1, Ordering::SeqCst);
            })
            .is_err()
        {
            relay.active.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|metadata| (metadata.dev(), metadata.ino()) == self.identity)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

impl Relay {
    fn proxy_connection(&self, client: &UnixStream) {
        if endpoint::check_peer(client).is_err() || client.set_nonblocking(false).is_err() {
            return;
        }
        let mut wire = frame::Deadline::new(client, Instant::now() + ADMISSION_WAIT);
        let Ok(binding) = frame::read_json::<Binding>(&mut wire, FRAME_LIMIT) else {
            return;
        };
        let (server, generation, id) = match self.connect_route(
            client,
            &binding.host,
            (Some(&binding.workspace), Some(&binding.generation)),
        ) {
            Ok(route) => route,
            Err((status, _)) => {
                let _ = frame::write_json(&mut wire, &status, FRAME_LIMIT);
                return;
            }
        };
        if frame::write_json(&mut wire, &200u16, FRAME_LIMIT).is_ok() {
            let _ = client.set_read_timeout(None);
            let _ = client.set_write_timeout(None);
            let _ = server.set_nodelay(true);
            splice(client, &server);
        }
        let _ = client.shutdown(Shutdown::Both);
        let _ = server.shutdown(Shutdown::Both);
        self.release(&binding.host, &generation, id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;

    const HOST: &str = "web.s0123456789ab.localhost";
    const WORKSPACE: &str = "0123456789abcdef0123456789abcdef";

    fn selected_generation() -> Binding {
        Binding {
            workspace: WORKSPACE.into(),
            host: HOST.into(),
            generation: "selected".into(),
        }
    }

    fn listener() -> TcpListener {
        TcpListener::bind(("127.0.0.1", 0)).unwrap()
    }

    #[test]
    fn proxy_ingress_distinguishes_a_deadline_from_an_immediate_refusal() {
        let (client, _server) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_millis(100);
        let error = admit(client, &selected_generation(), deadline).unwrap_err();
        assert_eq!(error.code, "upstream_timeout");

        let (client, mut server) = UnixStream::pair().unwrap();
        frame::write_json(&mut server, &503u16, FRAME_LIMIT).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let error = admit(client, &selected_generation(), deadline).unwrap_err();
        assert_eq!(error.code, "route_unavailable");
    }

    #[test]
    fn proxy_ingress_refuses_a_withdrawn_generation_before_forwarding() {
        let relay = Relay::default();
        let previous = listener();
        let replacement = listener();
        relay
            .publish(
                HOST,
                WORKSPACE,
                "selected",
                previous.local_addr().unwrap().port(),
            )
            .unwrap();
        let selected = selected_generation();
        relay.withdraw("selected").unwrap();
        relay
            .publish(
                HOST,
                WORKSPACE,
                "replacement",
                replacement.local_addr().unwrap().port(),
            )
            .unwrap();

        let (mut client, server) = UnixStream::pair().unwrap();
        frame::write_json(&mut client, &selected, FRAME_LIMIT).unwrap();
        relay.proxy_connection(&server);
        assert_eq!(
            frame::read_json::<u16>(&mut client, FRAME_LIMIT).unwrap(),
            503
        );
        for listener in [previous, replacement] {
            listener.set_nonblocking(true).unwrap();
            assert_eq!(
                listener.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn proxy_ingress_closes_both_sockets_on_withdrawal() {
        let relay = Relay::default();
        let upstream = listener();
        relay
            .publish(
                HOST,
                WORKSPACE,
                "selected",
                upstream.local_addr().unwrap().port(),
            )
            .unwrap();
        let (mut client, server) = UnixStream::pair().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        frame::write_json(&mut client, &selected_generation(), FRAME_LIMIT).unwrap();
        std::thread::scope(|scope| {
            let mut client = client;
            let relay = &relay;
            let serving = scope.spawn(move || relay.proxy_connection(&server));
            assert_eq!(
                frame::read_json::<u16>(&mut client, FRAME_LIMIT).unwrap(),
                200
            );
            upstream.set_nonblocking(true).unwrap();
            let (mut accepted, _) = upstream.accept().unwrap();
            accepted.set_nonblocking(false).unwrap();
            accepted
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            client.write_all(b"payload").unwrap();
            let mut payload = [0; 7];
            accepted.read_exact(&mut payload).unwrap();
            assert_eq!(&payload, b"payload");
            relay.withdraw("selected").unwrap();
            assert_eq!(client.read(&mut payload).unwrap(), 0);
            assert_eq!(accepted.read(&mut payload).unwrap(), 0);
            serving.join().unwrap();
        });
    }
}
