//! Program output: the complete stdout and stderr a goal asserts on, and an
//! interleaved, bounded chunk log that observations read incrementally
//! through an opaque cursor.

use crate::error::{Error, Result};
use canonic_mcp_kit::page::{Position, Scope};
use serde_json::{Value, json};
use std::collections::VecDeque;

/// Retained bytes of each complete stream.
pub(crate) const STREAM_LIMIT: usize = 16 * 1024 * 1024;
/// Retained bytes of the chunk log before the oldest chunks are dropped.
const LOG_LIMIT: usize = 4 * 1024 * 1024;
/// Default and maximum bytes one observation returns.
pub(crate) const READ_DEFAULT: usize = 16 * 1024;
pub(crate) const READ_MAX: usize = 256 * 1024;
/// Maximum bytes one wait returns. A wait can't be repeated for output it
/// already returned, so its largest result has to fit one manager reply:
/// JSON can write a byte as six, and the result holds the output twice.
pub(crate) const WAIT_MAX: usize = 64 * 1024;

/// Which stream a chunk came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Source {
    Stdout,
    Stderr,
    /// A terminal's combined output.
    Terminal,
    /// A protocol message, as JSON text.
    Message,
}

/// One piece of output. Positions count bytes of chunk text from 1, so a
/// position can name a byte inside a chunk: a read that stops mid-chunk
/// resumes there instead of skipping the chunk's rest.
#[derive(Clone, Debug)]
struct Chunk {
    /// The position of the chunk's first byte.
    start: u64,
    source: Source,
    text: String,
}

impl Chunk {
    fn end(&self) -> u64 {
        self.start + self.text.len() as u64
    }
}

/// Retained bytes of a terminal recording.
const RECORDING_LIMIT: usize = 4 * 1024 * 1024;

/// A terminal session as asciinema v2 events, kept as failure evidence.
#[derive(Debug)]
struct Recording {
    profile: super::capture::Profile,
    // A PTY read can end within a UTF-8 scalar.
    pending: Vec<u8>,
    started: std::time::Instant,
    cols: u16,
    rows: u16,
    /// Seconds since the start, event code (`o` output, `r` resize) and data.
    events: Vec<(f64, &'static str, String)>,
    size: usize,
    truncated: bool,
}

/// The output of one program session.
#[derive(Debug)]
pub(crate) struct Transcript {
    incarnation: [u8; 16],
    chunks: VecDeque<Chunk>,
    retained: usize,
    /// The position after the newest byte.
    next: u64,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
    pub(crate) truncated: bool,
    /// When the assertion buffers are full, keep the latest bytes separately.
    pub(crate) pipe_overflow: [Vec<u8>; 2],
    recording: Option<Recording>,
}

impl Default for Transcript {
    fn default() -> Self {
        Self {
            incarnation: *uuid::Uuid::new_v4().as_bytes(),
            chunks: VecDeque::new(),
            retained: 0,
            next: 1,
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
            recording: None,
            pipe_overflow: Default::default(),
        }
    }
}

/// One incremental read.
#[derive(Debug)]
pub(crate) struct Read {
    pub(crate) entries: Vec<Value>,
    pub(crate) text: String,
    pub(crate) next: u64,
    /// Output older than the cursor was dropped from the bounded log.
    pub(crate) skipped: bool,
    /// More output was available than the limit allowed.
    pub(crate) more: bool,
}

impl Transcript {
    pub(crate) fn push(&mut self, source: Source, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let stream = match source {
            Source::Stdout | Source::Terminal => Some(&mut self.stdout),
            Source::Stderr => Some(&mut self.stderr),
            Source::Message => None,
        };
        if let Some(stream) = stream {
            let room = STREAM_LIMIT.saturating_sub(stream.len());
            if room < bytes.len() {
                self.truncated = true;
                if source != Source::Terminal {
                    // One extra byte distinguishes a cut line from a complete one.
                    const LEN: usize = super::capture::PIPE_BYTES + 1;
                    let tail = &mut self.pipe_overflow[usize::from(source == Source::Stderr)];
                    if tail.is_empty() {
                        tail.extend_from_slice(&stream[stream.len().saturating_sub(LEN)..]);
                    }
                    let fresh = &bytes[bytes.len().saturating_sub(LEN)..];
                    tail.drain(..(tail.len() + fresh.len()).saturating_sub(LEN));
                    tail.extend_from_slice(fresh);
                }
            }
            stream.extend_from_slice(&bytes[..room.min(bytes.len())]);
        }
        let text = String::from_utf8_lossy(bytes).into_owned();
        if source == Source::Terminal
            && let Some(recording) = &mut self.recording
        {
            let mut data = std::mem::take(&mut recording.pending);
            data.extend_from_slice(bytes);
            if let Some(tail) = data
                .utf8_chunks()
                .last()
                .filter(|chunk| !chunk.invalid().is_empty())
                && std::str::from_utf8(tail.invalid()).is_err_and(|e| e.error_len().is_none())
            {
                recording.pending.extend_from_slice(tail.invalid());
                data.truncate(data.len() - recording.pending.len());
            }
            if !data.is_empty() {
                self.record("o", String::from_utf8_lossy(&data).into_owned());
            }
        }
        self.retained += text.len();
        let start = self.next;
        self.next += text.len() as u64;
        self.chunks.push_back(Chunk {
            start,
            source,
            text,
        });
        while self.retained > LOG_LIMIT {
            if let Some(old) = self.chunks.pop_front() {
                self.retained -= old.text.len();
            }
        }
    }
    /// Starts recording terminal output at `cols` x `rows`.
    pub(crate) fn start_recording(
        &mut self,
        cols: u16,
        rows: u16,
        profile: super::capture::Profile,
    ) {
        self.recording = Some(Recording {
            profile,
            pending: Vec::new(),
            started: std::time::Instant::now(),
            cols,
            rows,
            events: Vec::new(),
            size: 0,
            truncated: false,
        });
    }
    /// Records a terminal resize.
    pub(crate) fn resized(&mut self, cols: u16, rows: u16) {
        self.record("r", format!("{cols}x{rows}"));
    }
    fn record(&mut self, code: &'static str, data: String) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        if recording.truncated || recording.size + data.len() > RECORDING_LIMIT {
            recording.truncated = true;
            return;
        }
        recording.size += data.len();
        recording
            .events
            .push((recording.started.elapsed().as_secs_f64(), code, data));
    }
    /// The terminal recording as an asciinema v2 file.
    pub(crate) fn cast(&self) -> Option<String> {
        let recording = self.recording.as_ref()?;
        let mut header = json!({"version":2,"width":recording.cols,"height":recording.rows,"env":{"TERM":"xterm-256color"}});
        header["testrun_profile"] = json!(recording.profile);
        if recording.truncated || !recording.pending.is_empty() {
            header["testrun_truncated"] = json!(true);
            header["title"] = json!("Incomplete terminal recording");
        }
        let mut text = header.to_string();
        for (time, code, data) in &recording.events {
            text.push('\n');
            text.push_str(&json!([(time * 1e6).round() / 1e6, code, data]).to_string());
        }
        text.push('\n');
        Some(text)
    }
    /// The position after the newest output.
    pub(crate) fn end(&self) -> u64 {
        self.next
    }
    /// Whether any output arrived after `after`.
    pub(crate) fn has_output_since(&self, after: u64) -> bool {
        self.next > after
    }
    /// The index of the retained chunk holding position `at`, or of the
    /// first chunk after it.
    fn chunk_at(&self, at: u64) -> usize {
        self.chunks.partition_point(|chunk| chunk.end() <= at)
    }
    /// Output from position `after`, up to `limit` bytes of text.
    ///
    /// A chunk larger than `limit` is returned in pieces: `next` then names
    /// the first unreturned byte inside it, so the following read continues
    /// there. Pieces end on character boundaries, and a limit below one
    /// character still returns that character so reads always advance.
    pub(crate) fn read(&self, after: u64, limit: usize) -> Read {
        let first = self.chunks.front().map_or(self.next, |c| c.start);
        let skipped = after < first && after < self.next;
        let mut entries = Vec::new();
        let mut text = String::new();
        let start = after.max(first);
        let mut next = start;
        let mut more = false;
        for chunk in self.chunks.range(self.chunk_at(start)..) {
            // Only the first chunk can start before `start`.
            let mut offset = usize::try_from(start.saturating_sub(chunk.start))
                .unwrap_or(usize::MAX)
                .min(chunk.text.len());
            offset = chunk.text.ceil_char_boundary(offset);
            let rest = &chunk.text[offset..];
            if !text.is_empty() && text.len() + rest.len() > limit {
                more = true;
                break;
            }
            let mut piece = rest;
            if piece.len() > limit {
                let mut cut = piece.floor_char_boundary(limit);
                if cut == 0 {
                    cut = piece.ceil_char_boundary(1);
                }
                piece = &piece[..cut];
                more = cut < rest.len();
            }
            text.push_str(piece);
            entries.push(json!({"source":chunk.source,"text":piece}));
            next = chunk.start + (offset + piece.len()) as u64;
            if more {
                break;
            }
        }
        Read {
            entries,
            text,
            next,
            skipped,
            more,
        }
    }
    /// The position from which the newest output fits in `limit` bytes, at
    /// most the start of its last character.
    pub(crate) fn tail_start(&self, limit: usize) -> u64 {
        let Some(newest) = self.chunks.back() else {
            return self.next;
        };
        let last = newest.start + newest.text.floor_char_boundary(newest.text.len() - 1) as u64;
        let from = self.next.saturating_sub(limit as u64);
        let Some(chunk) = self.chunks.get(self.chunk_at(from)) else {
            return last;
        };
        // Only the oldest retained chunk can start after `from`.
        let offset = usize::try_from(from.saturating_sub(chunk.start)).unwrap_or(usize::MAX);
        let start = chunk.start + chunk.text.ceil_char_boundary(offset) as u64;
        start.min(last)
    }
    /// The last `limit` bytes of combined output.
    pub(crate) fn tail(&self, limit: usize) -> String {
        let mut pieces = Vec::new();
        let mut size = 0;
        for chunk in self.chunks.iter().rev() {
            if chunk.source == Source::Message {
                continue;
            }
            pieces.push(chunk.text.as_str());
            size += chunk.text.len();
            if size >= limit {
                break;
            }
        }
        pieces.reverse();
        super::tail(&pieces.concat(), limit).to_owned()
    }
    fn scope(target: &str) -> Scope {
        Scope::new(
            "program_output",
            canonic_mcp_kit::page::digest(target.as_bytes()),
        )
    }
    /// An opaque cursor for position `at` of `target`.
    pub(crate) fn cursor(&self, target: &str, at: u64) -> String {
        let mut key = at.to_be_bytes().to_vec();
        key.extend(self.incarnation);
        Self::scope(target)
            .encode(&Position::Keyset(key))
            .unwrap_or_default()
    }
    /// The position a cursor names; refuses cursors from another target or
    /// session, past the end or inside a character.
    pub(crate) fn position(&self, target: &str, cursor: &str) -> Result<u64> {
        let invalid = || {
            Error::new(
                "invalid_cursor",
                "The cursor does not belong to this target's output; observe again without cursor",
            )
        };
        match Self::scope(target).decode(cursor).map_err(|_| invalid())? {
            Position::Keyset(key) if key.len() == 24 && key[8..] == self.incarnation => {
                let at = u64::from_be_bytes(key[..8].try_into().map_err(|_| invalid())?);
                if at == 0 || at > self.next {
                    return Err(invalid());
                }
                if let Some(chunk) = self.chunks.get(self.chunk_at(at))
                    && at > chunk.start
                    && !chunk
                        .text
                        .is_char_boundary(usize::try_from(at - chunk.start).map_err(|_| invalid())?)
                {
                    return Err(invalid());
                }
                Ok(at)
            }
            _ => Err(invalid()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_capture_keeps_final_errors_after_the_stream_limit() {
        let mut transcript = Transcript::default();
        transcript.stderr.resize(STREAM_LIMIT, b'x');
        transcript.push(Source::Stderr, b"\nfinal ");
        transcript.push(Source::Stderr, b"error");
        assert!(transcript.truncated);
        assert!(transcript.pipe_overflow[1].ends_with(b"\nfinal error"));
        assert_eq!(
            transcript.pipe_overflow[1].len(),
            super::super::capture::PIPE_BYTES + 1
        );
    }

    #[test]
    fn terminal_capture_records_split_unicode() {
        let mut transcript = Transcript::default();
        transcript.start_recording(80, 24, Default::default());
        for chunk in "✓界".as_bytes().chunks(2) {
            transcript.push(Source::Terminal, chunk);
        }
        let cast = transcript.cast().unwrap();
        assert!(cast.contains('✓') && cast.contains('界') && !cast.contains('�'));
    }

    #[test]
    fn reads_incrementally_with_cursors() {
        let mut transcript = Transcript::default();
        transcript.push(Source::Stdout, b"hello ");
        transcript.push(Source::Stderr, b"warn\n");
        let first = transcript.read(1, READ_DEFAULT);
        assert_eq!(first.text, "hello warn\n");
        let cursor = transcript.cursor("command:a", first.next);
        transcript.push(Source::Stdout, b"world\n");
        let position = transcript.position("command:a", &cursor).unwrap();
        assert_eq!(transcript.read(position, READ_DEFAULT).text, "world\n");
        assert_eq!(transcript.stdout, b"hello world\n");
        assert_eq!(transcript.stderr, b"warn\n");
        assert_eq!(
            transcript.position("command:b", &cursor).unwrap_err().code,
            "invalid_cursor"
        );
        assert_eq!(
            Transcript::default()
                .position("command:a", &cursor)
                .unwrap_err()
                .code,
            "invalid_cursor"
        );
    }

    #[test]
    fn limits_reads_and_tails() {
        let mut transcript = Transcript::default();
        for _ in 0..10 {
            transcript.push(Source::Terminal, b"0123456789");
        }
        let read = transcript.read(1, 25);
        assert_eq!(read.text.len(), 20);
        assert!(read.more);
        assert_eq!(transcript.tail(15), "567890123456789");
    }

    /// A read from the tail returns the newest output that fits the limit,
    /// wherever its chunks begin.
    #[test]
    fn a_tail_read_ends_with_the_newest_output() {
        let mut transcript = Transcript::default();
        assert_eq!(transcript.tail_start(10), 1);
        transcript.push(Source::Stdout, b"first");
        transcript.push(Source::Stdout, "second é".as_bytes());
        for (limit, expected) in [
            (100, "firstsecond é"),
            (11, "stsecond é"),
            (9, "second é"),
            (4, "d é"),
            (3, " é"),
            // Limits that cut or cannot hold the last character.
            (2, "é"),
            (1, "é"),
        ] {
            let read = transcript.read(transcript.tail_start(limit), limit);
            assert_eq!(read.text, expected, "limit {limit}");
            assert!(!read.more, "limit {limit}");
        }
    }

    /// A chunk larger than the read limit continues at the next cursor
    /// instead of losing its rest, and every page ends on a character
    /// boundary.
    #[test]
    fn reads_a_chunk_larger_than_the_limit_across_cursors() {
        let mut transcript = Transcript::default();
        let large = format!("{}end", "é".repeat(5000));
        transcript.push(Source::Stdout, large.as_bytes());
        transcript.push(Source::Stderr, b"next");
        let mut after = 1;
        let mut text = String::new();
        for _ in 0..10 {
            let cursor = transcript.cursor("command:a", after);
            let read = transcript.read(transcript.position("command:a", &cursor).unwrap(), 4097);
            assert!(read.text.len() <= 4097);
            text.push_str(&read.text);
            after = read.next;
            if !read.more {
                break;
            }
        }
        assert_eq!(text, format!("{large}next"));
        assert!(!transcript.read(after, 4097).more);
        assert!(transcript.read(after, 4097).text.is_empty());
        // A cursor naming the inside of a character is not one Testrun made.
        let inside = transcript.cursor("command:a", 2);
        assert_eq!(
            transcript.position("command:a", &inside).unwrap_err().code,
            "invalid_cursor"
        );
    }

    /// A limit smaller than one character still advances by one character.
    #[test]
    fn a_limit_below_one_character_still_advances() {
        let mut transcript = Transcript::default();
        transcript.push(Source::Stdout, "éa".as_bytes());
        let first = transcript.read(1, 1);
        assert_eq!((first.text.as_str(), first.more), ("é", true));
        let second = transcript.read(first.next, 1);
        assert_eq!((second.text.as_str(), second.more), ("a", false));
    }

    #[test]
    fn records_terminal_sessions_as_casts() {
        let mut transcript = Transcript::default();
        assert_eq!(transcript.cast(), None);
        transcript.start_recording(80, 24, Default::default());
        transcript.push(Source::Terminal, b"hi\r\n");
        transcript.resized(100, 30);
        let cast = transcript.cast().unwrap();
        let lines: Vec<Value> = cast
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines[0]["version"], 2);
        assert_eq!(lines[0]["width"], 80);
        assert_eq!(lines[1][1], "o");
        assert_eq!(lines[1][2], "hi\r\n");
        assert_eq!(
            (&lines[2][1], &lines[2][2]),
            (&json!("r"), &json!("100x30"))
        );
    }
}
