//! Pure HTTP/1.x request-head validation and hop-by-hop rewriting for the gateway.

use std::net::IpAddr;

/// Largest accepted request head, including the request line and all headers.
pub(super) const MAX_HEAD: usize = 64 * 1024;
pub(crate) const GENERATION_HEADER: &str = "x-hub-route-generation";
pub(crate) const DISPATCH_HEADER: &str = "x-hub-route-dispatch";

/// A validated request head ready to forward to its route's upstream.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Head {
    /// Lowercase route host without port or trailing dot.
    pub(super) host: String,
    pub(super) generation: Option<String>,
    pub(super) dispatch: Option<String>,
    /// Whether the client requested a protocol upgrade such as WebSocket.
    pub(super) upgrade: bool,
    /// Rewritten head bytes, terminated by an empty line.
    pub(super) bytes: Vec<u8>,
}

/// Returns the length of a complete head, including its terminating empty line.
pub(super) fn head_length(buffer: &[u8]) -> Option<usize> {
    buffer
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

fn route_host(value: &str) -> Option<String> {
    let host = value.trim().to_ascii_lowercase();
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            name.to_owned()
        }
        Some(_) => return None,
        None => host,
    };
    let host = host.strip_suffix('.').unwrap_or(&host).to_owned();
    (!host.is_empty()
        && host.len() <= 253
        && host.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || b".-".contains(&byte)
        }))
    .then_some(host)
}

fn routing_header<'a>(
    mut values: impl Iterator<Item = &'a str>,
    invalid: &'static str,
) -> Result<Option<String>, &'static str> {
    let value = values.next();
    if values.next().is_some() || value.is_some_and(|id| !crate::workspaces::model::valid_id(id)) {
        return Err(invalid);
    }
    Ok(value.map(str::to_owned))
}

/// Validates one request head and rewrites hop-by-hop and forwarding headers.
///
/// Non-upgrade requests are forwarded with `Connection: close`, so each client
/// connection carries one routed request and the gateway never parses bodies.
pub(super) fn rewrite(head: &[u8], client: IpAddr) -> Result<Head, &'static str> {
    let text = std::str::from_utf8(head).map_err(|_| "request head is not UTF-8")?;
    let text = text
        .strip_suffix("\r\n\r\n")
        .ok_or("request head is incomplete")?;
    let mut lines = text.split("\r\n");
    let request = lines.next().ok_or("request line is missing")?;
    if request.contains(['\r', '\n']) {
        return Err("request line contains a bare line break");
    }
    let mut parts = request.split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("request line must contain method, target and version");
    };
    if !token(method)
        || !(target.starts_with('/') || (method == "OPTIONS" && target == "*"))
        || target.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
    {
        return Err("request line is not an origin-form HTTP/1.x request");
    }
    let mut headers = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            return Err("folded headers are not accepted");
        }
        let (name, value) = line.split_once(':').ok_or("header lacks a colon")?;
        if !token(name) || value.contains(['\r', '\n', '\0']) {
            return Err("header name or value is invalid");
        }
        headers.push((name.to_ascii_lowercase(), name, value.trim()));
    }
    let values = |name: &'static str| {
        headers
            .iter()
            .filter(move |(lower, ..)| lower == name)
            .map(|(.., value)| *value)
    };
    let hosts: Vec<_> = values("host").collect();
    let [host] = hosts.as_slice() else {
        return Err("exactly one Host header is required");
    };
    let route = route_host(host).ok_or("Host header is not a route name")?;
    let generation = routing_header(values(GENERATION_HEADER), "invalid route generation")?;
    let dispatch = routing_header(values(DISPATCH_HEADER), "invalid route dispatch token")?;
    let lengths: Vec<_> = values("content-length").collect();
    if (!lengths.is_empty() && values("transfer-encoding").next().is_some())
        || lengths.windows(2).any(|pair| pair[0] != pair[1])
        || lengths
            .iter()
            .any(|length| length.is_empty() || !length.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err("request framing is ambiguous");
    }
    let connection: Vec<String> = values("connection")
        .flat_map(|value| value.split(','))
        .map(|item| item.trim().to_ascii_lowercase())
        .filter(|item| !item.is_empty())
        .collect();
    let upgrade =
        connection.iter().any(|item| item == "upgrade") && values("upgrade").next().is_some();
    let mut bytes = Vec::with_capacity(head.len() + 128);
    bytes.extend_from_slice(request.as_bytes());
    bytes.extend_from_slice(b"\r\n");
    for (lower, name, value) in &headers {
        let hop = matches!(
            lower.as_str(),
            "connection"
                | "keep-alive"
                | "proxy-connection"
                | "forwarded"
                | "x-forwarded-for"
                | "x-forwarded-host"
                | "x-forwarded-proto"
                | GENERATION_HEADER
                | DISPATCH_HEADER
        ) || (lower == "upgrade" && !upgrade)
            || (connection.contains(lower) && lower != "upgrade");
        if !hop {
            bytes.extend_from_slice(format!("{name}: {value}\r\n").as_bytes());
        }
    }
    let connection = if upgrade { "Upgrade" } else { "close" };
    bytes.extend_from_slice(
        format!(
            "Connection: {connection}\r\nX-Forwarded-For: {client}\r\nX-Forwarded-Host: {host}\r\nX-Forwarded-Proto: http\r\n\r\n"
        )
        .as_bytes(),
    );
    Ok(Head {
        host: route,
        generation,
        dispatch,
        upgrade,
        bytes,
    })
}

/// Builds a gateway-generated plain-text response that names a stable cause code.
pub(super) fn response(status: u16, code: &str, dispatch: Option<&str>) -> Vec<u8> {
    let reason = match status {
        400 => "Bad Request",
        404 => "Not Found",
        431 => "Request Header Fields Too Large",
        502 => "Bad Gateway",
        _ => "Service Unavailable",
    };
    let body = format!("hub gateway: {code}\n");
    let dispatch = dispatch.map_or_else(String::new, |token| {
        format!("{DISPATCH_HEADER}: {token}\r\n")
    });
    format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nX-Hub-Gateway: {code}\r\n{dispatch}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}
