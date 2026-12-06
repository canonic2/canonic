//! The allowlist proxy a guarded run reaches the network through.
//!
//! It accepts HTTP `CONNECT` tunnels and absolute-form HTTP requests on
//! loopback. A host on the allowlist (exact, or `*.example.com` for its
//! subdomains) is connected; any other host gets `403` and becomes a
//! `network` finding.

use super::{Findings, Violation};
use crate::error::{Error, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const MAX_HEAD: usize = 16 * 1024;

/// A running proxy, stopped when dropped.
pub(crate) struct Proxy {
    port: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Proxy {
    pub(crate) async fn start(allow: Vec<String>, findings: Findings) -> Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.map_err(|error| {
            Error::new(
                "PROXY_START",
                format!("Cannot start the network proxy: {error}"),
            )
        })?;
        let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
        let allow = std::sync::Arc::new(allow);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let allow = allow.clone();
                let findings = findings.clone();
                tokio::spawn(async move {
                    let _ = serve(stream, &allow, &findings).await;
                });
            }
        });
        Ok(Self { port, task })
    }
    pub(crate) fn port(&self) -> u16 {
        self.port
    }
    pub(crate) fn stop(self) {}
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Whether `host` matches an allowlist entry.
pub(crate) fn allowed(host: &str, allow: &[String]) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    allow.iter().any(|entry| {
        let entry = entry.to_ascii_lowercase();
        match entry.strip_prefix("*.") {
            Some(suffix) => host.len() > suffix.len() && host.ends_with(&format!(".{suffix}")),
            None => host == entry,
        }
    })
}

async fn serve(
    mut client: TcpStream,
    allow: &[String],
    findings: &Findings,
) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(1024);
    let mut buffer = [0u8; 4096];
    let end = loop {
        let read = client.read(&mut buffer).await?;
        if read == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buffer[..read]);
        if let Some(position) = head.windows(4).position(|w| w == b"\r\n\r\n") {
            break position + 4;
        }
        if head.len() > MAX_HEAD {
            return client
                .write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\nConnection: close\r\n\r\n",
                )
                .await;
        }
    };
    let text = String::from_utf8_lossy(&head[..end]).into_owned();
    let mut words = text.lines().next().unwrap_or_default().split_whitespace();
    let (method, target, version) = (
        words.next().unwrap_or_default().to_owned(),
        words.next().unwrap_or_default().to_owned(),
        words.next().unwrap_or("HTTP/1.1").to_owned(),
    );
    let (host, port, origin) = if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host(&target, 443);
        (host, port, None)
    } else if let Ok(url) = url::Url::parse(&target) {
        let host = url.host_str().unwrap_or_default().to_owned();
        let port = url.port_or_known_default().unwrap_or(80);
        let mut path = url.path().to_owned();
        if let Some(query) = url.query() {
            path.push('?');
            path.push_str(query);
        }
        (host, port, Some(path))
    } else {
        return client
            .write_all(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n")
            .await;
    };
    if !allowed(&host, allow) {
        findings.push(Violation {
            operation: "network".into(),
            target: format!("{host}:{port}"),
            detail: "proxy-denied".into(),
            process: None,
        });
        return client
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
    }
    let mut upstream = match TcpStream::connect((host.as_str(), port)).await {
        Ok(stream) => stream,
        Err(_) => {
            return client
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nConnection: close\r\n\r\n")
                .await;
        }
    };
    match origin {
        None => {
            client
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await?
        }
        Some(path) => {
            let rest = text.split_once("\r\n").map_or("\r\n", |(_, rest)| rest);
            upstream
                .write_all(format!("{method} {path} {version}\r\n{rest}").as_bytes())
                .await?;
        }
    }
    upstream.write_all(&head[end..]).await?;
    tokio::io::copy_bidirectional(&mut client, &mut upstream).await?;
    Ok(())
}

fn split_host(target: &str, default: u16) -> (String, u16) {
    if let Some(rest) = target.strip_prefix('[')
        && let Some((host, port)) = rest.split_once("]:")
    {
        return (host.to_owned(), port.parse().unwrap_or(default));
    }
    match target.rsplit_once(':') {
        Some((host, port)) => (host.to_owned(), port.parse().unwrap_or(default)),
        None => (target.to_owned(), default),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allowlist_matches_exact_hosts_and_subdomains() {
        let allow = vec!["example.com".to_owned(), "*.acme.test".to_owned()];
        assert!(allowed("example.com", &allow));
        assert!(allowed("EXAMPLE.com.", &allow));
        assert!(!allowed("www.example.com", &allow));
        assert!(allowed("api.acme.test", &allow));
        assert!(!allowed("acme.test", &allow));
        assert!(!allowed("evilacme.test", &allow));
    }

    #[tokio::test]
    async fn denied_connect_becomes_a_finding() {
        let findings = Findings::default();
        let proxy = Proxy::start(vec!["example.com".into()], findings.clone())
            .await
            .unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", proxy.port()))
            .await
            .unwrap();
        stream
            .write_all(
                b"CONNECT blocked.example.org:443 HTTP/1.1\r\nHost: blocked.example.org\r\n\r\n",
            )
            .await
            .unwrap();
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.unwrap();
        assert!(String::from_utf8_lossy(&reply).starts_with("HTTP/1.1 403"));
        assert_eq!(findings.snapshot()[0].target, "blocked.example.org:443");
    }
}
