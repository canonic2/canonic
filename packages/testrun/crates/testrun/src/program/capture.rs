//! Snapshot terminal cells before the compact observation discards information.
//! Only owned frames cross from a live parser to the rendering worker.
mod render;
pub(crate) mod replay;

use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use vt100::{Color, Screen};

type Rgb = [u8; 3];

const MAX_CELLS: u32 = 65_536;
const CELL_WIDTH: std::ops::RangeInclusive<u16> = 4..=32;
const CELL_HEIGHT: std::ops::RangeInclusive<u16> = 8..=64;
const FONT_SIZE: std::ops::RangeInclusive<u16> = 6..=48;

pub(super) const PIPE_BYTES: usize = 16 * 1024;

/// Pipes do not carry a cursor or a reliable ordering between streams.
/// Show stdout followed by stderr using the same default size as a command.
pub(crate) fn synthetic(
    stdout: &[u8],
    stderr: &[u8],
    overflow: &[Vec<u8>; 2],
    profile: Profile,
) -> Result<Frame> {
    let stdout = if overflow[0].is_empty() {
        stdout
    } else {
        &overflow[0]
    };
    let stderr = if overflow[1].is_empty() {
        stderr
    } else {
        &overflow[1]
    };
    let mut parser = vt100::Parser::new(24u16.try_into().unwrap(), 80u16.try_into().unwrap(), 1);
    for (i, stream) in [stdout, stderr].into_iter().enumerate() {
        if stream.is_empty() {
            continue;
        }
        if i == 1 && !stdout.is_empty() {
            parser.process(b"\x1b[0m");
            if !stdout.ends_with(b"\n") {
                parser.process(b"\r\n");
            }
        }
        let start = stream.len().saturating_sub(PIPE_BYTES);
        let mut tail = &stream[start..];
        if start > 0 && stream[start - 1] != b'\n' {
            // Avoid a partial escape sequence or UTF-8 character on a cut line.
            if let Some(n) = tail.iter().position(|&b| b == b'\n')
                && n + 1 < tail.len()
            {
                tail = &tail[n + 1..];
            } else {
                while tail.first().is_some_and(|b| b & 0xc0 == 0x80) {
                    tail = &tail[1..];
                }
            }
        }
        for (index, part) in tail.split(|b| *b == b'\n').enumerate() {
            if index != 0 {
                parser.process(b"\r\n");
            }
            parser.process(part);
        }
    }
    let mut frame = Frame::snapshot(parser.screen(), profile, "synthetic")?;
    frame.cursor = None;
    frame.truncated = stdout.len() > PIPE_BYTES
        || stderr.len() > PIPE_BYTES
        || parser.screen().scrollback_len() > 0;
    Ok(frame)
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Profile {
    pub(crate) cell_width: u16,
    pub(crate) cell_height: u16,
    pub(crate) font_size: u16,
    pub(crate) foreground: Rgb,
    pub(crate) background: Rgb,
    pub(crate) palette: [Rgb; 16],
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            cell_width: 8,
            cell_height: 16,
            font_size: 13,
            foreground: [204; 3],
            background: [0; 3],
            palette: [
                [0, 0, 0],
                [205, 0, 0],
                [0, 205, 0],
                [205, 205, 0],
                [0, 0, 238],
                [205, 0, 205],
                [0, 205, 205],
                [229, 229, 229],
                [127, 127, 127],
                [255, 0, 0],
                [0, 255, 0],
                [255, 255, 0],
                [92, 92, 255],
                [255, 0, 255],
                [0, 255, 255],
                [255, 255, 255],
            ],
        }
    }
}

impl Profile {
    pub(super) fn pixel_size(self, cols: u16, rows: u16) -> (u32, u32) {
        (
            u32::from(cols) * u32::from(self.cell_width),
            u32::from(rows) * u32::from(self.cell_height),
        )
    }

    fn is_valid(self) -> bool {
        CELL_WIDTH.contains(&self.cell_width)
            && CELL_HEIGHT.contains(&self.cell_height)
            && FONT_SIZE.contains(&self.font_size)
    }

    pub(crate) fn schema() -> Value {
        let range = |limits: std::ops::RangeInclusive<u16>| json!({"type":"integer","minimum":limits.start(),"maximum":limits.end()});
        let rgb = json!({"type":"array","minItems":3,"maxItems":3,
            "items":{"type":"integer","minimum":0,"maximum":255}});
        json!({"type":"object","additionalProperties":false,"properties":{
            "cell_width":range(CELL_WIDTH),
            "cell_height":range(CELL_HEIGHT),
            "font_size":range(FONT_SIZE),
            "foreground":rgb,"background":rgb,
            "palette":{"type":"array","minItems":16,"maxItems":16,"items":rgb}
        }})
    }

    fn rgb(&self, color: Color, default: Rgb) -> Rgb {
        match color {
            Color::Default => default,
            Color::Rgb(r, g, b) => [r, g, b],
            Color::Idx(i @ 0..=15) => self.palette[usize::from(i)],
            Color::Idx(i @ 232..=255) => [8 + (i - 232) * 10; 3],
            Color::Idx(i) => {
                let n = i - 16;
                let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
                [level(n / 36), level(n / 6 % 6), level(n % 6)]
            }
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Frame {
    version: u8,
    pub(crate) source: &'static str,
    cols: u16,
    rows: u16,
    profile: Profile,
    font: &'static str,
    missing_glyphs: usize,
    alternate_screen: bool,
    cursor: Option<[u16; 2]>,
    cells: Vec<Cell>,
    pub(crate) truncated: bool,
}

#[derive(Debug, Serialize)]
struct Cell {
    x: u16,
    y: u16,
    width: u16,
    text: String,
    fg: Rgb,
    bg: Rgb,
    // b bold, d dim, i italic, u underline, r reverse.
    m: String,
}

pub(crate) struct Picture {
    pub(crate) png: Vec<u8>,
    pub(crate) frame: Vec<u8>,
    missing: usize,
}

impl Frame {
    pub(crate) fn snapshot(
        screen: &Screen,
        profile: Profile,
        source: &'static str,
    ) -> Result<Self> {
        let (rows, cols) = screen.size();
        let (rows, cols) = (rows.get(), cols.get());
        let (w, h) = profile.pixel_size(cols, rows);
        if w > 8192
            || h > 8192
            || w * h > 12_000_000
            || u32::from(cols) * u32::from(rows) > MAX_CELLS
        {
            return Err(Error::new(
                "CAPTURE_TOO_LARGE",
                "Resize the terminal before taking a screenshot",
            ));
        }
        let (cy, cx) = screen.cursor_position();
        let mut cells = Vec::new();
        for y in 0..rows {
            for x in 0..cols {
                let Some(c) = screen.cell(y, x) else { continue };
                if c.is_wide_continuation() {
                    continue;
                }
                let bg = profile.rgb(c.bgcolor(), profile.background);
                let text = c.contents();
                if (text.is_empty() || text == " ")
                    && !c.inverse()
                    && !c.underline()
                    && bg == profile.background
                {
                    continue;
                }
                let mut m = String::new();
                for (on, flag) in [
                    (c.bold(), 'b'),
                    (c.dim(), 'd'),
                    (c.italic(), 'i'),
                    (c.underline(), 'u'),
                    (c.inverse(), 'r'),
                ] {
                    if on {
                        m.push(flag);
                    }
                }
                cells.push(Cell {
                    x,
                    y,
                    text: text.to_owned(),
                    width: if c.is_wide() { 2 } else { 1 },
                    fg: profile.rgb(c.fgcolor(), profile.foreground),
                    bg,
                    m,
                });
            }
        }
        Ok(Self {
            version: 1,
            source,
            cols,
            rows,
            profile,
            font: "DejaVu Sans Mono",
            missing_glyphs: 0,
            alternate_screen: screen.alternate_screen(),
            cursor: (!screen.hide_cursor() && cx < cols && cy < rows).then_some([cx, cy]),
            cells,
            truncated: false,
        })
    }

    pub(crate) fn contains_home(&self) -> bool {
        let mut text = String::new();
        let mut pos = 0;
        for cell in &self.cells {
            let index = usize::from(cell.y) * usize::from(self.cols) + usize::from(cell.x);
            text.extend(std::iter::repeat_n(' ', index.saturating_sub(pos)));
            text.push_str(&cell.text);
            pos = index + usize::from(cell.width);
        }
        crate::snapshot::Redaction::host_home().apply_paths(&text) != text
    }

    fn encode(mut self) -> Result<Picture> {
        let (png, missing) = render::png(&self)?;
        self.missing_glyphs = missing;
        let frame = serde_json::to_vec(&self).map_err(|_| {
            Error::new("CAPTURE_ENCODING_FAILED", "Cannot serialize terminal frame")
        })?;
        Ok(Picture {
            png,
            frame,
            missing,
        })
    }

    pub(crate) async fn picture(self) -> Result<Picture> {
        tokio::task::spawn_blocking(move || self.encode())
            .await
            .map_err(|_| Error::new("CAPTURE_ENCODING_FAILED", "Terminal rendering failed"))?
    }

    /// Store a capture outside the tested process's writable run directory.
    pub(crate) async fn save(self) -> Result<Value> {
        tokio::task::spawn_blocking(move || self.publish())
            .await
            .map_err(|_| Error::new("CAPTURE_ENCODING_FAILED", "Terminal rendering failed"))?
    }

    fn publish(self) -> Result<Value> {
        let (width, height) = self.profile.pixel_size(self.cols, self.rows);
        let mut result = json!({"source":self.source,"cols":self.cols,"rows":self.rows,"truncated":self.truncated,
            "width":width, "height":height});
        let picture = self.encode()?;
        result["missingGlyphs"] = json!(picture.missing);
        let root =
            canonic_supervisor_kit::endpoint::prepare_directory(&crate::managed::data_root()?)
                .map_err(|error| canonic_testrun_host::runtime_error::failure(&error))?;
        let dir =
            canonic_supervisor_kit::endpoint::prepare_directory(root.join("terminal-captures"))
                .map_err(|error| canonic_testrun_host::runtime_error::failure(&error))?;
        expire(&dir, std::time::Duration::from_secs(7 * 86400));
        let base = dir.join(format!("terminal-{}", uuid::Uuid::new_v4()));
        let path = base.with_extension("png");
        let frame = base.with_extension("json");
        crate::artifacts::write(&path, &picture.png)?;
        crate::artifacts::write(&frame, &picture.frame)?;
        let mut attachment = path.clone();
        if picture.png.len() > 2 * 1024 * 1024 {
            attachment = base.with_extension("preview.png");
            crate::artifacts::write(&attachment, &crate::capture::thumbnail(&picture.png)?.bytes)?;
        }
        result["path"] = json!(path);
        result["framePath"] = json!(frame);
        result["attachment"] = json!({"path":attachment,"mimeType":"image/png"});
        Ok(result)
    }
}

/// Delete only this publisher's expired artifacts, including partial pairs.
fn expire(dir: &std::path::Path, ttl: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((id, ext)) = name
            .to_str()
            .and_then(|n| n.strip_prefix("terminal-"))
            .and_then(|n| n.split_once('.'))
        else {
            continue;
        };
        if matches!(ext, "png" | "json" | "preview.png")
            && uuid::Uuid::try_parse(id).is_ok()
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| at.elapsed().ok())
                .is_some_and(|age| age > ttl)
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_capture_expires_only_owned_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let name = format!("terminal-{}", uuid::Uuid::new_v4());
        for ext in ["json", "preview.png", "png", "txt"] {
            let path = dir.path().join(format!("{name}.{ext}"));
            let file = std::fs::File::create(path).unwrap();
            file.set_modified(std::time::SystemTime::UNIX_EPOCH)
                .unwrap();
        }
        expire(dir.path(), std::time::Duration::from_secs(7 * 86400));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(dir.path().join(format!("{name}.txt")).exists());
    }

    #[test]
    fn terminal_capture_preserves_width_tints_and_blank_cells() {
        let mut parser = vt100::Parser::new(3u16.try_into().unwrap(), 16u16.try_into().unwrap(), 0);
        parser.process("\x1b[?25l界✓\x1b[1;3;4;7;38;5;80;48;2;20;30;40m   ".as_bytes());
        let frame = Frame::snapshot(parser.screen(), Profile::default(), "emulated").unwrap();
        assert_eq!(frame.cells[0].width, 2);
        assert_eq!(frame.cells[1].x, 2);
        let last = frame.cells.last().unwrap();
        assert_eq!(
            (last.x, last.fg, last.bg),
            (5, [95, 215, 215], [20, 30, 40])
        );
        assert_eq!(last.m, "biur");
        assert!(frame.cursor.is_none());
        let (png, missing) = render::png(&frame).unwrap();
        assert_eq!(missing, 1, "Only the CJK character needs another font");
        assert_eq!(render::png(&frame).unwrap().0, png);
        let image = image::load_from_memory(&png).unwrap().to_rgb8();
        assert_eq!(image.dimensions(), (128, 48));
        assert_eq!(image.get_pixel(42, 0).0, last.fg);
        assert_eq!(image.get_pixel(42, 14).0, last.bg);
        assert!((16..24).any(|x| (0..16).any(|y| image.get_pixel(x, y).0 != [0; 3])));
    }

    #[test]
    fn terminal_capture_keeps_styles_beyond_the_observation_limit() {
        let mut parser =
            vt100::Parser::new(10u16.try_into().unwrap(), 100u16.try_into().unwrap(), 0);
        parser.process("\x1b[31ma\x1b[32mb".repeat(400).as_bytes());
        let frame = Frame::snapshot(parser.screen(), Profile::default(), "emulated").unwrap();
        assert_eq!(frame.cells.len(), 800);
        assert_eq!(frame.cells[799].fg, [0, 205, 0]);
    }

    #[test]
    fn terminal_capture_pipe_is_bounded_and_has_no_cursor() {
        let frame = synthetic(
            b"ready\n",
            b"\x1b[31mfailed",
            &Default::default(),
            Profile::default(),
        )
        .unwrap();
        assert_eq!(frame.source, "synthetic");
        let mut tail = vec![b'x'; PIPE_BYTES];
        tail.extend_from_slice(b"\nfinal");
        let end = synthetic(&tail, b"", &Default::default(), Profile::default()).unwrap();
        assert!(end.truncated);
        assert_eq!(end.cells[0].text, "f");
        assert!(frame.cursor.is_none());
        assert_eq!(frame.cells[5].y, 1);
        assert_eq!(frame.cells[5].fg, [205, 0, 0]);
        assert!(!frame.truncated);
        assert!(
            synthetic(&[b'\n'; 26], b"", &Default::default(), Profile::default())
                .unwrap()
                .truncated
        );
    }
}
