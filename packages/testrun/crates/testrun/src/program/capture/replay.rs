//! Offline, bounded asciinema v2 playback. No child process or terminal I/O.
use super::{Frame, Profile};
use crate::error::{Error, Result};
use serde::Deserialize;
use std::io::Read;
use std::path::Path;

#[derive(Deserialize)]
struct Header {
    version: u8,
    width: u16,
    height: u16,
    #[serde(default)]
    testrun_profile: Profile,
    #[serde(default)]
    testrun_truncated: Option<bool>,
    title: Option<String>,
}

fn invalid() -> Error {
    Error::invalid("Expected an asciinema v2 recording with valid dimensions and timed events")
}

fn size(cols: u16, rows: u16) -> Result<(std::num::NonZeroU16, std::num::NonZeroU16)> {
    if !(2..=1000).contains(&cols)
        || !(2..=1000).contains(&rows)
        || u32::from(cols) * u32::from(rows) > super::MAX_CELLS
    {
        return Err(invalid());
    }
    Ok((rows.try_into().unwrap(), cols.try_into().unwrap()))
}

fn playback(text: &str, at_ms: Option<u64>) -> Result<Frame> {
    let mut lines = text.lines();
    let header: Header =
        serde_json::from_str(lines.next().ok_or_else(invalid)?).map_err(|_| invalid())?;
    let profile = header.testrun_profile;
    if header.version != 2 || !profile.is_valid() {
        return Err(invalid());
    }
    let (rows, cols) = size(header.width, header.height)?;
    let mut parser = vt100::Parser::new(rows, cols, super::super::terminal::SCROLLBACK);
    let mut previous = 0.0;
    let mut resizes = 0;
    for line in lines {
        let (at, kind, data): (f64, String, String) =
            serde_json::from_str(line).map_err(|_| invalid())?;
        if at < previous {
            return Err(invalid());
        }
        if at_ms.is_some_and(|limit| at > limit as f64 / 1000.0) {
            break;
        }
        previous = at;
        match kind.as_str() {
            "o" => parser.process(data.as_bytes()),
            "r" => {
                resizes += 1;
                if resizes > 1000 {
                    return Err(invalid());
                }
                let (cols, rows) = data.split_once('x').ok_or_else(invalid)?;
                let (rows, cols) = size(
                    cols.parse().map_err(|_| invalid())?,
                    rows.parse().map_err(|_| invalid())?,
                )?;
                parser.screen_mut().set_size(rows, cols);
            }
            "i" | "m" => {}
            _ => return Err(invalid()),
        }
    }
    let mut frame = Frame::snapshot(parser.screen(), profile, "replayed")?;
    frame.truncated = header
        .testrun_truncated
        .unwrap_or_else(|| header.title.as_deref() == Some("Truncated after 4 MiB"));
    Ok(frame)
}

pub(crate) fn read(path: &Path, at_ms: Option<u64>) -> Result<Frame> {
    let io = |_| Error::invalid("Select a readable terminal recording");
    const LIMIT: u64 = 32 * 1024 * 1024;
    if !path.symlink_metadata().map_err(io)?.is_file() {
        return Err(invalid());
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .map_err(io)?
        .take(LIMIT + 1)
        .read_to_string(&mut text)
        .map_err(io)?;
    if text.len() as u64 > LIMIT {
        return Err(Error::invalid("Recording exceeds 32 MiB"));
    }
    playback(&text, at_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_capture_restores_scrolled_rows_and_historical_truncation() {
        let text = r#"{"version":2,"width":20,"height":2,"title":"Truncated after 4 MiB"}
[0,"o","A\r\nB\r\nC"]
[1,"r","20x3"]"#;
        let frame = playback(text, None).unwrap();
        assert!(frame.truncated);
        assert_eq!(frame.cells[0].text, "A");
        assert_eq!(frame.cells[2].y, 2);
        assert!(
            !playback(&text.replace("Truncated after 4 MiB", "Demo"), None)
                .unwrap()
                .truncated
        );
    }

    #[test]
    fn terminal_capture_stops_at_timestamp_and_replays_resize() {
        let text = "{\"version\":2,\"width\":20,\"height\":8}\n[0,\"o\",\"Hi\"]\n[0.2,\"r\",\"40x10\"]\n[0.3,\"o\",\"!\"]\n";
        let early = playback(text, Some(50)).unwrap();
        assert_eq!((early.cols, early.cells.len()), (20, 2));
        let end = playback(text, None).unwrap();
        assert_eq!((end.cols, end.rows, end.cells.len()), (40, 10, 3));
        assert_eq!(end.source, "replayed");
        assert!(playback(&text.replace("40x10", "1000x1000"), None).is_err());
    }
}
