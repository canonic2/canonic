//! Live media packets from a helper, routed to the streams that want them.
//!
//! A packet is a 32-byte big-endian header and its payload. The header holds
//! `DKLM`, kind, keyframe flag, two zero bytes, stream, width, height,
//! microseconds (eight bytes) and payload length.
use crate::{Packet, Sound, SoundSource};
use canonic_driver_kit_core::video;
use std::{
    collections::HashMap,
    io::{ErrorKind, Read, Result},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
    },
    time::Duration,
};

const MAGIC: [u8; 4] = *b"DKLM";
const HEADER: usize = 32;
const MAX_PAYLOAD: usize = 16 * 1024 * 1024;
/// About two seconds of video with both kinds of sound, and longer without.
const BACKLOG: usize = 256;

/// Cloned into the thread that drains one helper.
#[derive(Clone, Default)]
pub(crate) struct Feed {
    /// The granted sound. Anything else a helper sends is dropped.
    sound: Sound,
    routes: Arc<Mutex<Routes>>,
}

#[derive(Default)]
struct Routes {
    live: HashMap<u32, Route>,
    /// The helper can send nothing more.
    ended: bool,
}

struct Route {
    sender: SyncSender<Packet>,
    sequence: u64,
    /// Later frames depend on one that was dropped.
    broken: bool,
}

impl Feed {
    pub(crate) fn new(sound: Sound) -> Self {
        Self {
            sound,
            ..Self::default()
        }
    }

    /// Returns nothing once the helper can send no more.
    pub(crate) fn open(&self, stream: u32) -> Option<Receiver<Packet>> {
        let mut routes = self.routes();
        if routes.ended {
            return None;
        }
        let (sender, packets) = sync_channel(BACKLOG);
        let route = Route {
            sender,
            sequence: 0,
            broken: false,
        };
        routes.live.insert(stream, route);
        Some(packets)
    }

    pub(crate) fn close(&self, stream: u32) {
        self.routes().live.remove(&stream);
    }

    pub(crate) fn clear(&self) {
        self.routes().live.clear();
    }

    /// End every stream for good.
    pub(crate) fn end(&self) {
        let mut routes = self.routes();
        routes.ended = true;
        routes.live.clear();
    }

    /// Drain a helper until it exits or breaks the format, then end its streams.
    /// Never wait for a consumer, so the helper can always finish a write.
    pub(super) fn run(&self, input: impl Read) {
        let _ = self.drain(input);
        self.end();
    }

    fn drain(&self, mut input: impl Read) -> Result<()> {
        // System libraries can log before the helper takes over this channel.
        let mut header = [0; HEADER];
        input.read_exact(&mut header[..4])?;
        while header[..4] != MAGIC {
            header.copy_within(1..4, 0);
            input.read_exact(&mut header[3..4])?;
        }
        input.read_exact(&mut header[4..])?;
        loop {
            let length = word(&header, 28) as usize;
            if header[..4] != MAGIC || length > MAX_PAYLOAD {
                return Err(ErrorKind::InvalidData.into());
            }
            let mut data = vec![0; length];
            input.read_exact(&mut data)?;
            self.deliver(&header, data)?;
            input.read_exact(&mut header)?;
        }
    }

    fn deliver(&self, header: &[u8; HEADER], data: Vec<u8>) -> Result<()> {
        let stream = word(header, 8);
        let mut routes = self.routes();
        let Some(route) = routes.live.get_mut(&stream) else {
            return Ok(());
        };
        let micros = (u64::from(word(header, 20)) << 32) | u64::from(word(header, 24));
        let time = Duration::from_micros(micros);
        let source = match header[4] {
            0 => {
                routes.live.remove(&stream);
                return Ok(());
            }
            1 => {
                let keyframe = header[5] != 0;
                route.sequence += 1;
                route.broken &= !keyframe;
                if route.broken {
                    return Ok(());
                }
                let packet = Packet::Video(video::Frame {
                    sequence: route.sequence,
                    width: word(header, 12),
                    height: word(header, 16),
                    time,
                    keyframe,
                    data,
                });
                route.broken = matches!(route.sender.try_send(packet), Err(TrySendError::Full(_)));
                return Ok(());
            }
            2 if self.sound.system => SoundSource::System,
            3 if self.sound.microphone => SoundSource::Microphone,
            2 | 3 => return Ok(()),
            _ => return Err(ErrorKind::InvalidData.into()),
        };
        let (samples, _) = data.as_chunks::<2>();
        let samples = samples.iter().map(|sample| i16::from_le_bytes(*sample));
        let _ = route.sender.try_send(Packet::Sound {
            source,
            time,
            samples: samples.collect(),
        });
        Ok(())
    }

    fn routes(&self) -> MutexGuard<'_, Routes> {
        self.routes.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn word(header: &[u8; HEADER], at: usize) -> u32 {
    u32::from_be_bytes([header[at], header[at + 1], header[at + 2], header[at + 3]])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(kind: u8, keyframe: bool, stream: u32, payload: &[u8]) -> Vec<u8> {
        let mut bytes = MAGIC.to_vec();
        bytes.extend([kind, u8::from(keyframe), 0, 0]);
        for value in [stream, 640, 480, 0, 1500] {
            bytes.extend(value.to_be_bytes());
        }
        bytes.extend(u32::try_from(payload.len()).unwrap().to_be_bytes());
        bytes.extend(payload);
        bytes
    }

    #[test]
    fn a_slow_reader_resumes_at_a_keyframe() {
        let feed = Feed::default();
        let packets = feed.open(1).unwrap();
        let mut input = packet(1, true, 1, b"key");
        for _ in 0..BACKLOG {
            input.extend(packet(1, false, 1, b"delta"));
        }
        // The last delta did not fit, so nothing that follows it can be decoded.
        assert!(feed.drain(input.as_slice()).is_err());
        assert_eq!(packets.try_iter().count(), BACKLOG);
        let later = [
            packet(1, false, 1, b"delta"),
            packet(1, true, 1, b"key"),
            packet(1, false, 1, b"delta"),
        ]
        .concat();
        feed.run(later.as_slice());
        let resumed: Vec<_> = packets
            .iter()
            .map(|packet| match packet {
                Packet::Video(frame) => (frame.sequence, frame.keyframe),
                Packet::Sound { .. } => unreachable!("no sound was sent"),
            })
            .collect();
        let next = BACKLOG as u64 + 3;
        assert_eq!(resumed, [(next, true), (next + 1, false)]);
    }

    #[test]
    fn an_oversized_packet_ends_every_stream() {
        let feed = Feed::default();
        let packets = feed.open(1).unwrap();
        let mut input = packet(1, true, 1, b"");
        input[28..32].copy_from_slice(&u32::MAX.to_be_bytes());
        feed.run(input.as_slice());
        assert!(packets.recv().is_err());
        // Nothing can feed a later stream, so it must not start.
        assert!(feed.open(2).is_none());
    }
}
