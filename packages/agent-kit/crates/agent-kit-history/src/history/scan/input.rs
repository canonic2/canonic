//! Meter file I/O separately from the JSON Lines bytes delivered by a decoder.
use super::{Budget, Error, Result, Stamp, open};
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
};

#[derive(Clone, Copy)]
pub(super) enum Range {
    Probe,
    Prefix(u64),
    Full,
}

pub(super) fn compressed(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().ends_with(b".jsonl.zst")
}

fn decode(source: &mut dyn Read, compressed: bool) -> Result<Box<dyn Read + '_>> {
    if !compressed {
        return Ok(Box::new(source));
    }
    #[cfg(feature = "history-zstd")]
    {
        // Limit decoder allocations separately from the output budget.
        let mut decoder = zstd::stream::read::Decoder::new(source).map_err(|_| Error::Encoding)?;
        decoder.window_log_max(25).map_err(|_| Error::Encoding)?;
        Ok(Box::new(decoder))
    }
    #[cfg(not(feature = "history-zstd"))]
    Err(Error::Encoding)
}

pub(super) fn consume<T>(
    path: &Path,
    stamp: &Stamp,
    range: Range,
    budget: &mut Budget,
    parse: impl FnOnce(&mut dyn BufRead) -> Result<T>,
) -> Result<T> {
    let file = open(path)?;
    stamp.verify(&file)?;
    let compressed = compressed(path);
    // A prefix can be much larger than its compressed representation.
    let (stored, decoded) = match range {
        Range::Full => {
            if stamp.bytes > budget.stored || budget.decoded == 0 {
                return Err(Error::Limit);
            }
            (stamp.bytes, budget.decoded.saturating_add(1))
        }
        Range::Prefix(bytes) => {
            if !compressed && bytes > stamp.bytes {
                return Err(Error::Base);
            }
            if bytes > budget.decoded || (!compressed && bytes > budget.stored) {
                return Err(Error::Limit);
            }
            (if compressed { budget.stored } else { bytes }, bytes)
        }
        Range::Probe => (budget.stored, budget.decoded),
    };
    let mut raw = (&file).take(stored);
    let mut stream = decode(&mut raw, compressed)?.take(decoded);
    let result = parse(&mut BufReader::new(&mut stream));
    let produced = decoded - stream.limit();
    drop(stream);
    let fetched = stored - raw.limit();
    budget.stored -= fetched;
    budget.decoded = budget.decoded.saturating_sub(produced);
    stamp.verify(&file)?;
    let short = matches!(range, Range::Prefix(_)) && produced < decoded;
    if fetched == stored
        && fetched < stamp.bytes
        && (short || matches!(result, Err(Error::Unavailable)))
    {
        return Err(Error::Limit);
    }
    if compressed && matches!(result, Err(Error::Unavailable)) {
        return Err(Error::Encoding);
    }
    let value = result?;
    if short {
        return Err(Error::Base);
    }
    Ok(value)
}
