//! Optional system GStreamer encoder and full-track decoder, worker-owned.
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::{
    ffi::{CString, c_char, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::NonNull,
};

unsafe extern "C" {
    fn sb_browser_gst_available() -> i32;
    fn sb_browser_gst_open(path: *const c_char, width: u32, height: u32) -> *mut c_void;
    fn sb_browser_gst_append(handle: *mut c_void, bytes: *const u8, length: usize, pts: u64)
    -> i32;
    fn sb_browser_gst_finish(handle: *mut c_void, end: u64) -> i32;
    fn sb_browser_gst_close(handle: *mut c_void);
    fn sb_browser_gst_verify(
        path: *const c_char,
        width: u32,
        height: u32,
        expected: u64,
        frames: *mut u64,
        last_pts: *mut u64,
        end: *mut u64,
    ) -> i32;
}

pub(in crate::browser) fn available() -> bool {
    // SAFETY: native initialization is guarded by pthread_once; only factory
    // discovery occurs here, without retaining a recording or caller memory.
    unsafe { sb_browser_gst_available() != 0 }
}

fn path_string(path: &Path) -> Result<CString> {
    CString::new(path.as_os_str().as_bytes()).map_err(|_| Error::invalid("Invalid recording path"))
}

pub(in crate::browser::recording) struct Writer {
    handle: NonNull<c_void>,
    width: u32,
    height: u32,
}

impl Writer {
    pub fn open(path: &Path, width: u32, height: u32) -> Result<Self> {
        if !available() {
            return Err(Error::new(
                "RECORDING_UNAVAILABLE",
                "Install GStreamer base, good, bad, ugly and libav plugins for Linux browser recording",
            ));
        }
        if width == 0
            || height == 0
            || width % 2 != 0
            || height % 2 != 0
            || width > 8192
            || height > 8192
            || u64::from(width) * u64::from(height) > 8_000_000
        {
            return Err(Error::new(
                "INVALID_MEDIA_FRAME",
                "Invalid Linux recording canvas",
            ));
        }
        let path = path_string(path)?;
        // SAFETY: native open copies the terminated path and returns sole
        // ownership of a capsule used and dropped on this recording worker.
        let handle = NonNull::new(unsafe { sb_browser_gst_open(path.as_ptr(), width, height) })
            .ok_or_else(|| Error::new("RECORDING_FAILED",
                "Cannot start the Linux encoder; inspect the recording directory and GStreamer runtime"))?;
        Ok(Self {
            handle,
            width,
            height,
        })
    }

    pub fn append(&mut self, jpeg: &[u8], pts: u64) -> Result<bool> {
        let pixels = super::super::pixels::nv12(jpeg, self.width, self.height)?;
        // SAFETY: the capsule is exclusive; the native writer copies the
        // bounded pixels before this call returns.
        match unsafe {
            sb_browser_gst_append(self.handle.as_ptr(), pixels.as_ptr(), pixels.len(), pts)
        } {
            0 => Ok(true),
            1 => Ok(false),
            _ => Err(Error::new(
                "RECORDING_FAILED",
                "Linux browser encoder could not append a frame",
            )),
        }
    }

    pub fn finish(self, end: u64) -> Result<()> {
        // SAFETY: finish has sole capsule access. Drop releases it even on a
        // bounded EOS timeout; a failed track is never registered as evidence.
        if unsafe { sb_browser_gst_finish(self.handle.as_ptr(), end) } != 0 {
            return Err(Error::new(
                "RECORDING_FAILED",
                "Linux browser recording finalization failed",
            ));
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // SAFETY: this capsule has one owner and is closed exactly once.
        unsafe { sb_browser_gst_close(self.handle.as_ptr()) };
    }
}

pub(in crate::browser::recording) fn verify(
    path: &Path,
    width: u32,
    height: u32,
    expected: u64,
) -> Result<Value> {
    let path = path_string(path)?;
    let mut frames = 0;
    let mut last_pts = 0;
    let mut end = 0;
    // SAFETY: terminated path and writable out pointers outlive the
    // bounded synchronous decoder. No native object survives verification.
    if unsafe {
        sb_browser_gst_verify(
            path.as_ptr(),
            width,
            height,
            expected,
            &mut frames,
            &mut last_pts,
            &mut end,
        )
    } != 0
    {
        return Err(Error::new(
            "INVALID_ARTIFACT",
            "Linux browser recording failed full-track decoding",
        ));
    }
    Ok(
        json!({"decodable":true,"verification":"full_track","decodedFrames":frames,"lastPtsNs":last_pts,"endNs":end,"timescale":1000000,"width":width,"height":height,
        "codec":"h264","container":"mp4","decoder":"gstreamer-avdec-h264"}),
    )
}

#[cfg(all(test, feature = "acceptance-browser-lifecycle"))]
#[test]
fn linux_encoder_preserves_static_duration_and_rejects_wrong_track() {
    assert!(available(), "Install the documented GStreamer plugins");
    let root = tempfile::tempdir().unwrap();
    let movie = root.path().join("recording.mp4");
    let pixels = image::RgbImage::from_pixel(66, 50, image::Rgb([220, 30, 40]));
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
        .encode_image(&pixels)
        .unwrap();
    let mut writer = Writer::open(&movie, 66, 50).unwrap();
    assert!(writer.append(&jpeg, 0).unwrap());
    assert!(writer.append(&jpeg, 2_000_000_000).unwrap());
    writer.finish(2_001_000_000).unwrap();
    let proof = verify(&movie, 66, 50, 2).unwrap();
    assert_eq!(proof["decodedFrames"], 2);
    assert_eq!(proof["lastPtsNs"], 2_000_000_000u64);
    super::super::verify_timing(&proof, 2_000_000_000, 2_001_000_000).unwrap();
    assert!(verify(&movie, 50, 66, 2).is_err());
    assert!(verify(&movie, 66, 50, 3).is_err());
    let varied = root.path().join("varied.mp4");
    let mut writer = Writer::open(&varied, 66, 50).unwrap();
    for pts in [0, 33_333_333, 2_345_678_901] {
        assert!(writer.append(&jpeg, pts).unwrap());
    }
    writer.finish(2_800_123_456).unwrap();
    let proof = verify(&varied, 66, 50, 3).unwrap();
    super::super::verify_timing(&proof, 2_345_678_901, 2_800_123_456).unwrap();
    // Two pre-start source frames can receive PTS 0 and 1 ns. The MP4 track
    // cannot represent that interval; declined frames must not enter its count.
    let quantized = root.path().join("quantized.mp4");
    let mut writer = Writer::open(&quantized, 66, 50).unwrap();
    assert!(writer.append(&jpeg, 0).unwrap());
    assert!(!writer.append(&jpeg, 1).unwrap());
    assert!(!writer.append(&jpeg, 999).unwrap());
    assert!(writer.append(&jpeg, 1_000).unwrap());
    assert!(writer.append(&jpeg, 33_333_333).unwrap());
    writer.finish(40_000_000).unwrap();
    let proof = verify(&quantized, 66, 50, 3).unwrap();
    super::super::verify_timing(&proof, 33_333_333, 40_000_000).unwrap();
    assert!(
        matches!(Writer::open(&root.path().join("missing/output.mp4"), 66, 50),
        Err(error) if error.code == "RECORDING_FAILED")
    );
}
