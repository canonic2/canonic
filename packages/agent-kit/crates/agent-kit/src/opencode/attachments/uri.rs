use super::{Error, Request, STANDARD, Snapshot};
use base64::Engine as _;
use percent_encoding::percent_decode_str;
use url::Url;

pub(super) struct Lines {
    start: usize,
    end: usize,
}

impl Lines {
    pub(super) fn select(&self, bytes: &[u8]) -> Vec<u8> {
        let mut selected = Vec::new();
        for row in bytes
            .split_inclusive(|b| *b == b'\n')
            .skip(self.start - 1)
            .take(self.end - self.start + 1)
        {
            selected.extend_from_slice(row);
        }
        selected
    }

    fn parse(url: &Url) -> Result<Option<Self>, Error> {
        let mut start = None;
        let mut end = None;
        for (key, value) in url.query_pairs() {
            let dest = match key.as_ref() {
                "start" => &mut start,
                "end" => &mut end,
                _ => return Err(Error::Input),
            };
            if !value.bytes().all(|b| b.is_ascii_digit()) || dest.is_some() {
                return Err(Error::Input);
            }
            *dest = Some(value.parse::<usize>().map_err(|_| Error::Input)?);
        }
        if start.is_none() && end.is_none() {
            return Ok(None);
        }
        let start = start.unwrap_or(1);
        let end = end.unwrap_or(usize::MAX);
        if start == 0 || end < start {
            return Err(Error::Input);
        }
        Ok(Some(Self { start, end }))
    }
}

fn escapes(s: &str) -> bool {
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b == b'%'
            && !(bytes.next().is_some_and(|n| n.is_ascii_hexdigit())
                && bytes.next().is_some_and(|n| n.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}

fn inline(body: &str, limit: usize) -> Result<Snapshot, Error> {
    let (header, payload) = body.split_once(',').ok_or(Error::Input)?;
    if body.contains('#') || !escapes(payload) {
        return Err(Error::Input);
    }
    let encoded = header
        .rsplit_once(';')
        .is_some_and(|(_, flag)| flag.eq_ignore_ascii_case("base64"));
    let max = if encoded {
        limit.div_ceil(3).saturating_mul(4)
    } else {
        limit
    };
    let raw: Vec<_> = percent_decode_str(payload)
        .take(max.saturating_add(1))
        .collect();
    if raw.len() > max {
        return Err(Error::Limit);
    }
    let data = if encoded {
        STANDARD.decode(raw).map_err(|_| Error::Input)?
    } else {
        raw
    };
    if data.len() > limit {
        return Err(Error::Limit);
    }
    Ok(Snapshot::Bytes(data))
}

pub(super) fn load(
    raw: &str,
    limit: usize,
    read: impl FnOnce(Request<'_>, usize) -> Result<Snapshot, Error>,
) -> Result<(Snapshot, Option<Lines>), Error> {
    let (scheme, body) = raw.split_once(':').ok_or(Error::Input)?;
    if raw.chars().any(char::is_control) {
        return Err(Error::Input);
    }
    if scheme.eq_ignore_ascii_case("data") {
        return Ok((inline(body, limit)?, None));
    }
    if scheme.eq_ignore_ascii_case("media") && !body.trim().is_empty() {
        let snapshot = read(Request::Media(raw), limit)?;
        if matches!(snapshot, Snapshot::Directory(_)) {
            return Err(Error::Input);
        }
        return Ok((snapshot, None));
    }
    if !scheme.eq_ignore_ascii_case("file")
        || !body.starts_with('/')
        || raw.contains('\\')
        || !escapes(raw)
    {
        return Err(Error::Input);
    }
    let url = Url::parse(raw).map_err(|_| Error::Input)?;
    if url.host().is_some()
        || url.fragment().is_some()
        || url.path().starts_with("//")
        || percent_decode_str(url.path()).any(|b| b == 0 || b == b'\\')
    {
        return Err(Error::Input);
    }
    let lines = Lines::parse(&url)?;
    let path = url.to_file_path().map_err(|()| Error::Input)?;
    if !path.is_absolute() {
        return Err(Error::Input);
    }
    Ok((read(Request::File(&path), limit)?, lines))
}
