//! Live video and sound from one surface.
use canonic_driver_kit_core::video;
use std::{sync::mpsc::Receiver, time::Duration};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SoundSource {
    System,
    Microphone,
}

/// Times count from the start of the stream, so video and sound line up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Packet {
    /// A still picture repeats about once a second. A keyframe comes at least
    /// every three seconds.
    Video(video::Frame),
    /// 48 kHz stereo samples, interleaved left then right.
    Sound {
        source: SoundSource,
        time: Duration,
        samples: Vec<i16>,
    },
}

/// A blocking iterator over a live stream. It ends when the stream does.
///
/// Read it on its own thread. A reader that falls 256 packets behind loses the
/// packets that follow, and video then resumes at a keyframe.
#[derive(Debug)]
pub struct Stream(pub(super) Receiver<Packet>);

impl Iterator for Stream {
    type Item = Packet;

    fn next(&mut self) -> Option<Packet> {
        self.0.recv().ok()
    }
}
