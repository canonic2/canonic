//! The sender's TLS endpoint lives in the foreground Hub process. The outer
//! client connection authenticates the relay independently of the inner TLS.
#[cfg(test)]
mod tests;

use super::{Bytes, Delivery, Headers, Outcome, RETRY_DELAY, Workspace, protocol};
use crate::integrations::tls;
use anyhow::{Context as _, Result, bail, ensure};
use rustls::{
    ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection, StreamOwned,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, pem::PemObject as _},
};
use serde::Deserialize;
use std::{
    io::{self, Read, Write},
    net::{TcpStream, ToSocketAddrs as _},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use ureq::http::{HeaderMap, HeaderValue, Uri, header, uri::PathAndQuery};

const MAX_HEAD: usize = 24 * 1024;
const IO_WAIT: Duration = Duration::from_secs(25);
const REQUEST_WAIT: Duration = Duration::from_secs(5);

// Cap total time to receive a request even if a peer trickles TLS records.
struct Transport {
    socket: TcpStream,
    until: Option<Instant>,
}

impl Transport {
    fn remaining(&self) -> io::Result<Duration> {
        let Some(until) = self.until else {
            return Ok(IO_WAIT);
        };
        until
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

impl Read for Transport {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(self.remaining()?))?;
        self.socket.read(buf)
    }
}

impl Write for Transport {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(self.remaining()?))?;
        self.socket.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

fn wait_for_sender(stream: &mut (impl Read + Write)) -> Result<bool> {
    let mut ready = false;
    loop {
        let mut status = [0];
        stream.read_exact(&mut status)?;
        match status[0] {
            protocol::TUNNEL_BUSY if !ready => return Ok(false),
            protocol::TUNNEL_DENIED => bail!("private connector refused, check hostname and grant"),
            protocol::TUNNEL_READY if !ready => ready = true,
            protocol::TUNNEL_IDLE if ready => {
                stream.write_all(&status)?;
                stream.flush()?;
            }
            protocol::TUNNEL_START if ready => return Ok(true),
            _ => bail!("invalid private tunnel status"),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    hostname: String,
    method: String,
    path: String,
    certificate: PathBuf,
    key: PathBuf,
}

pub(in crate::integrations) struct Private {
    settings: Settings,
    identity: Arc<ServerConfig>,
}

impl Private {
    pub(in crate::integrations) fn load(path: &Path, services: &[String]) -> Result<Self> {
        let settings: Settings = serde_json::from_slice(&std::fs::read(path)?)
            .context("invalid private proxy settings")?;
        ensure!(
            services.len() == 1
                && matches!(
                    ServerName::try_from(settings.hostname.as_str()),
                    Ok(ServerName::DnsName(_))
                )
                && settings.hostname.contains('.')
                && !settings.hostname.ends_with('.')
                && settings.hostname == settings.hostname.to_ascii_lowercase()
                && !settings.hostname.ends_with(".canonic.sh")
                && settings.hostname != "canonic.sh"
                && settings.path.starts_with('/')
                && !settings.path.starts_with("//")
                && settings
                    .path
                    .parse::<PathAndQuery>()
                    .is_ok_and(|v| v.path() == settings.path && v.query().is_none())
                && matches!(
                    settings.method.as_str(),
                    "GET" | "POST" | "PUT" | "PATCH" | "DELETE"
                )
                && settings.certificate.is_absolute()
                && settings.key.is_absolute(),
            "select one service, customer DNS name, exact HTTP route and absolute certificate and key paths"
        );
        let certs =
            CertificateDer::pem_file_iter(&settings.certificate)?.collect::<Result<Vec<_>, _>>()?;
        let key = PrivateKeyDer::from_pem_file(&settings.key)?;
        let mut identity = ServerConfig::builder_with_provider(tls::provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(certs, key)?;
        identity.alpn_protocols = vec![b"http/1.1".to_vec()];
        identity.send_tls13_tickets = 0;
        Ok(Self {
            settings,
            identity: Arc::new(identity),
        })
    }

    pub(super) fn run(
        &self,
        connector: &Workspace,
        origin: &Uri,
        ca: Option<&Path>,
        token: &str,
    ) -> Result<()> {
        let name = origin.host().context("missing connector hostname")?;
        ensure!(
            !name.eq_ignore_ascii_case(&self.settings.hostname),
            "use a distinct customer hostname"
        );
        let mut roots = RootCertStore::empty();
        if let Some(path) = ca {
            for cert in CertificateDer::pem_file_iter(path)? {
                roots.add(cert?)?;
            }
        } else {
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        }
        let mut outer = ClientConfig::builder_with_provider(tls::proxy_provider())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
        outer.alpn_protocols = vec![protocol::TUNNEL_ALPN.to_vec()];
        let outer = Arc::new(outer);
        let intro = protocol::Tunnel {
            attachment: connector.attachment.clone(),
            hostname: self.settings.hostname.clone(),
            service: connector.services[0].clone(),
            token: token.into(),
        };
        let bytes = zeroize::Zeroizing::new(serde_json::to_vec(&intro)?);
        drop(intro);
        ensure!(
            bytes.len() <= protocol::MAX_INTRO,
            "invalid tunnel registration"
        );
        let server = ServerName::try_from(name.to_owned())?;
        let size = u16::try_from(bytes.len())?.to_be_bytes();
        let connect = || -> Result<_> {
            let socket = (name, origin.port_u16().unwrap_or(443))
                .to_socket_addrs()?
                .find_map(|addr| TcpStream::connect_timeout(&addr, super::EDGE_WAIT).ok())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
            let mut stream = StreamOwned::new(
                ClientConnection::new(outer.clone(), server.clone())?,
                Transport {
                    socket,
                    until: Some(Instant::now() + super::EDGE_WAIT),
                },
            );
            stream.conn.complete_io(&mut stream.sock)?;
            ensure!(
                stream.conn.alpn_protocol() == Some(protocol::TUNNEL_ALPN),
                "private tunnel unavailable"
            );
            stream.write_all(&size)?;
            stream.write_all(&bytes)?;
            stream.flush()?;
            stream.sock.until = None;
            Ok(wait_for_sender(&mut stream)?.then_some(stream))
        };
        let mut delay = RETRY_DELAY;
        loop {
            match connect() {
                Ok(Some(mut stream)) => {
                    delay = RETRY_DELAY;
                    stream.sock.until = Some(Instant::now() + REQUEST_WAIT);
                    // Never send local errors or decrypted traffic to the relay.
                    let _ = self.serve(connector, &mut stream);
                    stream.conn.send_close_notify();
                    let _ = stream.flush();
                    // Drain late encrypted input until the relay closes or our
                    // existing deadline expires, so a reset cannot cut off a reply.
                    let _ = stream.sock.socket.shutdown(std::net::Shutdown::Write);
                    let _ = io::copy(&mut stream.sock, &mut io::sink());
                    continue;
                }
                Err(error)
                    if !error.downcast_ref::<io::Error>().is_some_and(|e| {
                        !e.get_ref()
                            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<rustls::Error>)
                    }) =>
                {
                    return Err(error);
                }
                Ok(None) | Err(_) => (),
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    }

    fn serve(
        &self,
        connector: &Workspace,
        stream: &mut StreamOwned<ClientConnection, Transport>,
    ) -> Result<()> {
        let mut tls = StreamOwned::new(ServerConnection::new(self.identity.clone())?, &mut *stream);
        tls.conn.complete_io(&mut *tls.sock)?;
        ensure!(
            tls.conn
                .server_name()
                .is_some_and(|name| name.eq_ignore_ascii_case(&self.settings.hostname)),
            "wrong hostname"
        );
        let request = read_request(&mut tls, &self.settings)?;
        tls.sock.sock.until = Some(Instant::now() + super::EDGE_WAIT);
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|_| anyhow::anyhow!("cannot issue local request ID"))?;
        let delivery = Delivery {
            id: format!("req_{:032x}", u128::from_be_bytes(random)),
            service: connector.services[0].clone(),
            request,
        };
        let (status, headers, body) = match connector.deliver(&delivery) {
            Outcome::Response {
                status,
                headers,
                body,
            } if (200..600).contains(&status) => (
                status,
                headers.decode().context("invalid response")?,
                body.0,
            ),
            Outcome::Offline => (503, HeaderMap::new(), Vec::new()),
            Outcome::Timeout => (504, HeaderMap::new(), Vec::new()),
            _ => (502, HeaderMap::new(), Vec::new()),
        };
        let mut head = Vec::new();
        write!(head, "HTTP/1.1 {status} \r\nConnection: close\r\n")?;
        for (name, value) in &headers {
            write!(head, "{name}: ")?;
            head.extend_from_slice(value.as_bytes());
            head.extend_from_slice(b"\r\n");
        }
        let has_body = !matches!(status, 204 | 304);
        if has_body {
            write!(head, "Content-Length: {}\r\n", body.len())?;
        }
        head.extend_from_slice(b"\r\n");
        tls.write_all(&head)?;
        if has_body {
            tls.write_all(&body)?;
        }
        tls.conn.send_close_notify();
        tls.flush()?;
        Ok(())
    }
}

// Parse exactly one length-delimited request. Reconstruct it through the same
// header filter and generation-bound local transport as the HTTP connector.
fn read_request(input: &mut impl Read, settings: &Settings) -> Result<protocol::Request> {
    let mut bytes = Vec::new();
    let mut chunk = [0; 4096];
    let mut headers = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Request::new(&mut headers);
    let end = loop {
        let start = bytes.len().saturating_sub(3);
        let n = input.read(&mut chunk)?;
        ensure!(n != 0, "incomplete request");
        bytes.extend_from_slice(&chunk[..n]);
        if bytes[start..].windows(4).any(|w| w == b"\r\n\r\n") {
            let httparse::Status::Complete(end) = parsed.parse(&bytes)? else {
                bail!("invalid head")
            };
            ensure!(end <= MAX_HEAD, "head limit");
            break end;
        }
        ensure!(bytes.len() < MAX_HEAD, "head limit");
    };
    let target = parsed
        .path
        .context("missing target")?
        .parse::<PathAndQuery>()?;
    ensure!(
        parsed.version == Some(1)
            && parsed.method == Some(settings.method.as_str())
            && target.path() == settings.path,
        "route not admitted"
    );
    let mut map = HeaderMap::new();
    for field in parsed.headers.iter() {
        map.append(
            header::HeaderName::from_bytes(field.name.as_bytes())?,
            HeaderValue::from_bytes(field.value)?,
        );
    }
    let mut hosts = map.get_all(header::HOST).iter();
    let host = hosts.next().context("missing host")?.to_str()?;
    ensure!(
        hosts.next().is_none()
            && host
                .strip_suffix(":443")
                .unwrap_or(host)
                .eq_ignore_ascii_case(&settings.hostname)
            && !map.contains_key(header::TRANSFER_ENCODING)
            && !map.contains_key(header::UPGRADE)
            && !map.contains_key(header::EXPECT),
        "invalid request"
    );
    let mut lengths = map.get_all(header::CONTENT_LENGTH).iter();
    let size = lengths
        .next()
        .map(|v| v.to_str())
        .transpose()?
        .unwrap_or("0");
    ensure!(
        lengths.next().is_none() && size.bytes().all(|b| b.is_ascii_digit()),
        "ambiguous body"
    );
    let len = size.parse::<usize>()?;
    ensure!(
        len <= protocol::MAX_BODY && bytes.len() <= end + len,
        "invalid body"
    );
    let mut body = vec![0; len];
    let received = &bytes[end..];
    body[..received.len()].copy_from_slice(received);
    input.read_exact(&mut body[received.len()..])?;
    Ok(protocol::Request {
        method: settings.method.clone(),
        target: target.to_string(),
        headers: Headers::capture(&map),
        body: Bytes(body),
    })
}
