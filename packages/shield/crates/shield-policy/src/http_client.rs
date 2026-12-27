//! Recognizes the read-only curl and wget forms that a web fetch and an
//! optional file write describe completely, without executing them.
//! Any other option or an unusual URL leaves the command to
//! argv policy.
use std::{borrow::Cow, collections::BTreeMap};

pub(crate) mod local;

/// The HTTP client a recognized command runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Client {
    Curl,
    Wget,
}

/// One recognized download: the fetch it performs and the file it writes.
#[derive(Debug, PartialEq, Eq)]
pub struct Fetch<'a> {
    pub(crate) client: Client,
    pub url: Cow<'a, str>,
    pub(crate) method: &'static str,
    /// Whether the client follows redirects: `follow` or `none`.
    pub(crate) redirects: &'static str,
    /// The file written with the response body; stdout and `/dev/null` are none.
    pub output: Option<&'a str>,
    /// curl's leading `-q` or wget's `--no-config`.
    pub(crate) skips_config: bool,
    /// Whether the client looks up `~/.netrc` credentials when a server asks
    /// for them: wget does unless `--no-netrc`; curl only with `-n`.
    pub(crate) reads_netrc: bool,
}

impl Fetch<'_> {
    pub(crate) fn reads_config_or_netrc(&self) -> bool {
        !self.skips_config || self.reads_netrc
    }
}

pub(crate) struct Transfer<'a> {
    pub(crate) fetch: Option<Fetch<'a>>,
    pub(crate) local: Option<local::Request<'a>>,
}

/// Both grammars preserve one slot per URL in operand order. A missing
/// classification for one URL must not erase evidence for the other URLs.
pub(crate) fn transfers<'a>(executable: &str, arguments: &[&'a str]) -> Vec<Transfer<'a>> {
    let mut fetches = fetch_slots(executable, arguments)
        .unwrap_or_default()
        .into_iter();
    let mut locals = local::requests(executable, arguments)
        .unwrap_or_default()
        .into_iter();
    (0..fetches.len().max(locals.len()))
        .map(|_| Transfer {
            fetch: fetches.next().flatten(),
            local: locals.next().flatten(),
        })
        .collect()
}

/// The recognized fetch for a literal command, or None when any part of it is
/// outside the read-only subset.
#[must_use]
pub fn fetch<'a>(executable: &str, arguments: &[&'a str]) -> Option<Fetch<'a>> {
    let [fetch]: [_; 1] = fetch_slots(executable, arguments)?.try_into().ok()?;
    fetch
}

/// Every transfer in a supported command. curl batches share request options;
/// output options describe transfers in order.
#[must_use]
pub fn fetches<'a>(executable: &str, arguments: &[&'a str]) -> Option<Vec<Fetch<'a>>> {
    fetch_slots(executable, arguments)?.into_iter().collect()
}

fn fetch_slots<'a>(executable: &str, arguments: &[&'a str]) -> Option<Vec<Option<Fetch<'a>>>> {
    match client(executable)? {
        Client::Curl => curl(arguments),
        Client::Wget => wget(arguments).map(|fetch| vec![Some(fetch)]),
    }
}

/// Whether an output path is standard output.
pub(crate) fn prints_to(path: &str) -> bool {
    matches!(path, "-" | "/dev/stdout" | "/dev/fd/1")
}

/// Whether a recognized [`fetch`] prints the whole response body and nothing
/// else: `-w` and `-i` add text, and a header can select part of the body.
pub(crate) fn prints_only_body(arguments: &[&str]) -> bool {
    !arguments.iter().any(|argument| {
        if let Some(option) = argument.strip_prefix("--") {
            matches!(
                option,
                "include" | "head" | "write-out" | "header" | "spider"
            )
        } else {
            argument.starts_with('-') && argument.contains(['i', 'I', 'w', 'H'])
        }
    })
}

/// Whether curl or wget, under any path, prints a response body it downloads.
/// Unlike [`fetch`], this covers every option: an unknown one is assumed to
/// leave the output alone.
pub(crate) fn prints_download(executable: &str, arguments: &[&str]) -> bool {
    // Short options that take a value, other than the output.
    let (values, output) = match executable.rsplit('/').next() {
        Some("curl") => ("AbcCdDeEFhHKmPQrtTuUwxXyYz", 'o'),
        Some("wget") => ("aABDeiIloPQRtTUwX", 'O'),
        _ => return false,
    };
    let curl = output == 'o';
    // curl prints unless told otherwise; wget saves a file.
    let mut prints = curl;
    let mut position = 0;
    while let Some(argument) = arguments.get(position) {
        position += 1;
        if let Some(option) = argument.strip_prefix("--") {
            let (name, attached) = option
                .split_once('=')
                .map_or((option, None), |(name, value)| (name, Some(value)));
            if name == if curl { "output" } else { "output-document" } {
                let value = attached.or_else(|| arguments.get(position).copied());
                position += usize::from(attached.is_none());
                prints = value.is_some_and(prints_to);
            } else if curl && matches!(name, "remote-name" | "remote-name-all") {
                prints = false;
            }
        } else if let Some(flags) = argument.strip_prefix('-') {
            for (index, flag) in flags.char_indices() {
                let attached = &flags[index + flag.len_utf8()..];
                if flag == output {
                    let value = if attached.is_empty() {
                        position += 1;
                        arguments.get(position - 1).copied()
                    } else {
                        Some(attached)
                    };
                    prints = value.is_some_and(prints_to);
                    break;
                }
                if curl && flag == 'O' {
                    prints = false;
                } else if values.contains(flag) {
                    position += usize::from(attached.is_empty());
                    break;
                }
            }
        }
    }
    prints
}

/// Whether web rules can decide this program's fetches.
#[must_use]
pub fn is_client(executable: &str) -> bool {
    client(executable).is_some()
}

fn client(executable: &str) -> Option<Client> {
    match executable {
        "curl" | "/bin/curl" | "/usr/bin/curl" => Some(Client::Curl),
        "wget" | "/bin/wget" | "/usr/bin/wget" => Some(Client::Wget),
        _ => None,
    }
}

/// The environment variables that can change what a client requests, grouped
/// by effect, for reported environments and native observations alike.
/// Values are not retained: only whether a proxy value is nonempty matters.
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent configuration and proxy observations"
)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    /// A nonempty proxy variable or `NETRC`, which can change every fetch.
    any_client: bool,
    /// `CURL_HOME` or `XDG_CONFIG_HOME`, which locate curl's configuration.
    curl_config: bool,
    /// `WGETRC`, `SYSTEM_WGETRC`, `WGET2RC` or `XDG_CONFIG_HOME`.
    wget_config: bool,
    /// Wget2 can read `SYSTEM_WGET2RC` even with `--no-config`.
    wget2_system_config: bool,
}

impl Environment {
    pub(crate) fn reported(environment: &BTreeMap<String, String>) -> Self {
        Self::from_entries(
            environment
                .iter()
                .map(|(name, value)| (name, !value.is_empty())),
        )
    }

    /// Builds the observation from variable names and whether each value is nonempty.
    pub fn from_entries(entries: impl IntoIterator<Item = (impl AsRef<str>, bool)>) -> Self {
        let mut environment = Self::default();
        for (name, nonempty) in entries {
            let name = name.as_ref();
            match name {
                "CURL_HOME" => environment.curl_config = true,
                "WGETRC" | "SYSTEM_WGETRC" | "WGET2RC" => environment.wget_config = true,
                "SYSTEM_WGET2RC" => environment.wget2_system_config = true,
                "XDG_CONFIG_HOME" => {
                    environment.curl_config = true;
                    environment.wget_config = true;
                }
                "NETRC" => environment.any_client = true,
                _ => {
                    environment.any_client |= nonempty
                        && ["http_proxy", "https_proxy", "all_proxy", "no_proxy"]
                            .iter()
                            .any(|proxy| name.eq_ignore_ascii_case(proxy));
                }
            }
        }
        environment
    }

    /// Whether these variables can change this fetch. Proxy and credential
    /// locations always can, as can a Wget2 system override for wget.
    /// Other configuration locations matter unless the client skips its
    /// configuration and reads no netrc.
    pub(crate) fn changes(self, fetch: &Fetch<'_>) -> bool {
        self.any_client
            || match fetch.client {
                Client::Curl => self.curl_config && fetch.reads_config_or_netrc(),
                Client::Wget => {
                    self.wget2_system_config || (self.wget_config && fetch.reads_config_or_netrc())
                }
            }
    }
}

#[derive(Default)]
struct CurlUrls<'a> {
    positional: Vec<&'a str>,
    named: Option<&'a str>,
    /// A header was accepted on the condition that every URL is local.
    local_only: bool,
}

impl<'a> CurlUrls<'a> {
    fn finish(mut self) -> Option<Vec<&'a str>> {
        if let Some(url) = self.named {
            // Mixing --url and positional URLs affects transfer and output order.
            if !self.positional.is_empty() {
                return None;
            }
            self.positional.push(url);
        }
        (1..=64)
            .contains(&self.positional.len())
            .then_some(self.positional)
    }
}

#[derive(Default)]
enum CurlMethod {
    #[default]
    Automatic,
    Head,
    Explicit(&'static str),
}

impl CurlMethod {
    fn set_explicit(&mut self, value: &str, allowed: &[&'static str]) -> Option<()> {
        let method = allowed.iter().copied().find(|known| *known == value)?;
        if matches!(self, Self::Explicit(_)) || matches!(self, Self::Head) && method != "HEAD" {
            return None;
        }
        *self = Self::Explicit(method);
        Some(())
    }

    fn set_head(&mut self) -> Option<()> {
        match self {
            Self::Automatic => *self = Self::Head,
            Self::Head | Self::Explicit("HEAD") => {}
            Self::Explicit(_) => return None,
        }
        Some(())
    }

    fn name_or(self, default: &'static str) -> &'static str {
        match self {
            Self::Automatic => default,
            Self::Head => "HEAD",
            Self::Explicit(method) => method,
        }
    }
}

fn curl<'a>(arguments: &[&'a str]) -> Option<Vec<Option<Fetch<'a>>>> {
    let mut urls = CurlUrls::default();
    let mut outputs = (None, 0);
    let mut method = CurlMethod::default();
    let mut follow = false;
    let skips_config = arguments.first() == Some(&"-q");
    let mut noproxy = false;
    let mut get = false;
    let mut query = Vec::new();
    let mut options = true;
    let mut position = usize::from(skips_config);
    while position < arguments.len() {
        let argument = arguments[position];
        position += 1;
        if !options || argument == "-" || !argument.starts_with('-') {
            urls.positional.push(argument);
        } else if argument == "--" {
            options = false;
        } else if let Some(name) = argument.strip_prefix("--") {
            // curl long options take their value as the next argument.
            match name {
                name if curl_plain_flag(name) => {}
                "head" => method.set_head()?,
                "get" => get = true,
                "location" => follow = true,
                _ => {
                    let value = *arguments.get(position)?;
                    position += 1;
                    match (name, value) {
                        ("noproxy", "*" | "127.0.0.1") if skips_config && !noproxy => {
                            noproxy = true;
                        }
                        ("data-urlencode", _) => query.push(encoded_query(value)?),
                        _ => curl_value(name, value, &mut urls, &mut outputs, &mut method)?,
                    }
                }
            }
        } else {
            let flags = &argument[1..];
            for (index, flag) in flags.char_indices() {
                match flag {
                    's' | 'S' | 'f' | 'i' | 'g' => {}
                    'I' => method.set_head()?,
                    'G' => get = true,
                    'L' => follow = true,
                    flag => {
                        let name = curl_value_option(flag)?;
                        let attached = &flags[index + 1..];
                        let value = if attached.is_empty() {
                            position += 1;
                            *arguments.get(position - 1)?
                        } else {
                            attached
                        };
                        curl_value(name, value, &mut urls, &mut outputs, &mut method)?;
                        break;
                    }
                }
            }
        }
    }
    if !query.is_empty() && !get {
        return None;
    }
    let local_only = urls.local_only;
    let urls = urls.finish()?;
    let (file, output_count) = outputs;
    if output_count > urls.len() {
        return None;
    }
    // Proxy bypass and headers for a local service hold only when every URL is
    // local. A redirect could leave it, and curl repeats custom headers there.
    let stays_on = |host: fn(&str) -> bool| {
        !follow && urls.iter().all(|url| literal_host(url).is_some_and(host))
    };
    if local_only && !stays_on(local::local_host)
        || noproxy && !stays_on(|host| host == "127.0.0.1")
    {
        return None;
    }
    let method = method.name_or("GET");
    Some(
        urls.into_iter()
            .enumerate()
            .map(|(index, url)| {
                Some(Fetch {
                    client: Client::Curl,
                    url: query_url(url, &query)?,
                    method,
                    redirects: if follow { "follow" } else { "none" },
                    output: file.filter(|_| index == 0),
                    skips_config,
                    reads_netrc: false,
                })
            })
            .collect(),
    )
}

/// Inline data-urlencode forms only. Before `=`, names are already encoded;
/// without `=`, any `@` selects file/stdin input and cannot be a plain fetch.
fn encoded_query(value: &str) -> Option<String> {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let (name, content) = match value.split_once('=') {
        Some((name, content)) => (name, content),
        None if !value.contains('@') => ("", value),
        None => return None,
    };
    let mut result = String::new();
    if !name.is_empty() {
        result.push_str(name);
        result.push('=');
    }
    for byte in content.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            result.push(char::from(byte));
        } else {
            result.push('%');
            result.push(char::from(HEX[usize::from(byte >> 4)]));
            result.push(char::from(HEX[usize::from(byte & 15)]));
        }
    }
    Some(result)
}

/// Retain the effective query in policy evidence, including an existing query
/// and fragment. No query means no allocation for ordinary downloads.
fn query_url<'a>(url: &'a str, query: &[String]) -> Option<Cow<'a, str>> {
    literal_url(url)?;
    if query.is_empty() {
        return Some(Cow::Borrowed(url));
    }
    let (base, fragment) = url.split_at(url.find('#').unwrap_or(url.len()));
    let separator = match base.split_once('?') {
        Some((_, previous)) if previous.is_empty() || previous.ends_with('&') => "",
        Some(_) => "&",
        None => "?",
    };
    let effective = format!("{base}{separator}{}{fragment}", query.join("&"));
    literal_url(&effective)?;
    Some(Cow::Owned(effective))
}

fn curl_value_option(flag: char) -> Option<&'static str> {
    Some(match flag {
        'X' => "request",
        'H' => "header",
        'd' => "data",
        'm' => "max-time",
        'w' => "write-out",
        'u' => "user",
        'o' => "output",
        _ => return None,
    })
}

/// Long curl flags that change neither the request nor where the response goes.
fn curl_plain_flag(name: &str) -> bool {
    matches!(
        name,
        "silent"
            | "show-error"
            | "fail"
            | "fail-with-body"
            | "include"
            | "globoff"
            | "compressed"
            | "retry-connrefused"
            | "retry-all-errors"
    )
}

/// The same for curl options with a value. Retrying repeats the same request.
fn curl_plain_value(name: &str, value: &str) -> bool {
    match name {
        "max-time" | "connect-timeout" => positive(value),
        "retry" | "retry-delay" | "retry-max-time" => {
            !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
        }
        "write-out" => inspection_write_out(value),
        _ => false,
    }
}

fn curl_value<'a>(
    name: &str,
    value: &'a str,
    urls: &mut CurlUrls<'a>,
    outputs: &mut (Option<&'a str>, usize),
    method: &mut CurlMethod,
) -> Option<()> {
    match name {
        "request" => method.set_explicit(value, &["GET", "HEAD"]),
        "header" => {
            let (name, content) = header_parts(value)?;
            if read_only_header(name) {
                return Some(());
            }
            urls.local_only = true;
            // A fetch rule reviews a read, not the identity it runs with.
            (local::keeps_request(name, content) && !local::credential_header(name)).then_some(())
        }
        "output" if !value.is_empty() => {
            let (file, count) = outputs;
            let named_file = !matches!(value, "-" | "/dev/null");
            if *count == 64 || file.is_some() || (named_file && *count != 0) {
                return None;
            }
            *file = named_file.then_some(value);
            *count += 1;
            Some(())
        }
        "url" => set_once(&mut urls.named, value),
        _ => curl_plain_value(name, value).then_some(()),
    }
}

fn header_parts(value: &str) -> Option<(&str, &str)> {
    let (name, content) = value.split_once(':')?;
    let content = content.trim();
    (!content.is_empty() && !value.chars().any(char::is_control)).then_some((name, content))
}

/// Inline headers that negotiate, validate or select the response to a read.
/// Any host accepts these; a local service accepts more, see
/// [`local::keeps_request`].
fn read_only_header(name: &str) -> bool {
    [
        "accept",
        "accept-charset",
        "accept-encoding",
        "accept-language",
        "cache-control",
        "if-match",
        "if-modified-since",
        "if-none-match",
        "if-range",
        "if-unmodified-since",
        "pragma",
        "range",
    ]
    .iter()
    .any(|header| name.eq_ignore_ascii_case(header))
}

fn wget<'a>(arguments: &[&'a str]) -> Option<Fetch<'a>> {
    let mut arguments = arguments.iter().copied();
    let mut output = None;
    let mut spider = false;
    let mut follow = true;
    let mut no_hsts = false;
    let mut no_netrc = false;
    let mut skips_config = false;
    let url = loop {
        let argument = arguments.next()?;
        if argument == "--" {
            break arguments.next()?;
        }
        if argument == "-" || !argument.starts_with('-') {
            break argument;
        }
        if argument == "-nv" {
            continue;
        }
        if let Some(option) = argument.strip_prefix("--") {
            let (name, attached) = option
                .split_once('=')
                .map_or((option, None), |(name, value)| (name, Some(value)));
            match (name, attached) {
                ("quiet" | "no-verbose" | "server-response", None) => {}
                ("spider", None) => spider = true,
                ("no-hsts", None) => no_hsts = true,
                ("no-netrc", None) => no_netrc = true,
                ("no-config", None) => skips_config = true,
                _ => {
                    let value = if let Some(value) = attached {
                        value
                    } else {
                        arguments.next()?
                    };
                    wget_value(name, value, &mut output, &mut follow)?;
                }
            }
        } else {
            let flags = &argument[1..];
            for (index, flag) in flags.char_indices() {
                match flag {
                    'q' | 'S' => {}
                    'O' | 'T' => {
                        let attached = &flags[index + 1..];
                        let value = if attached.is_empty() {
                            arguments.next()?
                        } else {
                            attached
                        };
                        let name = if flag == 'O' {
                            "output-document"
                        } else {
                            "timeout"
                        };
                        wget_value(name, value, &mut output, &mut follow)?;
                        break;
                    }
                    _ => return None,
                }
            }
        }
    };
    // With POSIXLY_CORRECT, GNU Wget stops reading options at the first
    // operand. Require the URL to be the last argument.
    if arguments.next().is_some() {
        return None;
    }
    // -O opens/truncates its output at startup, even with --spider. Keep the
    // combination outside this subset instead of discarding that write.
    if spider && output.is_some() {
        return None;
    }
    // Without -O, wget names its file from the URL and the files already in cwd.
    // Without --no-hsts, it reads and rewrites ~/.wget-hsts outside file policy.
    if (output.is_none() && !spider) || !no_hsts {
        return None;
    }
    literal_url(url)?;
    Some(Fetch {
        client: Client::Wget,
        url: url.into(),
        method: "GET",
        redirects: if follow { "follow" } else { "none" },
        output: output.filter(|path| !["-", "/dev/null"].contains(path)),
        skips_config,
        reads_netrc: !no_netrc,
    })
}

fn wget_value<'a>(
    name: &str,
    value: &'a str,
    output: &mut Option<&'a str>,
    follow: &mut bool,
) -> Option<()> {
    match name {
        "output-document" if !value.is_empty() => set_once(output, value),
        "timeout" => positive(value).then_some(()),
        "tries" => (positive(value) && value.bytes().all(|b| b.is_ascii_digit())).then_some(()),
        "max-redirect" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()) => {
            *follow = value.bytes().any(|b| b != b'0');
            Some(())
        }
        _ => None,
    }
}

fn set_once<'a>(slot: &mut Option<&'a str>, value: &'a str) -> Option<()> {
    slot.replace(value).is_none().then_some(())
}

/// A positive decimal number of seconds or attempts.
fn positive(value: &str) -> bool {
    let mut parts = value.splitn(2, '.');
    let whole = parts.next().unwrap_or_default();
    let fraction = parts.next();
    !whole.is_empty()
        && whole.bytes().all(|b| b.is_ascii_digit())
        && fraction.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
        && value.bytes().any(|b| b.is_ascii_digit() && b != b'0')
}

/// curl write-out restricted to response inspection: `@file` reads a file and
/// directives such as `%output{}` write one.
fn inspection_write_out(value: &str) -> bool {
    const VARIABLES: [&str; 9] = [
        "http_code",
        "response_code",
        "size_download",
        "time_total",
        "content_type",
        "url_effective",
        "remote_ip",
        "remote_port",
        "num_connects",
    ];
    if value.starts_with('@') {
        return false;
    }
    let mut rest = value;
    while let Some(index) = rest.find('%') {
        rest = &rest[index + 1..];
        if let Some(after) = rest.strip_prefix('%') {
            rest = after;
            continue;
        }
        let Some((name, after)) = rest.strip_prefix('{').and_then(|r| r.split_once('}')) else {
            return false;
        };
        if !VARIABLES.contains(&name) {
            return false;
        }
        rest = after;
    }
    true
}

/// A literal absolute HTTP(S) URL with a host and no user information,
/// whitespace, backslashes or curl globbing.
fn literal_url(value: &str) -> Option<url::Url> {
    let authority_and_path = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))?;
    // Curl treats a bracketed IPv6 authority as an address. Keep brackets
    // outside the exact loopback authority subject to the globbing check.
    let glob_checked = authority_and_path
        .strip_prefix("[::1]")
        .unwrap_or(authority_and_path);
    if glob_checked
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "\\{}[]".contains(c))
    {
        return None;
    }
    let url = url::Url::parse(value).ok()?;
    (url.host_str().is_some_and(|host| !host.is_empty())
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

/// The host spelling in the submitted URL, before URL parser normalization.
fn literal_host(value: &str) -> Option<&str> {
    let (_, authority_and_path) = value.split_once("://")?;
    authority_and_path.split(['/', ':', '?', '#']).next()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recognized(source: &str) -> Option<Fetch<'_>> {
        let words: Vec<&str> = source.split(' ').collect();
        fetch(words[0], &words[1..])
    }

    const URL: &str = "https://registry.example.com/catalog.json";

    #[test]
    fn curl_accepts_only_the_loopback_ipv6_authority_without_url_globs() {
        let url = "http://[::1]:3579/health";
        let fetch = fetch("curl", &["-I", url]).unwrap();
        assert_eq!(fetch.url, url);
        assert_eq!(fetch.method, "HEAD");
        for url in [
            "http://[::1]:3579/assets/[1-2].js",
            "http://[::1]:3579/{a,b}",
            "http://[::1]@example.com/",
            "http://[::1%25lo0]:3579/health",
            "http://[2001:db8::1]:3579/health",
        ] {
            assert!(fetches("curl", &[url]).is_none(), "{url}");
        }
    }

    #[test]
    fn curl_batches_preserve_transfer_order_and_first_output() {
        let found = fetches(
            "curl",
            &["-q", "-o", "result.json", URL, "https://other.example.com/"],
        )
        .unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].url, URL);
        assert_eq!(found[0].output, Some("result.json"));
        assert_eq!(found[1].url, "https://other.example.com/");
        assert_eq!(found[1].output, None);
        for arguments in [
            vec![URL, "ftp://other.example.com/"],
            vec![URL, "--url", URL],
            vec![URL, "--next", URL],
            vec![URL, "-o", "a", "-o", "b", URL],
        ] {
            assert!(fetches("curl", &arguments).is_none(), "{arguments:?}");
        }
        assert!(fetches("curl", &vec![URL; 65]).is_none());
    }

    #[test]
    fn curl_downloads_are_a_fetch_and_an_output_write() {
        let fetch = recognized(
            "curl --fail --silent --show-error --output /tmp/catalog.json https://registry.example.com/catalog.json",
        )
        .unwrap();
        assert_eq!(
            fetch,
            Fetch {
                client: Client::Curl,
                url: URL.into(),
                method: "GET",
                redirects: "none",
                output: Some("/tmp/catalog.json"),
                skips_config: false,
                reads_netrc: false,
            }
        );
        let bundled =
            recognized("curl -fsSLo catalog.json https://registry.example.com/catalog.json")
                .unwrap();
        assert_eq!(
            (bundled.redirects, bundled.output),
            ("follow", Some("catalog.json"))
        );
        let head =
            recognized("/usr/bin/curl -q -sI https://registry.example.com/catalog.json").unwrap();
        assert_eq!(
            (head.method, head.output, head.skips_config),
            ("HEAD", None, true)
        );
        for source in [
            "curl https://registry.example.com/catalog.json",
            "curl -s -o - https://registry.example.com/catalog.json",
            "curl -s -o /dev/null -w %{http_code} https://registry.example.com/catalog.json",
            "curl -m 2.5 --connect-timeout 3 -X GET --url https://registry.example.com/catalog.json",
            "curl -s -- https://registry.example.com/catalog.json",
            "curl -s --retry 10 --retry-connrefused --retry-delay 1 -w \\nHTTP%{http_code}\\n https://registry.example.com/catalog.json",
            "curl --retry 0 --retry-max-time 30 --retry-all-errors https://registry.example.com/catalog.json",
        ] {
            assert_eq!(recognized(source).map(|f| f.output), Some(None), "{source}");
        }
    }

    #[test]
    fn curl_forms_outside_the_read_only_subset_are_not_recognized() {
        for source in [
            "curl -d @notes.txt https://registry.example.com/",
            "curl --data x https://registry.example.com/",
            "curl -F file=@notes.txt https://registry.example.com/",
            "curl -T notes.txt https://registry.example.com/",
            "curl -H Authorization:x https://registry.example.com/",
            "curl -H Origin:https://other.example.com https://registry.example.com/",
            "curl -H Origin:https://other.example.com http://localhost:x@registry.example.com/",
            "curl -H X-Vault-Token:x http://localhost:3000/",
            "curl -u user:secret https://registry.example.com/",
            "curl -n https://registry.example.com/",
            "curl -K acme.conf https://registry.example.com/",
            "curl -x http://proxy.example.com https://registry.example.com/",
            "curl --resolve registry.example.com:443:192.0.2.1 https://registry.example.com/",
            "curl -O https://registry.example.com/catalog.json",
            "curl -X POST https://registry.example.com/",
            "curl -I -X GET https://registry.example.com/",
            "curl -w @format.txt https://registry.example.com/",
            "curl -w %output{acme.txt} https://registry.example.com/",
            "curl -m 0 https://registry.example.com/",
            "curl --retry many https://registry.example.com/",
            "curl --retry-delay 1.5 https://registry.example.com/",
            "curl --output=catalog.json https://registry.example.com/",
            "curl -o a.json -o b.json https://registry.example.com/",
            "curl https://registry.example.com/a https://registry.example.com/b",
            "curl https://registry.example.com/{a,b}",
            "curl https://user@registry.example.com/",
            "curl http:registry.example.com/",
            "curl ftp://registry.example.com/",
            "curl -s -q https://registry.example.com/",
            "curl -s",
            "/opt/acme/bin/curl https://registry.example.com/",
        ] {
            assert_eq!(recognized(source), None, "{source}");
        }
    }

    #[test]
    fn curl_headers_for_a_local_service_need_every_url_to_be_local() {
        let local = "http://localhost:3000/";
        for (urls, expected) in [
            ([local, "http://127.0.0.1:3000/"], Some(2)),
            ([local, URL], None),
            ([URL, local], None),
        ] {
            let mut arguments = vec!["-H", "Origin: https://other.example.com"];
            arguments.extend(urls);
            assert_eq!(
                fetches("curl", &arguments).map(|found| found.len()),
                expected,
                "{urls:?}"
            );
        }
    }

    #[test]
    fn curl_query_data_is_inline_and_requires_get_in_any_option_order() {
        for arguments in [
            vec!["-sG", "--data-urlencode", "query=sum(rate(x[2m]))", URL],
            vec![URL, "--data-urlencode", "query=sum(rate(x[2m]))", "--get"],
        ] {
            let found = fetch("curl", &arguments).unwrap();
            assert_eq!(found.method, "GET");
            assert_eq!(
                found.url,
                format!("{URL}?query=sum%28rate%28x%5B2m%5D%29%29")
            );
        }
        let found = fetch(
            "curl",
            &[
                "-GI",
                "--data-urlencode",
                "a=one two",
                "--data-urlencode",
                "=x@y",
                "--data-urlencode",
                "caf\u{e9}",
                "https://registry.example.com/?old=1#section",
            ],
        )
        .unwrap();
        assert_eq!(found.method, "HEAD");
        assert_eq!(
            found.url,
            "https://registry.example.com/?old=1&a=one%20two&x%40y&caf%C3%A9#section"
        );
        for arguments in [
            vec!["--data-urlencode", "query=x", URL],
            vec!["-G", "--data-urlencode", "@notes.txt", URL],
            vec!["-G", "--data-urlencode", "query@notes.txt", URL],
            vec!["-G", "--data-urlencode", "@-", URL],
            vec!["-G", "--data-urlencode"],
            vec!["-G", "--data-urlencode", "q=x", "-X", "POST", URL],
            vec!["-G", "--data-urlencode", "q=x", "-d", "@notes.txt", URL],
        ] {
            assert_eq!(fetch("curl", &arguments), None, "{arguments:?}");
        }
        // An @ after '=' is literal data, not a file selector.
        assert!(fetch("curl", &["-G", "--data-urlencode", "q=@notes.txt", URL]).is_some());
        // curl searches for '=' first, and only considers '@' when '=' is absent.
        // These are inline query names, even though '@' precedes '='.
        for value in ["q@notes.txt=x", "@notes.txt=x", "q@secrets="] {
            let found = fetch("curl", &["-G", "--data-urlencode", value, URL]).unwrap();
            assert_eq!(found.url, format!("{URL}?{value}"));
        }
        for url in [
            "https://registry.example.com/?",
            "https://registry.example.com/?old=1&",
        ] {
            let found = fetch("curl", &["-G", "--data-urlencode", "q=x", url]).unwrap();
            assert_eq!(found.url, format!("{url}q=x"));
        }
    }

    #[test]
    fn wget_downloads_need_a_named_output_or_spider() {
        let fetch = recognized(
            "wget --no-hsts -q -O /tmp/catalog.json https://registry.example.com/catalog.json",
        )
        .unwrap();
        assert_eq!(
            (
                fetch.client,
                fetch.method,
                fetch.redirects,
                fetch.output,
                fetch.reads_netrc
            ),
            (
                Client::Wget,
                "GET",
                "follow",
                Some("/tmp/catalog.json"),
                true
            )
        );
        let pinned = recognized("wget --no-hsts --no-netrc --max-redirect=0 -qO- https://registry.example.com/catalog.json").unwrap();
        assert_eq!(
            (pinned.redirects, pinned.output, pinned.reads_netrc),
            ("none", None, false)
        );
        assert!(!pinned.skips_config);
        let no_config = format!("wget --no-config --no-hsts --no-netrc -O - {URL}");
        assert!(recognized(&no_config).unwrap().skips_config);
        // With POSIXLY_CORRECT, GNU Wget stops reading options at the URL, so
        // an option after it may not apply: the URL must come last.
        for source in [
            format!("wget --no-hsts --no-netrc -O - {URL} --no-config"),
            format!("wget --no-config --no-hsts -O - {URL} --no-netrc"),
            format!("wget {URL} --no-hsts --no-netrc -O -"),
        ] {
            assert!(recognized(&source).is_none(), "{source}");
        }
        assert!(recognized(&format!("wget --no-hsts --no-netrc -O - -- {URL}")).is_some());
        let spider = recognized(
            "/usr/bin/wget --no-hsts -nv --spider --tries 2 -T 5 https://registry.example.com/",
        )
        .unwrap();
        assert_eq!(spider.output, None);
        for options in [
            "-O /dev/null",
            "-qO/dev/null",
            "--output-document=/dev/null",
        ] {
            let source = format!("wget --no-hsts --no-netrc {options} {URL}");
            assert_eq!(recognized(&source).map(|fetch| fetch.output), Some(None));
        }
        for source in [
            // Without --no-hsts, wget reads and rewrites ~/.wget-hsts.
            "wget -qO- https://registry.example.com/catalog.json",
            "wget --no-netrc -q -O catalog.json https://registry.example.com/catalog.json",
            "wget --no-hsts https://registry.example.com/catalog.json",
            "wget --no-hsts -r -O site.html https://registry.example.com/",
            "wget --no-hsts --post-data=x -O - https://registry.example.com/",
            "wget --no-hsts --header=X:y -O - https://registry.example.com/",
            "wget --no-hsts --user=acme -O - https://registry.example.com/",
            "wget --no-hsts --hsts-file=hsts -O - https://registry.example.com/",
            "wget --no-config --config=config --no-hsts -O - https://registry.example.com/",
            "wget --no-hsts -e robots=off -O - https://registry.example.com/",
            "wget --no-hsts -i urls.txt -O -",
            "wget --no-hsts -P downloads -O - https://registry.example.com/",
            "wget --no-hsts --tries 1.5 -O - https://registry.example.com/",
            "wget --no-hsts -O - https://registry.example.com/a https://registry.example.com/b",
        ] {
            assert_eq!(recognized(source), None, "{source}");
        }
    }

    #[test]
    fn wget_spider_with_any_output_option_is_not_a_modeled_fetch() {
        for options in [
            "--spider -O out.txt",
            "-O out.txt --spider",
            "--spider -qOout.txt",
            "--output-document=out.txt --spider",
            "--spider --output-document out.txt",
            "--spider -O -",
        ] {
            let source = format!("wget --no-hsts --no-netrc {options} {URL}");
            assert_eq!(recognized(&source), None, "{source}");
        }
    }

    #[test]
    fn reported_proxies_and_configuration_locations_change_the_request() {
        let changes = |name: &str, value: &str, command: &[&str]| {
            let environment =
                Environment::reported(&BTreeMap::from([(name.to_owned(), value.to_owned())]));
            environment.changes(&fetch(command[0], &command[1..]).unwrap())
        };
        let curl = ["curl", "-fsS", "https://registry.example.com/"];
        let curl_quiet = ["curl", "-q", "-fsS", "https://registry.example.com/"];
        let wget = ["wget", "--no-hsts", "-qO-", "https://registry.example.com/"];
        let wget_quiet = [
            "wget",
            "--no-config",
            "--no-hsts",
            "--no-netrc",
            "-qO-",
            "https://registry.example.com/",
        ];
        for (name, value) in [
            ("https_proxy", "http://proxy.example.com"),
            ("HTTPS_PROXY", "http://proxy.example.com"),
            ("ALL_PROXY", "socks5://proxy.example.com"),
            ("NETRC", "/srv/acme/netrc"),
        ] {
            for command in [&curl[..], &curl_quiet, &wget, &wget_quiet] {
                assert!(changes(name, value, command), "{name} {command:?}");
            }
        }
        for (name, changed) in [
            ("CURL_HOME", [true, false, false, false]),
            ("XDG_CONFIG_HOME", [true, false, true, false]),
            ("WGETRC", [false, false, true, false]),
            ("SYSTEM_WGETRC", [false, false, true, false]),
            ("WGET2RC", [false, false, true, false]),
            ("SYSTEM_WGET2RC", [false, false, true, true]),
            ("HOME", [false; 4]),
        ] {
            for (command, expected) in [&curl[..], &curl_quiet, &wget, &wget_quiet]
                .into_iter()
                .zip(changed)
            {
                assert_eq!(
                    changes(name, "/srv/acme", command),
                    expected,
                    "{name} {command:?}"
                );
            }
        }
        assert!(!changes("https_proxy", "", &curl));
        assert!(changes("XDG_CONFIG_HOME", "", &wget));
        assert!(!changes("XDG_CONFIG_HOME", "", &wget_quiet));
        // Shield ignores configuration locations only for a fetch that reads
        // neither configuration nor ~/.netrc. wget reads ~/.netrc by default,
        // so --no-config alone stays conservative.
        let wget_netrc = [
            "wget",
            "--no-config",
            "--no-hsts",
            "-qO-",
            "https://registry.example.com/",
        ];
        assert!(changes("XDG_CONFIG_HOME", "/srv/acme", &wget_netrc));
    }
}
