use super::{Challenge, Result, invalid};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream},
    time::{Duration, Instant},
};
use url::Url;

/// The listener's HTTP response says nothing about native authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Responded(u16),
    /// Continue observing Codex. A local browser may have arrived first.
    Unconfirmed,
}

fn parameter(url: &Url, key: &str) -> Result<String> {
    let mut values = url.query_pairs().filter(|(name, _)| name == key);
    let (_, value) = values.next().ok_or_else(invalid)?;
    if values.next().is_some() || value.is_empty() || value.contains(['\r', '\n', '\0', '\u{fffd}'])
    {
        return Err(invalid());
    }
    Ok(value.into_owned())
}

fn query(url: &Url) -> Result<BTreeMap<String, String>> {
    let mut fields = BTreeMap::new();
    for (key, value) in url.query_pairs() {
        if key.is_empty()
            || key.contains(['\r', '\n', '\0', '\u{fffd}'])
            || value.contains(['\r', '\n', '\0', '\u{fffd}'])
            || fields
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Err(invalid());
        }
    }
    Ok(fields)
}

fn callback(auth: &Url, pasted: &str) -> Result<(SocketAddr, String)> {
    let redirect = parameter(auth, "redirect_uri")?;
    let state = parameter(auth, "state")?;
    let url = Url::parse(&redirect).map_err(|_| invalid())?;
    let ip = match url.host_str() {
        Some("127.0.0.1" | "localhost") => IpAddr::V4(Ipv4Addr::LOCALHOST),
        Some("[::1]") => IpAddr::V6(Ipv6Addr::LOCALHOST),
        _ => return Err(invalid()),
    };
    let port = url.port().filter(|p| *p != 0).ok_or_else(invalid)?;
    let host = format!("{}:{port}", url.host_str().ok_or_else(invalid)?);
    // Compare the literal authority and path before parsing the pasted query.
    // Reject userinfo, alternative IP spellings and dot-segment normalization.
    let base = format!("{host}{}", url.path());
    if redirect.split('?').next() != Some(format!("http://{base}").as_str())
        || url.fragment().is_some()
        || url.path().starts_with("//")
        || pasted.len() > 16384
        || !pasted.is_ascii()
        || pasted.contains(char::is_control)
        || pasted.contains([' ', '#', '\\', ';'])
    {
        return Err(invalid());
    }
    let (address, args) = pasted
        .strip_prefix("http://")
        .unwrap_or(pasted)
        .split_once('?')
        .ok_or_else(invalid)?;
    if address != base {
        return Err(invalid());
    }
    if args.split('%').skip(1).any(|s| {
        s.as_bytes()
            .get(..2)
            .is_none_or(|hex| !hex.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(invalid());
    }
    let incoming = Url::parse(&format!("http://{base}?{args}")).map_err(|_| invalid())?;
    let fields = query(&incoming)?;
    for (key, value) in query(&url)? {
        if matches!(key.as_str(), "state" | "code" | "error") || fields.get(&key) != Some(&value) {
            return Err(invalid());
        }
    }
    if fields.get("state") != Some(&state)
        || fields.contains_key("code") == fields.contains_key("error")
        || fields
            .get("code")
            .or_else(|| fields.get("error"))
            .is_none_or(String::is_empty)
    {
        return Err(invalid());
    }
    let request = format!(
        "GET {}?{args} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n",
        url.path()
    );
    Ok((SocketAddr::new(ip, port), request))
}

fn deliver(address: &SocketAddr, mut request: &[u8], until: Instant) -> io::Result<u16> {
    let remaining = || {
        until
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)
    };
    let mut socket = TcpStream::connect_timeout(address, remaining()?)?;
    while !request.is_empty() {
        socket.set_write_timeout(Some(remaining()?))?;
        let count = socket.write(request)?;
        if count == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        request = &request[count..];
    }
    let mut status = [0; 13];
    let mut rest = status.as_mut_slice();
    while !rest.is_empty() {
        socket.set_read_timeout(Some(remaining()?))?;
        let count = socket.read(rest)?;
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        rest = &mut rest[count..];
    }
    if !matches!(&status[..9], b"HTTP/1.1 " | b"HTTP/1.0 ") || status[12] != b' ' {
        return Err(io::ErrorKind::InvalidData.into());
    }
    std::str::from_utf8(&status[9..12])
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|v| (100..600).contains(v))
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

impl Challenge {
    /// Forward a host-approved browser redirect once to the trusted native
    /// listener on this machine. Blocking I/O. Never follows redirects, uses
    /// a proxy, resolves DNS or interprets the HTTP response as login success.
    ///
    /// # Errors
    /// Rejects mismatched redirects, missing or repeated OAuth fields, replay,
    /// non-loopback destinations and invalid deadlines before opening a socket.
    pub fn deliver_callback(&mut self, pasted: &str, timeout: Duration) -> Result<Delivery> {
        if self.sent || timeout.is_zero() {
            return Err(invalid());
        }
        let until = Instant::now().checked_add(timeout).ok_or_else(invalid)?;
        let (address, request) = callback(&self.url, pasted)?;
        self.sent = true;
        Ok(deliver(&address, request.as_bytes(), until)
            .map_or(Delivery::Unconfirmed, Delivery::Responded))
    }
}
