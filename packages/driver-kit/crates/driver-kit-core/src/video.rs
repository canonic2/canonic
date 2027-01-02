//! One encoded video frame, shared by capture drivers and viewer transport.
use std::time::Duration;

/// An H.264 frame as an Annex B access unit with four-byte start codes.
/// A keyframe carries its own parameter sets, so decoding can start there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Increases by one per captured frame. A gap means that frames were dropped.
    pub sequence: u64,
    pub width: u32,
    pub height: u32,
    /// Time since the stream started.
    pub time: Duration,
    pub keyframe: bool,
    pub data: Vec<u8>,
}
