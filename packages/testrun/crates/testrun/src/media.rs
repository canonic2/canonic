//! Mobile feed adapters composed over the shared private media transport.
pub use canonic_testrun_media::media::{Frame, encode, encode_packet, h264_configuration, lengths};
use canonic_testrun_media::media::{Health, Preview};
#[cfg(target_os = "macos")]
mod device;
mod simulator;
pub struct Media(canonic_testrun_media::media::Media);
impl std::ops::Deref for Media {
    type Target = canonic_testrun_media::media::Media;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Media {
    pub async fn start() -> crate::error::Result<Self> {
        canonic_testrun_media::media::Media::start().await.map(Self)
    }
    pub fn close(&mut self) -> crate::error::Result<()> {
        self.0.close()
    }
}
