//! Mobile feed adapters composed over Driver Kit's private media transport.
pub use canonic_driver_kit_media::media::{
    Frame, encode, encode_packet, h264_configuration, lengths,
};
use serde_json::Value;
use std::sync::Arc;

pub struct Media(canonic_driver_kit_media::media::Media);
impl std::ops::Deref for Media {
    type Target = canonic_driver_kit_media::media::Media;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl Media {
    pub async fn start() -> crate::error::Result<Self> {
        canonic_driver_kit_media::media::Media::start()
            .await
            .map(Self)
    }
    pub fn close(&mut self) -> crate::error::Result<()> {
        self.0.close()
    }
    #[cfg(target_os = "macos")]
    pub async fn device_preview(
        &self,
        source: Arc<crate::device_media::Source>,
        target: &Value,
    ) -> crate::error::Result<Value> {
        canonic_driver_kit_ios::preview::start_device_preview(&self.0, source, target).await
    }
    pub(crate) async fn preview(
        &self,
        source: Arc<crate::simulator::Source>,
        target: &Value,
        format: &str,
    ) -> crate::error::Result<Value> {
        canonic_driver_kit_ios::preview::start_simulator_preview(&self.0, source, target, format)
            .await
    }
}
