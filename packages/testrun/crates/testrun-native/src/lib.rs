//! Owned native bridge linkage and complete video-track verification.
#[cfg(target_os = "macos")]
mod video {
    use canonic_testrun_foundation::error::{Error, Result};
    use std::ffi::{CString, c_char};
    unsafe extern "C" {
        fn sb_video_track_verify(
            path: *const c_char,
            frames: *mut u64,
            width: *mut u32,
            height: *mut u32,
            last_pts: *mut u64,
            budget_seconds: f64,
        ) -> i32;
    }
    fn cstring(value: &str) -> Result<CString> {
        CString::new(value).map_err(|_| Error::invalid("Native identifier contains a NUL byte"))
    }
    pub fn verify_video_track(path: &std::path::Path) -> Result<serde_json::Value> {
        let path = cstring(
            path.to_str()
                .ok_or_else(|| Error::invalid("Video path is not UTF-8"))?,
        )?;
        let mut width = 0;
        let mut height = 0;
        let mut frames = 0;
        let mut last_pts = 0;
        // SAFETY: the path and output pointers remain valid throughout this call.
        let status = unsafe {
            sb_video_track_verify(
                path.as_ptr(),
                &mut frames,
                &mut width,
                &mut height,
                &mut last_pts,
                60.0,
            )
        };
        if status != 0 {
            return Err(Error::new(
                if status == -2 {
                    "TIMEOUT"
                } else {
                    "INVALID_ARTIFACT"
                },
                if status == -2 {
                    "Full-track video verification exhausted its budget"
                } else {
                    "Native video artifact did not decode completely"
                },
            )
            .details(serde_json::json!({"nativeStatus":status,"decodedFrames":frames})));
        }
        Ok(
            serde_json::json!({"decodable":true,"verification":"full_track","width":width,"height":height,"decodedFrames":frames,"lastPtsNs":last_pts}),
        )
    }
}
#[cfg(target_os = "macos")]
pub use video::verify_video_track;
