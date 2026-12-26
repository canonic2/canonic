//! A small HTTP/1.1 client for MCP Streamable HTTP traffic. Every connection is
//! registered with its bridge, so closing the bridge closes its requests and
//! streams at once, and response bodies stream as they arrive (JSON or SSE).

use crate::interface::http1;
use std::{
    collections::HashMap,
    fmt::Write as _,
    io::{self, BufReader, Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use zeroize::Zeroizing;

#[cfg(windows)]
mod windows;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_TIMEOUT: Duration = Duration::from_mins(1);

trait Stream: Read + Write + Send {}
impl<T: Read + Write + Send> Stream for T {}

/// The open connections of one bridge.
#[derive(Default)]
pub(crate) struct Connections {
    open: Mutex<HashMap<u64, TcpStream>>,
    next: AtomicU64,
    closed: AtomicBool,
}

impl Connections {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Close every connection and refuse new ones.
    pub(crate) fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let open = std::mem::take(&mut *self.open.lock().unwrap_or_else(PoisonError::into_inner));
        for stream in open.values() {
            let _ = stream.shutdown(Shutdown::Both);
            #[cfg(windows)]
            windows::cancel(stream);
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(super) fn register(self: &Arc<Self>, stream: &TcpStream) -> io::Result<Registration> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        // Checked under the lock so `close` cannot miss a connection.
        if self.is_closed() {
            return Err(closed());
        }
        open.insert(id, stream.try_clone()?);
        Ok(Registration {
            owner: Arc::clone(self),
            id,
        })
    }
}

fn closed() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "bridge closed")
}

pub(super) struct Registration {
    owner: Arc<Connections>,
    id: u64,
}

impl Registration {
    /// The cause of a failed read. Windows reports the read that closing the
    /// bridge cancelled as a timeout.
    fn cause(&self, error: io::Error) -> io::Error {
        if error.kind() == io::ErrorKind::TimedOut && self.owner.is_closed() {
            closed()
        } else {
            error
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.owner
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.id);
    }
}

/// Shared TLS settings with the bundled web PKI roots.
pub(crate) struct Client {
    tls: Arc<rustls::ClientConfig>,
}

impl Client {
    pub(crate) fn new() -> anyhow::Result<Self> {
        let roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Self::with_roots(roots)
    }

    pub(super) fn with_roots(roots: rustls::RootCertStore) -> anyhow::Result<Self> {
        let config =
            rustls::ClientConfig::builder_with_provider(crate::integrations::tls::provider())
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self {
            tls: Arc::new(config),
        })
    }

    /// Send one request on a new connection registered with `connections`.
    pub(crate) fn send(
        &self,
        connections: &Arc<Connections>,
        method: &str,
        url: &url::Url,
        headers: &[(&str, &str)],
        body: Option<&[u8]>,
    ) -> io::Result<Response> {
        let host = url
            .host_str()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL has no host"))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL has no port"))?;
        let tcp = connect(host, port)?;
        let registration = connections.register(&tcp)?;
        tcp.set_write_timeout(Some(WRITE_TIMEOUT))?;
        tcp.set_nodelay(true)?;
        let mut stream: Box<dyn Stream> = match url.scheme() {
            "https" => {
                let name =
                    rustls::pki_types::ServerName::try_from(host.to_owned()).map_err(|_| {
                        io::Error::new(io::ErrorKind::InvalidInput, "Invalid server name")
                    })?;
                let connection = rustls::ClientConnection::new(Arc::clone(&self.tls), name)
                    .map_err(io::Error::other)?;
                Box::new(rustls::StreamOwned::new(connection, tcp))
            }
            "http" => Box::new(tcp),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Unsupported URL scheme",
                ));
            }
        };
        // The head carries the Authorization header, so it is cleared after use.
        let mut head = Zeroizing::new(format!("{method} {} HTTP/1.1\r\nHost: {host}", target(url)));
        if url.port().is_some() {
            let _ = write!(head, ":{port}");
        }
        head.push_str("\r\nConnection: close\r\nUser-Agent: hub\r\n");
        for (name, value) in headers {
            if name.contains(['\r', '\n', ':']) || value.contains(['\r', '\n']) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Invalid header",
                ));
            }
            let _ = write!(head, "{name}: {value}\r\n");
        }
        if let Some(body) = body {
            let _ = write!(head, "Content-Length: {}\r\n", body.len());
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        if let Some(body) = body {
            stream.write_all(body)?;
        }
        stream.flush()?;
        let response = http1::read(BufReader::new(stream), method)
            .map_err(|error| registration.cause(error))?;
        Ok(Response {
            status: response.status,
            headers: response.headers,
            body: Body {
                decoded: response.body,
                registration,
            },
        })
    }
}

/// Resolve reserved localhost names without consulting host DNS.
pub(crate) fn localhost_addresses(host: &str, port: u16) -> Option<[std::net::SocketAddr; 2]> {
    (host == "localhost" || host.ends_with(".localhost")).then(|| {
        [
            std::net::SocketAddr::from(([127, 0, 0, 1], port)),
            std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)),
        ]
    })
}

fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = match localhost_addresses(host, port) {
        Some(addresses) => addresses.to_vec(),
        None => (host, port).to_socket_addrs()?.collect(),
    };
    let mut last = io::Error::new(io::ErrorKind::NotFound, "Server address not found");
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn target(url: &url::Url) -> String {
    let mut target = url.path().to_owned();
    if let Some(query) = url.query() {
        target.push('?');
        target.push_str(query);
    }
    target
}

pub(crate) struct Response {
    pub(crate) status: u16,
    headers: Vec<(String, String)>,
    body: Body,
}

impl Response {
    /// Every value of a header, such as several `WWW-Authenticate` challenges.
    pub(crate) fn headers(&self, name: &str) -> impl Iterator<Item = &str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .filter(move |(key, _)| *key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The status, every header (names in lowercase) and the decoded body.
    pub(crate) fn into_parts(self) -> (u16, Vec<(String, String)>, Body) {
        (self.status, self.headers, self.body)
    }
}

pub(crate) struct Body {
    decoded: http1::Body<BufReader<Box<dyn Stream>>>,
    registration: Registration,
}

impl Read for Body {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.decoded
            .read(buffer)
            .map_err(|error| self.registration.cause(error))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::BufRead, net::TcpListener, thread};

    /// Answers one request with the body `{}`, once it has all arrived: Windows
    /// resets a connection closed with unread data.
    fn serve_once(response: &'static [u8]) -> (url::Url, thread::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = url::Url::parse(&format!(
            "http://127.0.0.1:{}/mcp?x=1",
            listener.local_addr().unwrap().port()
        ))
        .unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 4096];
            while !request.ends_with(b"\r\n\r\n{}") {
                let read = stream.read(&mut buffer).unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&buffer[..read]);
            }
            stream.write_all(response).unwrap();
            request
        });
        (url, handle)
    }

    #[test]
    fn requests_carry_headers_and_chunked_bodies_decode() {
        let (url, server) = serve_once(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nMcp-Session-Id: acme-1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n",
        );
        let client = Client::new().unwrap();
        let connections = Connections::new();
        let response = client
            .send(
                &connections,
                "POST",
                &url,
                &[("Accept", "application/json")],
                Some(b"{}"),
            )
            .unwrap();
        assert_eq!(response.status, 200);
        assert_eq!(response.headers("MCP-SESSION-ID").next(), Some("acme-1"));
        let (_, _, mut body) = response.into_parts();
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes).unwrap();
        drop(body);
        assert_eq!(bytes, b"{\"a\":1}");
        let request = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(
            request.starts_with("POST /mcp?x=1 HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("Accept: application/json\r\n"));
        assert!(request.contains("Content-Length: 2\r\n"));
        assert!(connections.open.lock().unwrap().is_empty());
    }

    #[test]
    fn closing_connections_interrupts_a_streaming_read() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut stream = BufReader::new(stream);
            loop {
                let mut line = String::new();
                assert_ne!(stream.read_line(&mut line).unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
            }
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n")
                .unwrap();
            // Keep the stream open until the client closes it.
            match stream.read(&mut [0]) {
                Ok(0) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) => {}
                result => panic!("The server did not observe client shutdown: {result:?}"),
            }
        });
        let client = Client::new().unwrap();
        let connections = Connections::new();
        let url = url::Url::parse(&format!("http://127.0.0.1:{port}/mcp")).unwrap();
        let response = client.send(&connections, "GET", &url, &[], None).unwrap();
        let (_, _, mut body) = response.into_parts();
        let (ready, started) = std::sync::mpsc::channel();
        let (finished, completion) = std::sync::mpsc::channel();
        let reader = thread::spawn(move || {
            ready.send(()).unwrap();
            let mut bytes = Vec::new();
            // Keep the production read unbounded: completion must come from
            // shutdown, rather than a timeout configured on the client socket.
            let result = body.read_to_end(&mut bytes);
            finished.send((result, bytes)).unwrap();
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(
            completion.recv_timeout(Duration::from_millis(50)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        connections.close();
        let (result, bytes) = completion
            .recv_timeout(Duration::from_secs(2))
            .expect("Shutdown did not interrupt the active body read");
        assert!(!result.as_ref().is_err_and(|error| matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        )));
        assert_eq!(bytes, [] as [u8; 0]);
        reader.join().unwrap();
        server.join().unwrap();
        assert!(connections.open.lock().unwrap().is_empty());
        assert!(client.send(&connections, "GET", &url, &[], None).is_err());
    }
}
