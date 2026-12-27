//! `terminal` targets: a PTY session backed by the `vt100` terminal emulator.
//!
//! Observations are a typed screen (text, style runs, cursor, alternate
//! screen and modes); assertions use the emulated screen, never raw bytes.
//! The session answers the terminal queries programs send at startup
//! (cursor position, device attributes, colors, version, mode reports and
//! size), so they never stall waiting for a terminal that is not there.

use super::capture::{Frame, Profile};
use super::{Exit, Shared, transcript::Source};
use crate::error::{Error, Result};
use crate::isolation::Prepared;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Scrollback rows the emulator keeps.
pub(super) const SCROLLBACK: usize = 1000;

/// A screen dimension for the emulator. Callers accept only 2 through 1000.
fn dimension(value: u16) -> NonZeroU16 {
    NonZeroU16::new(value).unwrap_or(NonZeroU16::MIN)
}

/// A running terminal session.
pub(crate) struct Terminal {
    profile: Profile,
    parser: Arc<Mutex<vt100::Parser>>,
    writer: Writer,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    killer: Mutex<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    group: Arc<crate::isolation::group::Group>,
    done: tokio::sync::watch::Receiver<bool>,
    shared: Arc<Shared>,
}

fn pty_error(action: &str, error: impl std::fmt::Display) -> Error {
    Error::new("TERMINAL_START", format!("Cannot {action}: {error}"))
}

/// The least time between a pressed key and the input before and after it.
///
/// The Windows console removes paste markers, so a program there takes keys
/// that arrive together for pasted text, in which Enter confirms nothing.
/// Programs built on `canonic-tui-kit` join keys up to 30 ms apart.
const KEY_PAUSE: Option<Duration> = if cfg!(windows) {
    Some(Duration::from_millis(50))
} else {
    None
};

/// One queued piece of input.
enum Input {
    /// Text, a paste, a click or a query reply.
    Bytes(Vec<u8>),
    /// The encoded keys of one `press`.
    Keys(Vec<Vec<u8>>),
}

/// Input for the PTY, written in order by a dedicated thread.
///
/// A write to the PTY blocks while the program does not read its input, and
/// pressed keys can need pauses between them. Callers (async act paths) and
/// the reader thread (query replies) only queue input here, so neither
/// blocks: a blocked caller would hold a Tokio worker, and a blocked reader
/// would stop draining output, which stalls a program that writes before it
/// reads and deadlocks it with the writer.
#[derive(Clone)]
struct Writer(std::sync::mpsc::Sender<Input>);

impl Writer {
    fn start(pty: Box<dyn Write + Send>) -> std::io::Result<Self> {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("testrun-terminal-writer".into())
            .spawn(move || write_loop(pty, receiver, KEY_PAUSE))?;
        Ok(Self(sender))
    }
    /// Queues `input`; fails once the terminal no longer accepts input.
    fn send(&self, input: Input) -> bool {
        self.0.send(input).is_ok()
    }
}

/// Writes queued input until every sender is gone or the terminal closed;
/// dropping the receiver in `inputs` then makes later sends fail.
///
/// With `key_pause`, each pressed key is its own write, at least that long
/// after the input before it and before the input after it. Without it, the
/// keys of one `press` are one write.
fn write_loop(
    mut pty: impl Write,
    inputs: impl IntoIterator<Item = Input>,
    key_pause: Option<Duration>,
) {
    // When the last write ended, and whether it was a pressed key.
    let mut last: Option<(Instant, bool)> = None;
    for input in inputs {
        let (writes, pressed) = match input {
            Input::Bytes(bytes) => (vec![bytes], false),
            Input::Keys(keys) if key_pause.is_some() => (keys, true),
            Input::Keys(keys) => (vec![keys.concat()], true),
        };
        for bytes in writes {
            if let (Some(pause), Some((ended, after_key))) = (key_pause, last)
                && (pressed || after_key)
            {
                std::thread::sleep(pause.saturating_sub(ended.elapsed()));
            }
            if pty.write_all(&bytes).and_then(|()| pty.flush()).is_err() {
                return;
            }
            last = Some((Instant::now(), pressed));
        }
    }
}

impl Terminal {
    pub(crate) fn spawn(
        prepared: Prepared,
        cols: u16,
        rows: u16,
        shared: Arc<Shared>,
        profile: Profile,
    ) -> Result<Self> {
        let system = portable_pty::native_pty_system();
        let pair = system
            .openpty(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| pty_error("open a terminal", error))?;
        let mut command = portable_pty::CommandBuilder::new(&prepared.argv[0]);
        command.args(&prepared.argv[1..]);
        command.env_clear();
        for (name, value) in &prepared.env {
            command.env(name, value);
        }
        command.cwd(&prepared.cwd);
        shared
            .lock()
            .transcript
            .start_recording(cols, rows, profile);
        let started = Instant::now();
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| pty_error(&format!("start {}", prepared.argv[0]), error))?;
        drop(pair.slave);
        let group = Arc::new(crate::isolation::group::Group::of(
            child.process_id().unwrap_or(0),
        )?);
        let killer = child.clone_killer();
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| pty_error("read the terminal", error))?;
        let writer = Writer::start(
            pair.master
                .take_writer()
                .map_err(|error| pty_error("write the terminal", error))?,
        )
        .map_err(|error| pty_error("start the terminal writer", error))?;
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            dimension(rows),
            dimension(cols),
            SCROLLBACK,
        )));
        let (eof_tx, eof_rx) = std::sync::mpsc::channel::<()>();
        {
            let parser = parser.clone();
            let writer = writer.clone();
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("testrun-terminal-reader".into())
                .spawn(move || read_loop(reader, &parser, &writer, &shared, eof_tx, profile))
                .map_err(|error| pty_error("start the terminal reader", error))?;
        }
        let (done_tx, done) = tokio::sync::watch::channel(false);
        {
            let shared = shared.clone();
            let group = group.clone();
            let runtime = tokio::runtime::Handle::current();
            let mut prepared = prepared;
            std::thread::Builder::new()
                .name("testrun-terminal-wait".into())
                .spawn(move || {
                    let status = child.wait();
                    let leftovers = group.leftovers();
                    if !leftovers.is_empty() {
                        group.kill();
                    }
                    // Output written before exit arrives before the exit.
                    let _ = eof_rx.recv_timeout(Duration::from_secs(2));
                    runtime.block_on(prepared.settle());
                    let killed = shared.lock().exit.as_ref().is_some_and(|e| e.killed);
                    let code = status
                        .ok()
                        .map(|status| i32::try_from(status.exit_code()).unwrap_or(i32::MAX));
                    shared.exited(Exit {
                        code: if killed { None } else { code },
                        signal: None,
                        killed,
                        violations: prepared.findings.snapshot(),
                        leftovers,
                        duration_ms: started.elapsed().as_millis() as u64,
                    });
                    let _ = done_tx.send(true);
                })
                .map_err(|error| pty_error("watch the terminal program", error))?;
        }
        Ok(Self {
            profile,
            parser,
            writer,
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            group,
            done,
            shared,
        })
    }

    pub(crate) fn write(&self, bytes: &[u8]) -> Result<Value> {
        self.send(Input::Bytes(bytes.to_vec()))?;
        Ok(json!({"written":bytes.len()}))
    }

    /// Queues input, never written inline: see `Writer`.
    fn send(&self, input: Input) -> Result<()> {
        if *self.done.borrow() {
            return Err(Error::new(
                "PROGRAM_EXITED",
                "The terminal program has exited",
            ));
        }
        if !self.writer.send(input) {
            return Err(Error::new(
                "PROGRAM_EXITED",
                "The terminal no longer accepts input",
            ));
        }
        Ok(())
    }

    pub(crate) fn press(&self, keys: &[String]) -> Result<Value> {
        let application = self.lock_parser().screen().application_cursor();
        let encoded = keys
            .iter()
            .map(|key| super::keys::encode(key, application).map_err(Error::invalid))
            .collect::<Result<_>>()?;
        self.send(Input::Keys(encoded))?;
        Ok(json!({"keys":keys}))
    }

    /// Pastes text, bracketed when the program enabled bracketed paste.
    pub(crate) fn paste(&self, text: &str) -> Result<Value> {
        let bracketed = self.lock_parser().screen().bracketed_paste();
        let mut bytes = Vec::new();
        if bracketed {
            bytes.extend_from_slice(b"\x1b[200~");
        }
        // Normalize newlines to carriage returns, as terminals send them.
        bytes.extend(text.replace("\r\n", "\r").replace('\n', "\r").into_bytes());
        if bracketed {
            bytes.extend_from_slice(b"\x1b[201~");
        }
        self.write(&bytes)?;
        Ok(json!({"bracketed":bracketed,"bytes":bytes.len()}))
    }

    pub(crate) fn resize(&self, cols: u16, rows: u16) -> Result<Value> {
        self.master
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .resize(portable_pty::PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|error| {
                Error::new(
                    "TERMINAL_RESIZE",
                    format!("Cannot resize the terminal: {error}"),
                )
            })?;
        {
            // Use the same ordering as the PTY reader. Do not interleave a
            // resize with recording the bytes parsed at the previous size.
            let mut state = self.shared.lock();
            self.lock_parser()
                .screen_mut()
                .set_size(dimension(rows), dimension(cols));
            state.transcript.resized(cols, rows);
        }
        self.shared.notify();
        Ok(json!({"cols":cols,"rows":rows}))
    }

    pub(crate) fn signal(&self, signal: i32) -> Result<Value> {
        #[cfg(unix)]
        {
            if !self.group.signal(signal) {
                return Err(Error::new(
                    "PROGRAM_EXITED",
                    "The terminal program is no longer running",
                ));
            }
        }
        #[cfg(windows)]
        {
            let _ = signal;
            self.group.kill();
        }
        Ok(json!({"signal":signal}))
    }

    /// Clicks the center of the `nth` occurrence of `text` on the screen.
    pub(crate) fn click(&self, text: &str, nth: usize) -> Result<Value> {
        let (row, col, encoding, mode) = {
            let parser = self.lock_parser();
            let screen = parser.screen();
            let (_, cols) = screen.size();
            let mut found = None;
            let mut count = 0;
            for (row, line) in screen.rows(0, cols.get()).enumerate() {
                let mut from = 0;
                while let Some(offset) = line[from..].find(text) {
                    count += 1;
                    let start = line[..from + offset].chars().count();
                    if count == nth {
                        found = Some((row, start + text.chars().count() / 2));
                        break;
                    }
                    from += offset + text.len().max(1);
                }
                if found.is_some() {
                    break;
                }
            }
            let (row, col) = found.ok_or_else(|| {
                Error::new("TEXT_NOT_FOUND", format!("`{text}` occurrence {nth} is not on the screen; observe the screen and retry"))
            })?;
            (
                row,
                col,
                screen.mouse_protocol_encoding(),
                screen.mouse_protocol_mode(),
            )
        };
        if mode == vt100::MouseProtocolMode::None {
            return Err(Error::new(
                "MOUSE_DISABLED",
                "The program has not enabled mouse reporting; use press to move to the item instead",
            ));
        }
        let (x, y) = (col + 1, row + 1);
        let bytes = if encoding == vt100::MouseProtocolEncoding::Sgr {
            format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").into_bytes()
        } else {
            let clamp = |v: usize| u8::try_from((v + 32).min(255)).unwrap_or(255);
            let mut bytes = vec![0x1b, b'[', b'M', 32, clamp(x), clamp(y)];
            bytes.extend([0x1b, b'[', b'M', 35, clamp(x), clamp(y)]);
            bytes
        };
        self.write(&bytes)?;
        Ok(json!({"row":row,"col":col}))
    }

    fn lock_parser(&self) -> std::sync::MutexGuard<'_, vt100::Parser> {
        self.parser
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The visible screen as text, rows joined by newlines.
    pub(crate) fn text(&self) -> String {
        lines(self.lock_parser().screen()).join("\n")
    }

    /// The typed screen observation.
    pub(crate) fn screen(&self, capture: bool) -> Result<(Value, Option<Frame>)> {
        let parser = self.lock_parser();
        let screen = parser.screen();
        let frame = capture
            .then(|| Frame::snapshot(screen, self.profile, "emulated"))
            .transpose()?;
        Ok((describe(screen), frame))
    }

    pub(crate) fn frame(&self) -> Result<Frame> {
        Frame::snapshot(self.lock_parser().screen(), self.profile, "emulated")
    }

    pub(crate) async fn stop(&self) {
        if !*self.done.borrow() {
            self.shared.mark_killed();
            let _ = self
                .killer
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .kill();
            self.group.kill();
            let mut done = self.done.clone();
            let _ = tokio::time::timeout(Duration::from_secs(10), done.wait_for(|d| *d)).await;
        }
    }
}

fn color(color: vt100::Color) -> Value {
    match color {
        vt100::Color::Default => Value::Null,
        vt100::Color::Idx(index) => json!(index),
        vt100::Color::Rgb(r, g, b) => json!(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

/// The visible rows, without trailing blanks.
fn lines(screen: &vt100::Screen) -> Vec<String> {
    let (_, cols) = screen.size();
    screen
        .rows(0, cols.get())
        .map(|row| row.trim_end().to_owned())
        .collect()
}

/// The typed screen: rows of text, style runs, cursor and modes.
pub(crate) fn describe(screen: &vt100::Screen) -> Value {
    let (rows, cols) = screen.size();
    let (rows, cols) = (rows.get(), cols.get());
    let lines = lines(screen);
    let mut styles = Vec::new();
    for row in 0..rows {
        let mut run: Option<(u16, Value, u16)> = None;
        for col in 0..cols {
            let style = screen.cell(row, col).map(|cell| {
                json!({"fg":color(cell.fgcolor()),"bg":color(cell.bgcolor()),"bold":cell.bold(),"italic":cell.italic(),"underline":cell.underline(),"inverse":cell.inverse()})
            });
            let plain = style.as_ref().is_none_or(|s| {
                s["fg"].is_null()
                    && s["bg"].is_null()
                    && s["bold"] == false
                    && s["italic"] == false
                    && s["underline"] == false
                    && s["inverse"] == false
            });
            match (&mut run, plain) {
                (Some((_, current, length)), false) if Some(&*current) == style.as_ref() => {
                    *length += 1
                }
                _ => {
                    if let Some((start, style, length)) = run.take() {
                        styles.push(json!({"row":row,"col":start,"length":length,"style":style}));
                    }
                    if !plain {
                        run = Some((col, style.unwrap_or(Value::Null), 1));
                    }
                }
            }
            if styles.len() >= 512 {
                break;
            }
        }
        if let Some((start, style, length)) = run {
            styles.push(json!({"row":row,"col":start,"length":length,"style":style}));
        }
    }
    let (cursor_row, cursor_col) = screen.cursor_position();
    json!({
        "cols":cols,"rows":rows,"lines":lines,"styles":styles,
        "cursor":{"row":cursor_row,"col":cursor_col,"visible":!screen.hide_cursor()},
        "alternateScreen":screen.alternate_screen(),
        "modes":{
            "applicationCursor":screen.application_cursor(),
            "applicationKeypad":screen.application_keypad(),
            "bracketedPaste":screen.bracketed_paste(),
            "mouse":format!("{:?}", screen.mouse_protocol_mode()),
        },
    })
}

fn read_loop(
    mut reader: Box<dyn Read + Send>,
    parser: &Mutex<vt100::Parser>,
    writer: &Writer,
    shared: &Shared,
    eof: std::sync::mpsc::Sender<()>,
    profile: Profile,
) {
    let mut buffer = vec![0u8; 16 * 1024];
    let mut scanner = Scanner::default();
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        let bytes = &buffer[..read];
        let mut replies = Vec::new();
        {
            // Acquire shared state before the parser, as in resize.
            let mut state = shared.lock();
            let mut parser = parser
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut start = 0;
            for (end, query) in scanner.scan(bytes) {
                parser.process(&bytes[start..end]);
                start = end;
                if let Some(reply) = answer(&query, parser.screen(), &profile) {
                    replies.push(reply);
                }
            }
            parser.process(&bytes[start..]);
            drop(parser);
            state.transcript.push(Source::Terminal, bytes);
            state.last_output = Instant::now();
        }
        if !replies.is_empty() {
            // Queued so the reader keeps draining output while input is
            // blocked; see `Writer`.
            writer.send(Input::Bytes(replies.concat()));
        }
        shared.notify();
    }
    let _ = eof.send(());
}

/// A query a program sent, recognized by [`Scanner`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Query {
    Csi {
        private: Option<u8>,
        params: String,
        intermediate: Option<u8>,
        final_byte: u8,
    },
    Osc {
        body: String,
        st: bool,
    },
}

#[derive(Default)]
enum ScanState {
    #[default]
    Ground,
    Escape,
    Csi,
    Osc,
    OscEscape,
}

/// Finds CSI and OSC sequences across chunk boundaries.
#[derive(Default)]
pub(crate) struct Scanner {
    state: ScanState,
    buffer: Vec<u8>,
}

impl Scanner {
    /// The end offset in `bytes` and the sequence of each complete CSI or
    /// OSC sequence that could be a query.
    pub(crate) fn scan(&mut self, bytes: &[u8]) -> Vec<(usize, Query)> {
        let mut found = Vec::new();
        for (index, &byte) in bytes.iter().enumerate() {
            match self.state {
                ScanState::Ground => {
                    if byte == 0x1b {
                        self.state = ScanState::Escape;
                    }
                }
                ScanState::Escape => match byte {
                    b'[' => {
                        self.state = ScanState::Csi;
                        self.buffer.clear();
                    }
                    b']' => {
                        self.state = ScanState::Osc;
                        self.buffer.clear();
                    }
                    0x1b => {}
                    _ => self.state = ScanState::Ground,
                },
                ScanState::Csi => {
                    if (0x40..=0x7e).contains(&byte) {
                        if let Some(query) = csi(&self.buffer, byte) {
                            found.push((index + 1, query));
                        }
                        self.state = ScanState::Ground;
                    } else if self.buffer.len() < 64 {
                        self.buffer.push(byte);
                    } else {
                        self.state = ScanState::Ground;
                    }
                }
                ScanState::Osc => match byte {
                    0x07 => {
                        found.push((
                            index + 1,
                            Query::Osc {
                                body: String::from_utf8_lossy(&self.buffer).into_owned(),
                                st: false,
                            },
                        ));
                        self.state = ScanState::Ground;
                    }
                    0x1b => self.state = ScanState::OscEscape,
                    _ if self.buffer.len() < 256 => self.buffer.push(byte),
                    _ => self.state = ScanState::Ground,
                },
                ScanState::OscEscape => {
                    if byte == b'\\' {
                        found.push((
                            index + 1,
                            Query::Osc {
                                body: String::from_utf8_lossy(&self.buffer).into_owned(),
                                st: true,
                            },
                        ));
                    }
                    self.state = ScanState::Ground;
                }
            }
        }
        found
    }
}

fn csi(buffer: &[u8], final_byte: u8) -> Option<Query> {
    let (private, rest) = match buffer.first() {
        Some(&b @ (b'?' | b'>' | b'<' | b'=')) => (Some(b), &buffer[1..]),
        _ => (None, buffer),
    };
    let (params, intermediate) = match rest.last() {
        Some(&b @ 0x20..=0x2f) => (&rest[..rest.len() - 1], Some(b)),
        _ => (rest, None),
    };
    let params = std::str::from_utf8(params).ok()?.to_owned();
    // Only queries matter; everything else the emulator handles.
    matches!(final_byte, b'n' | b'c' | b'q' | b'u' | b't' | b'p').then_some(Query::Csi {
        private,
        params,
        intermediate,
        final_byte,
    })
}

/// The reply a terminal sends to `query`, given the screen when it arrived.
#[expect(
    clippy::too_many_lines,
    reason = "one flat match arm per supported terminal query reads best as a single table"
)]
fn answer(query: &Query, screen: &vt100::Screen, profile: &Profile) -> Option<Vec<u8>> {
    let (rows, cols) = screen.size();
    let reply = match query {
        Query::Csi {
            private: None,
            params,
            intermediate: None,
            final_byte: b'n',
        } if params == "6" => {
            let (row, col) = screen.cursor_position();
            format!("\x1b[{};{}R", row + 1, col + 1)
        }
        Query::Csi {
            private: Some(b'?'),
            params,
            intermediate: None,
            final_byte: b'n',
        } if params == "6" => {
            let (row, col) = screen.cursor_position();
            format!("\x1b[?{};{}R", row + 1, col + 1)
        }
        Query::Csi {
            private: None,
            params,
            intermediate: None,
            final_byte: b'n',
        } if params == "5" => "\x1b[0n".into(),
        Query::Csi {
            private: None,
            params,
            intermediate: None,
            final_byte: b'c',
        } if params.is_empty() || params == "0" => "\x1b[?62;22c".into(),
        Query::Csi {
            private: Some(b'>'),
            params,
            intermediate: None,
            final_byte: b'c',
        } if params.is_empty() || params == "0" => "\x1b[>1;10;0c".into(),
        Query::Csi {
            private: Some(b'>'),
            params,
            intermediate: None,
            final_byte: b'q',
        } if params.is_empty() || params == "0" => {
            format!("\x1bP>|testrun {}\x1b\\", env!("CARGO_PKG_VERSION"))
        }
        Query::Csi {
            private: Some(b'?'),
            params,
            intermediate: None,
            final_byte: b'u',
        } if params.is_empty() => "\x1b[?0u".into(),
        Query::Csi {
            private: None,
            params,
            intermediate: None,
            final_byte: b't',
        } if params == "18" => {
            format!("\x1b[8;{rows};{cols}t")
        }
        Query::Csi {
            private: None,
            params,
            intermediate: None,
            final_byte: b't',
        } if params == "14" => {
            let (width, height) = profile.pixel_size(cols.get(), rows.get());
            format!("\x1b[4;{height};{width}t")
        }
        Query::Csi {
            private: Some(b'?'),
            params,
            intermediate: Some(b'$'),
            final_byte: b'p',
        } => {
            let mode: u32 = params.parse().ok()?;
            let state = match mode {
                1 => Some(screen.application_cursor()),
                25 => Some(!screen.hide_cursor()),
                1049 | 47 | 1047 => Some(screen.alternate_screen()),
                2004 => Some(screen.bracketed_paste()),
                _ => None,
            };
            let value = match state {
                Some(true) => 1,
                Some(false) => 2,
                None => 0,
            };
            format!("\x1b[?{mode};{value}$y")
        }
        Query::Osc { body, st } => {
            let terminator = if *st { "\x1b\\" } else { "\x07" };
            let [r, g, b] = match body.as_str() {
                "10;?" | "12;?" => profile.foreground,
                "11;?" => profile.background,
                _ => return None,
            };
            let color = format!(
                "{};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}",
                &body[..2]
            );
            format!("\x1b]{color}{terminator}")
        }
        Query::Csi { .. } => return None,
    };
    Some(reply.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn answer(query: &Query, screen: &vt100::Screen) -> Option<Vec<u8>> {
        super::answer(query, screen, &Profile::default())
    }

    #[test]
    fn scanner_finds_queries_across_chunks() {
        let mut scanner = Scanner::default();
        assert!(scanner.scan(b"hello \x1b[").is_empty());
        let found = scanner.scan(b"6n rest \x1b]11;?\x07 \x1b[1;31m");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].0, 2);
        assert_eq!(
            found[1].1,
            Query::Osc {
                body: "11;?".into(),
                st: false
            }
        );
    }

    #[test]
    fn answers_cursor_attribute_and_color_queries() {
        let mut parser = vt100::Parser::new(dimension(24), dimension(80), 0);
        parser.process(b"\x1b[5;10H");
        let screen = parser.screen();
        let cpr = Query::Csi {
            private: None,
            params: "6".into(),
            intermediate: None,
            final_byte: b'n',
        };
        assert_eq!(answer(&cpr, screen).unwrap(), b"\x1b[5;10R");
        let da = Query::Csi {
            private: None,
            params: String::new(),
            intermediate: None,
            final_byte: b'c',
        };
        assert_eq!(answer(&da, screen).unwrap(), b"\x1b[?62;22c");
        let bg = Query::Osc {
            body: "11;?".into(),
            st: true,
        };
        assert_eq!(
            answer(&bg, screen).unwrap(),
            b"\x1b]11;rgb:0000/0000/0000\x1b\\"
        );
        let mode = Query::Csi {
            private: Some(b'?'),
            params: "2004".into(),
            intermediate: Some(b'$'),
            final_byte: b'p',
        };
        assert_eq!(answer(&mode, screen).unwrap(), b"\x1b[?2004;2$y");
        let sgr = Query::Csi {
            private: None,
            params: "1;31".into(),
            intermediate: None,
            final_byte: b'n',
        };
        assert!(answer(&sgr, screen).is_none());
    }

    /// Records each write and when it happened.
    #[derive(Default)]
    struct Writes(Vec<(Instant, Vec<u8>)>);

    impl Write for Writes {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.push((Instant::now(), bytes.to_vec()));
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Two keys of one press, a paste and a key, as the terminal gets them.
    fn written(key_pause: Option<Duration>) -> Vec<(Instant, Vec<u8>)> {
        let inputs = [
            Input::Keys(vec![b"y".to_vec(), b"\r".to_vec()]),
            Input::Bytes(b"two\rlines".to_vec()),
            Input::Keys(vec![b"\r".to_vec()]),
        ];
        let mut writes = Writes::default();
        write_loop(&mut writes, inputs, key_pause);
        writes.0
    }

    #[test]
    fn a_key_pause_separates_each_key_from_other_input() {
        let pause = Duration::from_millis(10);
        let writes = written(Some(pause));
        let bytes: Vec<&[u8]> = writes.iter().map(|(_, bytes)| bytes.as_slice()).collect();
        assert_eq!(bytes, [b"y".as_slice(), b"\r", b"two\rlines", b"\r"]);
        for pair in writes.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= pause, "{writes:?}");
        }
    }

    #[test]
    fn without_a_key_pause_one_press_is_one_write() {
        let writes = written(None);
        let bytes: Vec<&[u8]> = writes.iter().map(|(_, bytes)| bytes.as_slice()).collect();
        assert_eq!(bytes, [b"y\r".as_slice(), b"two\rlines", b"\r"]);
    }

    /// A prompt that takes keys arriving together for pasted text accepts the
    /// Enter of one `press`, and still sees a paste as one.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn one_press_answers_a_prompt_that_detects_pastes() {
        let dir = tempfile::tempdir().unwrap();
        // Joins keys at most 8 ms apart. The calls before `ready` load what the
        // loop uses, so the first key isn't read late.
        let script = "$enter = [string][char]13; $yes = $false; \
            [Threading.Thread]::Sleep(8); $null = [Console]::KeyAvailable; \
            [Console]::WriteLine('ready'); \
            while ($true) { \
                $keys = [string][Console]::ReadKey($true).KeyChar; \
                [Threading.Thread]::Sleep(8); \
                while ([Console]::KeyAvailable) { \
                    $keys += [Console]::ReadKey($true).KeyChar; \
                    [Threading.Thread]::Sleep(8) \
                }; \
                if ($keys.Length -gt 1) { [Console]::WriteLine('pasted ' + $keys.Replace($enter, '/')) } \
                elseif ($yes -and $keys -eq $enter) { [Console]::WriteLine('answered') }; \
                $yes = $keys -eq 'y' \
            }";
        let powershell = format!(
            "{}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe",
            std::env::var("SystemRoot").unwrap()
        );
        let terminal = Terminal::spawn(
            prepared(&[&powershell, "-NoProfile", "-Command", script], dir.path()),
            80,
            24,
            super::super::Shared::new(),
            Profile::default(),
        )
        .unwrap();
        let shows = async |text: &str, seconds: u64| {
            let deadline = Instant::now() + Duration::from_secs(seconds);
            terminal
                .shared
                .until(deadline, |_| terminal.text().contains(text).then_some(()))
                .await
                .is_some()
        };
        let ready = shows("ready", 60).await;
        // Such a prompt groups keys by time, so a host that stalls it can join
        // separate keys or split a paste. One of a few tries has to succeed;
        // the tests above hold every press to its pauses.
        let mut answered = false;
        for _ in 0..5 {
            terminal.press(&["y".into(), "Enter".into()]).unwrap();
            answered = shows("answered", 3).await;
            if answered {
                break;
            }
        }
        let mut pasted = false;
        for _ in 0..5 {
            terminal.paste("yes\nno").unwrap();
            pasted = shows("pasted yes/no", 3).await;
            if pasted {
                break;
            }
        }
        let screen = terminal.text();
        terminal.stop().await;
        assert!(ready, "the prompt started: {screen}");
        assert!(answered, "one press answered the prompt: {screen}");
        assert!(pasted, "the paste arrived as one: {screen}");
    }

    fn prepared(argv: &[&str], cwd: &std::path::Path) -> Prepared {
        #[cfg(unix)]
        let env = [
            ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
            ("TERM".to_owned(), "xterm-256color".to_owned()),
        ]
        .into();
        // PowerShell needs the host's variables to start.
        #[cfg(windows)]
        let env = std::env::vars().collect();
        Prepared {
            argv: argv.iter().map(|arg| (*arg).to_owned()).collect(),
            env,
            cwd: cwd.to_path_buf(),
            applied: crate::isolation::Applied {
                tier: "environment",
                write_guard: "off",
                violation_reporting: false,
                network: "unrestricted",
                reason: None,
            },
            findings: crate::isolation::Findings::default(),
            monitor: None,
            proxy: None,
            container: None,
        }
    }

    /// A large paste into a program that does not read its input returns
    /// promptly, and the reader keeps draining output and answering queries
    /// meanwhile; a blocked write must hold neither the caller nor the reader.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn writes_to_a_program_that_does_not_read_block_neither_caller_nor_reader() {
        let dir = tempfile::tempdir().unwrap();
        let script = "stty raw -echo; echo ready; sleep 1; printf '\\033[6n'; head -c 200000 /dev/zero | tr '\\000' y; echo done; sleep 30";
        let shared = super::super::Shared::new();
        let terminal = Arc::new(
            Terminal::spawn(
                prepared(&["/bin/sh", "-c", script], dir.path()),
                80,
                24,
                shared.clone(),
                Profile::default(),
            )
            .unwrap(),
        );
        let contains = |needle: &[u8]| {
            shared
                .lock()
                .transcript
                .stdout
                .windows(needle.len())
                .any(|w| w == needle)
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while !contains(b"ready") && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(contains(b"ready"), "the program started");
        let (sent, returned) = std::sync::mpsc::channel();
        {
            let terminal = terminal.clone();
            std::thread::spawn(move || {
                let _ = terminal.write(&vec![b'a'; 1024 * 1024]);
                let _ = sent.send(());
            });
        }
        let prompt = returned.recv_timeout(Duration::from_secs(5)).is_ok();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !contains(b"done") && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let drained = contains(b"done");
        terminal.stop().await;
        assert!(
            prompt,
            "the write returned while the program was not reading"
        );
        assert!(drained, "the reader kept draining output after a query");
    }

    #[test]
    fn describes_styles_cursor_and_modes() {
        let mut parser = vt100::Parser::new(dimension(4), dimension(20), 0);
        parser.process(b"plain \x1b[1;31mbold\x1b[0m\r\n\x1b[?2004h\x1b[?1049h");
        let screen = describe(parser.screen());
        assert_eq!(screen["modes"]["bracketedPaste"], true);
        assert_eq!(screen["alternateScreen"], true);
        parser.process(b"\x1b[?1049l");
        let screen = describe(parser.screen());
        assert_eq!(screen["lines"][0], "plain bold");
        assert_eq!(screen["styles"][0]["col"], 6);
        assert_eq!(screen["styles"][0]["length"], 4);
        assert_eq!(screen["styles"][0]["style"]["bold"], true);
        assert_eq!(screen["styles"][0]["style"]["fg"], 1);
    }
}
